import XCTest
import SwiftUI
@testable import Cypher

final class TranscriptScrollMotionTests: XCTestCase {
    func testFirstTouchProtectsTheBounceBeforeTheNextDragStarts() {
        var motion = TranscriptScrollMotion()
        motion.changed(to: .tracking, now: 0)
        XCTAssertTrue(motion.userScrolling, "Tracking was missing from the old drag guard")
        XCTAssertTrue(motion.blocksPositioning(now: 0))
        motion.changed(to: .interacting, now: 0.05)
        XCTAssertTrue(motion.blocksPositioning(now: 0.1))
        motion.changed(to: .decelerating, now: 0.2)
        XCTAssertTrue(motion.blocksPositioning(now: 1))
        // Grab the rubber-band before deceleration has finished.
        motion.changed(to: .tracking, now: 1.01)
        XCTAssertTrue(motion.blocksPositioning(now: 1.02))
        motion.changed(to: .interacting, now: 1.03)
        XCTAssertTrue(motion.blocksPositioning(now: 1.04))
    }

    func testIdleMustWaitForLateBounceGeometryToBecomeQuiet() {
        var motion = TranscriptScrollMotion()
        motion.changed(to: .decelerating, now: 0)
        motion.changed(to: .idle, now: 1)
        XCTAssertTrue(motion.blocksPositioning(now: 1.1))
        motion.geometryChanged(now: 1.12)
        XCTAssertTrue(motion.blocksPositioning(now: 1.2), "Late frames extend the quiet window")
        XCTAssertFalse(motion.blocksPositioning(now: 1.28))
        motion.didSettle()
        motion.geometryChanged(now: 2)
        XCTAssertFalse(motion.blocksPositioning(now: 2), "Normal idle reflows must not perpetually defer")
    }

    func testRapidRetouchesCannotUseThePreviousIdleDeadline() {
        var motion = TranscriptScrollMotion()
        for i in 0..<8 {
            let time = Double(i)
            motion.changed(to: .tracking, now: time)
            motion.changed(to: .interacting, now: time + 0.1)
            motion.changed(to: .decelerating, now: time + 0.2)
            motion.changed(to: .idle, now: time + 0.8)
            motion.changed(to: .tracking, now: time + 0.85)
            XCTAssertTrue(motion.blocksPositioning(now: time + 0.99))
        }
    }

    func testProgrammaticSpringsAlsoOwnTheirEntirePhase() {
        var motion = TranscriptScrollMotion()
        motion.changed(to: .animating, now: 0)
        XCTAssertFalse(motion.userScrolling, "Automatic motion must not break the user's pin")
        XCTAssertTrue(motion.blocksPositioning(now: 10), "Do not rely on a guessed spring duration")
        motion.changed(to: .idle, now: 10)
        XCTAssertTrue(motion.blocksPositioning(now: 10.1))
        XCTAssertFalse(motion.blocksPositioning(now: 10.2))
    }

    func testInitialLayoutAndSettledReflowsCanStillCorrect() {
        var motion = TranscriptScrollMotion()
        XCTAssertFalse(motion.blocksPositioning(now: 0))
        motion.geometryChanged(now: 0)
        XCTAssertFalse(motion.blocksPositioning(now: 0))
        motion.changed(to: .tracking, now: 1)
        motion.changed(to: .idle, now: 2)
        XCTAssertFalse(motion.blocksPositioning(now: 2.2))
        motion.didSettle()
        XCTAssertFalse(motion.blocksPositioning(now: 3))
    }

    func testStreamingCanRetargetItsOwnSpringButNeverNativeMotion() {
        var motion = TranscriptScrollMotion()
        for phase in [ScrollPhase.tracking, .interacting, .decelerating] {
            motion.changed(to: phase, now: 0)
            XCTAssertTrue(motion.blocksContentFollowing(now: 0.1))
        }
        motion.changed(to: .idle, now: 1)
        XCTAssertTrue(motion.blocksContentFollowing(now: 1.1))
        XCTAssertFalse(motion.blocksContentFollowing(now: 1.2))
        motion.didSettle()
        motion.changed(to: .animating, now: 2)
        XCTAssertFalse(motion.blocksContentFollowing(now: 2.1))
        XCTAssertTrue(motion.blocksPositioning(now: 2.1), "A measured clamp must not cancel the stream's spring")
    }

    func testLayoutShrinkDuringIdleCannotReengageBottomPin() {
        var motion = TranscriptScrollMotion()
        // Settled idle reader (e.g. unpinned mid-chat when toggling a docked sidebar).
        XCTAssertFalse(motion.allowsPinReengagement(now: 10, widthReflowUntil: 0))

        // Active user drag or momentum toward bottom MAY re-engage the pin.
        motion.changed(to: .interacting, now: 10)
        XCTAssertTrue(motion.allowsPinReengagement(now: 10.05, widthReflowUntil: 0))
        motion.changed(to: .decelerating, now: 10.1)
        XCTAssertTrue(motion.allowsPinReengagement(now: 10.2, widthReflowUntil: 0))

        // Immediate bounce tail after user flick may re-engage ONLY outside an active width reflow.
        motion.changed(to: .idle, now: 10.5)
        XCTAssertTrue(motion.allowsPinReengagement(now: 10.55, widthReflowUntil: 0))
        XCTAssertFalse(
            motion.allowsPinReengagement(now: 10.55, widthReflowUntil: 10.9),
            "Width-change reflow immediately after a scroll must not hijack an unpinned reader")

        // Once settled, layout shrinks alone must never re-engage the pin.
        motion.didSettle()
        XCTAssertFalse(motion.allowsPinReengagement(now: 11.0, widthReflowUntil: 0))

        // Programmatic scroll (.animating -> .idle) must NEVER allow pin re-engagement.
        motion.changed(to: .animating, now: 12.0)
        XCTAssertFalse(motion.allowsPinReengagement(now: 12.05, widthReflowUntil: 0))
        motion.changed(to: .idle, now: 12.1)
        XCTAssertFalse(
            motion.allowsPinReengagement(now: 12.15, widthReflowUntil: 0),
            "Programmatic jumps (such as reveal/round jumps) must not re-engage the bottom pin")
    }

    @MainActor
    func testTopmostVisibleRowIdUsesDocumentOrderAndFallback() {
        let documentOrder = ["u29", "a29#0", "u30", "a30#0", "a30#1", "u31"]
        // iOS `onScrollTargetVisibilityChange` can report visible ids in arbitrary order.
        XCTAssertEqual(
            TranscriptView.topmostVisibleRowId(
                visibleIds: ["a30#1", "u31", "u30", "a30#0"],
                in: documentOrder,
                fallbackRoundRowId: "u29"),
            "u30")
        // Empty or stale ids fall back to the active round prompt id.
        XCTAssertEqual(
            TranscriptView.topmostVisibleRowId(
                visibleIds: [],
                in: documentOrder,
                fallbackRoundRowId: "u30"),
            "u30")
        XCTAssertEqual(
            TranscriptView.topmostVisibleRowId(
                visibleIds: ["removed-row"],
                in: documentOrder,
                fallbackRoundRowId: "u30"),
            "u30")
    }

