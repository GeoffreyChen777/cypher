// Wave 3 chat2 ephemeral streaming (`FRAME.stream` 0x0c, `FRAME.peers` 0x0d,
// `hello.caps: ["ephemeral"]`) across ChatRoomClient, E2ERoomCipher, and
// SessionStore: live Loro delta import without advancing durable cursor or
// triggering gap repair, coalesced durable `FRAME.row` convergence, `e2e1`
// interop with fixed `batchId = "stream"` AAD, graceful invalid-frame drop,
// `bad_stream` tolerance, and older Edge backwards compatibility.

import Loro
import XCTest
@testable import Cypher

@MainActor
final class ChatEphemeralStreamTests: XCTestCase {
    private var cleanupChatIds: [String] = []

    override func tearDown() async throws {
        DocDisk.finishWrites()
        for chatId in cleanupChatIds {
            let url = DocDisk.chat2URL(for: chatId)
            try? FileManager.default.removeItem(at: url)
            try? FileManager.default.removeItem(at: DocDisk.honestURL(for: url))
            try? FileManager.default.removeItem(at: DocDisk.ledgerURL(for: url))
        }
        cleanupChatIds.removeAll()
    }

    private func makeChatId(_ prefix: String) -> String {
        let id = "\(prefix)-\(UUID().uuidString.lowercased().prefix(8))"
        cleanupChatIds.append(id)
        return id
    }

