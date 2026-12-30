// Scroll-phase tracker that tells transcript auto-scroll when the user's
// touch, deceleration and bounce have fully settled.

import SwiftUI

/// Automatic positioning must yield from the first touch (tracking), through
/// dragging/deceleration, until the last bounce geometry has settled. Negative
/// bottom distance during this interval is rubber-banding, not a broken layout.
struct TranscriptScrollMotion {
    static let quietInterval: TimeInterval = 0.15
    private(set) var phase: ScrollPhase = .idle
    private(set) var waitingForQuiet = false
    /// True only when the current quiet tail followed user-driven scrolling
    /// (`tracking` / `interacting` / `decelerating`), never a programmatic `.animating` scroll.
    private(set) var waitingAfterUserScroll = false
    private(set) var quietUntil: TimeInterval = 0

    var userScrolling: Bool {
        phase == .tracking || phase == .interacting || phase == .decelerating
    }

    var isMoving: Bool { phase != .idle }

    mutating func changed(to phase: ScrollPhase, now: TimeInterval) {
        self.phase = phase
        if phase != .idle {
            waitingForQuiet = true
            if userScrolling {
                waitingAfterUserScroll = true
            }
        } else if waitingForQuiet {
            quietUntil = now + Self.quietInterval
        }
    }

    mutating func geometryChanged(now: TimeInterval) {
        if phase == .idle, waitingForQuiet {
            quietUntil = now + Self.quietInterval
        }
    }

    func blocksPositioning(now: TimeInterval) -> Bool {
        isMoving || (waitingForQuiet && now < quietUntil)
    }

    /// Streaming may smoothly retarget its own spring, but must never take
    /// ownership from a touch, native momentum or the following bounce tail.
    func blocksContentFollowing(now: TimeInterval) -> Bool {
        phase == .animating ? false : blocksPositioning(now: now)
    }

    mutating func didSettle() {
        waitingForQuiet = false
        waitingAfterUserScroll = false
    }

    /// Whether a decreasing `distanceFromBottom` into the re-stick band may
    /// re-engage the bottom pin. Only user-driven scrolling (or its immediate
    /// bounce tail outside an active width-reflow window) may re-stick; layout
    /// shrinks or programmatic scrolls must never hijack an unpinned reader.
    func allowsPinReengagement(now: TimeInterval, widthReflowUntil: TimeInterval) -> Bool {
        if userScrolling { return true }
        return waitingAfterUserScroll && now < quietUntil && now >= widthReflowUntil
    }
}

/// Pure snapshot of transcript scroll geometry passed into `TranscriptPinGuard`.
struct TranscriptPinSnapshot: Equatable {
    let pinned: Bool
    let settled: Bool
    let padGlobalMaxY: CGFloat?
    let boundaryGlobalY: CGFloat
    let scrollY: CGFloat
    let viewportHeight: CGFloat
    let lastRowId: String?
    /// True when raw scroll geometry reports the viewport stranded past the
    /// content end (`distanceFromBottom < -1`) even if the bottom pad row was
    /// pushed off-screen and unrealized (`padGlobalMaxY == nil`).
    var strandedPastBottom: Bool = false
}

/// Snapshot of an in-flight earlier-page reveal (`pageEarlier()`).
struct PendingPageReveal: Equatable {
    let generation: UInt64
    let pinnedToBottom: Bool
    let baseScrollY: CGFloat
    var baseContentHeight: CGFloat
    let expectedFirstRowId: String
    let addedRowCount: Int
}

/// Result of matching a layout geometry update against `PendingPageReveal`.
enum TranscriptPageRevealOutcome: Equatable {
    case pending
    case pinToBottom
    case shiftOffset(targetY: CGFloat)
}