    // MARK: ScrollState bottom-boundary fallback

    @MainActor
    func testScrollStatePinBoundaryPrecedenceAndReset() {
        let scroll = ScrollState()
        XCTAssertEqual(scroll.pinBoundaryGlobalY, 0)

        // Fallback ScrollView bottom edge quantizes to 0.5pt and suppresses sub-0.5pt jitter.
        XCTAssertTrue(scroll.updateViewportBottom(812.3))
        XCTAssertEqual(scroll.viewportBottomGlobalY, 812.5)
        XCTAssertEqual(scroll.pinBoundaryGlobalY, 812.5)
        XCTAssertFalse(scroll.updateViewportBottom(812.6))

        // Trip pinGuard on a clamped scroll, then verify host-reported inset takes precedence and resets it.
        let clamped = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 850, boundaryGlobalY: 812.5,
            scrollY: 500, viewportHeight: 600, lastRowId: "r1")
        _ = scroll.pinGuard.evaluate(clamped, now: 10)
        XCTAssertEqual(scroll.pinGuard.evaluate(clamped, now: 10.05), .none)
        XCTAssertTrue(scroll.pinGuard.isInCooldown(now: 10.1))

        scroll.updateInsetTop(760, now: 10.2)
        XCTAssertEqual(scroll.insetTopGlobalY, 760)
        XCTAssertEqual(scroll.insetTopChangedAt, 10.2)
        XCTAssertEqual(scroll.pinBoundaryGlobalY, 760, "Host inset must take precedence over ScrollView fallback")
        XCTAssertFalse(scroll.pinGuard.isInCooldown(now: 10.2), "Boundary shift must clear prior pin cooldown")