    private func makeConfig(deviceId: String = "phone") -> AppConfig {
        AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
            userId: "u", orgId: "o", deviceId: deviceId, deviceName: "Phone", devBearer: "dev")
    }

    private func frames(_ socket: FakeWebSocket, _ kind: UInt8) -> [ChatWireFrame] {
        socket.sentData.compactMap(ChatWire.decode).filter { $0.kind == kind }
    }

    private func stateFrame(
        headSeq: UInt64 = 0,
        ephemeral: Bool? = nil,
        peers: Int? = nil,
        allEphemeral: Bool? = nil
    ) -> Data {
        var header: [String: Any] = [
            "headSeq": headSeq, "seqFloor": 0, "checkpointSeq": 0, "checkpointSize": 0,
            "rowCount": headSeq, "rowBytes": 0,
        ]
        if let ephemeral { header["ephemeral"] = ephemeral }
        if let peers { header["peers"] = peers }
        if let allEphemeral { header["allEphemeral"] = allEphemeral }
        return ChatWire.encode(ChatFrameType.state, header: header)
    }

    /// Appends one assistant message to a host `LoroDoc` and returns the
    /// incremental Loro update bytes.
    private func appendAssistantMessage(to doc: LoroDoc, id: String, initialText: String) throws -> (LoroText, Data) {
        let before = doc.oplogVv()
        let messages = doc.getList(id: "messages")
        let entry = try messages.insertContainer(pos: messages.len(), child: LoroMap())
        try entry.insert(key: "id", v: id)
        try entry.insert(key: "role", v: "assistant")
        try entry.insert(key: "createdAt", v: Int64(1_000))
        let parts = try entry.insertContainer(key: "parts", child: LoroList())
        let part = try parts.insertContainer(pos: 0, child: LoroMap())
        try part.insert(key: "id", v: "p-\(id)")
        try part.insert(key: "kind", v: "text")
        let text = try part.insertContainer(key: "text", child: LoroText())
        if !initialText.isEmpty {
            try text.insert(pos: 0, s: initialText)
        }
        doc.commit()
        return (text, try doc.export(mode: .updates(from: before)))
    }

    private func appendDelta(to doc: LoroDoc, text: LoroText, suffix: String) throws -> Data {
        let before = doc.oplogVv()
        try text.insert(pos: text.lenUnicode(), s: suffix)
        doc.commit()
        return try doc.export(mode: .updates(from: before))
    }

    private func assistantText(in store: SessionStore, id: String) -> String? {
        guard let entry = store.entries.first(where: { $0.id == id }) else { return nil }
        for part in entry.parts {
            if case .text(_, let content, _) = part { return content }
        }
        return nil
    }

    // MARK: Hello caps, Wave 3 state, FRAME.peers, and legacy Edge fallback

    func testHelloDeclaresEphemeralAndTracksPeerStateAcrossStateAndPeersFrames() async throws {
        let clock = ManualRoomClock()
        let transport = FakeWebSocketTransport()
        let log = EventLog()
        var cursor: UInt64 = 0
        let delegate = ChatRoomClient.Delegate(
            cursor: { cursor },
            cursorHonest: { true },
            containsFrontier: { _ in true },
            applyCheckpoint: { _, _ in true },
            applyRow: { _, seq in cursor = max(cursor, seq) },
            advanceCursor: { cursor = max(cursor, $0) },
            clampCursor: { cursor = $0 },
            setCursor: { cursor = $0 },
            event: { log.append($0) })
        let client = ChatRoomClient(
            chatId: "chat-peers", device: "phone",
            urlProvider: { URL(string: "wss://edge.test/chat2/chat-peers/ws") },
            checkpointRequest: { nil }, rowsRequest: { _ in nil }, pushRequest: { _ in nil },
            delegate: delegate, transport: transport, clock: clock)
        defer { Task { await client.stop() } }

        await client.start()
        try await waitUntil("initial hello never sent") {
            guard let sock = transport.last else { return false }
            return !self.frames(sock, ChatFrameType.hello).isEmpty
        }
        let socket = try transport.socket(at: 0)
        let hello = try XCTUnwrap(frames(socket, ChatFrameType.hello).first)
        XCTAssertEqual(hello.header["caps"] as? [String], ["ephemeral"])

        // Wave 3 state advertises ephemeral capability and peer view.
        socket.deliver(.data(stateFrame(headSeq: 0, ephemeral: true, peers: 1, allEphemeral: true)))
        await eventually { !self.frames(socket, ChatFrameType.rowsReq).isEmpty }
        socket.deliver(.data(ChatWire.encode(ChatFrameType.rowsDone, header: ["headSeq": 0])))
        await eventually { log.count("connected") == 1 }

        let statePeers = await client.peerState
        XCTAssertEqual(statePeers, ChatPeerState(ephemeral: true, peers: 1, allEphemeral: true))

        // Live FRAME.peers updates peer count and allEphemeral without closing/redialing.
        socket.deliver(
            .data(ChatWire.encode(ChatFrameType.peers, header: ["peers": 2, "allEphemeral": false])))
        await eventually("peers frame never applied") {
            await client.peerState == ChatPeerState(ephemeral: true, peers: 2, allEphemeral: false)
        }
        XCTAssertNil(socket.closeCode)
        XCTAssertEqual(transport.sockets.count, 1)

        // Malformed FRAME.peers is ignored without redialing.
        socket.deliver(.data(ChatWire.encode(ChatFrameType.peers, header: ["peers": "bad"])))
        await settle()
        let afterMalformed = await client.peerState
        XCTAssertEqual(afterMalformed, ChatPeerState(ephemeral: true, peers: 2, allEphemeral: false))
        XCTAssertNil(socket.closeCode)
        XCTAssertEqual(transport.sockets.count, 1)

        // Disconnect resets peerState cleanly.
        socket.fail()
        await eventually("disconnect never reset peerState") {
            await client.peerState == ChatPeerState()
        }
    }

    func testLegacyEdgeOmittingWave3StateFieldsJoinsWithDefaultPeerState() async throws {
        let clock = ManualRoomClock()
        let transport = FakeWebSocketTransport()
        let log = EventLog()
        let delegate = ChatRoomClient.Delegate(
            cursor: { 0 },
            cursorHonest: { true },
            containsFrontier: { _ in true },
            applyCheckpoint: { _, _ in true },
            applyRow: { _, _ in },
            advanceCursor: { _ in },
            clampCursor: { _ in },
            setCursor: { _ in },
            event: { log.append($0) })
        let client = ChatRoomClient(
            chatId: "chat-legacy", device: "phone",
            urlProvider: { URL(string: "wss://edge.test/chat2/chat-legacy/ws") },
            checkpointRequest: { nil }, rowsRequest: { _ in nil }, pushRequest: { _ in nil },
            delegate: delegate, transport: transport, clock: clock)
        defer { Task { await client.stop() } }

        await client.start()
        try await waitUntil("initial hello never sent") {
            guard let sock = transport.last else { return false }
            return !self.frames(sock, ChatFrameType.hello).isEmpty
        }
        let socket = try transport.socket(at: 0)
        // Older Edge omits ephemeral, peers, allEphemeral.
        socket.deliver(.data(stateFrame(headSeq: 0)))
        await eventually { !self.frames(socket, ChatFrameType.rowsReq).isEmpty }
        socket.deliver(.data(ChatWire.encode(ChatFrameType.rowsDone, header: ["headSeq": 0])))
        await eventually { log.count("connected") == 1 }

        let peerState = await client.peerState
        XCTAssertEqual(peerState, ChatPeerState(ephemeral: false, peers: 0, allEphemeral: false))
        XCTAssertNil(socket.closeCode)
    }

    // MARK: Plaintext FRAME.stream -> SessionStore live display & durable convergence

    func testPlaintextStreamAppliesLiveWithoutAdvancingCursorAndConvergesWithDurableRow() async throws {
        let chatId = makeChatId("stream-plain")
        let clock = ManualRoomClock()
        let transport = FakeWebSocketTransport()
        let store = SessionStore(chatId: chatId, config: makeConfig(), transport: transport, clock: clock)
        defer { store.stop() }

        store.start()
        try await waitUntil("initial hello never sent") {
            guard let sock = transport.last else { return false }
            return !self.frames(sock, ChatFrameType.hello).isEmpty
        }
        let socket = try transport.socket(at: 0)
        socket.deliver(.data(stateFrame(headSeq: 0, ephemeral: true, peers: 1, allEphemeral: true)))
        try await waitUntil("initial rowsReq never sent") { !self.frames(socket, ChatFrameType.rowsReq).isEmpty }
        socket.deliver(.data(ChatWire.encode(ChatFrameType.rowsDone, header: ["headSeq": 0])))
        try await waitUntil("store never connected") { store.connected }

        // Host writes durable row seq 1 (message start).
        let host = LoroDoc()
        let (text, row1) = try appendAssistantMessage(to: host, id: "m1", initialText: "Hello")
        let beforeStream = host.oplogVv()
        socket.deliver(
            .data(
                ChatWire.encode(
                    ChatFrameType.row, header: ["seq": 1, "device": "mac", "batchId": "b1"], payload: row1)))
        try await waitUntil("durable row 1 never projected") {
            self.assistantText(in: store, id: "m1") == "Hello" && store.cursor == 1
        }
        let rowsReqAfterRow1 = frames(socket, ChatFrameType.rowsReq).count

        // Host streams two ephemeral deltas via FRAME.stream (0 durable rows yet).
        let delta1 = try appendDelta(to: host, text: text, suffix: " world")
        let delta2 = try appendDelta(to: host, text: text, suffix: "!")
        socket.deliver(.data(ChatWire.encode(ChatFrameType.stream, header: ["device": "mac"], payload: delta1)))
        try await waitUntil("first stream delta never shown live") {
            self.assistantText(in: store, id: "m1") == "Hello world"
        }
        socket.deliver(.data(ChatWire.encode(ChatFrameType.stream, header: ["device": "mac"], payload: delta2)))
        try await waitUntil("second stream delta never shown live") {
            self.assistantText(in: store, id: "m1") == "Hello world!"
        }

        // Durable cursor MUST NOT advance on FRAME.stream, and no gap repair runs.
        XCTAssertEqual(store.cursor, 1, "ephemeral stream must never advance durable cursor")
        XCTAssertEqual(frames(socket, ChatFrameType.rowsReq).count, rowsReqAfterRow1, "no gap repair on stream")
        XCTAssertNil(socket.closeCode)

        // Even if the socket transiently reconnects before the host's durable flush,
        // RoomHeal must NOT push the host's unpersisted ephemeral ops from iOS.
        socket.fail()
        try await waitUntil("reconnect timer never armed") {
            clock.hasSleeper(lasting: 250 * 1_000_000, for: .reconnect)
        }
        clock.advance(nanoseconds: 250 * 1_000_000)
        try await waitUntil("second socket never sent hello") {
            transport.sockets.count == 2 && !self.frames(transport.sockets[1], ChatFrameType.hello).isEmpty
        }
        let socket2 = try transport.socket(at: 1)
        let hello2 = try XCTUnwrap(frames(socket2, ChatFrameType.hello).first)
        XCTAssertEqual((hello2.header["cursor"] as? NSNumber)?.uint64Value, 1, "reconnect hello keeps durable cursor 1")
        socket2.deliver(.data(stateFrame(headSeq: 1, ephemeral: true, peers: 1, allEphemeral: true)))
        try await waitUntil("second rowsReq never sent") { !self.frames(socket2, ChatFrameType.rowsReq).isEmpty }
        socket2.deliver(.data(ChatWire.encode(ChatFrameType.rowsDone, header: ["headSeq": 1])))
        await settle()
        XCTAssertTrue(
            frames(socket2, ChatFrameType.push).isEmpty,
            "RoomHeal must not push another device's ephemeral stream ops as durable rows")

        // Now the host finishes the turn and flushes one coalesced durable FRAME.row (seq 2)
        // covering delta1 + delta2 + trailing completion text.
        _ = try appendDelta(to: host, text: text, suffix: " Done.")
        let coalescedRow2 = try host.export(mode: .updates(from: beforeStream))
        let rowsReqBeforeRow2 = frames(socket2, ChatFrameType.rowsReq).count
        socket2.deliver(
            .data(
                ChatWire.encode(
                    ChatFrameType.row, header: ["seq": 2, "device": "mac", "batchId": "b2"],
                    payload: coalescedRow2)))
        try await waitUntil("coalesced durable row 2 never converged") {
            self.assistantText(in: store, id: "m1") == "Hello world! Done." && store.cursor == 2
        }
        XCTAssertEqual(frames(socket2, ChatFrameType.rowsReq).count, rowsReqBeforeRow2, "zero gap repair on row 2")
        XCTAssertNil(socket2.closeCode)
    }

    // MARK: e2e1 encrypted FRAME.stream interop & graceful drop of bad envelopes

    func testEncryptedE2e1StreamOpensWithFixedStreamBatchIdAndDropsInvalidCleanly() async throws {
        let key = E2EContentKey.generate()
        let otherKey = E2EContentKey.generate()

        // Direct cipher contract: matches Rust `EPHEMERAL_STREAM_BATCH_ID = "stream"` and `Kind::Row`.
        let cipher = E2ERoomCipher(chatId: "chat-e2e-unit", keys: E2ERowKeys(read: [key], write: key))
        let sealed = try XCTUnwrap(cipher.sealStream(device: "mac", update: Data("live delta".utf8)))
        let header = try E2EHeader.check(sealed, expected: .row)
        XCTAssertEqual(header.kind, .row)
        XCTAssertEqual(
            try E2EEnvelope.open(
                sealed, keys: [key],
                binding: .row(chatId: "chat-e2e-unit", room: "e2e1", batchId: "stream", device: "mac")),
            Data("live delta".utf8))
        let opened = await cipher.openStream(device: "mac", payload: sealed)
        XCTAssertEqual(opened, Data("live delta".utf8))
        // Domain-separated from durable UUID batch ids and other devices, without bumping unreadableRows.
        let wrongDevice = await cipher.openStream(device: "linux", payload: sealed)
        XCTAssertNil(wrongDevice)
        let durableSealed = try XCTUnwrap(
            cipher.sealRow(batchId: "550e8400-e29b-41d4-a716-446655440000", device: "mac", update: Data("row".utf8)))
        let openedAsStream = await cipher.openStream(device: "mac", payload: durableSealed)
        XCTAssertNil(openedAsStream)
        XCTAssertEqual(cipher.unreadableRows, 0, "dropped ephemeral stream frames must not increment unreadableRows")

        // Full SessionStore e2e1 integration: valid stream opens, invalid stream envelopes drop cleanly,
        // and durable e2e1 row converges.
        let chatId = makeChatId("stream-e2e1")
        let clock = ManualRoomClock()
        let transport = FakeWebSocketTransport()
        let store = SessionStore(chatId: chatId, config: makeConfig(), transport: transport, clock: clock)
        defer { store.stop() }
        let e2eField = E2ERowE2e(v: 1, state: "on", keys: [], since: 1)
        store.row = {
            Chat(
                id: chatId, deviceId: "mac", title: nil, archived: false, cwd: nil, branch: nil, checkoutId: nil,
                config: nil, lastMessagePreview: nil, lastMessageAt: nil, createdAt: 1, spaceId: nil, lastSeenAt: nil,
                e2e: e2eField)
        }
        store.keys = { _ in E2ERowKeys(read: [key], write: key) }

        store.start()
        try await waitUntil("e2e1 hello never sent") {
            guard let sock = transport.last else { return false }
            return !self.frames(sock, ChatFrameType.hello).isEmpty
        }
        XCTAssertEqual(store.room, "e2e1")
        let socket = try transport.socket(at: 0)
        socket.deliver(.data(stateFrame(headSeq: 0, ephemeral: true, peers: 1, allEphemeral: true)))
        try await waitUntil("e2e1 rowsReq never sent") { !self.frames(socket, ChatFrameType.rowsReq).isEmpty }
        socket.deliver(.data(ChatWire.encode(ChatFrameType.rowsDone, header: ["headSeq": 0])))
        try await waitUntil("e2e1 store never connected") { store.connected }

        let host = LoroDoc()
        let (text, msgStart) = try appendAssistantMessage(to: host, id: "e1", initialText: "Secret")
        let validStreamSealed = try E2EEnvelope.seal(
            msgStart, key: key,
            binding: .row(chatId: chatId, room: "e2e1", batchId: "stream", device: "mac"))
        socket.deliver(
            .data(ChatWire.encode(ChatFrameType.stream, header: ["device": "mac"], payload: validStreamSealed)))
        try await waitUntil("encrypted stream delta never rendered live") {
            self.assistantText(in: store, id: "e1") == "Secret"
        }
        XCTAssertEqual(store.cursor, 0, "e2e1 stream must not advance durable cursor")

        // Deliver a battery of invalid e2e1 FRAME.stream payloads: tampered, wrong key, wrong device,
        // durable-batchId AAD mismatch, plaintext non-envelope, missing device header.
        var tampered = validStreamSealed
        tampered[tampered.count - 1] ^= 0xff
        let wrongKeySealed = try E2EEnvelope.seal(
            Data("nope".utf8), key: otherKey,
            binding: .row(chatId: chatId, room: "e2e1", batchId: "stream", device: "mac"))
        let wrongDeviceSealed = try E2EEnvelope.seal(
            Data("nope".utf8), key: key,
            binding: .row(chatId: chatId, room: "e2e1", batchId: "stream", device: "other-mac"))
        let wrongBatchSealed = try E2EEnvelope.seal(
            Data("nope".utf8), key: key,
            binding: .row(chatId: chatId, room: "e2e1", batchId: "uuid-durable-batch", device: "mac"))

        socket.deliver(.data(ChatWire.encode(ChatFrameType.stream, header: ["device": "mac"], payload: tampered)))
        socket.deliver(.data(ChatWire.encode(ChatFrameType.stream, header: ["device": "mac"], payload: wrongKeySealed)))
        socket.deliver(
            .data(ChatWire.encode(ChatFrameType.stream, header: ["device": "mac"], payload: wrongDeviceSealed)))
        socket.deliver(
            .data(ChatWire.encode(ChatFrameType.stream, header: ["device": "mac"], payload: wrongBatchSealed)))
        socket.deliver(
            .data(ChatWire.encode(ChatFrameType.stream, header: ["device": "mac"], payload: Data("plaintext".utf8))))
        socket.deliver(.data(ChatWire.encode(ChatFrameType.stream, header: [:], payload: validStreamSealed)))
        await settle()

        XCTAssertNil(socket.closeCode, "invalid e2e1 stream frames must never close or redial the socket")
        XCTAssertEqual(transport.sockets.count, 1)
        XCTAssertEqual(store.unreadableRows, 0, "invalid e2e1 stream frames must not bump unreadableRows")
        XCTAssertEqual(store.cursor, 0)

        // Coalesced durable e2e1 FRAME.row converges cleanly and advances cursor to 1.
        _ = try appendDelta(to: host, text: text, suffix: " reply")
        let fullSnapshotUpdate = try host.export(mode: .updates(from: VersionVector()))
        let durableRow1 = try E2EEnvelope.seal(
            fullSnapshotUpdate, key: key,
            binding: .row(chatId: chatId, room: "e2e1", batchId: "batch-1", device: "mac"))
        socket.deliver(
            .data(
                ChatWire.encode(
                    ChatFrameType.row, header: ["seq": 1, "device": "mac", "batchId": "batch-1"],
                    payload: durableRow1)))
        try await waitUntil("durable e2e1 row 1 never converged") {
            self.assistantText(in: store, id: "e1") == "Secret reply" && store.cursor == 1
        }
        XCTAssertEqual(store.unreadableRows, 0)
        XCTAssertNil(socket.closeCode)
    }

    // MARK: bad_stream error tolerance

    func testBadStreamErrorDoesNotCloseSocketOrDisturbDurableOutbox() async throws {
        let clock = ManualRoomClock()
        let transport = FakeWebSocketTransport()
        let log = EventLog()
        var cursor: UInt64 = 0
        let delegate = ChatRoomClient.Delegate(
            cursor: { cursor },
            cursorHonest: { true },
            containsFrontier: { _ in true },
            applyCheckpoint: { _, _ in true },
            applyRow: { _, seq in cursor = max(cursor, seq) },
            advanceCursor: { cursor = max(cursor, $0) },
            clampCursor: { cursor = $0 },
            setCursor: { cursor = $0 },
            event: { log.append($0) })
        let client = ChatRoomClient(
            chatId: "chat-err", device: "phone",
            urlProvider: { URL(string: "wss://edge.test/chat2/chat-err/ws") },
            checkpointRequest: { nil }, rowsRequest: { _ in nil }, pushRequest: { _ in nil },
            delegate: delegate, transport: transport, clock: clock)
        defer { Task { await client.stop() } }

        await client.start()
        try await waitUntil("initial hello never sent") {
            guard let sock = transport.last else { return false }
            return !self.frames(sock, ChatFrameType.hello).isEmpty
        }
        let socket = try transport.socket(at: 0)
        socket.deliver(.data(stateFrame(headSeq: 0, ephemeral: true, peers: 1, allEphemeral: true)))
        await eventually { !self.frames(socket, ChatFrameType.rowsReq).isEmpty }
        socket.deliver(.data(ChatWire.encode(ChatFrameType.rowsDone, header: ["headSeq": 0])))
        await eventually { log.count("connected") == 1 }

        // Enqueue a durable push batch and confirm it goes out.
        await client.enqueue(update: Data([1, 2, 3]))
        try await waitUntil("durable push never sent") { !self.frames(socket, ChatFrameType.push).isEmpty }
        let batchId = try XCTUnwrap(frames(socket, ChatFrameType.push).first?.header["batchId"] as? String)

        // Receive bad_stream and stream-originated too_large (no batchId).
        socket.deliver(
            .data(
                ChatWire.encode(
                    ChatFrameType.error, header: ["code": "bad_stream", "message": "empty stream payload"])))
        socket.deliver(
            .data(
                ChatWire.encode(
                    ChatFrameType.error, header: ["code": "too_large", "message": "stream payload exceeds max"])))
        await settle()

        XCTAssertNil(socket.closeCode, "bad_stream must not close the socket")
        XCTAssertEqual(transport.sockets.count, 1)
        let stillPending = await client.hasPendingPushes
        XCTAssertTrue(stillPending, "bad_stream must not retire durable outbox batches")

        // The durable batch still acks normally on the same socket.
        socket.deliver(.data(ChatWire.encode(ChatFrameType.ack, header: ["batchId": batchId, "seq": 1])))
        await eventually("durable batch never acked") {
            !(await client.hasPendingPushes) && cursor == 1
        }
        XCTAssertNil(socket.closeCode)
    }
}
