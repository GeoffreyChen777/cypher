// Transcript scroll tracking and the jump-to-bottom button.

import SwiftUI
import UIKit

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
@MainActor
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
    /// Visible scroll container height (`geo.containerSize.height`), excluding
    /// safe-area/composer insets (and NOT subtracting `.defaultScrollAnchor`
    /// alignment insets). Used to detect short transcripts where content fits
    /// inside the viewport without overflowing.
    @ObservationIgnored var containerHeight: CGFloat = 0
    /// Container plus bottom inset: the longest correction still glided.
    @ObservationIgnored var viewportHeight: CGFloat = 0
    @ObservationIgnored var pinned = true
    @ObservationIgnored var motion = TranscriptScrollMotion()
    var userScrolling: Bool { motion.userScrolling }
    /// Programmatic spring deadline — correctPin stays quiet until it passes.
    @ObservationIgnored var animatingUntil: TimeInterval = 0
    /// Measured on-screen frames for correctPin: the transcript's bottom pad
    /// (written here) and the composer inset's top edge (written by
    /// SessionView, which owns the inset). Optional so valid `<= 0` global
    /// coordinates (overshot past top of viewport) remain distinct from an
    /// unrealized/disappeared pad (`nil`).
    @ObservationIgnored var padGlobalMaxY: CGFloat?
    @ObservationIgnored var padOwner: UUID?
    @ObservationIgnored var padRowId: String?
    @ObservationIgnored var padToken: UUID?
    /// Wakes `TranscriptView.settleToBottom()` as soon as pad/boundary frames arrive.
    @ObservationIgnored let padSignal = PadReportSignal()
    /// Number of settle loop iterations taken by the latest `settleToBottom()` (tests/diagnostics).
    @ObservationIgnored var lastSettleAttempts = 0
    /// Latest turn-scrubber jump; an older jump's trailing landing yields.
    @ObservationIgnored var turnJump: UInt64 = 0
    /// Paging: an earlier page was shown above the reader and awaits its
    /// matching layout pass (`TranscriptPageReveal`).
    @ObservationIgnored var pendingPageReveal: PendingPageReveal?
    var revealPending: Bool { pendingPageReveal != nil }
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
    /// Safety timeout for `keyboardTransitioning` in case UIKit drops a paired
    /// `didShow`/`didHide` notification (e.g. cancelled interactive dismiss).
    static let keyboardTransitionTimeout: TimeInterval = 1.0
    /// True between UIKit's keyboardWillShow/Hide and didShow/Hide — the
    /// no-correct window (flipped by SessionView / SideChatSheet).
    @ObservationIgnored var keyboardTransitioning = false
    @ObservationIgnored private var keyboardTransitionGeneration: UInt64 = 0
    @ObservationIgnored private var keyboardTransitionDeadline: TimeInterval = 0
    @ObservationIgnored private var keyboardTransitionTimeoutTask: Task<Void, Never>?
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
    /// Coalesces synchronous `.onChange` tail-follow triggers (local send,
    /// empty→non-empty hydration, contentSignature) into at most one next-turn
    /// `followTail()` pass after SwiftUI commits the new row.
    @ObservationIgnored var followTailQueued = false
    @ObservationIgnored var followTailAnimated = false
    @ObservationIgnored var followTailForceLand = false
    /// Coalesces near-top scroll-geometry paging checks off the geometry pass.
    @ObservationIgnored var pageEarlierQueued = false
    /// Preserves `force: true` across deferred corrections (while `isMoving`,
    /// `blocksPositioning`, or `animatingUntil` delays `correctPin(force: true)`).
    @ObservationIgnored var pendingForceCorrection = false
    /// Set when a local send just queued so an already-settled empty transcript
    /// shows the first message immediately without flipping back to `settled = false`.
    @ObservationIgnored var pendingLocalSend = false
    /// Last `SessionStore.localSendSequence` already handled via `scrollToBottomAfterSend()`.
    @ObservationIgnored var lastHandledLocalSendSequence: UInt64 = 0
    /// Set by TranscriptView; SessionView / SideChatSheet invoke it on didShow/didHide.
    @ObservationIgnored var requestCorrection: () -> Void = {}
    /// Set by TranscriptView; composers and shortcut senders invoke it after a
    /// successful send to re-pin and scroll back to the tail.
    @ObservationIgnored var requestScrollToBottom: () -> Void = {}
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

    /// True when measured scroll content fits inside the visible scroll
    /// container, so `.defaultScrollAnchor(.bottom, for: .alignment)` aligns
    /// the stack at `scrollY == 0` via top content inset.
    var contentFitsInViewport: Bool {
        TranscriptScrollViewport.contentFitsInViewport(
            contentHeight: contentHeight,
            containerHeight: containerHeight)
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

    /// Records a bottom-pad geometry update tagged with the reporting view's
    /// `owner`, `rowId`, and per-probe `token`. Accepts any finite coordinate,
    /// including `<= 0` when overscroll pushes the tail above the viewport.
    @discardableResult
    func recordPadFrame(_ globalMaxY: CGFloat, owner: UUID, rowId: String, token: UUID) -> Bool {
        guard globalMaxY.isFinite else { return false }
        padGlobalMaxY = globalMaxY
        padOwner = owner
        padRowId = rowId
        padToken = token
        return true
    }

    /// Clears the recorded bottom-pad coordinate only if the disappearing probe
    /// still owns it, preventing a retiring tail row's late `onDisappear` from
    /// clobbering the new tail row's freshly reported coordinate.
    func clearPadFrame(owner: UUID, rowId: String, token: UUID) {
        guard padOwner == owner, padRowId == rowId, padToken == token else { return }
        padGlobalMaxY = nil
        padRowId = nil
        padToken = nil
    }

    /// Explicitly invalidates the recorded bottom-pad coordinate (for example
    /// clearing the empty-transcript placeholder probe before hydrated rows
    /// settle, without wiping a real row's freshly reported coordinate).
    func invalidatePadFrame(owner: UUID? = nil, matchingRowId: String? = nil) {
        if let owner, padOwner != owner { return }
        if let matchingRowId, padRowId != matchingRowId { return }
        padGlobalMaxY = nil
        padRowId = nil
        padToken = nil
    }

    /// Measured distance from the bottom pad to the active bottom boundary when
    /// both are valid, falling back to raw `distanceFromBottom`.
    func effectiveDistanceFromBottom(owner: UUID? = nil) -> CGFloat {
        let validPad: CGFloat? =
            if let pad = padGlobalMaxY, pad.isFinite, owner == nil || padOwner == owner {
                pad
            } else {
                nil
            }
        return TranscriptBottomDistance.effective(
            rawDistance: distanceFromBottom,
            padGlobalMaxY: validPad,
            boundaryGlobalY: pinBoundaryGlobalY)
    }

    /// Clears any in-flight earlier-page reveal and anchor state.
    func clearPendingPageReveal() {
        pendingPageReveal = nil
        revealAnchorId = nil
        revealAnchorSeen = nil
        revealTarget = nil
    }

    /// Starts or ends a keyboard transition window with a generation-guarded
    /// timeout fallback so dropped/cancelled UIKit notifications never wedge
    /// `keyboardTransitioning` at `true`. When driven by `SessionScrollCoordinator`,
    /// `triggerCorrectionOnTimeout` is `false` because the coordinator owns the
    /// single timeout callback for the active topic.
    func setKeyboardTransitioning(
        _ transitioning: Bool,
        timeout: TimeInterval = ScrollState.keyboardTransitionTimeout,
        now: TimeInterval = Date().timeIntervalSinceReferenceDate,
        triggerCorrectionOnTimeout: Bool = true
    ) {
        keyboardTransitionGeneration &+= 1
        let generation = keyboardTransitionGeneration
        keyboardTransitionTimeoutTask?.cancel()
        keyboardTransitionTimeoutTask = nil
        keyboardTransitioning = transitioning
        guard transitioning else {
            keyboardTransitionDeadline = 0
            return
        }
        let clampedTimeout = max(0.05, timeout)
        keyboardTransitionDeadline = now + clampedTimeout
        guard triggerCorrectionOnTimeout else { return }
        keyboardTransitionTimeoutTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(clampedTimeout))
            guard let self, !Task.isCancelled, self.keyboardTransitionGeneration == generation else { return }
            self.keyboardTransitionTimeoutTask = nil
            guard self.keyboardTransitioning else { return }
            self.keyboardTransitioning = false
            self.keyboardTransitionDeadline = 0
            self.requestCorrection()
        }
    }

    /// True while a keyboard transition is active and has not passed its timeout.
    func isKeyboardTransitionActive(now: TimeInterval = Date().timeIntervalSinceReferenceDate) -> Bool {
        guard keyboardTransitioning else { return false }
        if keyboardTransitionDeadline > 0, now >= keyboardTransitionDeadline {
            keyboardTransitioning = false
            keyboardTransitionDeadline = 0
            keyboardTransitionTimeoutTask?.cancel()
            keyboardTransitionTimeoutTask = nil
            return false
        }
        return true
    }

    /// Re-engages bottom pin and asks the active `TranscriptView` to scroll to
    /// the newly sent message (including when unpinned, multi-page, or keyboard-up).
    func scrollToBottomAfterSend() {
        pinned = true
        if showJump { showJump = false }
        clearPendingPageReveal()
        animatingUntil = 0
        pinGuard.reset()
        pendingForceCorrection = true
        pendingLocalSend = true
        requestScrollToBottom()
    }
}

