// Transcript scroll tracking and the jump-to-bottom button.

import SwiftUI

/// Event-driven wakeup signal fired when `TranscriptView`'s bottom pad or
/// viewport boundary reports a layout frame, letting `settleToBottom()` reveal
/// warm transcripts on frame 0/1 instead of waiting out 50ms sleep ticks.
@MainActor
final class PadReportSignal {
    private var waiters: [UUID: CheckedContinuation<Void, Never>] = [:]

    nonisolated init() {}

    func notify() {
        guard !waiters.isEmpty else { return }
        let pending = Array(waiters.values)
        waiters.removeAll()
        for continuation in pending {
            continuation.resume()
        }
    }

    func wait(timeoutNs: UInt64) async {
        guard !Task.isCancelled else { return }
        let id = UUID()
        await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                waiters[id] = continuation
                Task { @MainActor [weak self] in
                    try? await Task.sleep(nanoseconds: timeoutNs)
                    if let pending = self?.waiters.removeValue(forKey: id) {
                        pending.resume()
                    }
                }
            }
        } onCancel: {
            Task { @MainActor [weak self] in
                if let pending = self?.waiters.removeValue(forKey: id) {
                    pending.resume()
                }
            }
        }
    }
}

/// Per-frame scroll tracking for the transcript. Only `showJump` is
/// observable — everything else is written every scroll frame and read only
/// inside closures/the settle loop, so observation (and with it, whole-body
/// re-evaluation per frame) must not see those writes.
@Observable
final class ScrollState {
    /// Flips at the jump threshold; observed by JumpToBottomButton alone.
    var showJump = false
    /// Something sits at the status row's trailing end (a workspace's "need
    /// you", the subagents count): the jump button rises clear of the row
    /// instead of dipping into it. Set by SessionView, which lays out the
    /// row; observed by JumpToBottomButton alone.
    var statusRowTrailing = false
    @ObservationIgnored var distanceFromBottom: CGFloat = 0
    @ObservationIgnored var contentHeight: CGFloat = 0
    /// Scroll position in `ScrollPosition.scrollTo(y:)` coordinates (the
    /// content offset plus the top inset). Measured nudges add to this.
    @ObservationIgnored var scrollY: CGFloat = 0
    /// Container plus bottom inset: the longest correction still glided.
    @ObservationIgnored var viewportHeight: CGFloat = 0
    @ObservationIgnored var pinned = true
    @ObservationIgnored var motion = TranscriptScrollMotion()
    var userScrolling: Bool { motion.userScrolling }
    /// Programmatic spring deadline — correctPin stays quiet until it passes.
    @ObservationIgnored var animatingUntil: TimeInterval = 0
    /// Measured on-screen frames for correctPin: the transcript's bottom pad
    /// (written here) and the composer inset's top edge (written by
    /// SessionView, which owns the inset).
    @ObservationIgnored var padGlobalMaxY: CGFloat = 0
    @ObservationIgnored var padOwner: UUID?
    /// Wakes `TranscriptView.settleToBottom()` as soon as pad/boundary frames arrive.
    @ObservationIgnored let padSignal = PadReportSignal()
    /// Number of settle loop iterations taken by the latest `settleToBottom()` (tests/diagnostics).
    @ObservationIgnored var lastSettleAttempts = 0
    /// Latest turn-scrubber jump; an older jump's trailing landing yields.
    @ObservationIgnored var turnJump: UInt64 = 0
    /// Paging: a page was shown above the reader, and the next content-height
    /// change (its layout) moves the offset by the page's height.
    @ObservationIgnored var revealPending = false
    @ObservationIgnored var revealGeneration: UInt64 = 0
    /// The row a page was shown above, held at `revealAnchorY` (its global
    /// minY then) while the page's rows near it measure, until
    /// `revealSettleUntil`.
    @ObservationIgnored var revealAnchorId: String?
    @ObservationIgnored var revealAnchorY: CGFloat = 0
    @ObservationIgnored var revealSettleUntil: TimeInterval = 0
    /// The anchor row's latest global minY.
    @ObservationIgnored var revealAnchorSeen: CGFloat?
    /// Where the last reveal scroll was sent: a layout from before it landed
    /// doesn't count.
    @ObservationIgnored var revealTarget: CGFloat?
    @ObservationIgnored var revealSettleQueued = false
    /// The earlier-messages loader's global maxY — where the first shown row
    /// starts — while it's realized.
    @ObservationIgnored var loaderMaxY: CGFloat?
    @ObservationIgnored var insetTopGlobalY: CGFloat = 0
    /// Fallback bottom boundary measured on the transcript's own `ScrollView`
    /// frame (already inset by safe area and any bottom `.safeAreaBar`). Used
    /// whenever a host view has not reported `insetTopGlobalY`.
    @ObservationIgnored var viewportBottomGlobalY: CGFloat = 0
    /// When the boundary last moved — correctPin trails transitions.
    @ObservationIgnored var insetTopChangedAt: TimeInterval = 0
    /// True between UIKit's keyboardWillShow/Hide and didShow/Hide — the
    /// no-correct window (flipped by SessionView, which owns the notifications).
    @ObservationIgnored var keyboardTransitioning = false
    /// Trailing re-check dedupe: one scheduled correction at a time.
    @ObservationIgnored var correctionScheduled = false
    @ObservationIgnored var correctionGeneration: UInt64 = 0
    /// Loop-breaking state machine guarding `correctPin()` against zero-progress
    /// retries and layout-feedback oscillations.
    @ObservationIgnored var pinGuard = TranscriptPinGuard()
    /// Coalesces synchronous geometry callbacks into at most one next-turn
    /// `correctPin()` pass per main-actor turn.
    @ObservationIgnored var pinCorrectionQueued = false
    @ObservationIgnored var pinCorrectionForce = false
    /// Set by TranscriptView; SessionView invokes it on didShow/didHide.
    @ObservationIgnored var requestCorrection: () -> Void = {}
    /// Effective reading-column width (`min(containerWidth, maxContentWidth)`),
    /// used to detect sidebar/rotation reflows that change wrapped row heights.
    @ObservationIgnored var readingWidth: CGFloat = 0
    /// Currently visible transcript row ids in top-to-bottom order (updated by
    /// `onScrollTargetVisibilityChange`, non-observable so scrolling never
    /// invalidates `TranscriptView.body`).
    @ObservationIgnored var visibleRowIds: [String] = []
    /// Active width-change reflow stabilization deadline; suppresses mid-reflow
    /// animated `correctPin` springs and false re-pins while the dedicated
    /// width-settle task holds the bottom or visible-row anchor.
    @ObservationIgnored var widthReflowUntil: TimeInterval = 0
    /// Visible top row anchored across an unpinned width change (retained across
    /// back-to-back panel toggles until the reflow settles or the user scrolls).
    @ObservationIgnored var widthAnchorId: String?
    /// Monotonic token cancelling older width-reflow settle passes.
    @ObservationIgnored var widthReflowGeneration: UInt64 = 0

