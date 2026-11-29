// What iOS build 52 (cypher-ios-v0.4.0-b52, on TestFlight) makes of an
// encrypted chat (docs/design/e2e-chats.md §2.1, §5.2, §8.3, §14.2): the
// stub room's frames and checkpoint, and the sealed registry rows of
// protocol/vectors/e2e-rows-v1.json.
//
// Why it matters: build 52 can't be updated in the field. If it choked on a
// stub (a redial loop, a re-seed that uploads its old plaintext copy) or on
// a sealed row (a chat that vanishes, a workspace taken for deleted), the
// owner's old phone would misbehave or leak until it updates.
//
// What must stay true: the stub's `state` decodes (its `stub` field is
// ignored) and plans a checkpoint load that keeps the cursor within
// `headSeq`; `bad_push` with a batch id retires that batch; the stub doc
// imports and shows one assistant message with the placeholder; an
// encrypted chat's row lists with the placeholder title and its child link;
// a sessions row with the stand-ins decodes with its subagents and question;
// a workspace (`bots`) row and a memory store stay; a plan record missing its
// sealed text is dropped.
//
// The decoders are copied below as they were at the tag (ChatFrames.swift
// `ChatStateHeader`, `chatCatchUpPlan`; ChatRoomClient.swift
// `handleErrorFrame`; Subagents.swift; Entities.swift `SessionRow`;
// WorkspaceStore.swift `project` / `changedRecords`; BotModels.swift `Bot`;
// BotRecords.swift `BotWork`; MemoryModels.swift `MemoryStore`), so later
// changes to the app's own types can't move what this pins. Leaf types they
// delegate to leniently (`try?`), and the ones unchanged since the tag
// (`PlanDecision`, `WorkStep`, `MemoryScope`, `MemoryPass`, …), are the
// app's. So is the transcript decoder (`SessionStore.decodeEntries` /
// `entryFrom`): since the tag its file gained only the goal strip and an id
// lookup.
// The Rust twin is crates/sync/tests/shipped_decoders.rs.

import Loro
import XCTest

@testable import Cypher

// MARK: - Build 52, copied

private struct B52ChatStateHeader: Equatable {
    var headSeq: UInt64
    var seqFloor: UInt64
    var checkpointSeq: UInt64
    var checkpointSize: UInt64
    var rowCount: UInt64
    var rowBytes: UInt64

    init?(_ header: [String: Any]) {
        func u64(_ key: String) -> UInt64 { (header[key] as? NSNumber)?.uint64Value ?? 0 }
        guard header["headSeq"] is NSNumber else { return nil }
        headSeq = u64("headSeq")
        seqFloor = u64("seqFloor")
        checkpointSeq = u64("checkpointSeq")
        checkpointSize = u64("checkpointSize")
        rowCount = u64("rowCount")
        rowBytes = u64("rowBytes")
    }
}

private enum B52CatchUpPlan: Equatable {
    case rowsOnly(after: UInt64)
    case checkpointThenRows(after: UInt64)
}

private func b52CatchUpPlan(cursor: UInt64, state: B52ChatStateHeader, frontierContained: Bool) -> B52CatchUpPlan {
    let cursor = cursor > state.headSeq ? 0 : cursor
    if state.checkpointSize == 0 {
        return .rowsOnly(after: cursor)
    }
    if frontierContained {
        return .rowsOnly(after: max(cursor, state.checkpointSeq))
    }
    return .checkpointThenRows(after: state.checkpointSeq)
}

/// `ChatRoomClient.handleErrorFrame`'s switch, as a verdict.
private enum B52ErrorVerdict: Equatable {
    case retire(batchId: String)
    case keepQueued
    case redial
    case ignore
}

private func b52ErrorVerdict(_ header: [String: Any]) -> B52ErrorVerdict {
    let code = header["code"] as? String ?? "?"
    let batchId = header["batchId"] as? String ?? ""
    switch code {
    case "too_large", "empty", "bad_push":
        return batchId.isEmpty ? .ignore : .retire(batchId: batchId)
    case "quota":
        return .keepQueued
    case "hello_first":
        return .redial
    default:
        return .ignore
    }
}

private enum B52SubagentMode: String, Codable { case sync, async, message }
private enum B52SubagentRunStatus: String, Codable { case running, done, error }

private struct B52SubagentRun: Codable, Hashable {
    var runId: String
    var toolCallId: String?
    var agent: String
    var model: String?
    var task: String
    var mode: B52SubagentMode
    var status: B52SubagentRunStatus
    var progress: String?
    var startedAt: Int64
    var updatedAt: Int64
    var endedAt: Int64?
    var childChatId: String?
}

