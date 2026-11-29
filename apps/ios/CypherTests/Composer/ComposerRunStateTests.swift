// The composer's Stop follows a live run, not what waits on the owner
// (docs/design/commands.md §18.1): a blocked goal after its run ended reads
// awaiting input on the dot but runs nothing, so the button is Send and a
// typed answer goes out as a Run; a live run, also one waiting on its own
// question, keeps Stop and Steer. view.rs `run_live`'s twin.

import XCTest

@testable import Cypher

final class ComposerRunStateTests: XCTestCase {
    private let now: Int64 = 10_000_000

    private func row(_ status: SessionStatus, age: Int64 = 1_000, asking: SessionAsk? = nil) -> SessionRow {
        SessionRow(chatId: "s1", deviceId: "mac", status: status, updatedAt: now - age, asking: asking)
    }

    /// What a blocked goal puts on its row (entities.rs `SessionAsk::for_goal`).
    private var goalAsk: SessionAsk {
        SessionAsk(
            requestId: "goal:g1", askedAt: now - 60_000,
            goal: GoalAsk(goalId: "g1", objective: "Import the CSVs", reason: "Needs an API key"))
    }

    private var questionAsk: SessionAsk { SessionAsk(requestId: "q1", askedAt: now - 5_000) }

    /// The button a composer over `row` shows (SessionView passes
    /// `sessionRunLive` as the composer's `runLive`; ComposerView shows Stop
    /// for `runLive && canControl`).
    private func action(_ row: SessionRow, hasContent: Bool) -> ComposerAction {
        ComposerAction(showStop: sessionRunLive(row, now: now), hasContent: hasContent)
    }

    func testAnIdleSessionWithABlockedGoalSendsRatherThanStops() {
        let blocked = row(.idle, asking: goalAsk)
        // The dot and Needs you still say it waits on the owner.
        XCTAssertEqual(effectiveStatus(blocked, now: now), .awaitingInput)
        XCTAssertFalse(sessionRunLive(blocked, now: now))
        // Empty: Send (a tap with nothing typed does nothing), never Stop.
        XCTAssertEqual(action(blocked, hasContent: false), .send)
        // An answer typed: Send, so ComposerView queues it as a Run.
        XCTAssertEqual(action(blocked, hasContent: true), .send)
        // A question its run died under: the same.
        let orphan = row(.idle, asking: questionAsk)
        XCTAssertEqual(effectiveStatus(orphan, now: now), .awaitingInput)
        XCTAssertEqual(action(orphan, hasContent: false), .send)
        let stale = row(.awaitingInput, age: sessionStaleMs + 1, asking: questionAsk)
        XCTAssertEqual(effectiveStatus(stale, now: now), .awaitingInput)
        XCTAssertEqual(action(stale, hasContent: false), .send)
    }

    func testALiveRunStillShowsStop() {
        let working = row(.working)
        XCTAssertTrue(sessionRunLive(working, now: now))
        XCTAssertEqual(action(working, hasContent: false), .stop)
        XCTAssertEqual(action(working, hasContent: true), .steer)
        // A run whose goal is blocked while its turn still winds down.
        XCTAssertEqual(action(row(.working, asking: goalAsk), hasContent: false), .stop)
        // Clock skew reads fresh; a stale row is a dead run.
        XCTAssertTrue(sessionRunLive(row(.working, age: -30_000), now: now))
        XCTAssertFalse(sessionRunLive(row(.working, age: sessionStaleMs + 1), now: now))
        XCTAssertFalse(sessionRunLive(row(.idle), now: now))
        XCTAssertFalse(sessionRunLive(row(.errored), now: now))
        XCTAssertFalse(sessionRunLive(nil, now: now))
    }

    func testALiveRunWaitingOnAQuestionStillShowsStop() {
        let asking = row(.awaitingInput, asking: questionAsk)
        XCTAssertEqual(effectiveStatus(asking, now: now), .awaitingInput)
        XCTAssertTrue(sessionRunLive(asking, now: now))
        XCTAssertEqual(action(asking, hasContent: false), .stop)
        XCTAssertEqual(action(asking, hasContent: true), .steer)
    }
}