/// Reusable UIKit keyboard lifecycle observer shared by `SessionView` and
/// `SideChatSheet` so every transcript with a composer handles `willShow`/
/// `didShow`/`willHide`/`didHide` with timeout protection.
struct TranscriptKeyboardTransitionModifier: ViewModifier {
    let activeScroll: @MainActor () -> ScrollState
    let setTransitioning: @MainActor (Bool) -> Void

    func body(content: Content) -> some View {
        content
            .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)) { _ in
                let active = activeScroll()
                if !active.userScrolling,
                    active.effectiveDistanceFromBottom() <= TranscriptView.stickThreshold
                {
                    active.pinned = true
                }
                setTransitioning(true)
            }
            .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardDidShowNotification)) { _ in
                setTransitioning(false)
                activeScroll().requestCorrection()
            }
            .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in
                setTransitioning(true)
            }
            .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardDidHideNotification)) { _ in
                setTransitioning(false)
                activeScroll().requestCorrection()
            }
    }
}

extension View {
    func transcriptKeyboardTracking(scroll: ScrollState) -> some View {
        modifier(
            TranscriptKeyboardTransitionModifier(
                activeScroll: { scroll },
                setTransitioning: { scroll.setKeyboardTransitioning($0) }))
    }

    func transcriptKeyboardTracking(
        activeScroll: @escaping @MainActor () -> ScrollState,
        setTransitioning: @escaping @MainActor (Bool) -> Void
    ) -> some View {
        modifier(
            TranscriptKeyboardTransitionModifier(
                activeScroll: activeScroll,
                setTransitioning: setTransitioning))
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
                .floatingGlassSurface(in: Circle(), interactive: true)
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
