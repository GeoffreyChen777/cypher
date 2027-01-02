// End-to-end encryption wired into the iPhone's sync (docs/design/
// e2e-chats.md, "Step 4 iOS as built"): the room client's sealing hook
// (sealed pushes, rows that don't open skipped with the cursor advanced, the
// frontier/checkpoint pair and a torn one redialled, the stub), which room a
// chat dials, the registry replica sealing on write and unsealing on read,
// the hello's caps and `state.clients`, and the key ring's flows against the
// shared vectors (protocol/vectors/e2e-keys-v1.json, e2e-rows-v1.json).

import CryptoKit
import Loro
import XCTest

@testable import Cypher

private func vectorFile(_ name: String) throws -> [String: Any] {
    let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/\(name)")
    return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
}

private func hexData(_ value: Any?) throws -> Data {
    try XCTUnwrap(TrustHex.decode(try XCTUnwrap(value as? String)))
}

private func decoded<T: Decodable>(_ type: T.Type, _ value: Any?) throws -> T {
    try JSONDecoder().decode(type, from: JSONSerialization.data(withJSONObject: try XCTUnwrap(value)))
}

private func list(_ value: Any?) throws -> [[String: Any]] {
    try XCTUnwrap(value as? [[String: Any]])
}

// MARK: - The room

@MainActor
final class E2ERoomTests: XCTestCase {
    @MainActor private final class Doc {
        var cursor: UInt64 = 0
        var contains = false
        var frontiers: [Data] = []
        var rows: [(Data, UInt64)] = []
        var skipped: [UInt64] = []
        var checkpoints: [Data] = []
        var ledger: [Data] = []
        var stubbed = 0
    }

    private let clock = ManualRoomClock()
    private let transport = FakeWebSocketTransport()
    private let doc = Doc()
    private var client: ChatRoomClient?
    private let key = E2EContentKey.generate()

    override func setUp() async throws {
        URLProtocol.registerClass(CheckpointStub.self)
        CheckpointStub.reset([])
    }

    override func tearDown() async throws {
        await client?.stop()
        CheckpointStub.finish()
        URLProtocol.unregisterClass(CheckpointStub.self)
    }

    private func start(cipher: E2ERoomCipher?) async {
        let doc = doc
        let delegate = ChatRoomClient.Delegate(
            cursor: { doc.cursor },
            cursorHonest: { true },
            containsFrontier: { frontier in
                doc.frontiers.append(frontier)
                return doc.contains
            },
            applyCheckpoint: { bytes, seq in
                doc.checkpoints.append(bytes)
                doc.cursor = max(doc.cursor, seq)
                return true
            },
            applyRow: { bytes, seq in
                doc.rows.append((bytes, seq))
                doc.cursor = max(doc.cursor, seq)
            },
            advanceCursor: { doc.cursor = max(doc.cursor, $0) },
            clampCursor: { doc.cursor = $0 },
            setCursor: { doc.cursor = $0 },
            event: { _ in },
            ledgerRebase: { _, frontier in
                doc.ledger.append(frontier)
                return .max
            },
            skipRow: { seq in
                doc.skipped.append(seq)
                doc.cursor = max(doc.cursor, seq)
            },
            stubbed: { doc.stubbed += 1 })
        let room = cipher == nil ? "chat2" : "e2e1"
        let client = ChatRoomClient(
            chatId: "chat-1", device: "phone",
            urlProvider: { URL(string: "wss://edge.test/\(room)/chat-1/ws") },
            checkpointRequest: { URLRequest(url: URL(string: "https://edge.test/\(room)/chat-1/checkpoint")!) },
            rowsRequest: { _ in nil }, pushRequest: { _ in nil },
            delegate: delegate, cipher: cipher, transport: transport, clock: clock)
        self.client = client
        await client.start()
    }

    private func socket(file: StaticString = #filePath, line: UInt = #line) async throws -> FakeWebSocket {
        try await waitUntil("no socket", file: file, line: line) { !self.transport.sockets.isEmpty }
        let socket = try transport.socket(at: 0, file: file, line: line)
        try await waitUntil("no hello", file: file, line: line) { !self.frames(socket, ChatFrameType.hello).isEmpty }
        return socket
    }

    private func frames(_ socket: FakeWebSocket, _ kind: UInt8) -> [ChatWireFrame] {
        socket.sentData.compactMap(ChatWire.decode).filter { $0.kind == kind }
    }

    private func state(_ extra: [String: Any] = [:], checkpointSeq: UInt64 = 0, size: Int = 0, payload: Data = Data())
        -> Data
    {
        var header: [String: Any] = [
            "headSeq": 3, "seqFloor": checkpointSeq, "checkpointSeq": checkpointSeq, "checkpointSize": size,
            "rowCount": 0, "rowBytes": 0,
        ]
        header.merge(extra) { $1 }
        return ChatWire.encode(ChatFrameType.state, header: header, payload: payload)
    }

    private func sealedRow(_ update: Data, batch: String, device: String = "mac", key: E2EContentKey? = nil) throws
        -> Data
    {
        try E2EEnvelope.seal(
            update, key: key ?? self.key,
            binding: .row(chatId: "chat-1", room: "e2e1", batchId: batch, device: device))
    }

    private func rowFrame(_ seq: UInt64, batch: String, device: String = "mac", payload: Data) -> Data {
        ChatWire.encode(ChatFrameType.row, header: ["seq": seq, "batchId": batch, "device": device], payload: payload)
    }

    func testRowsOpenAndOnesThatDontAreSkippedWithTheCursorAdvanced() async throws {
        let cipher = E2ERoomCipher(chatId: "chat-1", keys: E2ERowKeys(read: [key], write: key))
        await start(cipher: cipher)
        let socket = try await socket()
        socket.deliver(.data(state()))
        await eventually("no rows request") { !self.frames(socket, ChatFrameType.rowsReq).isEmpty }
        var tampered = try sealedRow(Data("two".utf8), batch: "b2")
        tampered[tampered.count - 1] ^= 1
        socket.deliver(.data(rowFrame(1, batch: "b1", payload: try sealedRow(Data("one".utf8), batch: "b1"))))
        socket.deliver(.data(rowFrame(2, batch: "b2", payload: tampered)))
        // Another key: unknown after one refresh.
        let other = E2EContentKey.generate()
        socket.deliver(
            .data(rowFrame(3, batch: "b3", payload: try sealedRow(Data("three".utf8), batch: "b3", key: other))))
        // Moved to another batch: the binding doesn't match.
        socket.deliver(.data(rowFrame(4, batch: "b9", payload: try sealedRow(Data("four".utf8), batch: "b4"))))
        await eventually("rows not all handled") { self.doc.cursor == 4 }
        XCTAssertEqual(doc.rows.map(\.0), [Data("one".utf8)])
        XCTAssertEqual(doc.skipped, [2, 3, 4])
        XCTAssertEqual(cipher.unreadableRows, 3)
        XCTAssertNil(socket.closeCode, "a row that doesn't open never redials")
    }

    func testAnUnknownKeyIsRefreshedOnceAndThenOpens() async throws {
        let newer = E2EContentKey.generate()
        let cipher = E2ERoomCipher(chatId: "chat-1", keys: E2ERowKeys(read: [key], write: key)) { [key] in
            E2ERowKeys(read: [key, newer], write: newer)
        }
        await start(cipher: cipher)
        let socket = try await socket()
        socket.deliver(.data(state()))
        await eventually { !self.frames(socket, ChatFrameType.rowsReq).isEmpty }
        socket.deliver(
            .data(rowFrame(1, batch: "b1", payload: try sealedRow(Data("re-keyed".utf8), batch: "b1", key: newer))))
        await eventually { self.doc.cursor == 1 }
        XCTAssertEqual(doc.rows.map(\.0), [Data("re-keyed".utf8)])
        XCTAssertEqual(cipher.keys.write, newer)
    }

