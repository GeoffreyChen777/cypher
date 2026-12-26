// Deterministic tests for decoupling iOS SessionStore warm in-memory snapshot
// caching from live ChatRoomClient WebSockets: preload hydration without
// dialing, on-screen connect / off-screen idle grace disconnect, outbox drain
// gating, suspension foreground & network path recovery, on-demand connect for
// local writes and cold @session references, and view visibility tracking.

import Foundation
import Loro
import SwiftUI
import XCTest
@testable import Cypher

@MainActor
private final class WarmCacheBackgroundDriver: BackgroundTaskDriver {
    private var nextId = 1
    private var handlers: [BackgroundTaskToken: @Sendable () -> Void] = [:]

    func begin(name: String, expirationHandler: @escaping @Sendable () -> Void) -> BackgroundTaskToken? {
        let token = BackgroundTaskToken(rawValue: nextId)
        nextId += 1
        handlers[token] = expirationHandler
        return token
    }

    func end(_ token: BackgroundTaskToken) {}

    func expireAll() {
        let copy = Array(handlers.values)
        handlers.removeAll()
        for handler in copy { handler() }
    }
}

private final class WarmCacheBackgroundClock: BackgroundKeepAliveClock, @unchecked Sendable {
    private let lock = NSLock()
    private var monoNs: UInt64 = 1_000_000_000
    private var wall = Date(timeIntervalSince1970: 1_700_000_000)

    func monotonicNowNs() -> UInt64 { lock.withLock { monoNs } }
    func wallNow() -> Date { lock.withLock { wall } }

    func advance(seconds: TimeInterval) {
        lock.withLock {
            if seconds >= 0 { monoNs += UInt64(seconds * 1_000_000_000) }
            wall = wall.addingTimeInterval(seconds)
        }
    }
}

@MainActor
final class SessionStoreWarmCacheTests: XCTestCase {
    private var prefix = ""
    private var createdChatIds: [String] = []
    private var createdRegistryURLs: [URL] = []
    private var activeModels: [AppModel] = []
    private var clock = ManualRoomClock()
    private var transport = FakeWebSocketTransport()

    override func setUp() async throws {
        prefix = "warm-\(UUID().uuidString.lowercased().prefix(8))"
        createdChatIds = []
        createdRegistryURLs = []
        activeModels = []
        clock = ManualRoomClock()
        transport = FakeWebSocketTransport()
    }

    override func tearDown() async throws {
        for model in activeModels {
            model.cancelAllIdleDisconnects()
            model.workspace?.stop()
            model.sessionStores.values.forEach { $0.stop() }
            model.sessionStores.removeAll()
        }
        activeModels.removeAll()
        DocDisk.finishWrites()
        for id in createdChatIds {
            let url = DocDisk.chat2URL(for: id)
            try? FileManager.default.removeItem(at: url)
            try? FileManager.default.removeItem(at: DocDisk.honestURL(for: url))
            try? FileManager.default.removeItem(at: DocDisk.ledgerURL(for: url))
        }
        for url in createdRegistryURLs {
            try? FileManager.default.removeItem(at: url)
        }
    }

    // MARK: Helpers

    private func chatId(_ suffix: String) -> String {
        let id = "\(prefix)-\(suffix)"
        if !createdChatIds.contains(id) { createdChatIds.append(id) }
        return id
    }