/// Pure viewport-fit predicate for short transcripts anchored to the bottom
/// via `.defaultScrollAnchor(.bottom, for: .alignment)`.
enum TranscriptScrollViewport {
    /// Returns `true` when measured content fits inside the visible scroll
    /// container (`contentHeight <= containerHeight + 1`). While true, SwiftUI
    /// aligns content to the bottom with a positive `contentInset.top` and
    /// resting `scrollY == 0`; issuing `scrollTo(id:anchor:.bottom)` in this
    /// regime can double-apply the top alignment inset (`contentOffset.y = -2 * topInset`)
    /// and throw rows below the viewport.
    static func contentFitsInViewport(contentHeight: CGFloat, containerHeight: CGFloat) -> Bool {
        guard contentHeight.isFinite, containerHeight.isFinite else { return false }
        guard contentHeight > 0, containerHeight > 0 else { return false }
        return contentHeight <= containerHeight + 1
    }
}

/// Pure resolver for earlier-page reveal compensation.
enum TranscriptPageReveal {
    static func resolve(
        pending: inout PendingPageReveal?,
        pinned: Bool,
        firstRowId: String?,
        contentHeight: CGFloat
    ) -> TranscriptPageRevealOutcome {
        guard var current = pending else { return .pending }
        // Only consume the reveal once the layout pass containing the newly
        // prepended page's first row lands; earlier streaming growth at the
        // tail updates the baseline height without prematurely consuming it.
        guard firstRowId == current.expectedFirstRowId else {
            current.baseContentHeight = contentHeight
            pending = current
            return .pending
        }
        guard abs(contentHeight - current.baseContentHeight) > 0.5 else {
            return .pending
        }
        pending = nil
        if pinned || current.pinnedToBottom {
            return .pinToBottom
        }
        let delta = contentHeight - current.baseContentHeight
        return .shiftOffset(targetY: max(0, current.baseScrollY + delta))
    }
}

/// Result of evaluating bottom-distance scroll geometry with keyboard-inset
/// immunity (`pad - boundary` preferred over raw `distanceFromBottom`).
struct TranscriptBottomDistanceUpdate: Equatable {
    var effectiveDistance: CGFloat
    var pinned: Bool
    var showJump: Bool
    var atBottom: Bool
    var shouldQueueCorrection: Bool
}

enum TranscriptBottomDistance {
    /// Returns measured `pad - boundary` when both are valid (immune to UIKit /
    /// SwiftUI `nativeInsetOvercount` while the keyboard is up), otherwise falls
    /// back to raw scroll-view `distanceFromBottom`.
    static func effective(
        rawDistance: CGFloat,
        padGlobalMaxY: CGFloat?,
        boundaryGlobalY: CGFloat
    ) -> CGFloat {
        if boundaryGlobalY > 0, let pad = padGlobalMaxY, pad.isFinite {
            return pad - boundaryGlobalY
        }
        return rawDistance
    }

    static func evaluate(
        previousRawDistance: CGFloat,
        rawDistance: CGFloat,
        padGlobalMaxY: CGFloat?,
        boundaryGlobalY: CGFloat,
        scrollY: CGFloat,
        pinned: Bool,
        userScrolling: Bool,
        allowsPinReengagement: Bool,
        stickThreshold: CGFloat = TranscriptView.stickThreshold,
        jumpThreshold: CGFloat = TranscriptView.jumpThreshold
    ) -> TranscriptBottomDistanceUpdate {
        let effective = Self.effective(
            rawDistance: rawDistance,
            padGlobalMaxY: padGlobalMaxY,
            boundaryGlobalY: boundaryGlobalY)
        let rawDelta = rawDistance - previousRawDistance
        var nextPinned = pinned
        var shouldQueueCorrection = false

        if userScrolling, rawDelta > 1, effective > 2 {
            // Break pin only on genuine upward scroll above the bottom edge,
            // never on rubber-band rebound (`effective <= 2`) or keyboard inset overcount.
            nextPinned = false
        } else if allowsPinReengagement, !nextPinned, effective <= stickThreshold, rawDelta < 0 {
            // Re-stick only on user scroll toward the bottom inside the band,
            // using measured distance so re-sticking works with the keyboard up.
            nextPinned = true
        } else if !userScrolling {
            let stranded = rawDistance < -1 || (effective < -1 && scrollY > 0.5)
            if stranded {
                shouldQueueCorrection = true
            } else if nextPinned, rawDelta > 1, effective > stickThreshold {
                shouldQueueCorrection = true
            }
        }

        let showJump = !nextPinned && effective > jumpThreshold
        let atBottom = nextPinned || effective <= stickThreshold
        return TranscriptBottomDistanceUpdate(
            effectiveDistance: effective,
            pinned: nextPinned,
            showJump: showJump,
            atBottom: atBottom,
            shouldQueueCorrection: shouldQueueCorrection)
    }
}

