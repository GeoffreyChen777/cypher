// The Decisions page on the phone (docs/design/workspace-segments.md §6.4):
// what it lists (active newest first with what they replaced, undone apart)
// and the owner's two fields written as registry updates with their own
// clocks — as the engine's `editBotDecision` / `undoBotDecision` write them.

import XCTest

@testable import Cypher

@MainActor
final class DecisionsPageTests: XCTestCase {
    /// A fresh registry per test (XCTest makes an instance per test).
    private let doc = RegistryDoc(deviceId: "ios-test")

    private func store() -> WorkspaceStore {
        let config = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
            userId: "test", orgId: "test", deviceId: "ios-test", deviceName: "Test")
        return WorkspaceStore(config: config, initialDocument: doc)
    }

    private func decision(_ id: String, at: Int64, _ extra: String = "", topic: String = "c2") -> String {
        #"{"id":"\#(id)","botId":"b1","at":\#(at),"recordedAt":\#(at),"text":"decision \#(id)","words":"w","segmentId":"\#(topic)","chatId":"\#(topic)"\#(extra)}"#
    }

    private func put(_ kind: String, _ id: String, _ json: String) throws {
        guard case .object(let fields) = try jsonFixture(json) else { return XCTFail("not an object") }
        doc.write(kind: kind, id: id, op: .upsert, set: fields)
    }

    func testThePageListsActiveReplacedAndUndone() throws {
        let decisions = try [
            decision("d1", at: 10, #","supersededBy":"d5""#),
            decision("d2", at: 12, #","undo":{"undone":true,"at":30}"#),
            decision("d3", at: 14, #","undo":{"undone":false,"at":31}"#),
            decision("d4", at: 16, #","undo":{"undone":true,"at":40}"#),
            decision("d5", at: 18, #","supersedes":["d1"]"#, topic: "c3"),
        ].map { try JSONDecoder().decode(TopicDecision.self, from: Data($0.utf8)) }
        let page = DecisionsPageModel(decisions, botId: "b1")
        XCTAssertEqual(page.active.map(\.id), ["d5", "d3"])
        XCTAssertEqual(page.active.first?.replaced.map(\.id), ["d1"])
        XCTAssertEqual(page.undone.map(\.id), ["d4", "d2"], "latest undo first")
        let topic = DecisionsPageModel(decisions, botId: "b1", segmentId: "c3")
        XCTAssertEqual(topic.active.map(\.id), ["d5"])
        XCTAssertTrue(topic.undone.isEmpty)
        XCTAssertTrue(DecisionsPageModel([], botId: "b1").isEmpty)
        XCTAssertNotNil(DecisionsPageModel.editError("  "))
        XCTAssertNotNil(DecisionsPageModel.editError(String(repeating: "x", count: 301)))
        XCTAssertNil(DecisionsPageModel.editError(String(repeating: "决", count: 300)))
    }

    func testEditAndUndoWriteTheOwnersFieldsWithClocks() async throws {
        try put("bots", "b1", #"{"id":"b1","name":"Atlas","hostDeviceId":"mac","chatId":"c2","createdAt":5}"#)
        try put("botDecisions", "d1", decision("d1", at: 10))
        let store = store()
        XCTAssertEqual(store.botRecords.decisions.map(\.id), ["d1"])

        try await store.editDecision(decisionId: "d1", text: "  Merge when green, then release ")
        var op = try XCTUnwrap(doc.pending.last?.ops.first)
        XCTAssertEqual(op.kind, "botDecisions")
        XCTAssertEqual(op.op, .update)
        XCTAssertEqual(Set(op.set?.keys ?? [:].keys), ["edit"], "only the owner's field, under its own clock")
        let edited = op.hlc
        guard case .object(let edit) = op.set?["edit"] else { return XCTFail("no edit") }
        XCTAssertEqual(edit["text"], .string("Merge when green, then release"))
        XCTAssertNotNil(edit["at"]?.int64Value)
        XCTAssertEqual(store.botRecords.decisions.first?.shownText, "Merge when green, then release")

        try await store.undoDecision(decisionId: "d1", undone: true)
        op = try XCTUnwrap(doc.pending.last?.ops.first)
        XCTAssertEqual(Set(op.set?.keys ?? [:].keys), ["undo"])
        XCTAssertTrue(op.hlc > edited, "a later write wins by its clock")
        XCTAssertEqual(store.botRecords.decisions.first?.isActive, false)
        try await store.undoDecision(decisionId: "d1", undone: false)
        XCTAssertEqual(store.botRecords.decisions.first?.isActive, true, "restored")

        let before = doc.pending.count
        do {
            try await store.editDecision(decisionId: "d1", text: "   ")
            XCTFail("an empty edit is an undo")
        } catch let error as BotActionError {
            XCTAssertEqual(error.message, "A decision needs some words. Undo it instead.")
        }
        do {
            try await store.undoDecision(decisionId: "gone", undone: true)
            XCTFail("no such decision")
        } catch let error as BotActionError {
            XCTAssertEqual(error.message, "This decision no longer exists.")
        }
        XCTAssertEqual(doc.pending.count, before, "nothing written for either")

        try await store.setTopicSettings(botId: "b1", settings: TopicSettings(idleMinutes: 720))
        op = try XCTUnwrap(doc.pending.last?.ops.first)
        XCTAssertEqual(op.kind, "bots")
        XCTAssertEqual(op.set, ["topics": .object(["idleMinutes": .int(720)])])
        XCTAssertEqual(store.bot(id: "b1")?.topics.idleMinutes, 720)
    }
}
