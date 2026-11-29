import Loro
import XCTest

@testable import Cypher

/// A session's question answered in its Needs you card, whatever it takes
/// (AskingQuestionForm, the twin of needs/question.rs): the card's shape per
/// kind of question, the answers it sends (QuestionFlow, the composer
/// panel's own model), and what it says once the question is answered
/// elsewhere or the host stopped waiting.
@MainActor
final class AskingCardTests: XCTestCase {
    private func question(
        _ id: String = "q", header: String = "Pick", _ text: String = "Which?", options: [String] = [],
        multi: Bool = false
    ) -> UserInputQuestion {
        UserInputQuestion(id: id, header: header, question: text, options: options, multiSelect: multi)
    }

    private func shape(_ flow: QuestionFlow, _ questions: [UserInputQuestion]) throws -> AskingCardShape {
        try XCTUnwrap(AskingCardShape(flow: flow, questions: questions))
    }

    private func sent(_ step: QuestionFlow.Step) -> [[String]]? {
        if case .send(let answers) = step { return answers.map(\.labels) }
        return nil
    }

    func testASingleChoiceIsOneTapAndItsSentinelReadsAsWritingAnAnswer() throws {
        let q = question(
            "q", "Which colour?\n\nContext:\nFor the logo",
            options: ["Blue", "Red", QuestionPresentation.customAnswerOption])
        let card = try shape(QuestionFlow(), [q])
        XCTAssertEqual(card.title, "Which colour?")
        XCTAssertEqual(card.context, "For the logo")
        XCTAssertNil(card.primary, "a tap answers")
        XCTAssertNil(card.field)
        XCTAssertNil(card.step)
        XCTAssertFalse(card.writeAnswer, "the sentinel is already the way to write one")
        XCTAssertEqual(card.options.map(\.title), ["Blue", "Red", "Write a custom answer"])
        XCTAssertEqual(
            card.options.last?.label, QuestionPresentation.customAnswerOption, "the wire label is what it answers")
    }

    func testAMultiSelectTogglesThenSendsItsPicksInWireOrder() throws {
        let q = question(options: ["Apple", "Banana", "Cherry"], multi: true)
        var flow = QuestionFlow()
        var card = try shape(flow, [q])
        XCTAssertTrue(card.multi)
        XCTAssertEqual(card.primary, "Send answer")
        XCTAssertFalse(card.canContinue, "nothing picked yet")
        XCTAssertTrue(card.writeAnswer)
        XCTAssertEqual(flow.advance([q]), .stay)
        let page = try XCTUnwrap(flow.current([q]))
        flow.select("Cherry", on: page)
        flow.select("Apple", on: page)
        flow.select("Banana", on: page)
        flow.select("Banana", on: page)
        card = try shape(flow, [q])
        XCTAssertEqual(card.options.map(\.picked), [true, false, true])
        XCTAssertTrue(card.canContinue)
        XCTAssertEqual(sent(flow.advance([q])), [["Apple", "Cherry"]])
    }

    func testAWrittenAnswerReplacesTheOptions() throws {
        let q = question(options: ["Apple", "Cherry"], multi: true)
        var flow = QuestionFlow()
        let page = try XCTUnwrap(flow.current([q]))
        flow.select("Apple", on: page)
        flow.writeAnswer(on: page)
        flow.draft.typed[q.id] = "  Durian "
        let card = try shape(flow, [q])
        XCTAssertEqual(card.field, "Your answer")
        XCTAssertTrue(card.options.allSatisfy { !$0.picked })
        XCTAssertEqual(sent(flow.advance([q])), [["Durian"]])
    }

    func testAListedMultiSelectGoesBackAsTheOneJoinedLine() throws {
        // pi-ask-user's RPC multi-select: a text prompt listing the options.
        let q = question(
            header: "Your answer", "Which fruit?\n\nOptions (select one or more):\n1. Apple\n2. Cherry — red")
        var flow = QuestionFlow()
        let card = try shape(flow, [q])
        XCTAssertTrue(card.multi)
        XCTAssertEqual(card.title, "Which fruit?")
        XCTAssertEqual(card.options.map(\.label), ["Apple", "Cherry"])
        let page = try XCTUnwrap(flow.current([q]))
        flow.select("Apple", on: page)
        flow.select("Cherry", on: page)
        XCTAssertEqual(sent(flow.advance([q])), [["Apple, Cherry"]])
    }

    func testFreeTextWaitsForTextAndSendsIt() throws {
        let q = question(header: "Your answer", "Which city?")
        var flow = QuestionFlow()
        var card = try shape(flow, [q])
        XCTAssertEqual(card.field, "Your answer")
        XCTAssertTrue(card.options.isEmpty)
        XCTAssertFalse(card.canContinue)
        flow.draft.typed[q.id] = " \n "
        XCTAssertEqual(flow.advance([q]), .stay, "whitespace is no answer")
        flow.draft.typed[q.id] = " Lisbon\n"
        card = try shape(flow, [q])
        XCTAssertTrue(card.canContinue)
        XCTAssertEqual(sent(flow.advance([q])), [["Lisbon"]])
    }