    private func makeConfig() -> AppConfig {
        let orgId = "org-\(prefix)"
        let userId = "user-\(prefix)"
        createdRegistryURLs.append(DocDisk.registryURL(orgId: orgId, userId: userId))
        return AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:9")!,
            mode: .dev,
            userId: userId,
            orgId: orgId,
            deviceId: "ios-phone",
            deviceName: "Phone",
            devBearer: "dev-token")
    }

    private func makeModel(
        chats: [(id: String, title: String, lastMessageAt: Int64, e2e: E2ERowE2e?)],
        bots: [(id: String, chatId: String)] = [],
        startWorkspace: Bool = false
    ) -> (model: AppModel, driver: WarmCacheBackgroundDriver, bgClock: WarmCacheBackgroundClock) {
        let driver = WarmCacheBackgroundDriver()
        let bgClock = WarmCacheBackgroundClock()
        let keepAlive = BackgroundKeepAlive(driver: driver, clock: bgClock)
        let model = AppModel(backgroundKeepAlive: keepAlive)
        model.roomClock = clock
        model.roomTransport = transport
        let config = makeConfig()
        model.config = config

        let doc = RegistryDoc(deviceId: config.deviceId)
        var rows: [RegistryRow] = [
            RegistryRow(
                kind: "spaces", id: "space-1", seq: 1, deleted: false, delHlc: nil,
                fields: [
                    "id": .string("space-1"), "deviceId": .string("mac-1"),
                    "path": .string("/tmp/project"), "createdAt": .int(1),
                ],
                clocks: ["id": "0001-000000-x"])
        ]
        for (ix, item) in chats.enumerated() {
            var fields: [String: JSONValue] = [
                "id": .string(item.id),
                "deviceId": .string("mac-1"),
                "title": .string(item.title),
                "archived": .bool(false),
                "spaceId": .string("space-1"),
                "createdAt": .int(Int64(ix + 1)),
                "lastMessageAt": .int(item.lastMessageAt),
            ]
            if let e2e = item.e2e, let encoded = JSONValue(encodable: e2e) {
                fields["e2e"] = encoded
            }
            rows.append(
                RegistryRow(
                    kind: "chats", id: item.id, seq: UInt64(ix + 2), deleted: false, delHlc: nil,
                    fields: fields, clocks: fields.mapValues { _ in "0001-000000-x" }))
        }
        for (ix, bot) in bots.enumerated() {
            let fields: [String: JSONValue] = [
                "id": .string(bot.id),
                "name": .string("Workspace \(bot.id)"),
                "hostDeviceId": .string("mac-1"),
                "chatId": .string(bot.chatId),
                "createdAt": .int(Int64(ix + 1)),
            ]
            rows.append(
                RegistryRow(
                    kind: "bots", id: bot.id, seq: UInt64(100 + ix), deleted: false, delHlc: nil,
                    fields: fields, clocks: fields.mapValues { _ in "0001-000000-x" }))
        }
        doc.applyState(seq: 1, full: true, gcFloor: 0, rows: rows)

        let workspace = WorkspaceStore(
            config: config, initialDocument: doc, transport: transport, clock: clock)
        workspace.onProject = { [weak model] in model?.reconsiderRooms() }
        model.workspace = workspace
        if startWorkspace { workspace.start() }
        activeModels.append(model)
        return (model, driver, bgClock)
    }

    private func seedSnapshot(
        chatId: String, cursor: UInt64, messages: [(id: String, role: MessageRole, text: String)]
    ) throws {
        let doc = LoroDoc()
        for msg in messages {
            try appendMessage(id: msg.id, role: msg.role, text: msg.text, to: doc)
        }
        var ledger = RoomLedger(room: "chat2")
        ledger.rebase(checkpointSeq: cursor, frontier: doc.oplogVv().toHashmap(), headSeq: cursor)
        DocDisk.saveChat2Later(doc: doc, id: chatId, cursor: cursor, honest: true, room: "chat2", ledger: ledger)
        DocDisk.finishWrites()
    }

    private func appendMessage(id: String, role: MessageRole, text: String, to doc: LoroDoc) throws {
        let map = try doc.getList(id: "messages").pushContainer(child: LoroMap())
        try map.insert(key: "id", v: id)
        try map.insert(key: "role", v: role.rawValue)
        try map.insert(key: "createdAt", v: Int64(1000))
        try map.insert(key: "deviceId", v: "mac-1")
        try map.insert(key: "status", v: MessageStatus.complete.rawValue)
        let parts = try map.insertContainer(key: "parts", child: LoroList())
        let part = try parts.pushContainer(child: LoroMap())
        try part.insert(key: "id", v: "p-\(id)")
        try part.insert(key: "kind", v: "text")
        try part.insert(key: "text", v: text)
        doc.commit()
    }

    private func chatSockets(for id: String, room: String = "chat2") -> [FakeWebSocket] {
        let requests = transport.requests
        let sockets = transport.sockets
        return zip(requests, sockets).compactMap { request, socket in
            request.url?.path == "/\(room)/\(id)/ws" ? socket : nil
        }
    }

    private func allChatSockets() -> [FakeWebSocket] {
        let requests = transport.requests
        let sockets = transport.sockets
        return zip(requests, sockets).compactMap { request, socket in
            guard let path = request.url?.path else { return nil }
            return (path.hasPrefix("/chat2/") || path.hasPrefix("/e2e1/")) ? socket : nil
        }
    }

    private func registrySockets() -> [FakeWebSocket] {
        let requests = transport.requests
        let sockets = transport.sockets
        return zip(requests, sockets).compactMap { request, socket in
            request.url?.path.hasPrefix("/registry/") == true ? socket : nil
        }
    }

    private func frames(_ socket: FakeWebSocket, kind: UInt8) -> [ChatWireFrame] {
        socket.sentData.compactMap(ChatWire.decode).filter { $0.kind == kind }
    }

    private func stateFrame(headSeq: UInt64 = 0, checkpointFrontier: Data? = nil) -> Data {
        if let frontier = checkpointFrontier, !frontier.isEmpty {
            return ChatWire.encode(
                ChatFrameType.state,
                header: [
                    "headSeq": headSeq, "seqFloor": headSeq, "checkpointSeq": headSeq,
                    "checkpointSize": frontier.count, "rowCount": 0, "rowBytes": 0,
                ],
                payload: frontier)
        }
        return ChatWire.encode(
            ChatFrameType.state,
            header: [
                "headSeq": headSeq, "seqFloor": 0, "checkpointSeq": 0,
                "checkpointSize": 0, "rowCount": 0, "rowBytes": 0,
            ])
    }

    private func rowsDoneFrame() -> Data {
        ChatWire.encode(ChatFrameType.rowsDone, header: [:])
    }

    private func joinChatSocket(_ socket: FakeWebSocket, headSeq: UInt64 = 0, store: SessionStore? = nil) async {
        await eventually("chat hello sent") { !self.frames(socket, kind: ChatFrameType.hello).isEmpty }
        let frontier: Data? =
            if let store, !store.doc.oplogVv().toHashmap().isEmpty {
                store.doc.oplogVv().encode()
            } else {
                nil
            }
        socket.deliver(.data(stateFrame(headSeq: headSeq, checkpointFrontier: frontier)))
        await eventually("chat rowsReq sent") { !self.frames(socket, kind: ChatFrameType.rowsReq).isEmpty }
        socket.deliver(.data(rowsDoneFrame()))
    }

    private func joinRegistrySocket(_ socket: FakeWebSocket, seq: UInt64 = 1) async {
        await eventually("registry hello sent") {
            socket.sentStrings.contains { $0.contains(#""t":"hello""#) }
        }
        socket.deliver(.string(#"{"t":"state","seq":\#(seq),"full":false,"rows":[]}"#))
    }

    private func registryProbeCount(_ socket: FakeWebSocket) -> Int {
        socket.sentStrings.filter { $0.contains(#""t":"probe""#) }.count
    }

    // MARK: 1. Preload hydrates from disk without dialing ChatRoom sockets

    func testPreloadSessionsHydratesFromDiskWithoutOpeningSockets() async throws {
        var specs: [(id: String, title: String, lastMessageAt: Int64, e2e: E2ERowE2e?)] = []
        for ix in 1...10 {
            let id = chatId("c\(ix)")
            try seedSnapshot(
                chatId: id, cursor: UInt64(ix),
                messages: [(id: "m-\(ix)", role: .user, text: "Hello from chat \(ix)")])
            specs.append((id: id, title: "Chat \(ix)", lastMessageAt: Int64(ix * 100), e2e: nil))
        }
        let (model, _, _) = makeModel(chats: specs)

        model.preloadSessions()
        XCTAssertEqual(model.sessionStores.count, AppModel.liveSessionLimit)
        // Top 8 most recent are c3..c10; c1 and c2 are outside liveSessionLimit.
        for ix in 3...10 {
            let id = chatId("c\(ix)")
            let store = try XCTUnwrap(model.sessionStores[id])
            await store.waitForInitialProjection()
            XCTAssertTrue(store.isHydrated)
            XCTAssertEqual(store.entries.map(\.id), ["m-\(ix)"])
            XCTAssertFalse(store.wantsRoomConnection)
            XCTAssertFalse(store.hasRoomClient)
            XCTAssertFalse(store.connected)
        }
        XCTAssertNil(model.sessionStores[chatId("c1")])
        XCTAssertNil(model.sessionStores[chatId("c2")])
        await settle()
        XCTAssertTrue(allChatSockets().isEmpty, "preloadSessions must not dial any ChatRoom sockets")

        // Registry / keyring updates must not spontaneously dial off-screen warm stores.
        model.reconsiderRooms()
        await settle()
        XCTAssertTrue(allChatSockets().isEmpty, "reconsiderRooms must not dial snapshot-only warm stores")
    }

    // MARK: 2. On-screen connect, grace-window disconnect preserving snapshot, re-enter cancels

    func testSessionOnScreenConnectsOffScreenDisconnectsAfterGraceAndReenterCancels() async throws {
        let id = chatId("grace")
        try seedSnapshot(
            chatId: id, cursor: 5,
            messages: [
                (id: "u1", role: .user, text: "First question"),
                (id: "a1", role: .assistant, text: "First answer"),
            ])
        let (model, _, _) = makeModel(chats: [(id: id, title: "Grace", lastMessageAt: 500, e2e: nil)])
        XCTAssertEqual(model.idleDisconnectGraceNs, 45_000_000_000, "default grace is 45s")
        model.idleDisconnectGraceNs = 10_000_000_000

        model.preloadSessions()
        let store = try XCTUnwrap(model.sessionStores[id])
        await store.waitForInitialProjection()
        XCTAssertEqual(store.entries.map(\.id), ["u1", "a1"])
        XCTAssertTrue(chatSockets(for: id).isEmpty)

        // Going on screen dials the room with the preserved cursor.
        model.sessionOnScreen(id)
        await eventually("socket dialed on screen") { self.chatSockets(for: id).count == 1 }
        let socket1 = chatSockets(for: id)[0]
        await joinChatSocket(socket1, headSeq: 5, store: store)
        await eventually("store connected") { store.connected }
        let helloCursor = (frames(socket1, kind: ChatFrameType.hello).first?.header["cursor"] as? NSNumber)?.uint64Value
        XCTAssertEqual(helloCursor, 5)

        // Two screens showing the same chat: leaving one keeps the room connected.
        model.sessionOnScreen(id)
        model.sessionOffScreen(id)
        await settle()
        XCTAssertNil(model.idleDisconnectTasks[id], "still visible on one screen")
        XCTAssertTrue(store.connected)

        // Leaving the last screen arms the 45s grace timer; re-entering cancels it.
        model.sessionOffScreen(id)
        await eventually("grace timer armed") { self.clock.hasSleeper(lasting: model.idleDisconnectGraceNs) }
        clock.advance(nanoseconds: model.idleDisconnectGraceNs / 2)
        await settle()
        XCTAssertTrue(store.connected)
        XCTAssertNil(socket1.closeCode)

        model.sessionOnScreen(id)
        XCTAssertNil(model.idleDisconnectTasks[id])
        clock.advance(nanoseconds: model.idleDisconnectGraceNs)
        await settle()
        XCTAssertEqual(chatSockets(for: id).count, 1, "re-entering within grace must keep the same socket")
        XCTAssertNil(socket1.closeCode)
        XCTAssertTrue(store.connected)

        // Leaving again and letting the full grace elapse disconnects cleanly while preserving entries.
        model.sessionOffScreen(id)
        await eventually("grace timer re-armed") { self.clock.hasSleeper(lasting: model.idleDisconnectGraceNs) }
        clock.advance(nanoseconds: model.idleDisconnectGraceNs - 1)
        await settle()
        XCTAssertTrue(store.hasRoomClient, "must not disconnect before grace completes")

        clock.advance(nanoseconds: 1)
        await eventually("disconnected after grace") { !store.hasRoomClient && !store.wantsRoomConnection }
        XCTAssertEqual(socket1.closeCode, .goingAway)
        XCTAssertFalse(store.connected)
        XCTAssertTrue(model.sessionStores[id] === store, "store stays warm in sessionStores")
        XCTAssertEqual(store.entries.map(\.id), ["u1", "a1"], "hydrated entries stay warm with zero flicker")

        // Re-opening reconnects cleanly from the preserved cursor without losing entries.
        model.sessionOnScreen(id)
        await eventually("reopened socket dialed") { self.chatSockets(for: id).count == 2 }
        let socket2 = chatSockets(for: id)[1]
        await eventually("second hello sent") { !self.frames(socket2, kind: ChatFrameType.hello).isEmpty }
        let cursor2 = (frames(socket2, kind: ChatFrameType.hello).first?.header["cursor"] as? NSNumber)?.uint64Value
        XCTAssertEqual(cursor2, 5)
        XCTAssertEqual(store.entries.map(\.id), ["u1", "a1"])
    }

    // MARK: 3. Unpushed writes block idle disconnect and disconnect once drained

    func testUnpushedWritesBlockIdleDisconnectAndDisconnectCleanlyAfterDrain() async throws {
        // (a) Unacked command push without pendingSends (`sendInterrupt`).
        let interruptId = chatId("outbox-int")
        let runId = chatId("outbox-run")
        let (model, _, _) = makeModel(chats: [
            (id: interruptId, title: "Interrupt", lastMessageAt: 200, e2e: nil),
            (id: runId, title: "Run", lastMessageAt: 300, e2e: nil),
        ])
        model.idleDisconnectGraceNs = 10_000_000_000
        let intChat = try XCTUnwrap(model.chat(id: interruptId))
        let intStore = try XCTUnwrap(model.sessionStore(for: intChat))
        await intStore.waitForInitialProjection()
        model.sessionOnScreen(interruptId)
        await eventually { self.chatSockets(for: interruptId).count == 1 }
        let intSocket = chatSockets(for: interruptId)[0]
        await joinChatSocket(intSocket, headSeq: 0)
        await eventually { intStore.connected }

        XCTAssertTrue(intStore.sendInterrupt())
        await eventually("interrupt push sent") { !self.frames(intSocket, kind: ChatFrameType.push).isEmpty }
        let intBatch = try XCTUnwrap(frames(intSocket, kind: ChatFrameType.push).first?.header["batchId"] as? String)

        model.sessionOffScreen(interruptId)
        await eventually { self.clock.hasSleeper(lasting: model.idleDisconnectGraceNs) }
        clock.advance(nanoseconds: model.idleDisconnectGraceNs)
        await eventually("awaiting outbox drain") { model.awaitingOutboxDrain.contains(interruptId) }
        await settle()
        XCTAssertTrue(intStore.hasRoomClient, "unacked push must block idle disconnect")
        XCTAssertNil(intSocket.closeCode)

        // ACKing the push empties the outbox and disconnects immediately while off-screen.
        intSocket.deliver(.data(ChatWire.encode(ChatFrameType.ack, header: ["batchId": intBatch, "seq": 1])))
        await eventually("disconnected after push ack drain") {
            !intStore.hasRoomClient && !intStore.wantsRoomConnection && !model.awaitingOutboxDrain.contains(interruptId)
        }
        XCTAssertEqual(intSocket.closeCode, .goingAway)

        // (b) `sendRun` holds both an unacked push AND `pendingSends` until host materializes it.
        let runChat = try XCTUnwrap(model.chat(id: runId))
        let runStore = try XCTUnwrap(model.sessionStore(for: runChat))
        await runStore.waitForInitialProjection()
        model.sessionOnScreen(runId)
        await eventually { self.chatSockets(for: runId).count == 1 }
        let runSocket = chatSockets(for: runId)[0]
        await joinChatSocket(runSocket, headSeq: 0)
        await eventually { runStore.connected }

        XCTAssertTrue(runStore.sendRun(prompt: "Ship it", chat: runChat))
        let pendingMessageId = try XCTUnwrap(runStore.pendingSends.first?.messageId)
        await eventually("run push sent") { !self.frames(runSocket, kind: ChatFrameType.push).isEmpty }
        let runBatch = try XCTUnwrap(frames(runSocket, kind: ChatFrameType.push).first?.header["batchId"] as? String)

        model.sessionOffScreen(runId)
        await eventually { self.clock.hasSleeper(lasting: model.idleDisconnectGraceNs) }
        clock.advance(nanoseconds: model.idleDisconnectGraceNs)
        await eventually { model.awaitingOutboxDrain.contains(runId) }
        await settle()
        XCTAssertTrue(runStore.hasRoomClient)

        // ACK clears ChatRoomClient.pending, but pendingSends still pins the room open.
        runSocket.deliver(.data(ChatWire.encode(ChatFrameType.ack, header: ["batchId": runBatch, "seq": 1])))
        await settle()
        XCTAssertTrue(runStore.hasRoomClient, "unmaterialized pendingSend must keep room open")
        XCTAssertNil(runSocket.closeCode)

        // Host writes the real user message row -> pendingSends clears -> disconnects cleanly.
        let hostDoc = LoroDoc()
        try appendMessage(id: pendingMessageId, role: .user, text: "Ship it", to: hostDoc)
        let rowBytes = try hostDoc.export(mode: .snapshot)
        runSocket.deliver(
            .data(ChatWire.encode(ChatFrameType.row, header: ["seq": 2, "batchId": "host-1"], payload: rowBytes)))
        await eventually("disconnected after pendingSend materialized") {
            runStore.pendingSends.isEmpty && !runStore.hasRoomClient && !runStore.wantsRoomConnection
        }
        XCTAssertEqual(runSocket.closeCode, .goingAway)
        XCTAssertEqual(runStore.entries.map(\.id), [pendingMessageId])
    }

    // MARK: 4. Suspension foreground & network recovery kick only on-screen + pending

    func testForegroundAfterSuspensionAndNetworkRecoveryAvoid8RoomReconnectStorm() async throws {
        let onScreenId = chatId("onscreen")
        let pendingId = chatId("pending")
        let graceId = chatId("grace")
        let warmIds = (1...5).map { chatId("warm-\($0)") }
        let allIds = [onScreenId, pendingId, graceId] + warmIds

        var specs: [(id: String, title: String, lastMessageAt: Int64, e2e: E2ERowE2e?)] = []
        for (ix, id) in allIds.enumerated() {
            try seedSnapshot(
                chatId: id, cursor: 3,
                messages: [(id: "m-\(ix)", role: .user, text: "Saved \(ix)")])
            specs.append((id: id, title: "Chat \(ix)", lastMessageAt: Int64(1000 - ix), e2e: nil))
        }
        let (model, driver, bgClock) = makeModel(chats: specs, startWorkspace: true)

        // Join the registry room.
        await eventually("registry dialed") { self.registrySockets().count == 1 }
        let regSocket1 = registrySockets()[0]
        await joinRegistrySocket(regSocket1, seq: 1)
        await eventually("workspace connected") { model.workspace?.connected == true }

        // Preload all 8 sessions (warm snapshots, 0 ChatRoom sockets).
        model.preloadSessions()
        XCTAssertEqual(model.sessionStores.count, 8)
        for id in allIds {
            await model.sessionStores[id]?.waitForInitialProjection()
        }
        await settle()
        XCTAssertTrue(allChatSockets().isEmpty)

        // 1) On-screen store: open and join.
        model.sessionOnScreen(onScreenId)
        await eventually { self.chatSockets(for: onScreenId).count == 1 }
        let onScreenSock1 = chatSockets(for: onScreenId)[0]
        let onScreenStore = try XCTUnwrap(model.sessionStores[onScreenId])
        await joinChatSocket(onScreenSock1, headSeq: 3, store: onScreenStore)
        await eventually { onScreenStore.connected }

        // 2) Pending store: open, join, enqueue unacked write, go off-screen.
        model.sessionOnScreen(pendingId)
        await eventually { self.chatSockets(for: pendingId).count == 1 }
        let pendingSock1 = chatSockets(for: pendingId)[0]
        let pendingStore = try XCTUnwrap(model.sessionStores[pendingId])
        await joinChatSocket(pendingSock1, headSeq: 3, store: pendingStore)
        await eventually { pendingStore.connected }
        XCTAssertTrue(pendingStore.sendInterrupt())
        await eventually { !self.frames(pendingSock1, kind: ChatFrameType.push).isEmpty }
        model.sessionOffScreen(pendingId)

        // 3) Clean grace store: open, join, then go off-screen (inside 45s grace).
        model.sessionOnScreen(graceId)
        await eventually { self.chatSockets(for: graceId).count == 1 }
        let graceSock1 = chatSockets(for: graceId)[0]
        let graceStore = try XCTUnwrap(model.sessionStores[graceId])
        await joinChatSocket(graceSock1, headSeq: 3, store: graceStore)
        await eventually { graceStore.connected }
        model.sessionOffScreen(graceId)
        await eventually { model.idleDisconnectTasks[graceId] != nil }

        // Part A: Background -> suspension -> foregrounded(afterSuspension: true).
        model.didEnterBackground()
        bgClock.advance(seconds: 35)
        driver.expireAll()
        let resume = model.foregrounded()
        XCTAssertTrue(resume.afterSuspension)

        // Registry, on-screen, and pending stores redial immediately.
        await eventually("registry redialed") { self.registrySockets().count == 2 }
        await eventually("on-screen redialed") { self.chatSockets(for: onScreenId).count == 2 }
        await eventually("pending redialed") { self.chatSockets(for: pendingId).count == 2 }
        XCTAssertEqual(regSocket1.closeCode, .goingAway)
        XCTAssertEqual(onScreenSock1.closeCode, .goingAway)
        XCTAssertEqual(pendingSock1.closeCode, .goingAway)

        // Clean off-screen grace store disconnects instead of redialing, preserving entries.
        await eventually("grace store disconnected instead of redialing") {
            !graceStore.hasRoomClient && !graceStore.wantsRoomConnection && model.idleDisconnectTasks[graceId] == nil
        }
        XCTAssertEqual(graceSock1.closeCode, .goingAway)
        XCTAssertEqual(chatSockets(for: graceId).count, 1, "clean grace store must not redial on suspension return")
        XCTAssertEqual(graceStore.entries.map(\.id), ["m-2"])

        // The 5 warm snapshot-only stores dial ZERO sockets.
        await settle()
        for warmId in warmIds {
            XCTAssertTrue(chatSockets(for: warmId).isEmpty, "\(warmId) must remain snapshot-only")
        }

        // Part B: Network path recovery (wifi -> cellular handover).
        let regSocket2 = registrySockets()[1]
        await joinRegistrySocket(regSocket2, seq: 2)
        let onScreenSock2 = chatSockets(for: onScreenId)[1]
        await joinChatSocket(onScreenSock2, headSeq: 3, store: onScreenStore)
        let pendingSock2 = chatSockets(for: pendingId)[1]
        await joinChatSocket(pendingSock2, headSeq: 3, store: pendingStore)
        await eventually {
            model.workspace?.connected == true
                && onScreenStore.connected
                && pendingStore.connected
        }

        // Put warm-1 into a clean off-screen grace window right before network hop.
        let warmGraceId = warmIds[0]
        model.sessionOnScreen(warmGraceId)
        await eventually { self.chatSockets(for: warmGraceId).count == 1 }
        let warmGraceSock = chatSockets(for: warmGraceId)[0]
        let warmGraceStore = try XCTUnwrap(model.sessionStores[warmGraceId])
        await joinChatSocket(warmGraceSock, headSeq: 3, store: warmGraceStore)
        await eventually { warmGraceStore.connected }
        model.sessionOffScreen(warmGraceId)
        await eventually { model.idleDisconnectTasks[warmGraceId] != nil }

        model.handleNetworkPathRecovery(key: "up:pdp_ip0")

        // Registry, on-screen, and pending stores receive probes.
        await eventually("registry probed") { self.registryProbeCount(regSocket2) == 1 }
        await eventually("on-screen probed") {
            self.frames(onScreenSock2, kind: ChatFrameType.probe).count == 1
        }
        await eventually("pending probed") {
            self.frames(pendingSock2, kind: ChatFrameType.probe).count == 1
        }

        // Clean grace store disconnects without probing or redialing.
        await eventually("warm grace disconnected on network hop") {
            !warmGraceStore.hasRoomClient && !warmGraceStore.wantsRoomConnection
                && model.idleDisconnectTasks[warmGraceId] == nil
        }
        XCTAssertEqual(warmGraceSock.closeCode, .goingAway)
        XCTAssertEqual(chatSockets(for: warmGraceId).count, 1)
        XCTAssertEqual(frames(warmGraceSock, kind: ChatFrameType.probe).count, 0)

        // Remaining 4 warm snapshot-only stores stay untouched with 0 sockets.
        await settle()
        for warmId in warmIds.dropFirst() {
            XCTAssertTrue(chatSockets(for: warmId).isEmpty, "\(warmId) must not dial on network hop")
        }
    }

    // MARK: 5. Local send & @session referenceContext connect on demand

    func testLocalSendAndReferenceContextOnSnapshotOnlyWarmStoreConnectOnDemand() async throws {
        let sendId = chatId("send-ondemand")
        let cachedRefId = chatId("ref-cached")
        let coldRefId = chatId("ref-cold")
        try seedSnapshot(
            chatId: sendId, cursor: 1,
            messages: [(id: "m-send", role: .user, text: "Existing message")])
        try seedSnapshot(
            chatId: cachedRefId, cursor: 1,
            messages: [(id: "m-cached", role: .user, text: "Cached architecture notes")])

        let (model, _, _) = makeModel(chats: [
            (id: sendId, title: "Send Target", lastMessageAt: 300, e2e: nil),
            (id: cachedRefId, title: "Cached Ref", lastMessageAt: 200, e2e: nil),
            (id: coldRefId, title: "Cold Ref", lastMessageAt: 100, e2e: nil),
        ])
        model.idleDisconnectGraceNs = 10_000_000_000

        model.preloadSessions()
        for id in [sendId, cachedRefId, coldRefId] {
            await model.sessionStores[id]?.waitForInitialProjection()
        }
        await settle()
        XCTAssertTrue(allChatSockets().isEmpty)

        // (a) Local write on a warm snapshot-only store connects on demand and disconnects after drain + grace.
        let sendStore = try XCTUnwrap(model.sessionStores[sendId])
        let syncedFrontier = sendStore.doc.oplogVv().encode()
        XCTAssertTrue(sendStore.sendInterrupt())
        await eventually("local send dialed on demand") { self.chatSockets(for: sendId).count == 1 }
        let sendSocket = chatSockets(for: sendId)[0]
        await eventually("local send hello") { !self.frames(sendSocket, kind: ChatFrameType.hello).isEmpty }
        sendSocket.deliver(.data(stateFrame(headSeq: 1, checkpointFrontier: syncedFrontier)))
        await eventually("local send rowsReq") { !self.frames(sendSocket, kind: ChatFrameType.rowsReq).isEmpty }
        sendSocket.deliver(.data(rowsDoneFrame()))
        await eventually("local send pushed") { !self.frames(sendSocket, kind: ChatFrameType.push).isEmpty }
        let sendBatch = try XCTUnwrap(frames(sendSocket, kind: ChatFrameType.push).first?.header["batchId"] as? String)
        sendSocket.deliver(.data(ChatWire.encode(ChatFrameType.ack, header: ["batchId": sendBatch, "seq": 2])))
        await eventually("grace timer armed for off-screen send") {
            self.clock.hasSleeper(lasting: model.idleDisconnectGraceNs)
        }
        clock.advance(nanoseconds: model.idleDisconnectGraceNs)
        await eventually("off-screen send store disconnected after grace") {
            !sendStore.hasRoomClient && !sendStore.wantsRoomConnection
        }
        XCTAssertEqual(sendSocket.closeCode, .goingAway)

        // (b) referenceContext on a hydrated cached store reads from memory with 0 sockets.
        let cachedRefs = try await model.sessionReferences([cachedRefId])
        XCTAssertEqual(cachedRefs.count, 1)
        XCTAssertTrue(cachedRefs[0].context.contains("Cached architecture notes"))
        XCTAssertTrue(chatSockets(for: cachedRefId).isEmpty, "hydrated store with content needs no socket")

        // (c) referenceContext on a cold empty warm store connects on demand, backfills, and disconnects after grace.
        let coldStore = try XCTUnwrap(model.sessionStores[coldRefId])
        XCTAssertTrue(coldStore.entries.isEmpty)
        let refTask = Task { try await model.sessionReferences([coldRefId]) }

        await eventually("cold reference dialed on demand") { self.chatSockets(for: coldRefId).count == 1 }
        let coldSocket = chatSockets(for: coldRefId)[0]
        await eventually("cold reference hello") { !self.frames(coldSocket, kind: ChatFrameType.hello).isEmpty }
        coldSocket.deliver(.data(stateFrame(headSeq: 1)))
        await eventually("cold reference rowsReq") { !self.frames(coldSocket, kind: ChatFrameType.rowsReq).isEmpty }

        let remoteDoc = LoroDoc()
        try appendMessage(id: "r1", role: .user, text: "Design review notes", to: remoteDoc)
        let rowBytes = try remoteDoc.export(mode: .snapshot)
        coldSocket.deliver(
            .data(ChatWire.encode(ChatFrameType.row, header: ["seq": 1, "batchId": "b1"], payload: rowBytes)))
        coldSocket.deliver(.data(rowsDoneFrame()))
        await eventually("cold store backfilled") { !coldStore.entries.isEmpty }

        // Advance through poll + settle window on the manual clock.
        for _ in 0..<6 {
            await eventually("reference poll sleeper") {
                self.clock.hasSleeper(lasting: AppModel.referencePollIntervalNs)
                    || model.onScreenSessions[coldRefId] == nil
            }
            if model.onScreenSessions[coldRefId] == nil { break }
            clock.advance(nanoseconds: AppModel.referencePollIntervalNs)
            await settle()
        }

        let coldRefs = try await refTask.value
        XCTAssertEqual(coldRefs.count, 1)
        XCTAssertTrue(coldRefs[0].context.contains("Design review notes"))
        XCTAssertNil(model.onScreenSessions[coldRefId])

        // After referenceContext releases it, idle grace disconnects while keeping backfilled entries warm.
        await eventually("cold reference grace armed") {
            self.clock.hasSleeper(lasting: model.idleDisconnectGraceNs)
        }
        clock.advance(nanoseconds: model.idleDisconnectGraceNs)
        await eventually("cold reference disconnected after grace") {
            !coldStore.hasRoomClient && !coldStore.wantsRoomConnection
        }
        XCTAssertEqual(coldSocket.closeCode, .goingAway)
        XCTAssertEqual(coldStore.entries.map(\.id), ["r1"])
    }

    // MARK: 6. reconsiderRooms only dials/switches stores wanting a live connection

    func testReconsiderRoomsSkipsColdOffScreenStoresAndSwitchesLiveStores() async throws {
        let warmEncryptedId = chatId("e2e-warm")
        let openEncryptedId = chatId("e2e-open")
        let e2e = E2ERowE2e(v: 1, state: "on", keys: [], since: 1)

        let (model, _, _) = makeModel(chats: [
            (id: warmEncryptedId, title: "Warm Locked", lastMessageAt: 200, e2e: e2e),
            (id: openEncryptedId, title: "Open Locked", lastMessageAt: 300, e2e: e2e),
        ])
        model.preloadSessions()
        let warmStore = try XCTUnwrap(model.sessionStores[warmEncryptedId])
        let openStore = try XCTUnwrap(model.sessionStores[openEncryptedId])
        var held = E2ERowKeys.none
        warmStore.keys = { _ in held }
        openStore.keys = { _ in held }
        await warmStore.waitForInitialProjection()
        await openStore.waitForInitialProjection()

        model.sessionOnScreen(openEncryptedId)
        await eventually { openStore.encryption == .locked }
        XCTAssertTrue(allChatSockets().isEmpty)

        // Keys arrive: reconsiderRooms dials e2e1 for the on-screen store, not the warm off-screen store.
        let key = E2EContentKey.generate()
        held = E2ERowKeys(read: [key], write: key)
        model.reconsiderRooms()

        await eventually("open encrypted store dialed e2e1") {
            self.chatSockets(for: openEncryptedId, room: "e2e1").count == 1
        }
        XCTAssertEqual(openStore.room, "e2e1")
        XCTAssertEqual(openStore.encryption, .encrypted)
        await settle()
        XCTAssertTrue(chatSockets(for: warmEncryptedId, room: "e2e1").isEmpty)
        XCTAssertTrue(chatSockets(for: warmEncryptedId, room: "chat2").isEmpty)
    }

    // MARK: 7. AskingCard and BotPostPage track session visibility

    func testAskingCardAndBotPostPageTrackSessionOnScreenLifecycle() async throws {
        let askingId = chatId("asking")
        let botChatId = chatId("bot-chat")
        let (model, _, _) = makeModel(
            chats: [
                (id: askingId, title: "Asking Session", lastMessageAt: 200, e2e: nil),
                (id: botChatId, title: "Workspace Chat", lastMessageAt: 300, e2e: nil),
            ],
            bots: [(id: "bot-1", chatId: botChatId)])

        let askingChat = try XCTUnwrap(model.chat(id: askingId))
        let askingStore = try XCTUnwrap(model.sessionStore(for: askingChat))
        await askingStore.waitForInitialProjection()
        XCTAssertTrue(chatSockets(for: askingId).isEmpty)

        // Mount AskingCard in a real hosted window: must connect on appear and arm grace on disappear.
        let askingHost = try HostedWindow(
            AskingCard(chat: askingChat, store: askingStore, source: "Work")
                .environment(model))
        await eventually("AskingCard marked session on screen") {
            model.onScreenSessions[askingId] == 1 && self.chatSockets(for: askingId).count == 1
        }
        askingHost.close()
        await eventually("AskingCard marked session off screen") {
            model.onScreenSessions[askingId] == nil && model.idleDisconnectTasks[askingId] != nil
        }

        // Mount BotPostPage in a real hosted window: must activate the workspace chat even while post is missing.
        let botChat = try XCTUnwrap(model.chat(id: botChatId))
        let botStore = try XCTUnwrap(model.sessionStore(for: botChat))
        await botStore.waitForInitialProjection()
        XCTAssertTrue(chatSockets(for: botChatId).isEmpty)

        let postHost = try HostedWindow(
            BotPostPage(botId: "bot-1", entryId: "missing-post")
                .environment(model))
        await eventually("BotPostPage marked workspace chat on screen") {
            model.onScreenSessions[botChatId] == 1 && self.chatSockets(for: botChatId).count == 1
        }
        postHost.close()
        await eventually("BotPostPage marked workspace chat off screen") {
            model.onScreenSessions[botChatId] == nil && model.idleDisconnectTasks[botChatId] != nil
        }
    }
}