private struct B52ChildChat: Codable, Hashable {
    var parentChatId: String
    var parentRunId: String
    var agent: String
    var task: String
    var mode: B52SubagentMode
    var toolCallId: String?
}

private func b52Decode<T: Decodable>(_ value: JSONValue?, as type: T.Type) -> T? {
    guard let value, let data = try? JSONEncoder().encode(value) else { return nil }
    return try? JSONDecoder().decode(type, from: data)
}

private func b52Snapshot(_ value: JSONValue?) -> [B52SubagentRun] {
    guard case .array(let values) = value else { return [] }
    var seen = Set<String>()
    return values.prefix(32).compactMap {
        guard let run = b52Decode($0, as: B52SubagentRun.self),
            !run.runId.isEmpty, !run.agent.isEmpty, seen.insert(run.runId).inserted
        else { return nil }
        return run
    }
}

private enum B52SessionStatus: String { case idle, working, awaitingInput, errored }

private struct B52SessionAsk: Hashable {
    var requestId: String
    var askedAt: Int64
    var fromChatId: String?

    init?(_ value: JSONValue?) {
        guard let object = value?.objectValue,
            let requestId = object["requestId"]?.stringValue, !requestId.isEmpty
        else { return nil }
        self.requestId = requestId
        askedAt = object["askedAt"]?.int64Value ?? 0
        fromChatId = object["fromChatId"]?.stringValue
    }
}

/// `SessionRow.init?(fields:)`: the keys it needs, and the parts a sealed
/// row changes (`subagents`, `asking`; `progress`, `notice`, `recovery`
/// are lenient and read as absent when null).
private struct B52SessionRow {
    var chatId: String
    var status: B52SessionStatus
    var subagents: [B52SubagentRun]
    var asking: B52SessionAsk?

    init?(fields f: [String: JSONValue]) {
        guard let chatId = f["chatId"]?.stringValue,
            f["deviceId"]?.stringValue != nil,
            let status = f["status"]?.stringValue.flatMap(B52SessionStatus.init(rawValue:))
        else { return nil }
        self.chatId = chatId
        self.status = status
        subagents = b52Snapshot(f["subagents"])
        asking = B52SessionAsk(f["asking"])
    }
}

/// `WorkspaceStore.project`'s `chats` closure: the guards that drop a row,
/// and the text it shows.
private struct B52ChatListing {
    var title: String?
    var lastMessagePreview: String?
    var child: B52ChildChat?

    init?(fields f: [String: JSONValue]) {
        guard f["deviceId"]?.stringValue != nil else { return nil }
        let child = b52Decode(f["child"], as: B52ChildChat.self)
        if let rawChild = f["child"], rawChild != .null, child == nil { return nil }
        title = f["title"]?.stringValue
        lastMessagePreview = f["lastMessagePreview"]?.stringValue
        self.child = child
    }
}

/// `Bot.init(from:)`'s throwing lines (the rest is `try?`).
private struct B52Bot: Decodable {
    var id: String
    var name: String
    var hostDeviceId: String
    var chatId: String
    var instructions: String?

    private enum CodingKeys: String, CodingKey { case id, name, icon, color, hostDeviceId, chatId, instructions }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        _ = try c.decodeIfPresent(String.self, forKey: .icon)
        _ = try c.decodeIfPresent(String.self, forKey: .color)
        hostDeviceId = try c.decode(String.self, forKey: .hostDeviceId)
        chatId = try c.decode(String.self, forKey: .chatId)
        instructions = try c.decodeIfPresent(String.self, forKey: .instructions)
    }
}

/// `BotWork.init(from:)`'s throwing lines.
private struct B52BotWork: Decodable {
    var id: String
    var title: String

    private enum CodingKeys: String, CodingKey {
        case id, botId, title, instruction, summary, steps, state, chatId, toolCallId, threadChatId
        case createdAt, startedAt, endedAt, result, decision, stopRequestedAt, bodyRev, resultRev
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        _ = try c.decode(String.self, forKey: .botId)
        title = try c.decode(String.self, forKey: .title)
        _ = try c.decode(.instruction, or: "")
        _ = try c.decodeIfPresent(String.self, forKey: .summary)
        let _: [WorkStep] = try c.decode(.steps, or: [])
        _ = try c.decode(.state, or: WorkState.proposed)
        _ = try c.decode(String.self, forKey: .chatId)
        _ = try c.decodeIfPresent(String.self, forKey: .toolCallId)
        _ = try c.decodeIfPresent(String.self, forKey: .threadChatId)
        _ = try c.decode(Int64.self, forKey: .createdAt)
        _ = try c.decodeIfPresent(Int64.self, forKey: .startedAt)
        _ = try c.decodeIfPresent(Int64.self, forKey: .endedAt)
        _ = try c.decodeIfPresent(String.self, forKey: .result)
        _ = try c.decodeIfPresent(PlanDecision.self, forKey: .decision)
        _ = try c.decodeIfPresent(Int64.self, forKey: .stopRequestedAt)
        _ = try c.decodeIfPresent(String.self, forKey: .bodyRev)
        _ = try c.decodeIfPresent(String.self, forKey: .resultRev)
    }
}

