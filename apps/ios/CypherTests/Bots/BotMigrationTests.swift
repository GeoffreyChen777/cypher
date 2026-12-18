// Native in-place workspace host migration (Step 3, iOS): Bot model parity,
// SegmentReason.hostTransfer & ActivityKind.hostMoved, E2EFields vector parity,
// BotSettingsForm host filtering & offline-takeover validation, MigrateBot wire
// encoding/decoding, error mapping, WorkspaceStore.migrateBot RPC calls, and
// migrated chat navigation replacement.

import XCTest
@testable import Cypher

final class BotMigrationTests: XCTestCase {
    // MARK: - Bot model & wire parity

    func testBotDecodesWithAndWithoutBotRoomIdAndMigratedAt() throws {
        let legacy = try decodeFixture(
            Bot.self,
            #"""
            {"id":"b1","name":"Ops","hostDeviceId":"mac","chatId":"c1","createdAt":1762761600000}
            """#)
        XCTAssertNil(legacy.botRoomId)
        XCTAssertNil(legacy.migratedAt)
        let legacyEncoded = try encodedJSON(legacy)
        guard case .object(let legacyFields) = legacyEncoded else { return XCTFail("expected JSON object") }
        XCTAssertNil(legacyFields["botRoomId"], "nil botRoomId stays off the wire")
        XCTAssertNil(legacyFields["migratedAt"], "nil migratedAt stays off the wire")

        let migratedJSON = #"""
            {"id":"b2","name":"Ops","hostDeviceId":"linux","chatId":"c2","createdAt":"2026-11-10T08:00:00Z",
             "botRoomId":"room-1","migratedAt":1764270000000}
            """#
        let migrated = try decodeFixture(Bot.self, migratedJSON)
        XCTAssertEqual(migrated.botRoomId, "room-1")
        XCTAssertEqual(migrated.migratedAt, 1_764_270_000_000)
        XCTAssertEqual(migrated.createdAt, 1_794_297_600_000)

        let roundTripped = try JSONDecoder().decode(Bot.self, from: JSONEncoder().encode(migrated))
        XCTAssertEqual(roundTripped, migrated)
        XCTAssertEqual(roundTripped.botRoomId, "room-1")
        XCTAssertEqual(roundTripped.migratedAt, 1_764_270_000_000)
    }

    func testSegmentReasonHostTransferAndActivityKindHostMoved() throws {
        let reason = try decodeFixture(SegmentReason.self, #""hostTransfer""#)
        XCTAssertEqual(reason, .hostTransfer)
        XCTAssertEqual(try encodedJSON(reason), .string("hostTransfer"))

        let segment = try decodeFixture(
            BotSegment.self,
            #"""
            {"id":"c3","botId":"b1","chatId":"c3","seq":3,"state":"open","reason":"hostTransfer",
             "openedAt":1764270000000,"prev":"c2"}
            """#)
        XCTAssertEqual(segment.reason, .hostTransfer)
        XCTAssertEqual(topicDividerReason(segment, previous: nil), "moved to a new host")

        let post = try decodeFixture(
            BotPost.self,
            #"{"kind":"topic","segmentId":"c3","prevSegmentId":"c2","reason":"hostTransfer"}"#)
        XCTAssertEqual(post, .topic(segmentId: "c3", prevSegmentId: "c2", reason: .hostTransfer))

        let kind = try decodeFixture(ActivityKind.self, #""hostMoved""#)
        XCTAssertEqual(kind, .hostMoved)
        XCTAssertEqual(kind.group, .plans)
        XCTAssertEqual(ActivityRow.symbol(.hostMoved), "arrow.left.arrow.right")

        let entry = try decodeFixture(
            BotActivity.self,
            #"""
            {"id":"act-1","botId":"b1","at":1764270000000,"kind":"hostMoved",
             "text":"Moved workspace host from MacBook Pro to Linux Box","chatId":"c3"}
            """#)
        XCTAssertEqual(entry.kind, .hostMoved)
        XCTAssertFalse(entry.failed)
        XCTAssertEqual(
            entry.parts,
            ActivityParts(verb: "Moved host to", subject: "Linux Box", detail: "from MacBook Pro"))
        let special = BotActivity(
            id: "act-2", botId: "b1", at: 1_764_270_000_001, kind: .hostMoved,
            text: "Moved workspace host from Lab: Mac to Go to Studio", chatId: "c3")
        XCTAssertEqual(
            special.parts,
            ActivityParts(verb: "Moved host to", subject: "Studio", detail: "from Lab: Mac to Go"))
    }

    func testE2EFieldsBotsRuleMatchesProtocolVector() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/e2e-rows-v1.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let registry = try XCTUnwrap(root["registryFields"] as? [String: Any])
        let table = try XCTUnwrap(registry["table"] as? [[String: Any]])
        let vectorBots = try XCTUnwrap(table.first { ($0["kind"] as? String) == "bots" })
        let swiftBots = try XCTUnwrap(E2EFields.rule("bots"))
        XCTAssertTrue(swiftBots.plain.contains("botRoomId"))
        XCTAssertTrue(swiftBots.plain.contains("migratedAt"))
        XCTAssertTrue(E2EFields.same(swiftBots.json, vectorBots), "bots E2EFields rule matches e2e-rows-v1.json")
        XCTAssertEqual(table.count, E2EFields.table.count)
        for (mine, theirs) in zip(E2EFields.table, table) {
            XCTAssertTrue(E2EFields.same(mine.json, theirs), mine.kind)
        }
    }

    // MARK: - BotSettingsForm migration host filtering & validation

    func testMigrationHostsExcludeCurrentHostAndMobileDevices() {
        let devices = [
            DeviceRow(id: "phone", name: "iPhone", platform: "ios"),
            DeviceRow(id: "tablet", name: "Android", platform: "Android"),
            DeviceRow(id: "cur", name: "Current Mac", platform: "macos"),
            DeviceRow(id: "linux-off", name: "Alpha Linux", platform: "linux"),
            DeviceRow(id: "vps", name: "Zeta Server", platform: "linux"),
            DeviceRow(id: "mac-on", name: "Beta Mac", platform: "darwin"),
        ]
        let hosts = BotSettingsDraft.migrationHosts(devices, currentHostId: "cur") {
            ["cur", "vps", "mac-on"].contains($0)
        }
        XCTAssertEqual(hosts.map(\.id), ["mac-on", "vps", "linux-off"])
        XCTAssertEqual(hosts.map(\.online), [true, true, false])
        XCTAssertEqual(hosts.map(\.laptop), [true, false, false])
    }

    func testMigrationDraftValidationAndOfflineTakeover() {
        let hosts = [
            BotHostOption(id: "vps", name: "Server", online: true, laptop: false),
            BotHostOption(id: "attic", name: "Attic Mac", online: false, laptop: true),
        ]
        // Online current host + online destination: ready immediately.
        var draft = BotMigrationDraft(currentHostId: "mac", hosts: hosts)
        XCTAssertEqual(draft.targetDeviceId, "vps")
        XCTAssertFalse(draft.needsOfflineConfirmation(currentHostOnline: true))
        XCTAssertFalse(draft.forceOffline(currentHostOnline: true))
        XCTAssertTrue(draft.canMigrate(hosts: hosts, currentHostOnline: true))
        XCTAssertNil(draft.problem(hosts: hosts, currentHostOnline: true))

        // Offline destination is rejected.
        draft.targetDeviceId = "attic"
        XCTAssertFalse(draft.canMigrate(hosts: hosts, currentHostOnline: true))
        XCTAssertEqual(draft.problem(hosts: hosts, currentHostOnline: true), "Attic Mac is offline.")

        // No online destinations available.
        let allOffline = [BotHostOption(id: "attic", name: "Attic Mac", online: false, laptop: true)]
        XCTAssertTrue(BotMigrationDraft.canOpenMigration(hosts: hosts))
        XCTAssertFalse(BotMigrationDraft.canOpenMigration(hosts: allOffline))
        XCTAssertFalse(BotMigrationDraft.canOpenMigration(hosts: []))
        let noneOnline = BotMigrationDraft(currentHostId: "mac", hosts: allOffline)
        XCTAssertNil(noneOnline.targetDeviceId)
        XCTAssertFalse(noneOnline.canMigrate(hosts: allOffline, currentHostOnline: true))
        XCTAssertEqual(
            noneOnline.problem(hosts: allOffline, currentHostOnline: true),
            "No other online desktop device is available.")

        // Offline current host requires explicit offline-takeover confirmation.
        draft.targetDeviceId = "vps"
        XCTAssertTrue(draft.needsOfflineConfirmation(currentHostOnline: false))
        XCTAssertFalse(draft.canMigrate(hosts: hosts, currentHostOnline: false))
        XCTAssertFalse(draft.forceOffline(currentHostOnline: false))
        draft.confirmOfflineTakeover = true
        XCTAssertTrue(draft.canMigrate(hosts: hosts, currentHostOnline: false))
        XCTAssertTrue(draft.forceOffline(currentHostOnline: false))

        // Engine `migrate_bot_offline_host` forces confirmation even if local presence thought old host was online.
        var serverPrompted = BotMigrationDraft(currentHostId: "mac", hosts: hosts)
        serverPrompted.confirmOfflineTakeover = true
        serverPrompted.noteOfflineHostError()
        XCTAssertFalse(serverPrompted.confirmOfflineTakeover)
        XCTAssertTrue(serverPrompted.needsOfflineConfirmation(currentHostOnline: true))
        XCTAssertFalse(serverPrompted.canMigrate(hosts: hosts, currentHostOnline: true))
        serverPrompted.confirmOfflineTakeover = true
        XCTAssertTrue(serverPrompted.canMigrate(hosts: hosts, currentHostOnline: true))
        XCTAssertTrue(serverPrompted.forceOffline(currentHostOnline: true))
    }

    func testOldHostSelectedProjectsDetection() {
        let spaces = [
            Space(id: "s-old-1", deviceId: "mac", path: "/p/app", gitDetected: true, createdAt: 1),
            Space(id: "s-old-2", deviceId: "mac", path: "/p/docs", gitDetected: false, createdAt: 2),
            Space(id: "s-new", deviceId: "vps", path: "/srv/api", gitDetected: true, createdAt: 3),
        ]
        let selected = BotScope(projects: .selected(["s-old-1", "s-new"]))
        XCTAssertEqual(
            BotMigrationDraft.oldHostSelectedProjects(scope: selected, currentHostId: "mac", spaces: spaces).map(\.id),
            ["s-old-1"])
        XCTAssertTrue(
            BotMigrationDraft.oldHostSelectedProjects(
                scope: BotScope(projects: .all), currentHostId: "mac", spaces: spaces
            ).isEmpty)
        XCTAssertTrue(
            BotMigrationDraft.oldHostSelectedProjects(
                scope: BotScope(projects: .noProjects), currentHostId: "mac", spaces: spaces
            ).isEmpty)
    }

    // MARK: - MigrateBot wire encoding, reply decoding, and error mapping

    func testMigrateBotRequestEncodingMatchesDenyUnknownFieldsContract() throws {
        let minimal = MigrateBotRequest(botId: "b1")
        XCTAssertEqual(try encodedJSON(minimal), try jsonFixture(#"{"botId":"b1"}"#))

        let offlineOnly = MigrateBotRequest(botId: "b1", forceOffline: true)
        XCTAssertEqual(
            try encodedJSON(offlineOnly),
            try jsonFixture(#"{"botId":"b1","forceOffline":true}"#))

        let full = MigrateBotRequest(
            botId: "b1", forceOffline: true, scope: BotScope(projects: .all))
        XCTAssertEqual(
            try encodedJSON(full),
            try jsonFixture(
                #"""
                {"botId":"b1","forceOffline":true,
                 "scope":{"projects":{"mode":"all"},"includeArchived":false,"transcripts":true}}
                """#))
    }

    func testMigrateBotReplyDecodingWithAndWithoutWarnings() throws {
        let noWarnings = try decodeFixture(
            MigrateBotReply.self,
            #"""
            {"bot":{"id":"b1","name":"Ops","hostDeviceId":"vps","chatId":"c2",
                    "createdAt":"2026-11-10T08:00:00Z","botRoomId":"room-1","migratedAt":1764270000000},
             "previousHostDeviceId":"mac","previousChatId":"c1","newChatId":"c2"}
            """#)
        XCTAssertEqual(noWarnings.bot.hostDeviceId, "vps")
        XCTAssertEqual(noWarnings.bot.chatId, "c2")
        XCTAssertEqual(noWarnings.bot.botRoomId, "room-1")
        XCTAssertEqual(noWarnings.bot.migratedAt, 1_764_270_000_000)
        XCTAssertEqual(noWarnings.previousHostDeviceId, "mac")
        XCTAssertEqual(noWarnings.previousChatId, "c1")
        XCTAssertEqual(noWarnings.newChatId, "c2")
        XCTAssertTrue(noWarnings.warnings.isEmpty)

        let withWarnings = try decodeFixture(
            MigrateBotReply.self,
            #"""
            {"bot":{"id":"b1","name":"Ops","hostDeviceId":"vps","chatId":"c2","createdAt":1762761600000},
             "previousHostDeviceId":"mac","previousChatId":"c1","newChatId":"c2",
             "warnings":["The previous host device was offline; local files were not transferred."]}
            """#)
        XCTAssertEqual(withWarnings.warnings.count, 1)
        XCTAssertTrue(withWarnings.warnings[0].contains("offline"))
    }

    func testMigrateBotErrorMapping() {
        // Older engines returning method-not-found / unknown-method errors.
        for raw in [
            "method not found: MigrateBot",
            "unknown method: MigrateBot",
            "unsupported method",
        ] {
            let mapped = BotActionError.fromMigration(RelayError.rpc(raw), device: "Mac mini")
            XCTAssertEqual(mapped.message, "Update Cypher on Mac mini to move this workspace there", raw)
            XCTAssertFalse(mapped.isOfflineHostError, raw)
            XCTAssertNil(mapped.migrationCode, raw)
        }

        // Structured migrate_bot_offline_host error.
        let offline = BotActionError.fromMigration(
            RelayError.rpc(
                "migrate_bot_offline_host: The current host device is offline. Confirm offline takeover to move this workspace here anyway."
            ),
            device: "Server")
        XCTAssertEqual(offline.migrationCode, .offlineHost)
        XCTAssertTrue(offline.isOfflineHostError)
        XCTAssertTrue(BotActionError.isOfflineHostError(offline))
        XCTAssertEqual(
            offline.message,
            "The current host device is offline. Confirm offline takeover to move this workspace here anyway.")

        // Structured migrate_bot_busy preserves the engine's specific reason.
        let busy = BotActionError.fromMigration(
            RelayError.rpc(
                "migrate_bot_busy: Wait for the running plan to finish or stop it before moving this workspace."
            ),
            device: "Server")
        XCTAssertEqual(busy.migrationCode, .busy)
        XCTAssertFalse(busy.isOfflineHostError)
        XCTAssertEqual(
            busy.message, "Wait for the running plan to finish or stop it before moving this workspace.")

        // Structured migrate_bot_e2e_locked.
        let locked = BotActionError.fromMigration(
            RelayError.rpc(
                "migrate_bot_e2e_locked: This workspace is end-to-end encrypted; unlock encryption on this device before moving it here."
            ),
            device: "Server")
        XCTAssertEqual(locked.migrationCode, .e2eLocked)
        XCTAssertFalse(locked.isOfflineHostError)
        XCTAssertEqual(
            locked.message,
            "This workspace is end-to-end encrypted; unlock encryption on this device before moving it here.")

        // Converting, alreadyHost, notFound, and e2e_requires_paired.
        let converting = BotActionError.fromMigration(
            RelayError.rpc("migrate_bot_e2e_converting: Wait for encryption to finish."), device: "Server")
        XCTAssertEqual(converting.migrationCode, .e2eConverting)

        let already = BotActionError.fromMigration(
            RelayError.rpc("migrate_bot_already_host: This workspace is already hosted on this device."),
            device: "Server")
        XCTAssertEqual(already.migrationCode, .alreadyHost)

        let notFound = BotActionError.fromMigration(
            RelayError.rpc("migrate_bot_not_found: No such workspace."), device: "Server")
        XCTAssertEqual(notFound.migrationCode, .notFound)

        let unpaired = BotActionError.fromMigration(
            RelayError.rpc("e2e_requires_paired: this chat is end-to-end encrypted; pair this device to open it."),
            device: "Server")
        XCTAssertEqual(unpaired.migrationCode, .e2eRequiresPaired)
        XCTAssertEqual(
            unpaired.message, "This workspace is end-to-end encrypted; pair this device with Server to move it.")

        // Target host offline is a relay transport failure, NOT an old-host offline takeover trigger.
        let targetOffline = BotActionError.fromMigration(RelayError.hostOffline, device: "Server")
        XCTAssertEqual(targetOffline.message, "Server is offline.")
        XCTAssertFalse(targetOffline.isOfflineHostError)
    }

    func testReplacingMigratedChatInNavigationPath() {
        XCTAssertEqual(
            SessionNavigation.replacingMigratedChat(from: "c1", toBotId: "b1", in: [.chat("c1")]),
            [.bot("b1")])
        XCTAssertEqual(
            SessionNavigation.replacingMigratedChat(
                from: "c1", toBotId: "b1", in: [.space("s1"), .chat("c1"), .chat("other")]),
            [.space("s1"), .bot("b1"), .chat("other")])
        XCTAssertEqual(
            SessionNavigation.replacingMigratedChat(from: "c1", toBotId: "b1", in: [.bot("b1"), .chat("c1")]),
            [.bot("b1")], "avoids duplicating an existing .bot route")
    }

    // MARK: - WorkspaceStore.migrateBot over DeviceRelayClient

    @MainActor
    func testWorkspaceStoreMigrateBotSendsRPCAndMapsRepliesAndErrors() async throws {
        let doc = RegistryDoc(deviceId: "ios-test")
        func put(_ kind: String, _ id: String, _ json: String) throws {
            guard case .object(let fields) = try jsonFixture(json) else { return XCTFail("not object") }
            doc.write(kind: kind, id: id, op: .upsert, set: fields)
        }
        try put("devices", "mac", #"{"id":"mac","name":"MacBook","platform":"macos"}"#)
        try put("devices", "vps", #"{"id":"vps","name":"Linux Server","platform":"linux"}"#)
        try put("bots", "b1", #"{"id":"b1","name":"Ops","hostDeviceId":"mac","chatId":"c1","createdAt":5}"#)

        let config = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
            userId: "u", orgId: "o", deviceId: "ios-test", deviceName: "Phone", devBearer: "dev-token")
        let store = WorkspaceStore(config: config, initialDocument: doc)
        let now = nowMs()

        // Local guard: offline target host fails before opening a relay.
        do {
            _ = try await store.migrateBot(botId: "b1", targetDeviceId: "vps", forceOffline: false, scope: nil)
            XCTFail("expected offline target error")
        } catch let error as BotActionError {
            XCTAssertEqual(error.message, "Linux Server is offline.")
            XCTAssertFalse(error.isOfflineHostError)
        }

        // Local guard: migrating onto current host fails with .alreadyHost.
        do {
            _ = try await store.migrateBot(botId: "b1", targetDeviceId: "mac", forceOffline: false, scope: nil)
            XCTFail("expected alreadyHost error")
        } catch let error as BotActionError {
            XCTAssertEqual(error.migrationCode, .alreadyHost)
        }

        // Bring destination online and inject a fake relay client.
        store.handle(.presence(device: "vps", at: now))
        let transport = FakeWebSocketTransport()
        let clock = ManualRoomClock()
        let relay = DeviceRelayClient(deviceId: "vps", config: config, transport: transport, clock: clock)
        store.setRelayClient(relay, for: "vps")

        func rpcFrames(_ socket: FakeWebSocket) -> [[String: Any]] {
            socket.sentData.compactMap { frame in
                guard let (header, payload) = DeviceRelayClient.decodeFrame(frame),
                    header.k == DeviceRelayClient.rpcKind
                else { return nil }
                return try? JSONSerialization.jsonObject(with: payload) as? [String: Any]
            }
        }

        // 1. Success path with forceOffline: true and warnings.
        let migrateTask = Task {
            try await store.migrateBot(botId: "b1", targetDeviceId: "vps", forceOffline: true, scope: nil)
        }
        await eventually("MigrateBot request sent") { transport.last?.sentData.count == 1 }
        let socket = try XCTUnwrap(transport.last)
        let firstReq = try XCTUnwrap(rpcFrames(socket).first)
        XCTAssertEqual(firstReq["method"] as? String, "MigrateBot")
        let firstParams = try XCTUnwrap(firstReq["params"] as? [String: Any])
        XCTAssertEqual(firstParams["botId"] as? String, "b1")
        XCTAssertEqual(firstParams["forceOffline"] as? Bool, true)
        XCTAssertNil(firstParams["scope"])

        let okReply: [String: Any] = [
            "bot": [
                "id": "b1", "name": "Ops", "hostDeviceId": "vps", "chatId": "c2",
                "createdAt": "2026-11-10T08:00:00Z", "botRoomId": "room-1", "migratedAt": 1_764_270_000_000,
            ],
            "previousHostDeviceId": "mac",
            "previousChatId": "c1",
            "newChatId": "c2",
            "warnings": ["Previous host was offline."],
        ]
        let okPayload = try JSONSerialization.data(withJSONObject: ["id": try XCTUnwrap(firstReq["id"]), "ok": okReply])
        socket.deliver(.data(DeviceRelayClient.encodeFrame(header: DeviceRelayClient.rpcHeader, payload: okPayload)))

        let reply = try await migrateTask.value
        XCTAssertEqual(reply.bot.hostDeviceId, "vps")
        XCTAssertEqual(reply.previousChatId, "c1")
        XCTAssertEqual(reply.newChatId, "c2")
        XCTAssertEqual(reply.bot.botRoomId, "room-1")
        XCTAssertEqual(reply.warnings, ["Previous host was offline."])

        // 2. Older engine error maps to update message, and false forceOffline is omitted on wire.
        let oldEngineTask = Task {
            try await store.migrateBot(botId: "b1", targetDeviceId: "vps", forceOffline: false, scope: nil)
        }
        await eventually("second MigrateBot request sent") { socket.sentData.count == 2 }
        let secondReq = try XCTUnwrap(rpcFrames(socket).dropFirst().first)
        let secondParams = try XCTUnwrap(secondReq["params"] as? [String: Any])
        XCTAssertEqual(secondParams["botId"] as? String, "b1")
        XCTAssertNil(secondParams["forceOffline"], "false forceOffline must stay off the wire")
        let errPayload = try JSONSerialization.data(
            withJSONObject: ["id": try XCTUnwrap(secondReq["id"]), "err": "unknown method: MigrateBot"])
        socket.deliver(.data(DeviceRelayClient.encodeFrame(header: DeviceRelayClient.rpcHeader, payload: errPayload)))

        do {
            _ = try await oldEngineTask.value
            XCTFail("expected unsupported method error")
        } catch let error as BotActionError {
            XCTAssertEqual(error.message, "Update Cypher on Linux Server to move this workspace there")
        }

        await relay.close()
        clock.advance(nanoseconds: 600_000_000_000)
        await settle()
    }
}