    func testTheCommentStepShowsThePickAndMayBeSkipped() throws {
        let q = question(
            header: "Optional comment", "Which colour?\n\nContext:\nFor the logo\n\nSelected options:\n- Blue\n- Red")
        var flow = QuestionFlow()
        let card = try shape(flow, [q])
        XCTAssertEqual(card.title, "Which colour?")
        XCTAssertEqual(card.context, "For the logo")
        XCTAssertEqual(card.picks, "Blue, Red")
        XCTAssertEqual(card.field, "Add a comment (optional)")
        XCTAssertEqual(card.primary, "Skip")
        XCTAssertTrue(card.canContinue, "a blank comment sends the pick as is")
        // Skipped: a blank answer, never a cancel (which drops the pick).
        XCTAssertEqual(sent(flow.advance([q])), [[""]])
        flow.draft.typed[q.id] = "like the sky"
        XCTAssertEqual(try shape(flow, [q]).primary, "Send answer")
        XCTAssertEqual(sent(flow.advance([q])), [["like the sky"]])
    }

    func testABatchStepsThroughItsPagesAndSendsThemTogether() throws {
        let batch = [
            question("a", "Which colour?", options: ["Blue", "Red"]),
            question("b", "Which fruit?", options: ["Apple", "Cherry"], multi: true),
            question("c", header: "Your answer", "Which city?"),
        ]
        var flow = QuestionFlow()
        var card = try shape(flow, batch)
        XCTAssertEqual(card.step, "1 of 3")
        XCTAssertEqual(card.primary, "Next", "a batch's single choice waits for Next")
        XCTAssertFalse(card.back)
        flow.select("Red", on: try XCTUnwrap(flow.current(batch)))
        XCTAssertEqual(flow.advance(batch), .next)
        card = try shape(flow, batch)
        XCTAssertEqual(card.step, "2 of 3")
        XCTAssertTrue(card.back)
        flow.select("Cherry", on: try XCTUnwrap(flow.current(batch)))
        XCTAssertEqual(flow.advance(batch), .next)
        // Back keeps the picks.
        flow.back()
        XCTAssertEqual(try shape(flow, batch).options.map(\.picked), [false, true])
        XCTAssertEqual(flow.advance(batch), .next)
        card = try shape(flow, batch)
        XCTAssertEqual(card.step, "3 of 3")
        XCTAssertEqual(card.primary, "Send answer")
        flow.draft.typed["c"] = "Lisbon"
        XCTAssertEqual(sent(flow.advance(batch)), [["Red"], ["Cherry"], ["Lisbon"]])
    }

    // MARK: - Answered elsewhere, no longer waiting

    private func makeStore() -> SessionStore {
        SessionStore(
            chatId: UUID().uuidString,
            config: AppConfig(
                edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
                userId: "test", orgId: "test", deviceId: "ios-test", deviceName: "Phone"))
    }

    private func entry(_ requestId: String, _ questions: [UserInputQuestion], resolved: Bool) -> MessageEntry {
        .fixture(
            "entry-\(requestId)",
            parts: [.input(id: requestId, requestId: requestId, questions: questions, resolved: resolved)])
    }

    func testAQuestionAnsweredElsewhereLeavesTheCard() throws {
        let store = makeStore()
        let batch = [question("a", options: ["x", "y"]), question("b", header: "Your answer", "Why?")]
        store.setEntries([entry("r1", batch, resolved: false)])
        XCTAssertEqual(store.openInputRequest?.requestId, "r1")
        // Another device answers: no question, and the line says so.
        store.setEntries([entry("r1", batch, resolved: true)])
        XCTAssertNil(store.openInputRequest)
        XCTAssertEqual(
            AskingCard.status(sent: store.sentAnswerOutcome, waiting: false, loaded: true, asking: true),
            "Nothing to answer right now.")
        // Its next stage is a request of its own, which the card makes
        // afresh (`.id(requestId)`).
        store.setEntries([entry("r1", batch, resolved: true), entry("r2", [question("c")], resolved: false)])
        XCTAssertEqual(store.openInputRequest?.requestId, "r2")
        XCTAssertEqual(
            AskingCard.status(sent: nil, waiting: false, loaded: false, asking: true), "Loading the question…")
        XCTAssertEqual(
            AskingCard.status(sent: nil, waiting: true, loaded: false, asking: true),
            "\(BoardNeedRow.waitingForDevice).")
    }

    func testAnAnswerTheHostTurnedDownSaysWhy() throws {
        let store = makeStore()
        let q = question(header: "Your answer", "Which city?")
        store.setEntries([entry("r1", [q], resolved: false)])
        var flow = QuestionFlow()
        flow.draft.typed[q.id] = "Lisbon"
        guard case .send(let answers) = flow.advance([q]) else { return XCTFail("not sent") }
        XCTAssertTrue(store.respondInput(requestId: "r1", answers: answers))
        XCTAssertNil(store.openInputRequest, "the card retires on the tap")
        let command = try XCTUnwrap(
            (store.doc.getDeepValue().mapValue?["commands"]?.listValue ?? []).compactMap(\.mapValue).last)
        XCTAssertEqual(command["kind"]?.stringValue, "respondInput")
        let id = try XCTUnwrap(command["id"]?.stringValue)
        XCTAssertEqual(
            AskingCard.status(sent: store.sentAnswerOutcome, waiting: false, loaded: true, asking: true), "Sending…")
        store.adoptCommandOutcomes([
            id: CommandOutcome(
                status: "rejected", resolution: "the running turn is no longer waiting on this question")
        ])
        XCTAssertEqual(
            AskingCard.status(sent: store.sentAnswerOutcome, waiting: false, loaded: true, asking: true),
            "No longer waiting: the running turn is no longer waiting on this question")
    }
}