        // While host inset is active, fallback viewport changes must not override the boundary or spuriously reset.
        let clampedInset = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 800, boundaryGlobalY: 760,
            scrollY: 500, viewportHeight: 600, lastRowId: "r1")
        _ = scroll.pinGuard.evaluate(clampedInset, now: 11)
        _ = scroll.pinGuard.evaluate(clampedInset, now: 11.05)
        XCTAssertTrue(scroll.pinGuard.isInCooldown(now: 11.1))
        XCTAssertTrue(scroll.updateViewportBottom(824))
        XCTAssertEqual(scroll.pinBoundaryGlobalY, 760)
        XCTAssertTrue(scroll.pinGuard.isInCooldown(now: 11.1))

        // Dropping host inset falls back seamlessly to the ScrollView's measured bottom edge.
        scroll.updateInsetTop(0, now: 11.2)
        XCTAssertEqual(scroll.pinBoundaryGlobalY, 824)
    }

    // MARK: TranscriptPinGuard loop-breaking state machine

    func testPinGuardBoundsMissingBoundaryJumps() {
        var guardState = TranscriptPinGuard()
        let missingBoundary = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 780, boundaryGlobalY: 0,
            scrollY: 200, viewportHeight: 600, lastRowId: "r10")

        // Pre-fix BotThreadPage scenario: missing boundary allows at most one jump per tail row.
        XCTAssertEqual(guardState.evaluate(missingBoundary, now: 0), .jumpToBottomRow(rowId: "r10"))
        for tick in 1...20 {
            XCTAssertEqual(
                guardState.evaluate(missingBoundary, now: Double(tick) * 0.016),
                .none,
                "Repeated geometry callbacks with boundary == 0 must not loop")
        }

        // A genuinely new tail row gets one jump, then stops again.
        let nextRow = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 820, boundaryGlobalY: 0,
            scrollY: 200, viewportHeight: 600, lastRowId: "r11")
        XCTAssertEqual(guardState.evaluate(nextRow, now: 0.4), .jumpToBottomRow(rowId: "r11"))
        XCTAssertEqual(guardState.evaluate(nextRow, now: 0.42), .none)

        // Once a real boundary arrives, measured corrections work normally.
        let bounded = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 780, boundaryGlobalY: 750,
            scrollY: 200, viewportHeight: 600, lastRowId: "r11")
        XCTAssertEqual(guardState.evaluate(bounded, now: 0.5), .scrollImmediate(targetY: 230))
        XCTAssertEqual(guardState.trippedCount, 0)
    }

    func testPinGuardBoundsMissingPadAndTripsCooldown() {
        var guardState = TranscriptPinGuard()
        let missingPad = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: nil, boundaryGlobalY: 750,
            scrollY: 200, viewportHeight: 600, lastRowId: "r10")

        XCTAssertEqual(guardState.evaluate(missingPad, now: 1.0), .jumpToBottomRow(rowId: "r10"))
        XCTAssertEqual(guardState.evaluate(missingPad, now: 1.05), .jumpToBottomRow(rowId: "r10"))
        XCTAssertEqual(guardState.evaluate(missingPad, now: 1.1), .none)
        XCTAssertEqual(guardState.trippedCount, 1)
        XCTAssertTrue(guardState.isInCooldown(now: 1.5))

        // Recovers once cooldown expires.
        XCTAssertEqual(guardState.evaluate(missingPad, now: 2.2), .jumpToBottomRow(rowId: "r10"))
    }

    func testPinGuardRequiresPositiveViewportHeightBeforeLargeJump() {
        var guardState = TranscriptPinGuard()
        // Before viewportHeight is measured (0), a small 30pt error must scroll by offset, not jump by row.
        let zeroViewport = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 780, boundaryGlobalY: 750,
            scrollY: 120, viewportHeight: 0, lastRowId: "r10")
        XCTAssertEqual(guardState.evaluate(zeroViewport, now: 1.0), .scrollImmediate(targetY: 150))

        // With viewportHeight > 0 and |error| > viewportHeight, jump once by row id; zero-progress repeat trips.
        let hugeError = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 1500, boundaryGlobalY: 750,
            scrollY: 120, viewportHeight: 600, lastRowId: "r10")
        XCTAssertEqual(guardState.evaluate(hugeError, now: 2.0), .jumpToBottomRow(rowId: "r10"))
        XCTAssertEqual(guardState.evaluate(hugeError, now: 2.05), .none)
        XCTAssertEqual(guardState.trippedCount, 1)
        XCTAssertTrue(guardState.isInCooldown(now: 2.5))
    }

    func testPinGuardTripsOnClampedScrollWithoutFalseTripOnPartialLanding() {
        var guardState = TranscriptPinGuard()
        // Partial landing toward the same targetY dedupes without tripping cooldown.
        let step1 = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 780, boundaryGlobalY: 750,
            scrollY: 100, viewportHeight: 600, lastRowId: "r10")
        XCTAssertEqual(guardState.evaluate(step1, now: 1.0), .scrollImmediate(targetY: 130))
        let midFlight = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 765, boundaryGlobalY: 750,
            scrollY: 115, viewportHeight: 600, lastRowId: "r10")
        XCTAssertEqual(guardState.evaluate(midFlight, now: 1.02), .none)
        XCTAssertEqual(guardState.trippedCount, 0)
        // A fresh expansion after partial landing corrects immediately.
        let expanded = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 775, boundaryGlobalY: 750,
            scrollY: 130, viewportHeight: 600, lastRowId: "r10")
        XCTAssertEqual(guardState.evaluate(expanded, now: 1.05), .scrollImmediate(targetY: 155))
        XCTAssertEqual(guardState.trippedCount, 0)

        // Clamped scroll (neither scrollY nor error moved) trips cooldown immediately.
        let clamped = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 790, boundaryGlobalY: 750,
            scrollY: 500, viewportHeight: 600, lastRowId: "r10")
        XCTAssertEqual(guardState.evaluate(clamped, now: 2.0), .scrollImmediate(targetY: 540))
        XCTAssertEqual(guardState.evaluate(clamped, now: 2.03), .none)
        XCTAssertEqual(guardState.trippedCount, 1)
        XCTAssertTrue(guardState.isInCooldown(now: 2.5))
    }

    func testPinGuardBreaksOscillationBurstAndRecovers() {
        var guardState = TranscriptPinGuard()
        let stateA = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 770, boundaryGlobalY: 750,
            scrollY: 400, viewportHeight: 600, lastRowId: "r10")
        let stateZero = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 750, boundaryGlobalY: 750,
            scrollY: 410, viewportHeight: 600, lastRowId: "r10")
        let stateB = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 730, boundaryGlobalY: 750,
            scrollY: 420, viewportHeight: 600, lastRowId: "r10")

        // Alternating positive/negative errors (even with transient error == 0 ticks)
        // must trip the sliding burst budget after `maxBurstCorrections` actions.
        var emitted = 0
        for step in 0..<12 {
            let now = 10.0 + Double(step) * 0.03
            _ = guardState.evaluate(stateZero, now: now - 0.005)
            let action = guardState.evaluate(step.isMultiple(of: 2) ? stateA : stateB, now: now)
            if action != .none { emitted += 1 }
        }
        XCTAssertEqual(emitted, TranscriptPinGuard.maxBurstCorrections)
        XCTAssertEqual(guardState.trippedCount, 1)
        XCTAssertTrue(guardState.isInCooldown(now: 10.5))

        // Forced correction (keyboard didShow/didHide) bypasses cooldown immediately.
        XCTAssertEqual(
            guardState.evaluate(stateA, now: 10.5, force: true),
            .scrollImmediate(targetY: 420))
        XCTAssertFalse(guardState.isInCooldown(now: 10.5))

        // Explicit reset clears cooldown as well.
        _ = guardState.evaluate(stateA, now: 10.52)  // zero progress -> trips cooldown
        XCTAssertTrue(guardState.isInCooldown(now: 10.6))
        guardState.reset()
        XCTAssertFalse(guardState.isInCooldown(now: 10.6))
        XCTAssertEqual(guardState.evaluate(stateA, now: 10.6), .scrollImmediate(targetY: 420))
    }

    func testPinGuardNormalConvergenceAndAnimationThreshold() {
        var guardState = TranscriptPinGuard()
        // Normal 3-step lazy height convergence stays clean.
        let s1 = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 780, boundaryGlobalY: 750,
            scrollY: 300, viewportHeight: 600, lastRowId: "r10")
        let s2 = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 762, boundaryGlobalY: 750,
            scrollY: 330, viewportHeight: 600, lastRowId: "r10")
        let s3 = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 754, boundaryGlobalY: 750,
            scrollY: 342, viewportHeight: 600, lastRowId: "r10")
        let done = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 751, boundaryGlobalY: 750,
            scrollY: 346, viewportHeight: 600, lastRowId: "r10")
        XCTAssertEqual(guardState.evaluate(s1, now: 1.0), .scrollImmediate(targetY: 330))
        XCTAssertEqual(guardState.evaluate(s2, now: 1.05), .scrollImmediate(targetY: 342))
        XCTAssertEqual(guardState.evaluate(s3, now: 1.1), .scrollImmediate(targetY: 346))
        XCTAssertEqual(guardState.evaluate(done, now: 1.15), .none)
        XCTAssertEqual(guardState.trippedCount, 0)

        // Short transcript sitting at scrollY == 0 above boundary converges immediately.
        let short = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 420, boundaryGlobalY: 750,
            scrollY: 0, viewportHeight: 600, lastRowId: "r1")
        XCTAssertEqual(guardState.evaluate(short, now: 2.0), .none)

        // Unpinned reader mid-history is left alone on positive error, clamped on negative overshoot.
        let unpinnedHistory = TranscriptPinSnapshot(
            pinned: false, settled: true, padGlobalMaxY: 850, boundaryGlobalY: 750,
            scrollY: 100, viewportHeight: 600, lastRowId: "r10")
        XCTAssertEqual(guardState.evaluate(unpinnedHistory, now: 2.1), .none)
        let unpinnedStranded = TranscriptPinSnapshot(
            pinned: false, settled: true, padGlobalMaxY: 710, boundaryGlobalY: 750,
            scrollY: 200, viewportHeight: 600, lastRowId: "r10")
        XCTAssertEqual(guardState.evaluate(unpinnedStranded, now: 2.2), .scrollImmediate(targetY: 160))

        // Error > 48pt glides only when settled; pre-reveal stays immediate.
        let largeSettled = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 870, boundaryGlobalY: 750,
            scrollY: 200, viewportHeight: 600, lastRowId: "r10")
        XCTAssertEqual(guardState.evaluate(largeSettled, now: 3.0), .scrollAnimated(targetY: 320))
        let largeUnsettled = TranscriptPinSnapshot(
            pinned: true, settled: false, padGlobalMaxY: 870, boundaryGlobalY: 750,
            scrollY: 200, viewportHeight: 600, lastRowId: "r10")
        XCTAssertEqual(guardState.evaluate(largeUnsettled, now: 4.0), .scrollImmediate(targetY: 320))
    }

    // MARK: Hosted SwiftUI regression tests

    @MainActor
    func testBareTranscriptViewMeasuresOwnBottomBoundaryWithoutLooping() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let chatId = "chat-atlas"
        let chat = try XCTUnwrap(model.chat(id: chatId))
        let store = try XCTUnwrap(model.sessionStore(for: chat))
        store.hasRevealed = false
        let scroll = ScrollState()

        // Host a bare TranscriptView with NO external `.safeAreaBar` at full
        // screen (real iPhone safe area) with a long overflowing transcript so
        // content scrolls and exercises real pin convergence.
        let hosted = try HostedWindow(
            TranscriptView(store: store, chatId: chatId, scroll: scroll)
                .environment(model))
        defer { hosted.close() }

        try await waitUntil("bare TranscriptView to measure viewport bottom and settle") {
            scroll.viewportBottomGlobalY > 0 && store.hasRevealed
        }
        await nextFrames(10)

        XCTAssertEqual(scroll.insetTopGlobalY, 0)
        XCTAssertGreaterThan(scroll.viewportBottomGlobalY, 0)
        XCTAssertEqual(scroll.pinBoundaryGlobalY, scroll.viewportBottomGlobalY)
        let padGlobalMaxY = try XCTUnwrap(scroll.padGlobalMaxY)
        XCTAssertLessThanOrEqual(
            abs(padGlobalMaxY - scroll.pinBoundaryGlobalY), 4,
            "Bare TranscriptView bottom pad should land flush on its self-measured bottom boundary")
        XCTAssertEqual(scroll.pinGuard.trippedCount, 0, "Normal bare TranscriptView should converge cleanly")
    }

    // MARK: Regression tests for all 8 scroll fixes

    @MainActor
    func testPinGuardRecoversNegativeMeasuredPadDirectlyInOnePullback() {
        var guardState = TranscriptPinGuard()
        // Overshot past the top of viewport (`padGlobalMaxY <= 0`, |error| > viewportHeight):
        // must NOT discard `padGlobalMaxY` or re-emit `.jumpToBottomRow`; pull directly back.
        let negativeSettled = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: -180, boundaryGlobalY: 750,
            scrollY: 2_000, viewportHeight: 600, lastRowId: "r20")
        XCTAssertEqual(
            guardState.evaluate(negativeSettled, now: 1.0),
            .scrollAnimated(targetY: 1_070),
            "Negative padGlobalMaxY must compute a direct pullback even when |error| > viewportHeight")
        XCTAssertEqual(guardState.trippedCount, 0)

        var unsettledGuard = TranscriptPinGuard()
        let zeroUnsettled = TranscriptPinSnapshot(
            pinned: false, settled: false, padGlobalMaxY: 0, boundaryGlobalY: 750,
            scrollY: 1_200, viewportHeight: 600, lastRowId: "r20")
        XCTAssertEqual(
            unsettledGuard.evaluate(zeroUnsettled, now: 2.0),
            .scrollImmediate(targetY: 450),
            "Valid padGlobalMaxY == 0 must pull back even while unpinned")
        XCTAssertEqual(unsettledGuard.trippedCount, 0)

        // ScrollState must preserve finite `<= 0` coordinates as non-nil.
        let scroll = ScrollState()
        let owner = UUID()
        let token = UUID()
        scroll.updateInsetTop(750)
        XCTAssertTrue(scroll.recordPadFrame(-180, owner: owner, rowId: "r20", token: token))
        XCTAssertEqual(scroll.padGlobalMaxY, -180)
        XCTAssertEqual(scroll.effectiveDistanceFromBottom(owner: owner), -930)
        XCTAssertFalse(scroll.recordPadFrame(.nan, owner: owner, rowId: "r20", token: token))
        XCTAssertEqual(scroll.padGlobalMaxY, -180)
    }

    func testPinGuardClampsUnpinnedStrandedPastBottomWithoutReEngagingPin() {
        var guardState = TranscriptPinGuard()
        // Normal unpinned history reading with unrealized pad must never jump.
        let unpinnedReading = TranscriptPinSnapshot(
            pinned: false, settled: true, padGlobalMaxY: nil, boundaryGlobalY: 750,
            scrollY: 300, viewportHeight: 600, lastRowId: "r50", strandedPastBottom: false)
        XCTAssertEqual(guardState.evaluate(unpinnedReading, now: 1.0), .none)
        XCTAssertEqual(guardState.trippedCount, 0)

        // Unpinned reader stranded in blank space (`distanceFromBottom < -1`) with
        // unrealized pad gets one bounded recovery jump, then trips cooldown on no progress.
        let unpinnedStranded = TranscriptPinSnapshot(
            pinned: false, settled: true, padGlobalMaxY: nil, boundaryGlobalY: 750,
            scrollY: 3_000, viewportHeight: 600, lastRowId: "r50", strandedPastBottom: true)
        XCTAssertEqual(guardState.evaluate(unpinnedStranded, now: 2.0), .jumpToBottomRow(rowId: "r50"))
        XCTAssertEqual(guardState.evaluate(unpinnedStranded, now: 2.05), .none)
        XCTAssertEqual(guardState.trippedCount, 1)
        XCTAssertTrue(guardState.isInCooldown(now: 2.5))
    }

    @MainActor
    func testScrollStatePadProbeOwnershipPreventsStaleTailDisappearClobber() {
        let scroll = ScrollState()
        let owner = UUID()
        let oldToken = UUID()
        let newToken = UUID()
        let recreatedToken = UUID()

        XCTAssertTrue(scroll.recordPadFrame(740, owner: owner, rowId: "r10", token: oldToken))
        // New tail row reports before the retiring tail row's `onDisappear` fires.
        XCTAssertTrue(scroll.recordPadFrame(790, owner: owner, rowId: "r11", token: newToken))
        scroll.clearPadFrame(owner: owner, rowId: "r10", token: oldToken)
        XCTAssertEqual(scroll.padGlobalMaxY, 790, "Retiring tail row disappear must not wipe new tail pad")
        XCTAssertEqual(scroll.padRowId, "r11")

        // Recreated probe on the same row id also stays protected against the old token's disappear.
        XCTAssertTrue(scroll.recordPadFrame(792, owner: owner, rowId: "r11", token: recreatedToken))
        scroll.clearPadFrame(owner: owner, rowId: "r11", token: newToken)
        XCTAssertEqual(scroll.padGlobalMaxY, 792)

        // Matching probe disappear clears cleanly when the tail row genuinely unmounts.
        scroll.clearPadFrame(owner: owner, rowId: "r11", token: recreatedToken)
        XCTAssertNil(scroll.padGlobalMaxY)
        XCTAssertNil(scroll.padRowId)
    }

    func testPageRevealPinnedStaysAtBottomAndUnpinnedIgnoresStreamingBeforePageLands() {
        // 1. Pinned page-earlier when prior window already exceeded 1 viewport:
        //    must stay pinned to bottom (never `scrollY + ΔH`).
        var pinnedPending: PendingPageReveal? = PendingPageReveal(
            generation: 1, pinnedToBottom: true, baseScrollY: 320, baseContentHeight: 1_200,
            expectedFirstRowId: "a97#p0.0", addedRowCount: 40)
        // Unrelated tail growth before the prepended page renders stays pending.
        XCTAssertEqual(
            TranscriptPageReveal.resolve(
                pending: &pinnedPending, pinned: true, firstRowId: "a117#p0.0", contentHeight: 1_240),
            .pending)
        XCTAssertEqual(pinnedPending?.baseContentHeight, 1_240)
        // Once the prepended page lays out, pinned reveal always returns `.pinToBottom`.
        XCTAssertEqual(
            TranscriptPageReveal.resolve(
                pending: &pinnedPending, pinned: true, firstRowId: "a97#p0.0", contentHeight: 5_240),
            .pinToBottom)
        XCTAssertNil(pinnedPending)

        // 2. Unpinned page-earlier with concurrent streaming growth before layout:
        //    must NOT consume `pending` on streaming tick and must shift by exact
        //    prepended page delta relative to `baseScrollY` snapshot.
        var unpinnedPending: PendingPageReveal? = PendingPageReveal(
            generation: 2, pinnedToBottom: false, baseScrollY: 85, baseContentHeight: 1_200,
            expectedFirstRowId: "a97#p0.0", addedRowCount: 40)
        XCTAssertEqual(
            TranscriptPageReveal.resolve(
                pending: &unpinnedPending, pinned: false, firstRowId: "a117#p0.0", contentHeight: 1_260),
            .pending,
            "Streaming growth before the prepended page renders must not consume revealPending")
        XCTAssertNotNil(unpinnedPending)
        XCTAssertEqual(unpinnedPending?.baseContentHeight, 1_260)
        // Same-height pass after body switch still waits for the layout height delta.
        XCTAssertEqual(
            TranscriptPageReveal.resolve(
                pending: &unpinnedPending, pinned: false, firstRowId: "a97#p0.0", contentHeight: 1_260),
            .pending)
        // Real prepended page lands (+3000pt): shifts from `baseScrollY` (85) by +3000 -> 3085.
        XCTAssertEqual(
            TranscriptPageReveal.resolve(
                pending: &unpinnedPending, pinned: false, firstRowId: "a97#p0.0", contentHeight: 4_260),
            .shiftOffset(targetY: 3_085))
        XCTAssertNil(unpinnedPending)
    }

    @MainActor
    func testKeyboardTransitionTimeoutAutoRecoversAndDoesNotContaminateTopicSwitch() async throws {
        let scroll = ScrollState()
        var corrections = 0
        scroll.requestCorrection = { corrections += 1 }
        scroll.setKeyboardTransitioning(true, timeout: 0.08)
        XCTAssertTrue(scroll.keyboardTransitioning)
        XCTAssertTrue(scroll.isKeyboardTransitionActive())

        try await waitUntil("keyboardTransitioning timeout auto-recovers") {
            !scroll.keyboardTransitioning && corrections == 1
        }

        // Clearing normally cancels the timeout so no late correction fires.
        scroll.setKeyboardTransitioning(true, timeout: 0.05)
        scroll.setKeyboardTransitioning(false)
        let sentinel = ScrollState()
        sentinel.setKeyboardTransitioning(true, timeout: 0.12)
        try await waitUntil("cancelled timeout window to elapse") {
            !sentinel.keyboardTransitioning
        }
        XCTAssertEqual(corrections, 1, "Explicit didShow/didHide must cancel pending safety timeout")

        // Coordinator never contaminates the next topic with an already-expired transition.
        let coordinator = SessionScrollCoordinator()
        let scrollA = coordinator.state(for: "topic-a", now: 100)
        coordinator.setKeyboardTransitioning(true, timeout: 0.5, now: 100)
        XCTAssertTrue(scrollA.keyboardTransitioning)
        let scrollB = coordinator.state(for: "topic-b", now: 101)
        XCTAssertFalse(
            scrollB.keyboardTransitioning,
            "Expired keyboardTransitioning must not leak onto the next topic")

        // Active transition on coordinator expires and triggers correction on active topic.
        var coordCorrections = 0
        scrollB.requestCorrection = { coordCorrections += 1 }
        coordinator.setKeyboardTransitioning(true, timeout: 0.08)
        XCTAssertTrue(scrollB.keyboardTransitioning)
        try await waitUntil("coordinator keyboardTransitioning timeout auto-recovers") {
            !scrollB.keyboardTransitioning && coordCorrections == 1
        }
    }

    @MainActor
    func testEffectiveBottomDistanceUnderKeyboardOvercountAndSendReEngagesPin() {
        // Keyboard raised: raw distanceFromBottom reads ~340pt at visual bottom,
        // while measured pad == boundary (480) gives effective distance 0.
        let rubberBand = TranscriptBottomDistance.evaluate(
            previousRawDistance: 320,
            rawDistance: 335,
            padGlobalMaxY: 475,
            boundaryGlobalY: 480,
            scrollY: 1_200,
            pinned: true,
            userScrolling: true,
            allowsPinReengagement: true)
        XCTAssertEqual(rubberBand.effectiveDistance, -5)
        XCTAssertTrue(rubberBand.pinned, "Bottom rubber-band rebound must not break pin under keyboard")
        XCTAssertFalse(rubberBand.showJump)
        XCTAssertTrue(rubberBand.atBottom)

        // Genuine user scroll upward breaks pin once effective distance > 2.
        let scrollUp = TranscriptBottomDistance.evaluate(
            previousRawDistance: 340,
            rawDistance: 360,
            padGlobalMaxY: 500,
            boundaryGlobalY: 480,
            scrollY: 1_180,
            pinned: true,
            userScrolling: true,
            allowsPinReengagement: true)
        XCTAssertEqual(scrollUp.effectiveDistance, 20)
        XCTAssertFalse(scrollUp.pinned, "Genuine upward drag must break pin")
        XCTAssertFalse(scrollUp.showJump)
        XCTAssertTrue(scrollUp.atBottom)

        // Scrolling back down into the 70pt band re-engages pin even though raw distance is 375pt.
        let reStick = TranscriptBottomDistance.evaluate(
            previousRawDistance: 420,
            rawDistance: 375,
            padGlobalMaxY: 515,
            boundaryGlobalY: 480,
            scrollY: 1_165,
            pinned: false,
            userScrolling: true,
            allowsPinReengagement: true)
        XCTAssertEqual(reStick.effectiveDistance, 35)
        XCTAssertTrue(reStick.pinned, "Measured pad distance must allow re-sticking while keyboard is up")
        XCTAssertFalse(reStick.showJump)
        XCTAssertTrue(reStick.atBottom)

        // Unpinned 200pt above bottom under keyboard: raw distance 540 > 320,
        // but measured 200 <= 320 keeps the jump button hidden.
        let midScroll = TranscriptBottomDistance.evaluate(
            previousRawDistance: 520,
            rawDistance: 540,
            padGlobalMaxY: 680,
            boundaryGlobalY: 480,
            scrollY: 1_000,
            pinned: false,
            userScrolling: false,
            allowsPinReengagement: false)
        XCTAssertFalse(midScroll.showJump)
        XCTAssertFalse(midScroll.atBottom)

        // Unpinned far up (pad unrealized): falls back to raw distance and shows jump button.
        let farUp = TranscriptBottomDistance.evaluate(
            previousRawDistance: 720,
            rawDistance: 740,
            padGlobalMaxY: nil,
            boundaryGlobalY: 480,
            scrollY: 400,
            pinned: false,
            userScrolling: false,
            allowsPinReengagement: false)
        XCTAssertTrue(farUp.showJump)
        XCTAssertFalse(farUp.atBottom)

        // Sending while unpinned resets pin, guard cooldown, and invokes bottom scroll.
        let scroll = ScrollState()
        scroll.pinned = false
        scroll.showJump = true
        scroll.pendingPageReveal = PendingPageReveal(
            generation: 1, pinnedToBottom: false, baseScrollY: 100, baseContentHeight: 900,
            expectedFirstRowId: "u0", addedRowCount: 10)
        let clamped = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 800, boundaryGlobalY: 750,
            scrollY: 500, viewportHeight: 600, lastRowId: "r1")
        _ = scroll.pinGuard.evaluate(clamped, now: 10)
        _ = scroll.pinGuard.evaluate(clamped, now: 10.05)
        XCTAssertTrue(scroll.pinGuard.isInCooldown(now: 10.1))

        var requestedScroll = 0
        scroll.requestScrollToBottom = { requestedScroll += 1 }
        scroll.scrollToBottomAfterSend()
        XCTAssertTrue(scroll.pinned)
        XCTAssertFalse(scroll.showJump)
        XCTAssertFalse(scroll.revealPending)
        XCTAssertFalse(scroll.pinGuard.isInCooldown(now: 10.1))
        XCTAssertTrue(scroll.pendingForceCorrection)
        XCTAssertTrue(scroll.pendingLocalSend)
        XCTAssertEqual(requestedScroll, 1)
    }

    func testSaveScrollAnchorMatchesAssistantHashDelimiterAndUserExactId() {
        let entries: [MessageEntry] = [
            .fixture("u1", role: .user, parts: [.text(id: "t0", text: "first")]),
            .fixture("a1", role: .assistant, parts: [.text(id: "p0", text: "reply 1")]),
            .fixture("u10", role: .user, parts: [.text(id: "t0", text: "tenth")]),
            .fixture("a10", role: .assistant, parts: [.text(id: "p0", text: "reply 10")]),
        ]
        // Assistant prose, tool group, and activity rows all use `"{entryId}#..."`.
        XCTAssertEqual(
            SessionScrollCoordinator.scrollAnchorEntryId(entries: entries, visibleRowIds: ["a1#p0.2", "a1#g0"]),
            "a1")
        XCTAssertEqual(
            SessionScrollCoordinator.scrollAnchorEntryId(entries: entries, visibleRowIds: ["a1#t0.activity"]),
            "a1")
        // Prefix collision check: `"a10#p0.0"` must match `"a10"`, never `"a1"`.
        XCTAssertEqual(
            SessionScrollCoordinator.scrollAnchorEntryId(entries: entries, visibleRowIds: ["a10#p0.0"]),
            "a10")
        // User bubble exact id match.
        XCTAssertEqual(
            SessionScrollCoordinator.scrollAnchorEntryId(entries: entries, visibleRowIds: ["u10", "a10#p0.0"]),
            "u10")
        // Document order wins regardless of visibility callback order.
        XCTAssertEqual(
            SessionScrollCoordinator.scrollAnchorEntryId(entries: entries, visibleRowIds: ["a10#p0.0", "a1#p0.1"]),
            "a1")
    }

    func testInitialHydrationHidesOnlyColdMultiRowSnapshotNotFirstLocalSend() {
        // Already-settled empty session sending its first message never re-hides.
        XCTAssertFalse(
            TranscriptView.shouldHideForInitialHydration(
                wasSettled: true, hasPendingSends: true, isLocalSend: false, rowCount: 1))
        XCTAssertFalse(
            TranscriptView.shouldHideForInitialHydration(
                wasSettled: true, hasPendingSends: false, isLocalSend: true, rowCount: 2))
        XCTAssertFalse(
            TranscriptView.shouldHideForInitialHydration(
                wasSettled: true, hasPendingSends: false, isLocalSend: false, rowCount: 1))
        // Cold-start multi-row snapshot hydration keeps hidden settle path.
        XCTAssertTrue(
            TranscriptView.shouldHideForInitialHydration(
                wasSettled: false, hasPendingSends: false, isLocalSend: false, rowCount: 10))
        XCTAssertTrue(
            TranscriptView.shouldHideForInitialHydration(
                wasSettled: true, hasPendingSends: false, isLocalSend: false, rowCount: 10))
    }

    @MainActor
    func testHostedLongConversationSendAfterEarlierPageAndKeyboardLeavesTailVisible() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let config = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
            userId: "test", orgId: "test", deviceId: "ios-test", deviceName: "Phone")
        let chatId = "hosted-long-send-\(UUID().uuidString.lowercased())"
        let store = SessionStore(chatId: chatId, config: config, offline: true)
        var allEntries = BenchRunner.syntheticEntries(turns: 60)
        store.setEntries(allEntries)
        store.demoResponder = { prompt, isSteer, _ in
            let next = MessageEntry.fixture(
                "sent-\(allEntries.count)", role: .user,
                parts: [.text(id: "t0", text: prompt)],
                createdAt: nowMs(), isSteer: isSteer)
            allEntries.append(next)
            store.setEntries(allEntries)
        }
        let chat = Chat(
            id: chatId, deviceId: "dev-mac", title: "Long scroll regression",
            archived: false, cwd: "/tmp/test", branch: nil,
            config: ChatConfig(harness: "pi", model: "demo", reasoning: nil, sandbox: "workspace-write"),
            lastMessageAt: nowMs(), createdAt: nowMs(), spaceId: nil, lastSeenAt: nowMs(), bot: nil)

        let scroll = ScrollState()
        let insetDriver = HostedComposerInsetDriver(barHeight: 76)
        let hosted = try HostedWindow(
            TranscriptSendHarnessFixture(store: store, chatId: chatId, scroll: scroll, insetDriver: insetDriver)
                .environment(model),
            frame: CGRect(x: 0, y: 0, width: 393, height: 852))
        defer { hosted.close() }

        try await waitUntil("long transcript to settle at bottom") {
            store.hasRevealed && scroll.pinBoundaryGlobalY > 0 && scroll.padGlobalMaxY != nil
        }
        await nextFrames(6)
        let initialPad = try XCTUnwrap(scroll.padGlobalMaxY)
        XCTAssertLessThanOrEqual(abs(initialPad - scroll.pinBoundaryGlobalY), 8)
        XCTAssertEqual(scroll.pinGuard.trippedCount, 0)

        // 1. Load an earlier page while pinned: must stay pinned to the tail without overshooting.
        store.loadEarlier()
        try await waitUntil("earlier page loaded into store") {
            store.entries.count > SessionStore.openMessages
        }
        await nextFrames(8)
        let padAfterPage = try XCTUnwrap(scroll.padGlobalMaxY)
        XCTAssertLessThanOrEqual(
            abs(padAfterPage - scroll.pinBoundaryGlobalY), 12,
            "Loading earlier pages while pinned must keep the tail flush with the boundary")
        XCTAssertEqual(scroll.pinGuard.trippedCount, 0)

        // 2. Simulate keyboard raising (~300pt shorter viewport) via UIKit notifications + inset shift.
        NotificationCenter.default.post(name: UIResponder.keyboardWillShowNotification, object: nil)
        XCTAssertTrue(scroll.keyboardTransitioning)
        insetDriver.barHeight = 360
        await nextFrames(4)
        NotificationCenter.default.post(name: UIResponder.keyboardDidShowNotification, object: nil)
        XCTAssertFalse(scroll.keyboardTransitioning)

        try await waitUntil("transcript re-pins above raised keyboard inset") {
            guard let pad = scroll.padGlobalMaxY else { return false }
            return abs(pad - scroll.pinBoundaryGlobalY) <= 12
        }

        // 3. Send a new message while keyboard is raised and earlier page is loaded.
        XCTAssertTrue(store.sendRun(prompt: "First follow-up with keyboard raised", chat: chat))
        let expectedTail1 = try XCTUnwrap(allEntries.last?.id)
        try await waitUntil("tail row after first send is realized and flush") {
            scroll.padRowId == expectedTail1
                && scroll.padGlobalMaxY.map { abs($0 - scroll.pinBoundaryGlobalY) <= 12 } == true
        }
        await nextFrames(6)
        XCTAssertTrue(scroll.pinned)
        XCTAssertEqual(scroll.pinGuard.trippedCount, 0)

        // 4. Simulate reading history (unpinned) and sending another message: must re-pin and show tail.
        scroll.pinned = false
        scroll.showJump = true
        XCTAssertTrue(store.sendRun(prompt: "Second follow-up from unpinned state", chat: chat))
        let expectedTail2 = try XCTUnwrap(allEntries.last?.id)
        try await waitUntil("unpinned send re-pins and lands on newly sent tail row") {
            scroll.pinned
                && !scroll.showJump
                && scroll.padRowId == expectedTail2
                && scroll.padGlobalMaxY.map { abs($0 - scroll.pinBoundaryGlobalY) <= 12 } == true
        }
        await nextFrames(6)
        XCTAssertEqual(scroll.pinGuard.trippedCount, 0)
    }

    func testShortTranscriptViewportFitAndImmediateNegativeScrollYRecovery() {
        XCTAssertFalse(TranscriptScrollViewport.contentFitsInViewport(contentHeight: 0, containerHeight: 742))
        XCTAssertFalse(TranscriptScrollViewport.contentFitsInViewport(contentHeight: 136, containerHeight: 0))
        XCTAssertFalse(TranscriptScrollViewport.contentFitsInViewport(contentHeight: .nan, containerHeight: 742))
        XCTAssertTrue(TranscriptScrollViewport.contentFitsInViewport(contentHeight: 44, containerHeight: 742))
        XCTAssertTrue(TranscriptScrollViewport.contentFitsInViewport(contentHeight: 136, containerHeight: 742))
        XCTAssertTrue(TranscriptScrollViewport.contentFitsInViewport(contentHeight: 742, containerHeight: 742))
        XCTAssertFalse(TranscriptScrollViewport.contentFitsInViewport(contentHeight: 760, containerHeight: 742))

        // Illegal negative scrollY (`contentOffset.y < -adjustedContentInset.top`) snaps
        // immediately back to `y == 0` rather than spring-animating over 300ms.
        var guardState = TranscriptPinGuard()
        let overshotTop = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: 1_348, boundaryGlobalY: 742,
            scrollY: -606, viewportHeight: 852, lastRowId: "first-user-msg")
        XCTAssertEqual(
            guardState.evaluate(overshotTop, now: 1.0),
            .scrollImmediate(targetY: 0),
            "Negative scrollY must snap immediately rather than spring-animating")
    }

    @MainActor
    func testHostedEmptySessionFirstSendRevealsWithoutBlankingOrPinGuardTrips() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let config = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
            userId: "test", orgId: "test", deviceId: "ios-test", deviceName: "Phone")
        let chatId = "hosted-empty-first-send-\(UUID().uuidString.lowercased())"
        let store = SessionStore(chatId: chatId, config: config, offline: true)
        var entries: [MessageEntry] = []
        store.setEntries(entries)
        store.demoResponder = { prompt, _, _ in
            let id = entries.isEmpty ? "first-user-msg" : "sent-user-\(entries.count)"
            entries.append(
                .fixture(id, role: .user, parts: [.text(id: "t0", text: prompt)], createdAt: nowMs()))
            store.setEntries(entries)
        }
        let chat = Chat(
            id: chatId, deviceId: "dev-mac", title: "Empty session",
            archived: false, cwd: "/tmp/test", branch: nil,
            config: ChatConfig(harness: "pi", model: "demo", reasoning: nil, sandbox: "workspace-write"),
            lastMessageAt: nil, createdAt: nowMs(), spaceId: nil, lastSeenAt: nil, bot: nil)

        let scroll = ScrollState()
        let insetDriver = HostedComposerInsetDriver(barHeight: 76)
        let hosted = try HostedWindow(
            TranscriptSendHarnessFixture(store: store, chatId: chatId, scroll: scroll, insetDriver: insetDriver)
                .environment(model),
            frame: CGRect(x: 0, y: 0, width: 393, height: 852))
        defer { hosted.close() }

        try await waitUntil("empty transcript to settle with valid boundary") {
            scroll.pinBoundaryGlobalY > 0 && scroll.padGlobalMaxY != nil && scroll.lastSettleAttempts > 0
        }
        await nextFrames(4)

        // 1. First message into an empty short transcript must never double-apply the top
        //    alignment inset (`contentOffset.y = -2 * topInset`) or blank the screen.
        XCTAssertTrue(store.sendRun(prompt: "Hello brand new chat!", chat: chat))
        try await waitUntil(
            "first sent message renders cleanly with its pad probe (hasRevealed=\(store.hasRevealed), entries=\(store.entries.count), padRowId=\(scroll.padRowId ?? "nil"), padMaxY=\(String(describing: scroll.padGlobalMaxY)), boundary=\(scroll.pinBoundaryGlobalY), scrollY=\(scroll.scrollY), contentH=\(scroll.contentHeight), containerH=\(scroll.containerHeight), pinned=\(scroll.pinned), trips=\(scroll.pinGuard.trippedCount))"
        ) {
            store.hasRevealed && scroll.padRowId == "first-user-msg" && scroll.padGlobalMaxY != nil
        }
        await nextFrames(6)

        let firstPad = try XCTUnwrap(scroll.padGlobalMaxY)
        XCTAssertGreaterThan(firstPad, 0, "First sent message must stay visible onscreen, not pushed above viewport")
        XCTAssertLessThanOrEqual(
            firstPad, scroll.pinBoundaryGlobalY + 12,
            "First sent message must not be pushed below viewport "
                + "(scrollY=\(scroll.scrollY), contentH=\(scroll.contentHeight), containerH=\(scroll.containerHeight))"
        )
        XCTAssertGreaterThanOrEqual(scroll.scrollY, -2, "Short transcript must not overscroll above top origin")
        XCTAssertEqual(scroll.pinGuard.trippedCount, 0)

        // 2. Second short message keeps the tail flush at the bottom boundary.
        XCTAssertTrue(store.sendRun(prompt: "Second short follow-up", chat: chat))
        try await waitUntil("second short message stays flush at bottom") {
            scroll.padRowId == "sent-user-1"
                && scroll.padGlobalMaxY.map { abs($0 - scroll.pinBoundaryGlobalY) <= 12 } == true
        }
        await nextFrames(4)
        XCTAssertGreaterThanOrEqual(scroll.scrollY, -2)
        XCTAssertEqual(scroll.pinGuard.trippedCount, 0)

        // 3. Tall message crossing from short transcript into overflow must follow cleanly to bottom.
        let longPrompt = Array(repeating: "Line of text overflowing the short viewport cleanly.", count: 35)
            .joined(separator: "\n")
        XCTAssertTrue(store.sendRun(prompt: longPrompt, chat: chat))
        try await waitUntil("short-to-overflow transition lands flush at bottom") {
            scroll.padRowId == "sent-user-2"
                && scroll.padGlobalMaxY.map { abs($0 - scroll.pinBoundaryGlobalY) <= 12 } == true
        }
        await nextFrames(6)
        XCTAssertGreaterThan(scroll.contentHeight, scroll.containerHeight)
        XCTAssertEqual(scroll.pinGuard.trippedCount, 0)
    }

    @MainActor
    func testHostedForcedCorrectionPreservesForceAcrossAnimatingAndQuietDelay() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let chatId = "chat-atlas"
        let chat = try XCTUnwrap(model.chat(id: chatId))
        let store = try XCTUnwrap(model.sessionStore(for: chat))
        store.hasRevealed = false
        let scroll = ScrollState()
        let insetDriver = HostedComposerInsetDriver(barHeight: 76)

        let hosted = try HostedWindow(
            TranscriptSendHarnessFixture(store: store, chatId: chatId, scroll: scroll, insetDriver: insetDriver)
                .environment(model),
            frame: CGRect(x: 0, y: 0, width: 393, height: 852))
        defer { hosted.close() }

        try await waitUntil("atlas transcript settled") {
            store.hasRevealed && scroll.pinBoundaryGlobalY > 0 && scroll.padGlobalMaxY != nil
        }
        await nextFrames(4)

        // Trip pinGuard cooldown, enter a short animating/quiet delay, then trigger forced correction.
        let now = Date().timeIntervalSinceReferenceDate
        let clamped = TranscriptPinSnapshot(
            pinned: true, settled: true, padGlobalMaxY: scroll.pinBoundaryGlobalY + 40,
            boundaryGlobalY: scroll.pinBoundaryGlobalY, scrollY: scroll.scrollY,
            viewportHeight: scroll.viewportHeight, lastRowId: "r-fake")
        _ = scroll.pinGuard.evaluate(clamped, now: now)
        _ = scroll.pinGuard.evaluate(clamped, now: now + 0.02)
        XCTAssertTrue(scroll.pinGuard.isInCooldown(now: now + 0.05))

        scroll.animatingUntil = now + 0.12
        scroll.requestCorrection()
        XCTAssertTrue(
            scroll.pendingForceCorrection,
            "Deferred forced correction must retain pendingForceCorrection until animatingUntil passes")

        try await waitUntil("deferred forced correction runs and clears pinGuard cooldown") {
            !scroll.pendingForceCorrection
                && !scroll.pinGuard.isInCooldown(now: Date().timeIntervalSinceReferenceDate)
        }
    }

    @MainActor
    func testHostedKeyboardTrackingModifierHandlesShowHideAndReArmsPin() async throws {
        let scroll = ScrollState()
        scroll.pinned = false
        scroll.distanceFromBottom = 20
        var corrections = 0
        scroll.requestCorrection = { corrections += 1 }

        let hosted = try HostedWindow(
            Color.clear
                .frame(width: 200, height: 200)
                .transcriptKeyboardTracking(scroll: scroll))
        defer { hosted.close() }
        await nextFrames(2)

        NotificationCenter.default.post(name: UIResponder.keyboardWillShowNotification, object: nil)
        try await waitUntil("willShow sets keyboardTransitioning and re-arms pin inside stickThreshold") {
            scroll.keyboardTransitioning && scroll.pinned
        }

        NotificationCenter.default.post(name: UIResponder.keyboardDidShowNotification, object: nil)
        try await waitUntil("didShow clears keyboardTransitioning and requests correction") {
            !scroll.keyboardTransitioning && corrections == 1
        }

        NotificationCenter.default.post(name: UIResponder.keyboardWillHideNotification, object: nil)
        try await waitUntil("willHide sets keyboardTransitioning") {
            scroll.keyboardTransitioning
        }

        NotificationCenter.default.post(name: UIResponder.keyboardDidHideNotification, object: nil)
        try await waitUntil("didHide clears keyboardTransitioning and requests correction") {
            !scroll.keyboardTransitioning && corrections == 2
        }
    }

    @MainActor
    func testBotThreadPageSettlesAndReleasesTrackingWhenRightPanelHides() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let chatId = "chat-atlas-thread-flaky"
        let chat = try XCTUnwrap(model.chat(id: chatId))
        let store = try XCTUnwrap(model.sessionStore(for: chat))
        store.hasRevealed = false
        let driver = RightPanelInteractiveDriver(interactive: true)

        let hosted = try HostedWindow(
            BotThreadRightPanelFixture(driver: driver, model: model, chatId: chatId))
        defer { hosted.close() }

        try await waitUntil("BotThreadPage to appear on screen and settle") {
            model.onScreenSessions[chatId] == 1 && store.hasRevealed
        }
        await nextFrames(10)

        // Closing a persistent tablet/Duo right panel flips `rightPanelInteractive` to false
        // while keeping `BotBoard` mounted warm offscreen: thread tracking must drop immediately.
        driver.interactive = false
        try await waitUntil("BotThreadPage to release session tracking while hidden offscreen") {
            model.onScreenSessions[chatId] == nil
        }
        await nextFrames(4)

        // Reopening restores session tracking cleanly without hanging.
        driver.interactive = true
        try await waitUntil("BotThreadPage to restore session tracking when interactive again") {
            model.onScreenSessions[chatId] == 1
        }
        await nextFrames(6)

        hosted.close()
        try await waitUntil("BotThreadPage to clear session tracking on close") {
            model.onScreenSessions[chatId] == nil
        }
    }
}

