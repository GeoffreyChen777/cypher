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
        XCTAssertLessThanOrEqual(
            abs(scroll.padGlobalMaxY - scroll.pinBoundaryGlobalY), 4,
            "Bare TranscriptView bottom pad should land flush on its self-measured bottom boundary")
        XCTAssertEqual(scroll.pinGuard.trippedCount, 0, "Normal bare TranscriptView should converge cleanly")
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