    func testPushesAreSealedAsTheirFrameIsBuilt() async throws {
        let cipher = E2ERoomCipher(chatId: "chat-1", keys: E2ERowKeys(read: [key], write: key))
        await start(cipher: cipher)
        let socket = try await socket()
        socket.deliver(.data(state()))
        await eventually { !self.frames(socket, ChatFrameType.rowsReq).isEmpty }
        socket.deliver(.data(ChatWire.encode(ChatFrameType.rowsDone, header: [:])))
        await client?.enqueue(update: Data("hello".utf8))
        await eventually("no push") { !self.frames(socket, ChatFrameType.push).isEmpty }
        let push = try XCTUnwrap(frames(socket, ChatFrameType.push).first)
        let batch = try XCTUnwrap(push.header["batchId"] as? String)
        XCTAssertNoThrow(try E2EHeader.check(push.payload, expected: .row))
        XCTAssertEqual(
            try E2EEnvelope.open(
                push.payload, keys: [key],
                binding: .row(chatId: "chat-1", room: "e2e1", batchId: batch, device: "phone")),
            Data("hello".utf8))
        // The ack's ledger note is the plaintext the room now holds.
        socket.deliver(.data(ChatWire.encode(ChatFrameType.ack, header: ["batchId": batch, "seq": 1])))
        await eventually { self.doc.cursor == 1 }
    }

    func testWithoutAWriteKeyNothingIsPushed() async throws {
        let cipher = E2ERoomCipher(chatId: "chat-1", keys: E2ERowKeys(read: [key], write: nil))
        await start(cipher: cipher)
        let socket = try await socket()
        socket.deliver(.data(state()))
        await eventually { !self.frames(socket, ChatFrameType.rowsReq).isEmpty }
        socket.deliver(.data(ChatWire.encode(ChatFrameType.rowsDone, header: [:])))
        await client?.enqueue(update: Data("hello".utf8))
        await settle()
        XCTAssertTrue(frames(socket, ChatFrameType.push).isEmpty)
        let pending = await client?.hasPendingPushes
        XCTAssertEqual(pending, true, "the batch waits for a key")
    }

    private func sealedPair(id: Data, frontierId: Data? = nil, frontier: Data, snapshot: Data) throws -> (
        body: Data, frontier: Data
    ) {
        let body = try E2EEnvelope.seal(
            E2EEnvelope.checkpointPlaintext(id: id, frontier: frontier, snapshot: snapshot), key: key,
            binding: .checkpoint(chatId: "chat-1", room: "e2e1", seqCovered: 10))
        let advertised = try E2EEnvelope.seal(
            E2EEnvelope.frontierPlaintext(id: frontierId ?? id, frontier: frontier), key: key,
            binding: .frontier(chatId: "chat-1", room: "e2e1", seqCovered: 10))
        return (body, advertised)
    }

    func testTheFrontierAndCheckpointOpenAsAPair() async throws {
        let id = E2EBytes.random(16)
        let frontier = Data([9, 9, 9])
        let snapshot = Data("snapshot".utf8)
        let pair = try sealedPair(id: id, frontier: frontier, snapshot: snapshot)
        CheckpointStub.reset([.body(status: 200, data: pair.body, end: .finish)])
        await start(cipher: E2ERoomCipher(chatId: "chat-1", keys: E2ERowKeys(read: [key], write: key)))
        let socket = try await socket()
        socket.deliver(.data(state(checkpointSeq: 10, size: pair.body.count, payload: pair.frontier)))
        await eventually("no checkpoint") { !self.doc.checkpoints.isEmpty }
        XCTAssertEqual(doc.checkpoints, [snapshot], "the Loro snapshot, opened")
        XCTAssertEqual(doc.frontiers, [frontier], "containment is judged on the opened frontier")
        await eventually { !self.frames(socket, ChatFrameType.rowsReq).isEmpty }
        XCTAssertEqual(doc.ledger, [frontier])
    }

    func testATornPairRedials() async throws {
        let pair = try sealedPair(
            id: E2EBytes.random(16), frontierId: E2EBytes.random(16), frontier: Data([1]), snapshot: Data("s".utf8))
        CheckpointStub.reset([.body(status: 200, data: pair.body, end: .finish)])
        await start(cipher: E2ERoomCipher(chatId: "chat-1", keys: E2ERowKeys(read: [key], write: key)))
        let socket = try await socket()
        socket.deliver(.data(state(checkpointSeq: 10, size: pair.body.count, payload: pair.frontier)))
        await eventually("a torn pair kept its socket") { socket.closeCode == .abnormalClosure }
        XCTAssertTrue(doc.checkpoints.isEmpty)
        XCTAssertTrue(frames(socket, ChatFrameType.rowsReq).isEmpty)
    }

    func testAFrontierThatDoesntOpenContainsNothing() async throws {
        let pair = try sealedPair(id: E2EBytes.random(16), frontier: Data([1]), snapshot: Data("s".utf8))
        CheckpointStub.reset([.body(status: 200, data: pair.body, end: .finish)])
        doc.contains = true
        await start(cipher: E2ERoomCipher(chatId: "chat-1", keys: E2ERowKeys(read: [key], write: key)))
        let socket = try await socket()
        // A plaintext frontier in an e2e1 room: refused, so the checkpoint
        // can't be confirmed either.
        socket.deliver(.data(state(checkpointSeq: 10, size: pair.body.count, payload: Data([1, 2, 3]))))
        await eventually { socket.closeCode == .abnormalClosure }
        XCTAssertTrue(doc.frontiers.isEmpty, "the doc isn't asked about a frontier that didn't open")
        XCTAssertTrue(doc.checkpoints.isEmpty)
    }

    func testAPlaintextClientLeavesAStubRoomWithoutImporting() async throws {
        CheckpointStub.reset([.body(status: 200, data: Data("stub doc".utf8), end: .finish)])
        await start(cipher: nil)
        let socket = try await socket()
        socket.deliver(.data(state(["stub": "e2e1"], checkpointSeq: 3, size: 8, payload: Data([1]))))
        await eventually("not told about the stub") { self.doc.stubbed == 1 }
        await settle()
        XCTAssertTrue(doc.checkpoints.isEmpty, "the stub is never imported")
        XCTAssertTrue(doc.rows.isEmpty)
        XCTAssertTrue(frames(socket, ChatFrameType.rowsReq).isEmpty)
        XCTAssertEqual(CheckpointStub.ranges.count, 0)
    }

    func testTheStateHeaderCarriesTheStub() {
        XCTAssertEqual(ChatStateHeader(["headSeq": 1, "stub": "e2e1"])?.stub, "e2e1")
        XCTAssertNil(ChatStateHeader(["headSeq": 1])?.stub)
    }
}

// MARK: - Which room

final class E2ERoomChoiceTests: XCTestCase {
    private let keys = E2ERowKeys(read: [E2EContentKey.generate()], write: nil)

    private func field(_ state: String) -> E2ERowE2e {
        E2ERowE2e(v: 1, state: state, keys: [], since: nil)
    }

