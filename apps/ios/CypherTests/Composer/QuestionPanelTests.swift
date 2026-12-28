import XCTest
@testable import Cypher

final class QuestionPanelTests: XCTestCase {
    private func question(
        _ prompt: String = "Which source?", header: String? = nil,
        options: [String] = ["Remote", "Local"],
        multi: Bool = false
    ) -> UserInputQuestion {
        UserInputQuestion(
            id: "q1", header: header ?? prompt, question: prompt,
            options: options, multiSelect: multi)
    }

    func testDuplicateDialogTitleAndContextArePresentedOnce() {
        let raw = "Which source?\n\nContext:\n设备各有自己的 catalog。\nKeep **this** detail."
        let wire = question(raw)
        let presentation = QuestionPresentation(wire)
        XCTAssertEqual(presentation.header, "Your input")
        XCTAssertEqual(presentation.prompt, "Which source?")
        XCTAssertEqual(presentation.context, "设备各有自己的 catalog。\nKeep **this** detail.")
        XCTAssertEqual(wire.header, raw)
        XCTAssertEqual(wire.question, raw, "Presentation must not mutate the protocol payload")
    }

    func testForwardedQuestionsDecodeWhoAsked() throws {
        let json = """
            [{"id":"q","header":"Pick","question":"Which?","options":["a","b"],"askedBy":"actor"},
             {"id":"r","header":"Pick","question":"Which?","options":["a"]}]
            """
        let questions = try JSONDecoder().decode([UserInputQuestion].self, from: Data(json.utf8))
        XCTAssertEqual(questions.map(\.askedBy), ["actor", nil])
    }

    func testShortNamedHeaderIsPreservedButDuplicateHeadingIsNot() {
        XCTAssertEqual(QuestionPresentation(question()).header, "Your input")
        XCTAssertEqual(QuestionPresentation(question(header: "Catalog source")).header, "Catalog source")
        XCTAssertNil(QuestionPresentation(question()).context)
    }

    func testContextKeepsNestedMarkersAndDoesNotSwallowOtherSections() {
        let context = "Read this literally.\n\nContext:\nA quoted subsection.\n\nSelected option:\nNot a comment stage."
        let presentation = QuestionPresentation(question("Choose?\n\nContext:\n\(context)"))
        XCTAssertEqual(presentation.context, context)
        XCTAssertNil(presentation.selection)
        XCTAssertFalse(presentation.isOptionalComment)
    }

    func testOptionalCommentSeparatesTheSelectionFromContext() {
        let presentation = QuestionPresentation(
            question(
                "Choose?\n\nContext:\nOriginal details.\n\nSelected options:\n- Remote\n- Local",
                header: "Optional comment", options: []))
        XCTAssertEqual(presentation.header, "Optional comment")
        XCTAssertEqual(presentation.prompt, "Choose?")
        XCTAssertEqual(presentation.context, "Original details.")
        XCTAssertEqual(presentation.selection, "- Remote\n- Local")
        XCTAssertTrue(presentation.isOptionalComment)
        XCTAssertFalse(QuestionPresentation(question(header: "Optional comment")).isOptionalComment)
    }

    func testSingleSelectCanBeChangedBeforeExplicitConfirmation() {
        let q = question()
        var draft = QuestionAnswerDraft()
        XCTAssertFalse(draft.hasAnswer(for: q))
        draft.select("Remote", for: q)
        XCTAssertTrue(draft.hasAnswer(for: q))
        draft.select("Local", for: q)
        XCTAssertEqual(draft.answers(for: [q]).first?.labels, ["Local"])
    }

    func testMultiSelectRepliesInWireOrderAndSupportsDeselecting() {
        let q = question(multi: true)
        var draft = QuestionAnswerDraft()
        draft.select("Local", for: q)
        draft.select("Remote", for: q)
        XCTAssertEqual(draft.answers(for: [q]).first?.labels, ["Remote", "Local"])
        draft.select("Remote", for: q)
        XCTAssertEqual(draft.answers(for: [q]).first?.labels, ["Local"])
    }

    func testCustomDraftRejectsWhitespaceAndOptionsClearIt() {
        let q = question()
        var draft = QuestionAnswerDraft()
        draft.typed[q.id] = " \n "
        XCTAssertFalse(draft.hasAnswer(for: q))
        draft.typed[q.id] = "  自定义 answer  "
        XCTAssertEqual(draft.answers(for: [q]).first?.labels, ["自定义 answer"])
        draft.select("Local", for: q)
        XCTAssertNil(draft.typed[q.id])
        XCTAssertEqual(draft.answers(for: [q]).first?.labels, ["Local"])
    }