/// Scroll action emitted by `TranscriptPinGuard.evaluate`.
enum TranscriptPinAction: Equatable {
    case none
    case jumpToBottomRow(rowId: String?)
    case scrollAnimated(targetY: CGFloat)
    case scrollImmediate(targetY: CGFloat)
}

/// Loop-breaking state machine for `TranscriptView.correctPin()`.
///
/// Guarantees that missing boundaries, unrealized bottom pads, clamped scroll
/// offsets, or oscillating layout estimates can never feed an unbounded
/// AttributeGraph layout loop (FrontBoard `0x8BADF00D` watchdog crash), while
/// preserving normal multi-step convergence and immediate recovery on user
/// scroll, content change, boundary change, or forced keyboard corrections.
struct TranscriptPinGuard {
    static let errorTolerance: CGFloat = 2
    static let animatedErrorThreshold: CGFloat = 48
    static let burstWindow: TimeInterval = 0.5
    static let maxBurstCorrections = 6
    static let cooldownDuration: TimeInterval = 1.0
    static let noProgressWindow: TimeInterval = 0.5
    static let maxUnboundedJumps = 1
    static let maxMissingPadJumps = 2

    private enum LastAttempt {
        case jump(rowId: String?, pad: CGFloat, boundary: CGFloat, at: TimeInterval)
        case scroll(scrollY: CGFloat, error: CGFloat, targetY: CGFloat, boundary: CGFloat, at: TimeInterval)
    }

    private(set) var cooldownUntil: TimeInterval = -.infinity
    /// Monotonic count of how many times the loop breaker tripped.
    private(set) var trippedCount = 0

    private var burstTimestamps: [TimeInterval] = []
    private var unboundedJumpRowId: String?
    private var unboundedJumpCount = 0
    private var missingPadRowId: String?
    private var missingPadBoundary: CGFloat = 0
    private var missingPadCount = 0
    private var missingPadAt: TimeInterval = -.infinity
    private var lastAttempt: LastAttempt?

    func isInCooldown(now: TimeInterval) -> Bool {
        now < cooldownUntil
    }

    /// Clears cooldown and retry state (preserving the diagnostic `trippedCount`).
    mutating func reset() {
        cooldownUntil = -.infinity
        burstTimestamps.removeAll(keepingCapacity: true)
        clearTransientState()
    }