    func testTheRowDecides() {
        let held = { (_: E2ERowE2e) in self.keys }
        let none = { (_: E2ERowE2e) in E2ERowKeys.none }
        XCTAssertEqual(E2ERoomChoice.of(e2e: nil, stubbed: false, keys: held), .chat2)
        XCTAssertEqual(E2ERoomChoice.of(e2e: field("converting"), stubbed: false, keys: held), .chat2)
        XCTAssertEqual(E2ERoomChoice.of(e2e: field("on"), stubbed: false, keys: held), .e2e1(keys))
        XCTAssertEqual(E2ERoomChoice.of(e2e: field("on"), stubbed: false, keys: none), .locked)
        // A stub before the row arrived: encrypted, keys unknown yet.
        XCTAssertEqual(E2ERoomChoice.of(e2e: nil, stubbed: true, keys: held), .locked)
        XCTAssertEqual(E2ERoomChoice.of(e2e: field("on"), stubbed: true, keys: held), .e2e1(keys))
        XCTAssertEqual(E2ERoomChoice.chat2.room, "chat2")
        XCTAssertEqual(E2ERoomChoice.e2e1(keys).room, "e2e1")
        XCTAssertNil(E2ERoomChoice.locked.room)
    }

    func testTheRowsMarkIsTheDesktopsTable() {
        func chat(_ state: String?, requested: Bool) -> Chat {
            Chat(
                id: "c", deviceId: "mac", title: nil, archived: false, cwd: nil, branch: nil, checkoutId: nil,
                config: nil, lastMessagePreview: nil, lastMessageAt: nil, createdAt: 1, spaceId: nil, lastSeenAt: nil,
                e2e: state.map { field($0) }, encryptRequestedAt: requested ? 5 : nil)
        }
        XCTAssertNil(chat(nil, requested: false).encryptionMark)
        XCTAssertEqual(chat(nil, requested: true).encryptionMark, .requested)
        XCTAssertEqual(chat("on", requested: true).encryptionMark, .on)
        XCTAssertEqual(chat("converting", requested: true).encryptionMark, .converting)
        XCTAssertEqual(chat("later", requested: false).encryptionMark, .other)
        XCTAssertTrue(chat("on", requested: false).isEncrypted)
        XCTAssertFalse(chat("converting", requested: false).isEncrypted)
    }

    func testTheRoutesNameTheRoom() async {
        let config = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:27641")!, mode: .dev, userId: "u", orgId: "o", deviceId: "phone",
            deviceName: "iPhone", devBearer: "u@o")
        let rows = await config.chat2RowsRequest(chatId: "c", after: 4, room: "e2e1")
        XCTAssertEqual(rows?.url?.path, "/e2e1/c/rows")
        let push = await config.chat2PushRequest(chatId: "c", batchId: "b", room: "e2e1")
        XCTAssertEqual(push?.url?.path, "/e2e1/c/rows")
        let socket = await config.chat2SocketURL(chatId: "c", room: "e2e1")
        XCTAssertEqual(socket?.path, "/e2e1/c/ws")
        let checkpoint = await config.chat2CheckpointRequest(chatId: "c")
        XCTAssertEqual(checkpoint?.url?.path, "/chat2/c/checkpoint")
    }
}

// MARK: - The registry

@MainActor
final class E2ERegistryTests: XCTestCase {
    private var vectors: [String: Any] = [:]
    private var vectorKeys: [String: E2EContentKey] = [:]
    private let ak = E2EAccountKey(version: 1, key: E2EBytes.random(32))

    override func setUpWithError() throws {
        vectors = try vectorFile("e2e-rows-v1.json")
        for k in try list(vectors["keys"]) {
            vectorKeys[try XCTUnwrap(k["name"] as? String)] = E2EContentKey(
                id: try hexData(k["id"]), key: try hexData(k["key"]))
        }
    }

    private var cache: E2EKeyCache {
        var ring = E2EKeyRing()
        ring.insert(ak)
        return E2EKeyCache(ring: ring)
    }

    /// The `e2e` field of `kind/id` carrying `key`, wrapped under the test AK.
    private func e2e(_ key: E2EContentKey, kind: String, id: String, state: String = "on") throws -> JSONValue {
        let wrap = try E2EWrap.wrapKey(key, ak: ak, rowKind: kind, rowId: id)
        let field = E2ERowE2e(
            v: 1, state: state,
            keys: [E2ERowKey(id: TrustHex.encode(key.id), ak: 1, wrap: E2EBytes.base64url(wrap))], since: 1)
        return try XCTUnwrap(JSONValue(encodable: field))
    }

    private func row(_ kind: String, _ id: String, _ fields: [String: JSONValue], clock: String = "0001-000000-x")
        -> RegistryRow
    {
        RegistryRow(
            kind: kind, id: id, seq: 1, deleted: false, delHlc: nil, fields: fields,
            clocks: fields.mapValues { _ in clock })
    }

    private func sealCase(_ name: String) throws -> [String: Any] {
        let registry = try XCTUnwrap(vectors["registryFields"] as? [String: Any])
        return try XCTUnwrap(try list(registry["seal"]).first { $0["name"] as? String == name })
    }

    func testTheReplicaUnsealsEncryptedRowsBeforeTheyAreRead() throws {
        let c = try sealCase("a chat row")
        let key = try XCTUnwrap(vectorKeys[c["key"] as? String ?? ""])
        let rowId = try XCTUnwrap(c["rowId"] as? String)
        var fields = (try XCTUnwrap(c["row"] as? [String: Any])).mapValues(JSONValue.init(any:))
        fields = fields.filter { !$0.value.isNull }
        fields["e2e"] = try e2e(key, kind: "chats", id: rowId)
        let doc = RegistryDoc(deviceId: "phone")
        doc.applyState(seq: 1, full: true, gcFloor: 0, rows: [row("chats", rowId, fields)])

        // No key: the stand-ins, nothing sealed shows.
        let locked = try XCTUnwrap(doc.overlayRow(kind: "chats", id: rowId))
        XCTAssertEqual(locked.fields["title"], .string(E2EFields.chatTitle))
        XCTAssertNil(locked.fields["titleSealed"])

        doc.sealer = cache
        let open = try XCTUnwrap(doc.overlayRow(kind: "chats", id: rowId))
        let expected = (try XCTUnwrap(c["fields"] as? [String: Any])).filter { !($0.value is NSNull) }
        for (field, value) in expected {
            XCTAssertEqual(open.fields[field], JSONValue(any: value), field)
        }
        XCTAssertNil(open.fields["childSealed"])
        // The stored row keeps its ciphertext.
        XCTAssertNotNil(doc.rawOverlayRow(kind: "chats", id: rowId)?.fields["titleSealed"])
    }

    func testWritesToAnEncryptedRowAreSealed() throws {
        let key = E2EContentKey.generate()
        let doc = RegistryDoc(deviceId: "phone")
        doc.sealer = cache
        doc.applyState(
            seq: 1, full: true, gcFloor: 0,
            rows: [
                row(
                    "chats", "c1",
                    ["id": .string("c1"), "deviceId": .string("mac"), "e2e": try e2e(key, kind: "chats", id: "c1")])
            ])
        doc.write(
            kind: "chats", id: "c1", op: .update, set: ["title": .string("Secret plan"), "archived": .bool(true)])
        let op = try XCTUnwrap(doc.pending.last?.ops.first)
        XCTAssertEqual(op.set?["title"], .string(E2EFields.chatTitle))
        XCTAssertEqual(op.set?["archived"], .bool(true), "plain fields stay plain")
        let sealed = try XCTUnwrap(op.set?["titleSealed"]?.stringValue)
        XCTAssertTrue(sealed.hasPrefix("e2e1:"))
        XCTAssertFalse(sealed.contains("Secret"))
        let opened = try E2EEnvelope.openField(sealed, keys: [key], rowKind: "chats", rowId: "c1", fieldName: "title")
        XCTAssertEqual(String(decoding: opened, as: UTF8.self), "\"Secret plan\"")
        XCTAssertEqual(doc.overlayRow(kind: "chats", id: "c1")?.fields["title"], .string("Secret plan"))
    }