    /// protocol/vectors/ask-user-options-v1.json: exactly the sentinel is the
    /// panel's (and the Needs you card's) "Write a custom answer", never a
    /// label that merely starts like it (cypher-proto runs the same file).
    func testFreeformSentinelFollowsTheSharedRule() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/ask-user-options-v1.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        XCTAssertEqual(root["sentinel"] as? String, QuestionPresentation.customAnswerOption)
        let labels = try XCTUnwrap(root["labels"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(labels.count, 6)
        for row in labels {
            let name = row["name"] as? String ?? ""
            XCTAssertEqual(
                QuestionPresentation.isFreeformOption(row["label"] as? String ?? ""), row["freeform"] as? Bool,
                name)
        }
    }

    func testDialogSentinelAndOptionLabelsAreNeverRewrittenInAnswers() {
        let sentinel = QuestionPresentation.customAnswerOption
        let q = question(options: ["Remote (Recommended)", sentinel])
        var draft = QuestionAnswerDraft()
        draft.select(sentinel, for: q)
        XCTAssertEqual(draft.answers(for: [q]).first?.labels, [sentinel])
        draft.select("Remote (Recommended)", for: q)
        XCTAssertEqual(draft.answers(for: [q]).first?.labels, ["Remote (Recommended)"])
    }

    func testMultiplePagesKeepSeparateAnswersAndEmptyCommentCanBeSkipped() {
        let first = question()
        var second = question("Add anything?", header: "Optional comment", options: [])
        second.id = "q2"
        var draft = QuestionAnswerDraft()
        draft.select("Remote", for: first)
        let answers = draft.answers(for: [first, second])
        XCTAssertEqual(answers.map(\.questionId), ["q1", "q2"])
        XCTAssertEqual(answers.map(\.labels), [["Remote"], []])
    }

    func testTranscriptChipDoesNotRepeatContextAndResolutionChangesVersion() throws {
        let q = question("Choose?\n\nContext:\nLong private background")
        func row(resolved: Bool) throws -> TranscriptRow {
            let entry = MessageEntry.fixture(
                "entry",
                parts: [.input(id: "input", requestId: "request", questions: [q], resolved: resolved)],
                createdAt: 0, deviceId: "device")
            return try XCTUnwrap(buildRows([entry]).first)
        }
        let pending = try row(resolved: false)
        let resolved = try row(resolved: true)
        if case .inputChip(let header, _, _, let answers) = resolved.kind {
            XCTAssertEqual(header, "Your input")
            XCTAssertTrue(answers.isEmpty)
        } else {
            XCTFail("Expected question chip")
        }
        XCTAssertNotEqual(pending.version, resolved.version)
        XCTAssertEqual(pending.id, resolved.id)

        let answeredEntry = MessageEntry.fixture(
            "entry",
            parts: [
                .input(
                    id: "input", requestId: "request", questions: [q], resolved: true,
                    answers: [UserInputAnswer(questionId: q.id, labels: ["Staging"])])
            ],
            createdAt: 0, deviceId: "device")
        let answered = try XCTUnwrap(buildRows([answeredEntry]).first)
        if case .inputChip(_, _, _, let answers) = answered.kind {
            XCTAssertEqual(answers, [InputAnswerPair(question: "Choose?", answer: "Staging")])
        } else {
            XCTFail("Expected answered question chip")
        }
        XCTAssertNotEqual(resolved.version, answered.version)
    }

    func testBlankOptionalCommentIsAnAnswerNotACancel() {
        let comment = question(
            "Choose?\n\nSelected option:\n- Remote", header: "Optional comment", options: [])
        let answers = QuestionAnswerDraft().answers(for: [comment])
        XCTAssertEqual(answers.first?.labels, [""])
    }

    func testRpcMultiSelectListBecomesCheckboxesAndAnswersJoined() {
        let raw = """
            Which targets?

            Context:
            Pick all that apply.

            Options (select one or more):
            1. iOS — the phone app
            2. Desktop
            3. Web — browser build
            spans two lines
            """
        let wire = question(raw, options: [])
        let presentation = QuestionPresentation(wire)
        XCTAssertEqual(presentation.prompt, "Which targets?")
        XCTAssertEqual(presentation.context, "Pick all that apply.")
        XCTAssertEqual(presentation.listedOptions.map(\.title), ["iOS", "Desktop", "Web"])
        XCTAssertEqual(presentation.listedOptions[2].description, "browser build\nspans two lines")
        let display = presentation.displayQuestion(wire)
        XCTAssertEqual(display.multiSelect, true)
        var draft = QuestionAnswerDraft()
        draft.select("Web", for: display)
        draft.select("iOS", for: display)
        XCTAssertEqual(draft.answers(for: [wire]).first?.labels, ["iOS, Web"])
        draft.typed[wire.id] = "Desktop"
        XCTAssertEqual(draft.answers(for: [wire]).first?.labels, ["Desktop"])
    }

    func testPromptWithoutAValidListStaysFreeText() {
        let wire = question("Notes?\n\nOptions (select one or more):\nnot a list", options: [])
        XCTAssertTrue(QuestionPresentation(wire).listedOptions.isEmpty)
    }
}
