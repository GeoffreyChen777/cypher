import XCTest

@testable import Cypher

/// A blocked goal in its Needs you card (GoalNeedsCard, the twin of
/// needs/goal.rs; docs/design/commands.md §14.5): the goal strip's actions
/// for a blocked goal, an answer that resumes, an edit saved in place, and
/// the session row's ask that names the goal.
@MainActor
final class GoalNeedsCardTests: XCTestCase {
    private let ask = GoalAsk(goalId: "g1", objective: "Call the\n  API", reason: "Needs an API key")

    func testABlockedGoalOffersTheStripsActions() {
        let shape = GoalNeedsShape(ask: ask, editing: false, typed: "")
        XCTAssertEqual(shape.title, "Call the API")
        XCTAssertEqual(shape.detail, "Needs an API key")
        XCTAssertEqual(shape.buttons.map(\.button), [.clear, .edit, .resume])
        XCTAssertEqual(shape.buttons.map(\.title), ["Clear goal", "Edit goal", "Resume"])
        XCTAssertTrue(shape.canContinue)
        // The strip's own rule for the same goal: Resume, Edit, Clear.
        let strip = GoalStrip.from(frame: [
            "goal": ["objective": "Call the API", "status": "blocked", "stoppedReason": "Needs an API key"]
        ])
        XCTAssertEqual(strip?.actions, [.resume, .edit, .clear])
    }

    func testATypedAnswerResumesWithIt() {
        let shape = GoalNeedsShape(ask: ask, editing: false, typed: "  The key is in .env ")
        XCTAssertEqual(shape.buttons.last?.button, .answer)
        XCTAssertEqual(shape.buttons.last?.title, "Send and resume")
        let request = GoalNeedsShape.request(.answer, typed: "  The key is in .env ")
        XCTAssertEqual(request?.action, "answer")
        XCTAssertEqual(request?.answer, "The key is in .env")
        XCTAssertNil(request?.objective)
        XCTAssertEqual(GoalNeedsShape.request(.resume, typed: "")?.action, "resume")
        XCTAssertEqual(GoalNeedsShape.request(.clear, typed: "")?.action, "clear")
        XCTAssertNil(GoalNeedsShape.request(.edit, typed: ""), "Edit only opens the field")
        XCTAssertNil(GoalNeedsShape.request(.cancel, typed: ""))
    }

    func testEditingSavesOnlyAChangedObjective() {
        let same = GoalNeedsShape(ask: ask, editing: true, typed: " Call the\n  API ")
        XCTAssertEqual(same.buttons.map(\.button), [.cancel, .save])
        XCTAssertFalse(same.canContinue, "the objective as it was: nothing to save")
        let changed = GoalNeedsShape(ask: ask, editing: true, typed: "Call the API v2")
        XCTAssertTrue(changed.canContinue)
        let request = GoalNeedsShape.request(.save, typed: " Call the API v2 ")
        XCTAssertEqual(request?.action, "edit")
        XCTAssertEqual(request?.objective, "Call the API v2")
    }

    /// The host's row of a blocked goal (entities.rs `SessionAsk::for_goal`).
    func testTheRowsAskNamesTheGoal() throws {
        let value = try jsonFixture(
            #"{"requestId":"goal:g1","askedAt":5,"goal":{"goalId":"g1","objective":"Call the API","reason":"Needs an API key"}}"#
        )
        let ask = try XCTUnwrap(SessionAsk(value))
        XCTAssertEqual(ask.requestId, "goal:g1")
        XCTAssertEqual(ask.goal, GoalAsk(goalId: "g1", objective: "Call the API", reason: "Needs an API key"))
        let question = try XCTUnwrap(SessionAsk(try jsonFixture(#"{"requestId":"r1","askedAt":5}"#)))
        XCTAssertNil(question.goal, "a question's ask names no goal")
    }
}