    func testWithoutAKeyTheSealedFieldsAreNotWritten() throws {
        let doc = RegistryDoc(deviceId: "phone")
        doc.applyState(
            seq: 1, full: true, gcFloor: 0,
            rows: [
                row(
                    "chats", "c1",
                    ["id": .string("c1"), "e2e": try e2e(E2EContentKey.generate(), kind: "chats", id: "c1")])
            ])
        XCTAssertTrue(doc.lacksWriteKey(kind: "chats", id: "c1"))
        doc.write(kind: "chats", id: "c1", op: .update, set: ["title": .string("Secret"), "archived": .bool(true)])
        let op = try XCTUnwrap(doc.pending.last?.ops.first)
        XCTAssertNil(op.set?["title"])
        XCTAssertNil(op.set?["titleSealed"])
        XCTAssertEqual(op.set?["archived"], .bool(true))
    }

    /// The desktop's rule (protocol/vectors/sealed-writes-v1.json): without a
    /// write key a cleared sealed field still lands, with its sealed twin
    /// cleared; a value waits and is written sealed once the key opens.
    func testWithoutAKeyAClearLandsAndAValueWaitsForTheKey() throws {
        let key = E2EContentKey.generate()
        let doc = RegistryDoc(deviceId: "phone")
        doc.applyState(
            seq: 1, full: true, gcFloor: 0,
            rows: [row("chats", "c1", ["id": .string("c1"), "e2e": try e2e(key, kind: "chats", id: "c1")])])
        XCTAssertTrue(doc.lacksWriteKey(kind: "chats", id: "c1"))

        doc.write(kind: "chats", id: "c1", op: .update, set: ["lastMessagePreview": .null])
        let clear = try XCTUnwrap(doc.pending.last?.ops.first)
        XCTAssertEqual(clear.set?["lastMessagePreview"], .null, "the clear is written")
        XCTAssertEqual(clear.set?["lastMessagePreviewSealed"], .null, "with its sealed twin")

        doc.write(kind: "chats", id: "c1", op: .update, set: ["title": .string("Secret plan")])
        let value = try XCTUnwrap(doc.pending.last?.ops.first)
        XCTAssertNil(value.set?["title"])
        XCTAssertNil(value.set?["titleSealed"])
        XCTAssertEqual(doc.held[.init(kind: "chats", id: "c1")]?["title"]?.value, .string("Secret plan"))
        XCTAssertEqual(doc.writeHeld(), 0, "still no key: it keeps waiting")

        doc.sealer = cache
        XCTAssertEqual(doc.writeHeld(), 1)
        let sealed = try XCTUnwrap(doc.pending.last?.ops.first)
        XCTAssertEqual(sealed.set?["title"], .string(E2EFields.chatTitle))
        let ciphertext = try XCTUnwrap(sealed.set?["titleSealed"]?.stringValue)
        let opened = try E2EEnvelope.openField(
            ciphertext, keys: [key], rowKind: "chats", rowId: "c1", fieldName: "title")
        XCTAssertEqual(String(decoding: opened, as: UTF8.self), "\"Secret plan\"")
        XCTAssertTrue(doc.held.isEmpty)
        XCTAssertEqual(doc.writeHeld(), 0, "written once")
    }

    /// A held value gives way to another device's newer write of the field,
    /// and a later write of the field by this phone replaces it.
    func testAHeldValueGivesWayToANewerWrite() throws {
        let key = E2EContentKey.generate()
        let doc = RegistryDoc(deviceId: "phone")
        let e2eField = try e2e(key, kind: "chats", id: "c1")
        doc.applyState(
            seq: 1, full: true, gcFloor: 0,
            rows: [row("chats", "c1", ["id": .string("c1"), "e2e": e2eField])])
        doc.write(kind: "chats", id: "c1", op: .update, set: ["title": .string("Mine")])
        doc.write(kind: "chats", id: "c1", op: .update, set: ["title": .string("Mine, later")])
        XCTAssertEqual(doc.held[.init(kind: "chats", id: "c1")]?["title"]?.value, .string("Mine, later"))
        // The desktop renames it (sealed, a newer clock) before the key opens here.
        doc.applyState(
            seq: 2, full: true, gcFloor: 0,
            rows: [
                row(
                    "chats", "c1",
                    [
                        "id": .string("c1"), "e2e": e2eField, "title": .string(E2EFields.chatTitle),
                        "titleSealed": .string("e2e1:from-the-desktop"),
                    ], clock: "9999999999999-000000-mac")
            ])
        doc.sealer = cache
        XCTAssertEqual(doc.writeHeld(), 0, "the newer write wins")
        XCTAssertTrue(doc.held.isEmpty)
    }

    func testRecordsAndSessionsUseTheirParentsKey() throws {
        let key = E2EContentKey.generate()
        let wk = E2EContentKey.generate()
        let doc = RegistryDoc(deviceId: "phone")
        doc.sealer = cache
        doc.applyState(
            seq: 1, full: true, gcFloor: 0,
            rows: [
                row("chats", "c1", ["id": .string("c1"), "e2e": try e2e(key, kind: "chats", id: "c1")]),
                row("bots", "b1", ["id": .string("b1"), "e2e": try e2e(wk, kind: "bots", id: "b1")]),
                row("botWork", "w1", ["id": .string("w1"), "botId": .string("b1"), "state": .string("proposed")]),
            ])
        // An owner decision on a plan: sealed under the workspace's key.
        doc.write(
            kind: "botWork", id: "w1", op: .update,
            set: ["decision": .object(["approve": .bool(true), "at": .int(5), "note": .string("ship it")])])
        let work = try XCTUnwrap(doc.pending.last?.ops.first?.set)
        XCTAssertEqual(work["decision"], .object(["approve": .bool(true), "at": .int(5)]))
        let sealed = try XCTUnwrap(work["decisionSealed"]?.stringValue)
        XCTAssertNoThrow(
            try E2EEnvelope.openField(sealed, keys: [wk], rowKind: "botWork", rowId: "w1", fieldName: "decision"))
        XCTAssertEqual(
            doc.overlayRow(kind: "botWork", id: "w1")?.fields["decision"]?.objectValue?["note"], .string("ship it"))
        // A sessions row reads under its chat's key.
        let progress = try E2EFields.sealFields(
            kind: "sessions", rowId: "c1", fields: ["progress": ["stage": "Testing"]], key: key)
        var fields = progress.mapValues(JSONValue.init(any:)).filter { !$0.value.isNull }
        fields["chatId"] = .string("c1")
        doc.applyRows(seq: 2, rows: [row("sessions", "c1", fields)])
        XCTAssertEqual(
            doc.overlayRow(kind: "sessions", id: "c1")?.fields["progress"], .object(["stage": .string("Testing")]))
    }