/// `MemoryStore.init(from:)`.
private struct B52MemoryStore: Decodable {
    var id: String
    var preview: String
    var lastPass: MemoryPass?

    private enum CodingKeys: String, CodingKey {
        case id, scope, hostDeviceId, files, bytes, pending, preview, createdAt, updatedAt
        case consolidation, lastPass, month, passRequestedAt, held, decided
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        _ = try c.decode(MemoryScope.self, forKey: .scope)
        _ = try c.decode(.hostDeviceId, or: "")
        _ = try c.decode(.files, or: 0)
        _ = try c.decode(.bytes, or: Int64(0))
        _ = try c.decode(.pending, or: 0)
        preview = try c.decode(.preview, or: "")
        _ = try c.decode(.createdAt, or: Int64(0))
        _ = try c.decode(.updatedAt, or: Int64(0))
        _ = try c.decode(.consolidation, or: Consolidation())
        lastPass = try c.decodeIfPresent(MemoryPass.self, forKey: .lastPass)
        _ = try c.decodeIfPresent(MonthUsage.self, forKey: .month)
        _ = try c.decodeIfPresent(Int64.self, forKey: .passRequestedAt)
        let _: [HeldWrite] = try c.decode(.held, or: [])
        let _: [HeldDecision] = try c.decode(.decided, or: [])
    }
}

/// `WorkspaceStore.changedRecords`: a row's fields are the record's JSON;
/// a row that doesn't decode is skipped.
private func b52Record<T: Decodable>(_ fields: [String: JSONValue], id: String, as type: T.Type) -> T? {
    var fields = fields
    if fields["id"] == nil { fields["id"] = .string(id) }
    guard let data = try? JSONEncoder().encode(JSONValue.object(fields)) else { return nil }
    return try? JSONDecoder().decode(T.self, from: data)
}

// MARK: - Inputs

private let placeholderTitle = "加密聊天"
private let placeholderMessage = "加密聊天，更新 Cypher 后查看"

/// The sealed rows of the shared vectors (`registryFields.seal[].row`), by kind.
private func sealedRows() throws -> [String: [String: JSONValue]] {
    let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/e2e-rows-v1.json")
    let file = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    let fields = try XCTUnwrap(file["registryFields"] as? [String: Any])
    let cases = try XCTUnwrap(fields["seal"] as? [[String: Any]])
    var out: [String: [String: JSONValue]] = [:]
    for item in cases {
        let kind = try XCTUnwrap(item["kind"] as? String)
        let data = try JSONSerialization.data(withJSONObject: try XCTUnwrap(item["row"]))
        out[kind] = try JSONDecoder().decode(JSONValue.self, from: data).objectValue
    }
    return out
}

/// The stub doc of §5.2: `meta.epoch = 2` and one complete assistant message
/// with one text part (the host builds it; this is its shape).
private func stubSnapshot() throws -> Data {
    let doc = LoroDoc()
    try doc.getMap(id: "meta").insert(key: "epoch", v: Int64(2))
    let message = try doc.getList(id: "messages").pushContainer(child: LoroMap())
    try message.insert(key: "id", v: "e2e1-stub")
    try message.insert(key: "role", v: "assistant")
    try message.insert(key: "status", v: "complete")
    try message.insert(key: "createdAt", v: Int64(1_764_400_000_000))
    let parts = try message.insertContainer(key: "parts", child: LoroList())
    let part = try parts.pushContainer(child: LoroMap())
    try part.insert(key: "id", v: "t0")
    try part.insert(key: "kind", v: "text")
    let text = try part.insertContainer(key: "text", child: LoroText())
    try text.insert(pos: 0, s: placeholderMessage)
    doc.commit()
    return try doc.export(mode: .snapshot)
}

// MARK: - Tests