@MainActor
@Observable
private final class RightPanelInteractiveDriver {
    var interactive: Bool

    init(interactive: Bool) {
        self.interactive = interactive
    }
}

private struct BotThreadRightPanelFixture: View {
    let driver: RightPanelInteractiveDriver
    let model: AppModel
    let chatId: String

    var body: some View {
        BotThreadPage(chatId: chatId)
            .environment(model)
            .environment(\.hostedInGlassPanel, true)
            .environment(\.rightPanelInteractive, driver.interactive)
    }
}

@MainActor
@Observable
private final class HostedComposerInsetDriver {
    var barHeight: CGFloat

    init(barHeight: CGFloat) {
        self.barHeight = barHeight
    }
}

private struct TranscriptSendHarnessFixture: View {
    let store: SessionStore
    let chatId: String
    let scroll: ScrollState
    let insetDriver: HostedComposerInsetDriver

    var body: some View {
        TranscriptView(store: store, chatId: chatId, scroll: scroll)
            .transcriptKeyboardTracking(scroll: scroll)
            .safeAreaBar(edge: .bottom, spacing: 0) {
                Color.clear
                    .frame(height: insetDriver.barHeight)
                    .onGeometryChange(for: CGFloat.self) {
                        $0.frame(in: .global).minY
                    } action: { [scroll] new in
                        scroll.updateInsetTop(new)
                    }
            }
    }
}