    func testAShippedClientsPlainRenameIsSealedAgain() throws {
        let key = E2EContentKey.generate()
        let doc = RegistryDoc(deviceId: "phone")
        doc.sealer = cache
        let sealed = try E2EEnvelope.sealField(
            Data("\"Old\"".utf8), key: key, rowKind: "chats", rowId: "c1", fieldName: "title")
        var stored = row(
            "chats", "c1",
            [
                "id": .string("c1"), "e2e": try e2e(key, kind: "chats", id: "c1"), "titleSealed": .string(sealed),
                "title": .string("Renamed on 0.4.10"),
            ])
        // The plain field is newer: a shipped desktop renamed it.
        stored.clocks["title"] = "0002-000000-old-mac"
        doc.applyState(seq: 1, full: true, gcFloor: 0, rows: [stored])
        XCTAssertEqual(doc.overlayRow(kind: "chats", id: "c1")?.fields["title"], .string("Renamed on 0.4.10"))
        XCTAssertEqual(doc.resealTitles(), 1)
        let op = try XCTUnwrap(doc.pending.last?.ops.first)
        XCTAssertEqual(op.set?["title"], .string(E2EFields.chatTitle))
        XCTAssertNotNil(op.set?["titleSealed"])
        XCTAssertEqual(doc.overlayRow(kind: "chats", id: "c1")?.fields["title"], .string("Renamed on 0.4.10"))
        XCTAssertEqual(doc.resealTitles(), 0, "once")
    }

    func testTheWorkspaceStoreShowsAnEncryptedChatOpened() throws {
        let key = E2EContentKey.generate()
        let doc = RegistryDoc(deviceId: "phone")
        doc.sealer = cache
        let title = try E2EEnvelope.sealField(
            Data("\"Fix the login bug\"".utf8), key: key, rowKind: "chats", rowId: "c1", fieldName: "title")
        doc.applyState(
            seq: 1, full: true, gcFloor: 0,
            rows: [
                row(
                    "chats", "c1",
                    [
                        "id": .string("c1"), "deviceId": .string("mac"), "createdAt": .int(1),
                        "e2e": try e2e(key, kind: "chats", id: "c1"), "title": .string(E2EFields.chatTitle),
                        "titleSealed": .string(title),
                    ]),
                row("chats", "c2", ["id": .string("c2"), "deviceId": .string("mac"), "createdAt": .int(2)]),
            ])
        let store = WorkspaceStore(config: DemoDataset.dummyConfig, initialDocument: doc)
        let encrypted = try XCTUnwrap(store.chats.first { $0.id == "c1" })
        XCTAssertTrue(encrypted.isEncrypted)
        XCTAssertEqual(encrypted.title, "Fix the login bug")
        XCTAssertEqual(encrypted.e2e?.keys.first?.id, TrustHex.encode(key.id))
        XCTAssertFalse(try XCTUnwrap(store.chats.first { $0.id == "c2" }).isEncrypted)
    }