    mutating func evaluate(
        _ snapshot: TranscriptPinSnapshot,
        now: TimeInterval,
        force: Bool = false
    ) -> TranscriptPinAction {
        if force {
            reset()
        }
        guard now >= cooldownUntil else { return .none }

        // Missing boundary: allow at most one unbounded jump per tail row until
        // a real boundary reports, the tail row changes, or state resets.
        guard snapshot.boundaryGlobalY > 0 else {
            guard snapshot.pinned || snapshot.strandedPastBottom else { return .none }
            if unboundedJumpRowId != snapshot.lastRowId {
                unboundedJumpRowId = snapshot.lastRowId
                unboundedJumpCount = 0
            }
            guard unboundedJumpCount < Self.maxUnboundedJumps else { return .none }
            guard recordCorrection(now: now) else { return .none }
            unboundedJumpCount += 1
            return .jumpToBottomRow(rowId: snapshot.lastRowId)
        }
        unboundedJumpRowId = nil
        unboundedJumpCount = 0

        // Missing bottom pad frame: bound repeated jumps for the same row and
        // boundary inside `noProgressWindow` so unrealized rows cannot spin.
        // When an unpinned reader is stranded in blank space past content end
        // (`strandedPastBottom`), allow one bounded clamp jump without altering
        // `pinned`.
        guard let pad = snapshot.padGlobalMaxY else {
            guard snapshot.pinned || snapshot.strandedPastBottom else { return .none }
            let maxJumps = snapshot.pinned ? Self.maxMissingPadJumps : 1
            let sameTarget =
                missingPadRowId == snapshot.lastRowId
                && abs(missingPadBoundary - snapshot.boundaryGlobalY) < 0.5
                && now - missingPadAt < Self.noProgressWindow
            if sameTarget {
                if missingPadCount >= maxJumps {
                    tripCooldown(now: now)
                    return .none
                }
                missingPadCount += 1
            } else {
                missingPadRowId = snapshot.lastRowId
                missingPadBoundary = snapshot.boundaryGlobalY
                missingPadCount = 1
            }
            missingPadAt = now
            guard recordCorrection(now: now) else { return .none }
            return .jumpToBottomRow(rowId: snapshot.lastRowId)
        }
        missingPadRowId = nil
        missingPadCount = 0

        // < 0 after native motion settles: overshot past the end due to a reflow.
        // > 0: tail parked short of the boundary — only wrong for a pinned feed.
        let error = pad - snapshot.boundaryGlobalY
        guard error < -Self.errorTolerance || (snapshot.pinned && error > Self.errorTolerance) else {
            clearTransientState()
            return .none
        }
        // Avoid scrolling past y = 0 when a short transcript sits above the boundary.
        if error < 0, snapshot.scrollY <= 0.5 {
            clearTransientState()
            return .none
        }

        // Large positive correction (> 1 viewport below the boundary): jump by
        // row id so LazyVStack does not realize every row in between. Negative
        // overshoots (`error < 0`, including `pad <= 0`) always pull directly
        // back across empty overscroll space via measured `scrollY + error`.
        if snapshot.viewportHeight > 0, error > snapshot.viewportHeight {
            if case .jump(let prevRowId, let prevPad, let prevBoundary, let prevAt) = lastAttempt,
                now - prevAt < Self.noProgressWindow,
                prevRowId == snapshot.lastRowId,
                abs(prevPad - pad) < 1,
                abs(prevBoundary - snapshot.boundaryGlobalY) < 0.5
            {
                tripCooldown(now: now)
                return .none
            }
            guard recordCorrection(now: now) else { return .none }
            lastAttempt = .jump(
                rowId: snapshot.lastRowId,
                pad: pad,
                boundary: snapshot.boundaryGlobalY,
                at: now)
            return .jumpToBottomRow(rowId: snapshot.lastRowId)
        }

        let targetY = max(0, snapshot.scrollY + error)
        if case .scroll(let prevScrollY, let prevError, let prevTargetY, let prevBoundary, let prevAt) = lastAttempt,
            now - prevAt < Self.noProgressWindow,
            abs(prevBoundary - snapshot.boundaryGlobalY) < 0.5
        {
            if abs(snapshot.scrollY - prevScrollY) < 0.5, abs(error - prevError) < 1 {
                tripCooldown(now: now)
                return .none
            }
            if abs(targetY - prevTargetY) < 0.5 {
                return .none
            }
        }

        guard recordCorrection(now: now) else { return .none }
        lastAttempt = .scroll(
            scrollY: snapshot.scrollY,
            error: error,
            targetY: targetY,
            boundary: snapshot.boundaryGlobalY,
            at: now)
        if snapshot.settled, snapshot.scrollY >= -1, abs(error) > Self.animatedErrorThreshold {
            return .scrollAnimated(targetY: targetY)
        }
        return .scrollImmediate(targetY: targetY)
    }

    private mutating func clearTransientState() {
        unboundedJumpRowId = nil
        unboundedJumpCount = 0
        missingPadRowId = nil
        missingPadBoundary = 0
        missingPadCount = 0
        missingPadAt = -.infinity
        lastAttempt = nil
    }

    private mutating func recordCorrection(now: TimeInterval) -> Bool {
        let cutoff = now - Self.burstWindow
        burstTimestamps.removeAll { $0 < cutoff }
        if burstTimestamps.count >= Self.maxBurstCorrections {
            tripCooldown(now: now)
            return false
        }
        burstTimestamps.append(now)
        return true
    }

    private mutating func tripCooldown(now: TimeInterval) {
        cooldownUntil = now + Self.cooldownDuration
        trippedCount += 1
        burstTimestamps.removeAll(keepingCapacity: true)
        clearTransientState()
    }
}