final class ShippedDecoderTests: XCTestCase {
    /// The stub room's `state`, as the Edge sends it (chat-room.ts
    /// `stateHeader`): the old `headSeq` kept, a checkpoint at it, `stub`.
    private let stubState: [String: Any] = [
        "headSeq": 41, "seqFloor": 41, "checkpointSeq": 41, "checkpointSize": 1_200,
        "rowCount": 0, "rowBytes": 0, "stub": "e2e1",
    ]

    func testTheStubsStateDecodesAndPlansACheckpointLoadWithinHeadSeq() throws {
        let state = try XCTUnwrap(B52ChatStateHeader(stubState))
        XCTAssertEqual(state.headSeq, 41)
        XCTAssertEqual(state.checkpointSeq, 41)
        // A phone that had the chat (cursor 41) and one that never did.
        for cursor: UInt64 in [0, 41] {
            XCTAssertEqual(
                b52CatchUpPlan(cursor: cursor, state: state, frontierContained: false),
                .checkpointThenRows(after: 41))
        }
        // A converted chat's frontier claims the old doc's version: a phone
        // with the old copy finds it contained and loads nothing at all.
        XCTAssertEqual(b52CatchUpPlan(cursor: 41, state: state, frontierContained: true), .rowsOnly(after: 41))
    }

    func testAPushIntoTheStubIsRetiredByItsBatchId() {
        // chat-room.ts handlePush in a stub room.
        XCTAssertEqual(
            b52ErrorVerdict(["code": "bad_push", "message": "encrypted chat: update Cypher", "batchId": "b-7"]),
            .retire(batchId: "b-7"))
        // `POST /rows` answers 409 {error:"stub"}; build 52 pushes over the
        // socket, so the frame is what it sees.
    }

    func testTheStubDocImportsAsOneAssistantMessageWithThePlaceholder() throws {
        let doc = LoroDoc()
        _ = try doc.importWith(bytes: try stubSnapshot(), origin: "remote")
        let entries = try XCTUnwrap(SessionStore.decodeEntries(from: doc))
        XCTAssertEqual(entries.count, 1)
        XCTAssertEqual(entries.first?.role, .assistant)
        XCTAssertEqual(entries.first?.parts, [.text(id: "t0", text: placeholderMessage)])
    }

    func testAnEncryptedChatListsWithThePlaceholderAndKeepsItsChildLink() throws {
        let row = try XCTUnwrap(try sealedRows()["chats"])
        XCTAssertNotNil(row["titleSealed"], "the vector row is sealed")
        let chat = try XCTUnwrap(B52ChatListing(fields: row))
        XCTAssertEqual(chat.title, placeholderTitle)
        XCTAssertNil(chat.lastMessagePreview)
        XCTAssertEqual(chat.child?.parentChatId, "chat-1")
        XCTAssertEqual(chat.child?.task, "")

        // With a preview, the placeholder preview shows.
        var withPreview = row
        withPreview["lastMessagePreview"] = .string(placeholderMessage)
        XCTAssertEqual(B52ChatListing(fields: withPreview)?.lastMessagePreview, placeholderMessage)
    }

    func testASealedSessionsRowKeepsItsSubagentsAndQuestion() throws {
        var row = try XCTUnwrap(try sealedRows()["sessions"])
        // The vector's status is a placeholder; hosts write these.
        row["status"] = .string("awaitingInput")
        row["deviceId"] = .string("device-a")
        let session = try XCTUnwrap(B52SessionRow(fields: row))
        XCTAssertEqual(session.status, .awaitingInput)
        XCTAssertEqual(session.subagents.map(\.runId), ["r1"])
        XCTAssertEqual(session.subagents.first?.task, "")
        XCTAssertEqual(session.asking?.requestId, "goal:g1")
    }

    func testAWorkspaceAndAMemoryStoreStayAndAPlanMissingItsTextIsDropped() throws {
        let rows = try sealedRows()
        let bot = try XCTUnwrap(b52Record(try XCTUnwrap(rows["bots"]), id: "bot-1", as: B52Bot.self))
        XCTAssertEqual(bot.name, "加密工作区")
        XCTAssertNil(bot.instructions)

        XCTAssertNil(b52Record(try XCTUnwrap(rows["botWork"]), id: "work-1", as: B52BotWork.self))

        var store = try XCTUnwrap(rows["memoryStores"])
        // Plain fields every store row carries; the vector holds only the
        // sealed ones and their neighbours.
        store["scope"] = .object(["kind": .string("you")])
        let decoded = try XCTUnwrap(b52Record(store, id: "mem-you", as: B52MemoryStore.self))
        XCTAssertEqual(decoded.preview, "")
        XCTAssertNil(decoded.lastPass?.summary)
    }
}