    func testTheRegistryHelloDeclaresE2e1AndReadsClients() async throws {
        let transport = FakeWebSocketTransport()
        let log = EventLog()
        let client = RegistryClient(
            device: "phone", urlProvider: { URL(string: "wss://edge.test/registry/o/ws") }, rowsRequest: { _ in nil },
            pushRequest: { nil },
            delegate: .init(
                helloCursor: { nil }, takePushable: { [] }, resetPushable: {}, acknowledge: { _, _ in },
                event: { log.append($0) }),
            transport: transport, clock: ManualRoomClock())
        await client.start()
        try await waitUntil("initial hello never sent") {
            transport.last?.sentStrings.contains { $0.contains(#""t":"hello""#) } == true
        }
        let socket = try transport.socket(at: 0)
        let hello = try XCTUnwrap(socket.sentStrings.first { $0.contains(#""t":"hello""#) })
        let caps = try XCTUnwrap(
            (try JSONSerialization.jsonObject(with: Data(hello.utf8)) as? [String: Any])?["caps"] as? [String])
        XCTAssertEqual(caps, ["trust", "e2e1", "notify", "conn_presence", "paged_sync"])
        socket.deliver(
            .string(
                #"{"t":"state","seq":1,"full":true,"rows":[],"clients":[{"device":"mac","at":5,"caps":["trust","e2e1"]},{"device":"ios-old","at":4,"caps":["trust"]}],"trust":{"length":7,"e2e":{"keys":2,"recoveryRev":1,"policyRev":0,"rev":9}}}"#
            ))
        await eventually { log.events.contains { $0.hasPrefix("trust(") } }
        XCTAssertTrue(log.events.contains { $0.contains("clients(") && $0.contains("ios-old") })
        XCTAssertTrue(log.events.contains { $0.contains("rev: 9") }, log.events.joined(separator: "\n"))
        // A malformed key head costs the head, never the join.
        socket.deliver(.string(#"{"t":"trust","length":8,"e2e":{"keys":"x"}}"#))
        await eventually { log.events.contains("trust(length: 8, e2e: nil)") }
        await client.stop()
    }
}

// MARK: - The key ring

@MainActor
private final class FakeTrustSource: E2ETrustSource {
    let deviceId: String
    var trustEntries: [TrustEntry]
    var trustKeys: TrustKeys
    var isPairedMember = true

    init(deviceId: String, entries: [TrustEntry], keys: TrustKeys) {
        self.deviceId = deviceId
        trustEntries = entries
        trustKeys = keys
    }
}

private actor FakeE2EEdge: E2EEdge {
    var snapshot: E2ESnapshot
    private(set) var reads = 0
    private(set) var posted: [(expect: UInt32, key: E2EAkRecord, envelopes: [E2EKeyEnvelope])] = []
    private(set) var putEnvelopesCalls: [[E2EKeyEnvelope]] = []
    private(set) var recoveries: [E2ERecoveryRecord] = []
    private(set) var policies: [E2EPolicyRecord] = []

    init(_ snapshot: E2ESnapshot) {
        self.snapshot = snapshot
    }

    func set(_ snapshot: E2ESnapshot) { self.snapshot = snapshot }

    func e2e() async throws -> E2ESnapshot {
        reads += 1
        return snapshot
    }

    func postKey(expect: UInt32, key: E2EAkRecord, envelopes: [E2EKeyEnvelope]) async throws -> E2ESwap {
        guard expect == snapshot.head.keys else { return .conflict }
        posted.append((expect, key, envelopes))
        snapshot.keys.append(key)
        snapshot.envelopes += envelopes
        snapshot.head.keys = key.version
        snapshot.head.rev += 1
        return .done
    }

    func putEnvelopes(_ envelopes: [E2EKeyEnvelope]) async throws {
        putEnvelopesCalls.append(envelopes)
        for envelope in envelopes
        where !snapshot.envelopes.contains(where: {
            $0.version == envelope.version && $0.to == envelope.to && $0.toKey == envelope.toKey
        }) {
            snapshot.envelopes.append(envelope)
        }
        snapshot.head.rev += 1
    }

    func putRecovery(expectRev: UInt32, recovery: E2ERecoveryRecord, envelopes: [E2EKeyEnvelope]) async throws
        -> E2ESwap
    {
        guard expectRev == (snapshot.recovery?.rev ?? 0) else { return .conflict }
        recoveries.append(recovery)
        snapshot.recovery = recovery
        snapshot.envelopes.removeAll { $0.to == E2EKeyEnvelope.recovery }
        snapshot.envelopes += envelopes
        snapshot.head.recoveryRev = recovery.rev
        return .done
    }

    func putPolicy(expectRev: UInt32, policy: E2EPolicyRecord) async throws -> E2ESwap {
        guard expectRev == (snapshot.policy?.rev ?? 0) else { return .conflict }
        policies.append(policy)
        snapshot.policy = policy
        return .done
    }
}

@MainActor
final class E2EKeyringTests: XCTestCase {
    private var file: [String: Any] = [:]
    private var entries: [TrustEntry] = []
    private var devices: [String: (sign: Curve25519.Signing.PrivateKey, dh: Curve25519.KeyAgreement.PrivateKey)] =
        [:]
    private var records: [E2EAkRecord] = []
    private var envelopes: [E2EKeyEnvelope] = []
    private var recovery: E2ERecoveryRecord?
    private var passphrase = ""
    private var ring: [UInt32: Data] = [:]
    private let phone = "ios-3fa94c21"

    override func setUpWithError() throws {
        file = try vectorFile("e2e-keys-v1.json")
        entries = try decoded([TrustEntry].self, (file["chain"] as? [String: Any])?["entries"])
        for d in try list(file["devices"]) {
            devices[try XCTUnwrap(d["id"] as? String)] = (
                try Curve25519.Signing.PrivateKey(rawRepresentation: try hexData(d["signSecret"])),
                try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: try hexData(d["dhSecret"]))
            )
        }
        records = try list(file["records"]).map { try decoded(E2EAkRecord.self, $0["record"]) }
        envelopes = try list(file["envelopes"]).map { try decoded(E2EKeyEnvelope.self, $0["envelope"]) }
        let rec = try XCTUnwrap(file["recovery"] as? [String: Any])
        recovery = try decoded(E2ERecoveryRecord.self, (rec["record"] as? [String: Any])?["record"])
        passphrase = try XCTUnwrap((rec["derivation"] as? [String: Any])?["passphrase"] as? String)
        for k in try list(file["accountKeys"]) {
            ring[UInt32((k["version"] as? NSNumber)?.uint32Value ?? 0)] = try hexData(k["key"])
        }
    }

    private func snapshot(
        envelopes: [E2EKeyEnvelope]? = nil, records: [E2EAkRecord]? = nil, recovery: E2ERecoveryRecord?? = nil,
        newChats: String = "manual"
    ) -> E2ESnapshot {
        let keys = records ?? self.records
        return E2ESnapshot(
            head: E2EHead(keys: keys.map(\.version).max() ?? 0, recoveryRev: 0, policyRev: 0, rev: 1), keys: keys,
            envelopes: envelopes ?? self.envelopes, recovery: recovery ?? self.recovery, policy: nil,
            newChats: newChats)
    }

    private func keyring(_ edge: FakeE2EEdge, device: String? = nil, storage: E2EKeyStorage = MemoryE2EKeyStorage())
        throws -> E2EKeyring
    {
        let id = device ?? phone
        let keys = try XCTUnwrap(devices[id])
        let source = FakeTrustSource(deviceId: id, entries: entries, keys: TrustKeys(sign: keys.sign, dh: keys.dh))
        sources.append(source)
        return E2EKeyring(userId: "user", source: source, edge: edge, storage: storage, stateDirectory: nil)
    }

    /// The key ring holds its trust source weakly, as it holds the app's.
    private var sources: [FakeTrustSource] = []

    func testAPairedPhoneOpensItsEnvelopeAndWalksTheRing() async throws {
        let edge = FakeE2EEdge(snapshot())
        let storage = MemoryE2EKeyStorage()
        let keyring = try keyring(edge, storage: storage)
        var changed = 0
        keyring.onKeysChanged = { changed += 1 }
        let synced1 = await keyring.sync()
        XCTAssertTrue(synced1)
        XCTAssertEqual(keyring.status.phase, .on)
        XCTAssertEqual(keyring.status.keyVersion, 2)
        XCTAssertEqual(keyring.cache.ring.keys.mapValues(\.key), ring)
        XCTAssertEqual(storage.load(userId: "user")?.keys.mapValues(\.key), ring, "kept in the Keychain")
        XCTAssertEqual(changed, 1)
        XCTAssertTrue(keyring.status.recoverySet)
        // Another account's ring isn't loaded.
        XCTAssertNil(storage.load(userId: "someone else"))
    }

    func testANewMemberIsHandedTheKey() async throws {
        // device-a has no envelope for v2 yet.
        let edge = FakeE2EEdge(snapshot(envelopes: envelopes.filter { !($0.to == "device-a" && $0.version == 2) }))
        let keyring = try keyring(edge)
        let synced2 = await keyring.sync()
        XCTAssertTrue(synced2)
        let written = await edge.putEnvelopesCalls.flatMap { $0 }
        let handed = try XCTUnwrap(written.first { $0.to == "device-a" })
        XCTAssertEqual(written.count, 1)
        XCTAssertEqual(handed.by, phone)
        let chain = try E2EChainState(entries: entries)
        let record = try XCTUnwrap(records.first { $0.version == 2 })
        XCTAssertNoThrow(try handed.verify(chain, record: record))
        let opened = try handed.open(secret: try XCTUnwrap(devices["device-a"]).dh, record: record)
        XCTAssertEqual(opened.key, ring[2])
    }

    func testWithoutAnEnvelopeThePhoneWaitsAndTheRecoveryPassphraseUnlocksIt() async throws {
        let edge = FakeE2EEdge(snapshot(envelopes: envelopes.filter { $0.to != phone }))
        let keyring = try keyring(edge)
        let synced3 = await keyring.sync()
        XCTAssertTrue(synced3)
        XCTAssertEqual(keyring.status.phase, .waitingForKey)
        XCTAssertFalse(keyring.cache.holdsKey)
        do {
            try await keyring.unlock(passphrase: "not the passphrase at all")
            XCTFail("a wrong passphrase unlocked")
        } catch {
            XCTAssertEqual(error.localizedDescription, "That passphrase doesn't open your keys.")
        }
        XCTAssertFalse(keyring.cache.holdsKey)
        try await keyring.unlock(passphrase: passphrase)
        XCTAssertEqual(keyring.status.phase, .on)
        XCTAssertEqual(keyring.cache.ring.keys.mapValues(\.key), ring)
        // A member then writes its own envelope: the passphrase is needed once.
        let written = await edge.putEnvelopesCalls.flatMap { $0 }
        XCTAssertTrue(written.contains { $0.to == self.phone && $0.version == 2 })
    }

    func testCheckingThePassphraseWritesNothing() async throws {
        let edge = FakeE2EEdge(snapshot())
        let keyring = try keyring(edge)
        let right = try await keyring.check(passphrase: passphrase)
        XCTAssertTrue(right)
        let wrong = try await keyring.check(passphrase: "a different passphrase")
        XCTAssertFalse(wrong)
        let recoveries = await edge.recoveries
        XCTAssertTrue(recoveries.isEmpty)
    }

    func testTurningEncryptionOnMintsTheKeyAndTheRecoveryRecord() async throws {
        let edge = FakeE2EEdge(snapshot(envelopes: [], records: [], recovery: .some(nil)))
        let keyring = try keyring(edge)
        let synced4 = await keyring.sync()
        XCTAssertTrue(synced4)
        XCTAssertEqual(keyring.status.phase, .notSetUp)
        do {
            try await keyring.setUp(passphrase: "too short")
            XCTFail("a short passphrase was taken")
        } catch {
            XCTAssertEqual(error.localizedDescription, "Use at least 12 characters.")
        }
        try await keyring.setUp(passphrase: "a long enough recovery passphrase")
        XCTAssertEqual(keyring.status.phase, .on)
        XCTAssertTrue(keyring.status.recoverySet)
        let chain = try E2EChainState(entries: entries)
        let postedKeys = await edge.posted
        let posted = try XCTUnwrap(postedKeys.first)
        XCTAssertEqual(posted.expect, 0)
        XCTAssertNoThrow(try posted.key.verify(chain))
        XCTAssertEqual(posted.key.version, 1)
        // Sealed to every full-control member: the Mac and this phone.
        XCTAssertEqual(Set(posted.envelopes.map(\.to)), ["device-a", phone])
        for envelope in posted.envelopes {
            let opened = try envelope.open(secret: try XCTUnwrap(devices[envelope.to]).dh, record: posted.key)
            XCTAssertEqual(opened.key, keyring.cache.ring.keys[1]?.key)
        }
        let recoveries = await edge.recoveries
        let record = try XCTUnwrap(recoveries.first)
        XCTAssertNoThrow(try record.verify(chain))
        let stored = await edge.snapshot.envelopes.filter { $0.to == E2EKeyEnvelope.recovery }
        XCTAssertEqual(stored.map(\.toKey), [record.pub])
        XCTAssertNoThrow(try record.unlock("a long enough recovery passphrase"))
    }

    func testTurningEncryptionOnWaitsForTheServerSwitch() async throws {
        let edge = FakeE2EEdge(snapshot(envelopes: [], records: [], recovery: .some(nil), newChats: "off"))
        let keyring = try keyring(edge)
        do {
            try await keyring.setUp(passphrase: "a long enough recovery passphrase")
            XCTFail("set up with the switch off")
        } catch {
            XCTAssertEqual(error.localizedDescription, "Encryption isn't available on this server yet.")
        }
        let posted = await edge.posted
        XCTAssertTrue(posted.isEmpty)
    }

    func testTheDefaultForNewChatsIsSignedAndSticks() async throws {
        let edge = FakeE2EEdge(snapshot())
        let keyring = try keyring(edge)
        let synced5 = await keyring.sync()
        XCTAssertTrue(synced5)
        XCTAssertFalse(keyring.newChatsEncrypted)
        try await keyring.setNewChatsEncrypted(true)
        let policies = await edge.policies
        let policy = try XCTUnwrap(policies.last)
        XCTAssertEqual(policy.newChats, "encrypted")
        XCTAssertNoThrow(try policy.verify(try E2EChainState(entries: entries)))
        XCTAssertTrue(keyring.newChatsEncrypted)
        // A Worker that hides the record can't make new chats plaintext.
        await edge.set(snapshot())
        let synced6 = await keyring.sync()
        XCTAssertTrue(synced6)
        XCTAssertTrue(keyring.newChatsEncrypted)
    }

    func testNewChatsAreEncryptedOnHostsThatCanReadThem() async throws {
        let edge = FakeE2EEdge(snapshot())
        let keyring = try keyring(edge)
        let synced7 = await keyring.sync()
        XCTAssertTrue(synced7)
        // device-a holds v2; device-b was removed.
        XCTAssertTrue(keyring.canEncryptNewChat(on: "device-a"))
        XCTAssertFalse(keyring.canEncryptNewChat(on: "device-b"))
        XCTAssertNil(keyring.newChat("c0", on: "device-a", requested: nil), "the default is plaintext")
        let field = try XCTUnwrap(keyring.newChat("c1", on: "device-a", requested: true))
        XCTAssertTrue(field.isOn)
        XCTAssertEqual(field.keys.first?.ak, 2)
        let keys = keyring.cache.keys(kind: "chats", id: "c1", e2e: field)
        XCTAssertNotNil(keys.write)
        // Another device holding the ring opens the same key.
        let other = E2EKeyCache(ring: keyring.cache.ring)
        XCTAssertEqual(other.keys(kind: "chats", id: "c1", e2e: field).write, keys.write)
        XCTAssertNil(keyring.newChat("c2", on: "device-b", requested: true), "a host without the key")
        try await keyring.setNewChatsEncrypted(true)
        XCTAssertNotNil(keyring.newChat("c3", on: "device-a", requested: nil))
        XCTAssertNil(keyring.newChat("c4", on: "device-a", requested: false))
        await edge.set(snapshot(newChats: "off"))
        let synced8 = await keyring.sync()
        XCTAssertTrue(synced8)
        XCTAssertNil(keyring.newChat("c5", on: "device-a", requested: true), "the switch is off")
    }

    func testAChatSeenEncryptedIsSuspectWithoutItsField() throws {
        let keyring = try keyring(FakeE2EEdge(snapshot()))
        let chat = Chat(
            id: "c1", deviceId: "device-a", title: nil, archived: false, cwd: nil, branch: nil, checkoutId: nil,
            config: nil, lastMessagePreview: nil, lastMessageAt: nil, createdAt: 1, spaceId: nil, lastSeenAt: nil)
        XCTAssertFalse(keyring.downgradeSuspect(chat))
        keyring.noteEncrypted(["c1"])
        XCTAssertTrue(keyring.downgradeSuspect(chat))
        keyring.confirmPlain("c1")
        XCTAssertFalse(keyring.downgradeSuspect(chat))
    }

    func testReadinessListsWhatBlocksTheDefault() async throws {
        let edge = FakeE2EEdge(snapshot(newChats: "auto"))
        let keyring = try keyring(edge)
        let synced9 = await keyring.sync()
        XCTAssertTrue(synced9)
        let now = UInt64(max(0, nowMs()))
        keyring.clients = [
            .init(device: "device-a", at: now, caps: ["trust", "e2e1"]),
            .init(device: phone, at: now, caps: ["trust", "e2e1"]),
            .init(device: "ios-old", at: now - 1000, caps: ["trust"]),
        ]
        XCTAssertFalse(keyring.status.readiness.ready)
        XCTAssertEqual(keyring.status.readiness.blockers.map(\.reason), ["olderCypher"])
        XCTAssertTrue(keyring.status.devices.contains { $0.deviceId == "ios-old" && $0.state == .olderCypher })
        XCTAssertTrue(keyring.status.devices.contains { $0.deviceId == phone && $0.isSelf && $0.state == .canRead })
    }

    func testSigningOutForgetsTheRing() async throws {
        let storage = MemoryE2EKeyStorage()
        let keyring = try keyring(FakeE2EEdge(snapshot()), storage: storage)
        let synced10 = await keyring.sync()
        XCTAssertTrue(synced10)
        keyring.forget()
        XCTAssertFalse(keyring.cache.holdsKey)
        XCTAssertNil(storage.load(userId: "user"))
    }

    func testKeyringPushPacingSkipsUnchangedReconnectAndWakesOnHeadMove() async throws {
        let edge = FakeE2EEdge(snapshot())
        let keyring = try keyring(edge)
        let t0 = ContinuousClock.now
        var clock = t0
        keyring.monotonicNow = { clock }

        keyring.start()
        defer { keyring.stop() }
        try await waitUntil("initial startup sync") { await edge.reads == 1 }
        XCTAssertEqual(keyring.pacer.lastSyncedRev, 1)
        XCTAssertFalse(keyring.pacer.carried)
        XCTAssertEqual(keyring.pacer.due, t0 + E2ESyncPacer.resync)

        // Joined registry reports the same rev: skips GET /trust/e2e and paces to 60 min.
        clock = t0 + .seconds(2)
        keyring.registryJoined()
        keyring.registryHead(E2EHead(keys: 2, recoveryRev: 0, policyRev: 0, rev: 1))
        await Task.yield()
        let readsAfterMatch = await edge.reads
        XCTAssertEqual(readsAfterMatch, 1)
        XCTAssertTrue(keyring.pacer.carried)
        XCTAssertEqual(keyring.pacer.due, t0 + E2ESyncPacer.safety)

        // Disconnect falls back to 5 min; unchanged reconnect restores 60 min without a fetch.
        clock = t0 + .seconds(600)
        keyring.registryLeft()
        XCTAssertFalse(keyring.pacer.carried)
        XCTAssertEqual(keyring.pacer.due, clock + E2ESyncPacer.resync)

        clock = t0 + .seconds(605)
        keyring.registryJoined()
        keyring.registryHead(E2EHead(keys: 2, recoveryRev: 0, policyRev: 0, rev: 1))
        await Task.yield()
        let readsAfterReconnect = await edge.reads
        XCTAssertEqual(readsAfterReconnect, 1)
        XCTAssertTrue(keyring.pacer.carried)
        XCTAssertEqual(keyring.pacer.due, t0 + E2ESyncPacer.safety)

        // Disconnected chainHead does not mark carried, but wakes immediately on rev mismatch.
        clock = t0 + .seconds(700)
        keyring.registryLeft()
        keyring.chainHead(E2EHead(keys: 2, recoveryRev: 0, policyRev: 0, rev: 1))
        XCTAssertFalse(keyring.pacer.carried)
        let readsAfterMatchingChainHead = await edge.reads
        XCTAssertEqual(readsAfterMatchingChainHead, 1)

        var updated = snapshot()
        updated.head.rev = 2
        await edge.set(updated)
        clock = t0 + .seconds(710)
        keyring.chainHead(updated.head)
        try await waitUntil("woke on chain-piggybacked rev mismatch", timeout: .seconds(5)) { await edge.reads == 2 }
        XCTAssertEqual(keyring.pacer.lastSyncedRev, 2)
        XCTAssertFalse(keyring.pacer.carried)
    }
}

// MARK: - The store

@MainActor
final class E2ESessionStoreTests: XCTestCase {
    private let chatId = "e2e-store-\(UUID().uuidString.lowercased().prefix(8))"

    override func tearDown() {
        DocDisk.finishWrites()
        try? FileManager.default.removeItem(at: DocDisk.chat2URL(for: chatId))
        try? FileManager.default.removeItem(at: DocDisk.honestURL(for: DocDisk.chat2URL(for: chatId)))
        try? FileManager.default.removeItem(at: DocDisk.ledgerURL(for: DocDisk.chat2URL(for: chatId)))
    }

    func testAnEncryptedChatWithoutAKeyDialsNothingAndAKeyMovesItToItsRoom() async throws {
        // A chat2 cursor from before the chat was encrypted.
        let old = LoroDoc()
        try old.getMap(id: "meta").insert(key: "title", v: "kept")
        old.commit()
        DocDisk.saveChat2(doc: old, id: chatId, cursor: 9, honest: true)
        let config = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:9")!, mode: .dev, userId: "u", orgId: "o", deviceId: "phone",
            deviceName: "iPhone", devBearer: "u@o")
        let store = SessionStore(chatId: chatId, config: config)
        let e2e = E2ERowE2e(v: 1, state: "on", keys: [], since: 1)
        let chatId = chatId
        store.row = {
            Chat(
                id: chatId, deviceId: "mac", title: nil, archived: false, cwd: nil, branch: nil, checkoutId: nil,
                config: nil, lastMessagePreview: nil, lastMessageAt: nil, createdAt: 1, spaceId: nil, lastSeenAt: nil,
                e2e: e2e)
        }
        var held = E2ERowKeys.none
        store.keys = { _ in held }
        store.start()
        await eventually("never locked") { store.encryption == .locked }
        XCTAssertEqual(store.room, "chat2", "nothing dialled, nothing reset")
        let key = E2EContentKey.generate()
        held = E2ERowKeys(read: [key], write: key)
        store.reconsiderRoom()
        XCTAssertEqual(store.encryption, .encrypted)
        XCTAssertEqual(store.room, "e2e1")
        store.stop()
        DocDisk.finishWrites()
        let saved = try XCTUnwrap(DocDisk.loadChat2(into: LoroDoc(), id: chatId))
        XCTAssertEqual(saved.room, "e2e1")
        XCTAssertEqual(saved.cursor, 0, "a cursor from another room reads as 0")
        XCTAssertEqual(DocDisk.loadLedger(id: chatId)?.describes("e2e1"), true)
        // The doc itself is kept.
        let doc = LoroDoc()
        _ = DocDisk.loadChat2(into: doc, id: chatId)
        XCTAssertEqual(doc.getMap(id: "meta").get(key: "title")?.asValue()?.stringValue, "kept")
    }

    /// Conversion (docs/design/e2e-chats.md §9.3 step 4): a chat synced
    /// through chat2 whose row turns `converting` stays there, and once the
    /// host switches it `on` the open store leaves chat2, dials e2e1 with a
    /// fresh cursor and keeps its doc. Nothing goes back to chat2.
    func testAChatWhoseRowSwitchesMidSessionRedialsE2e1AndKeepsItsDoc() async throws {
        let old = LoroDoc()
        try old.getMap(id: "meta").insert(key: "title", v: "kept across the switch")
        old.commit()
        DocDisk.saveChat2(doc: old, id: chatId, cursor: 7, honest: true)
        let config = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:9")!, mode: .dev, userId: "u", orgId: "o", deviceId: "phone",
            deviceName: "iPhone", devBearer: "u@o")
        let store = SessionStore(chatId: chatId, config: config)
        var e2e: E2ERowE2e? = nil
        let chatId = chatId
        store.row = {
            Chat(
                id: chatId, deviceId: "mac", title: nil, archived: false, cwd: nil, branch: nil, checkoutId: nil,
                config: nil, lastMessagePreview: nil, lastMessageAt: nil, createdAt: 1, spaceId: nil, lastSeenAt: nil,
                e2e: e2e)
        }
        let key = E2EContentKey.generate()
        store.keys = { _ in E2ERowKeys(read: [key], write: key) }
        store.start()
        await eventually("dials chat2") { store.isHydrated }
        XCTAssertEqual(store.room, "chat2")
        XCTAssertEqual(store.encryption, .plain)
        // Keyed: the host is seeding e2e1; the chat still syncs in chat2.
        e2e = E2ERowE2e(v: 1, state: "converting", keys: [], since: nil)
        store.reconsiderRoom()
        XCTAssertEqual(store.room, "chat2")
        XCTAssertEqual(store.encryption, .plain)
        // Switched: the row says on; the open store follows.
        e2e = E2ERowE2e(v: 1, state: "on", keys: [], since: 2)
        store.reconsiderRoom()
        XCTAssertEqual(store.room, "e2e1")
        XCTAssertEqual(store.encryption, .encrypted)
        store.stop()
        DocDisk.finishWrites()
        let saved = try XCTUnwrap(DocDisk.loadChat2(into: LoroDoc(), id: chatId))
        XCTAssertEqual(saved.room, "e2e1")
        XCTAssertEqual(saved.cursor, 0, "the chat2 cursor doesn't carry over")
        let doc = LoroDoc()
        _ = DocDisk.loadChat2(into: doc, id: chatId)
        XCTAssertEqual(
            doc.getMap(id: "meta").get(key: "title")?.asValue()?.stringValue, "kept across the switch")
    }
}
