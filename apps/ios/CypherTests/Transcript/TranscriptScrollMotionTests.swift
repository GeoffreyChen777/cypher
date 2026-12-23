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
}