    /// Active global-Y bottom boundary that the transcript's bottom pad meets
    /// while pinned: the host-reported inset top edge when present, otherwise
    /// the transcript `ScrollView`'s own measured safe-area bottom edge.
    var pinBoundaryGlobalY: CGFloat {
        if insetTopGlobalY > 0 { return insetTopGlobalY }
        return viewportBottomGlobalY > 0 ? viewportBottomGlobalY : 0
    }

    /// Records the host's bottom inset global minY and resets `pinGuard` when
    /// the boundary moves enough to warrant fresh convergence.
    func updateInsetTop(_ globalY: CGFloat, now: TimeInterval = Date().timeIntervalSinceReferenceDate) {
        guard globalY.isFinite else { return }
        let previous = insetTopGlobalY
        insetTopGlobalY = globalY
        insetTopChangedAt = now
        if abs(globalY - previous) > 1 {
            pinGuard.reset()
        }
    }

    /// Records the `ScrollView`'s own global maxY (quantized to 0.5pt to ignore
    /// sub-pixel jitter). Returns `true` when the value changed by more than
    /// 0.5pt, resetting `pinGuard` if this fallback is the active boundary.
    @discardableResult
    func updateViewportBottom(_ globalY: CGFloat) -> Bool {
        guard globalY.isFinite, globalY > 0 else { return false }
        let quantized = (globalY * 2).rounded() / 2
        guard abs(quantized - viewportBottomGlobalY) > 0.5 else { return false }
        viewportBottomGlobalY = quantized
        if insetTopGlobalY <= 0 {
            pinGuard.reset()
        }
        return true
    }
}

struct JumpToBottomButton: View {
    let scroll: ScrollState
    let action: () -> Void

    var body: some View {
        ZStack(alignment: .bottomTrailing) {
            if scroll.showJump {
                Button(action: action) {
                    Image(systemName: "arrow.down")
                        .font(.system(size: 14, weight: .medium))
                        .foregroundStyle(Theme.text)
                        .frame(width: 36, height: 36)
                }
                .glassEffect(.regular.interactive(), in: Circle())
                .transition(.opacity.combined(with: .move(edge: .bottom)))
            }
        }
        // 12pt above the COMPOSER, not the safe-area edge: the edge sits
        // atop the 24pt status-strip band (SessionView's inset), so dip into
        // it — the strip never hit-tests. Its trailing end can hold
        // capsules, though: then rise 8pt above the row instead.
        .padding(.bottom, scroll.statusRowTrailing ? 8 : -12)
        .motionAnimation(Motion.fadeQuick, value: scroll.showJump)
        .motionAnimation(Motion.fadeQuick, value: scroll.statusRowTrailing)
    }
}
