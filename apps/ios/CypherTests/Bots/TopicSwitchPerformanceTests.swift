// Root-cause regression tests and simulator topic-switching benchmark covering
// all 5 pillars of iOS parallel topic-switching responsiveness:
//   1. Virtualized TopicLead + O(S+D) memoized lead + PreparedTopicAbstract + TopicAbstractCache
//   2. WorkspaceStore.markSeen unseen guard + kind-generation/equality project() guards
//   3. Focus state isolation in HomeView (ActiveViewedChatBridge) & WorkspaceSidebarBoard + ChatTree cache
//   4. Open-topic snapshot-only preloading (0 extra sockets) + eviction protection + releaseWindow tail no-op
//      + shared host catalogs + TranscriptBuilderCache text memo reuse + BotView/SessionView/ComposerView/DuoRail reuse
//   5. Ambient scroll gating while unsettled + fast warm transcript reveal benchmark (55 archived topics, 220 decisions, 5 open topics)

import Foundation
import Loro
import Observation
import SwiftUI
import XCTest
import os
@testable import Cypher

@MainActor
final class TopicSwitchPerformanceTests: XCTestCase {
    private var prefix = ""
    private var createdChatIds: [String] = []
    private var createdRegistryURLs: [URL] = []
    private var activeModels: [AppModel] = []
    private var clock = ManualRoomClock()
    private var transport = FakeWebSocketTransport()

    override func setUp() async throws {
        prefix = "tswitch-\(UUID().uuidString.lowercased().prefix(8))"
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

    // MARK: - Helpers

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

    private func seedSnapshot(
        chatId: String, cursor: UInt64, messages: [(id: String, role: MessageRole, text: String)]
    ) throws {
        let doc = LoroDoc()
        for msg in messages {
            let map = try doc.getList(id: "messages").pushContainer(child: LoroMap())
            try map.insert(key: "id", v: msg.id)
            try map.insert(key: "role", v: msg.role.rawValue)
            try map.insert(key: "createdAt", v: Int64(1000))
            try map.insert(key: "deviceId", v: "mac-1")
            try map.insert(key: "status", v: MessageStatus.complete.rawValue)
            let parts = try map.insertContainer(key: "parts", child: LoroList())
            let part = try parts.pushContainer(child: LoroMap())
            try part.insert(key: "id", v: "p-\(msg.id)")
            try part.insert(key: "kind", v: "text")
            try part.insert(key: "text", v: msg.text)
            doc.commit()
        }
        var ledger = RoomLedger(room: "chat2")
        ledger.rebase(checkpointSeq: cursor, frontier: doc.oplogVv().toHashmap(), headSeq: cursor)
        DocDisk.saveChat2Later(doc: doc, id: chatId, cursor: cursor, honest: true, room: "chat2", ledger: ledger)
        DocDisk.finishWrites()
    }

    private func allChatSockets() -> [FakeWebSocket] {
        zip(transport.requests, transport.sockets).compactMap { request, socket in
            guard let path = request.url?.path else { return nil }
            return (path.hasPrefix("/chat2/") || path.hasPrefix("/e2e1/")) ? socket : nil
        }
    }

    private func makeDecision(
        id: String, botId: String, segmentId: String, chatId: String, at: Int64, text: String, words: String
    ) throws -> TopicDecision {
        try JSONDecoder().decode(
            TopicDecision.self,
            from: Data(
                """
                {"id":"\(id)","botId":"\(botId)","at":\(at),"recordedAt":\(at),
                 "text":"\(text)","words":"\(words)","segmentId":"\(segmentId)","chatId":"\(chatId)"}
                """.utf8))
    }

    private func makeHeavyTopicFixture(
        botId: String = "bot-bench",
        archivedCount: Int = 55,
        decisionsPerArchived: Int = 4,
        openCount: Int = 5
    ) throws -> (segments: [BotSegment], decisions: [TopicDecision], openChatIds: [String]) {
        let baseAt: Int64 = 1_760_000_000_000
        var segments: [BotSegment] = []
        var decisions: [TopicDecision] = []
        var prevId: String? = nil

        for ix in 1...archivedCount {
            let id = "\(botId)-arch-\(ix)"
            let openedAt = baseAt + Int64(ix) * 3_600_000
            let closedAt = openedAt + 1_800_000
            let isChinese = ix.isMultiple(of: 2)
            let summary =
                isChinese
                ? "## 总结 \(ix)\n你决定把折叠的话题卡片改成安静的一版：一行日期和标题，两行摘要，再往下是你自己说过的决定。旧卡片把摘要压成三行，经常在半个词上截断，中文里这件事更明显。我们先把四条规则写进 proto，再让两端按同一向量渲染。"
                : "### Summary \(ix)\nWe moved the **permission rules**, topic close pass, and `decision` rows into a shared table-driven contract. Both desktop and iOS read the same vectors so abstracts end cleanly on a sentence boundary."
            let segment = BotSegment(
                id: id, botId: botId, chatId: id, seq: ix, state: .closed,
                reason: ix == 1 ? .first : .owner,
                openedAt: openedAt, closedAt: closedAt,
                firstAt: openedAt + 1_000, lastAt: closedAt - 1_000,
                entries: 24, ownerMessages: 8, bytes: 32_000,
                title: isChinese ? "归档话题 \(ix)" : "Archived Topic \(ix)",
                summary: summary, summaryState: .done, prev: prevId, next: nil)
            segments.append(segment)
            prevId = id

            for d in 1...decisionsPerArchived {
                decisions.append(
                    try makeDecision(
                        id: "\(id)-d\(d)", botId: botId, segmentId: id, chatId: id,
                        at: openedAt + Int64(d) * 60_000,
                        text: isChinese ? "决定 \(ix)-\(d)：保持虚拟化渲染" : "Decision \(ix)-\(d): Keep virtualized rows",
                        words: isChinese ? "先按这条规则做" : "Let us standardize on this rule"))
            }
        }

        var openChatIds: [String] = []
        for ix in 1...openCount {
            let id = "\(botId)-open-\(ix)"
            let openedAt = baseAt + Int64(archivedCount + ix) * 3_600_000
            openChatIds.append(id)
            segments.append(
                BotSegment(
                    id: id, botId: botId, chatId: id, seq: archivedCount + ix,
                    state: .open, reason: .owner, openedAt: openedAt,
                    firstAt: openedAt + 1_000, lastAt: openedAt + 50_000,
                    entries: ix == 1 ? 2 : 12, ownerMessages: ix == 1 ? 1 : 6, bytes: 18_000,
                    title: "Open Topic \(ix)", prev: prevId))
        }
        return (segments, decisions, openChatIds)
    }

    // MARK: - Pillar 1: TopicLeadMemo, O(S+D) parity, PreparedTopicAbstract & TopicAbstractCache

    func testTopicLeadMemoReusesArchivedPrefixAcrossOpenTopicsAndProvidesO1EquatableContext() throws {
        let (segments, decisions, openIds) = try makeHeavyTopicFixture(
            archivedCount: 55, decisionsPerArchived: 4, openCount: 5)
        let zone = TimeZone(secondsFromGMT: 0)!
        let now: Int64 = 1_760_500_000_000

        let memo = TopicLeadMemo()
        let actions = TopicLeadActionBox()

        let expectedDivider1 = try XCTUnwrap(
            Topics.currentDivider(botId: "bot-bench", chatId: openIds[0], segments: segments, zone: zone))
        let first = memo.resolve(
            botId: "bot-bench", chatId: openIds[0], segments: segments, decisions: decisions,
            recordsVersion: 1, zone: zone, now: now)
        XCTAssertEqual(
            first.items, [.divider(expectedDivider1)],
            "Live transcript lead must contain only the current topic's divider (no historical cards)")
        XCTAssertEqual(memo.prefixBuilds, 1)
        XCTAssertEqual(memo.leadBuilds, 1)

        // Verify archivedLeadPrefix & precomputed TopicCardModel properties remain intact for History/cards.
        let archivedPrefix = Topics.archivedLeadPrefix(
            botId: "bot-bench", segments: segments, decisions: decisions, zone: zone, now: now)
        let cards = archivedPrefix.items.compactMap { item -> TopicCardModel? in
            if case .card(let card) = item { return card }
            return nil
        }
        XCTAssertEqual(cards.count, 55)
        XCTAssertEqual(cards[0].chinese, false)
        XCTAssertEqual(cards[0].countLine, "4 decisions · open to read")
        XCTAssertEqual(cards[1].chinese, true)
        XCTAssertEqual(cards[1].countLine, "4 项决定 · 展开查看")

        // Same topic re-evaluated: 0 index rebuilds, 0 lead rebuilds, O(1) equal TopicLeadContext.
        let firstAgain = memo.resolve(
            botId: "bot-bench", chatId: openIds[0], segments: segments, decisions: decisions,
            recordsVersion: 1, zone: zone, now: now)
        XCTAssertEqual(memo.prefixBuilds, 1)
        XCTAssertEqual(memo.leadBuilds, 1)
        let ctxA = TopicLeadContext(items: first.items, actions: actions, cacheToken: first.token)
        let ctxB = TopicLeadContext(items: firstAgain.items, actions: actions, cacheToken: firstAgain.token)
        XCTAssertEqual(ctxA, ctxB)

        // Switching across all 5 open topics reuses the indexed segments (prefixBuilds stays 1)
        // and emits only each topic's single divider.
        var tokens: [String: UInt64] = [openIds[0]: first.token]
        for chatId in openIds.dropFirst() {
            let expectedDivider = try XCTUnwrap(
                Topics.currentDivider(botId: "bot-bench", chatId: chatId, segments: segments, zone: zone))
            let got = memo.resolve(
                botId: "bot-bench", chatId: chatId, segments: segments, decisions: decisions,
                recordsVersion: 1, zone: zone, now: now)
            XCTAssertEqual(got.items, [.divider(expectedDivider)])
            tokens[chatId] = got.token
        }
        XCTAssertEqual(memo.prefixBuilds, 1, "Segment index must never rebuild across open-topic switches")
        XCTAssertEqual(memo.leadBuilds, 5)

        // Returning to openIds[0] hits the per-chat cache with the exact same cacheToken.
        let returned = memo.resolve(
            botId: "bot-bench", chatId: openIds[0], segments: segments, decisions: decisions,
            recordsVersion: 1, zone: zone, now: now)
        XCTAssertEqual(returned.token, tokens[openIds[0]])
        XCTAssertEqual(memo.prefixBuilds, 1)
        XCTAssertEqual(memo.leadBuilds, 5)

        // Bumping recordsVersion invalidates the prefix and produces a distinct cacheToken.
        let invalidated = memo.resolve(
            botId: "bot-bench", chatId: openIds[0], segments: segments, decisions: decisions,
            recordsVersion: 2, zone: zone, now: now)
        XCTAssertEqual(memo.prefixBuilds, 2)
        XCTAssertNotEqual(invalidated.token, first.token)
    }

    func testTopicAbstractCacheQuantizesReusesAcrossCardsAndStaysBounded() {
        let cache = TopicAbstractCache(maxEntries: 8)
        let cardMemo1 = TopicAbstractMemo(shared: cache)
        let cardMemo2 = TopicAbstractMemo(shared: cache)
        let summary = "We moved the permission rules into one shared contract so both clients match."

        let a = cardMemo1.text(.init(summary: summary, width: 337.1, fontPx: 13.0)) {
            "fitted-a"
        }
        // Second distinct card memo at 0.1pt width delta hits quantized shared cache (zero rebuild).
        let b = cardMemo2.text(.init(summary: summary, width: 337.2, fontPx: 13.0)) {
            "should-not-rebuild"
        }
        XCTAssertEqual(a, "fitted-a")
        XCTAssertEqual(b, "fitted-a")
        XCTAssertEqual(cache.builds, 1)

        // Bounded cache never exceeds maxEntries.
        for ix in 0..<25 {
            _ = cardMemo1.text(.init(summary: "summary-\(ix)", width: 300, fontPx: 13)) { "v-\(ix)" }
        }
        XCTAssertLessThanOrEqual(cache.count, 8)
    }

    // MARK: - Pillar 2: WorkspaceStore.markSeen & project() kind-generation guards

    func testWorkspaceStoreMarkSeenNoOpsUnlessUnseenAndWritesWhenUnseen() throws {
        let doc = RegistryDoc(deviceId: "ios-phone")
        let config = makeConfig()
        func putChat(_ id: String, lastMessageAt: Int64?, lastSeenAt: Int64?) {
            var fields: [String: JSONValue] = [
                "id": .string(id),
                "deviceId": .string("mac-1"),
                "archived": .bool(false),
                "createdAt": .int(1_000),
            ]
            if let lastMessageAt { fields["lastMessageAt"] = .int(lastMessageAt) }
            if let lastSeenAt { fields["lastSeenAt"] = .int(lastSeenAt) }
            doc.write(kind: "chats", id: id, op: .upsert, set: fields)
        }

        putChat("c-empty", lastMessageAt: nil, lastSeenAt: nil)
        putChat("c-seen", lastMessageAt: 5_000, lastSeenAt: 5_000)
        putChat("c-unseen", lastMessageAt: 8_000, lastSeenAt: 5_000)

        let store = WorkspaceStore(config: config, initialDocument: doc, transport: transport, clock: clock)
        let genAfterSeed = doc.generation(of: "chats")

        // Empty chat (lastMessageAt == nil) -> pure no-op.
        store.markSeen(chatId: "c-empty")
        XCTAssertEqual(doc.generation(of: "chats"), genAfterSeed)

        // Already-seen chat (lastSeenAt >= lastMessageAt) -> pure no-op.
        store.markSeen(chatId: "c-seen")
        XCTAssertEqual(doc.generation(of: "chats"), genAfterSeed)

        // Unseen chat (lastMessageAt > lastSeenAt) -> writes once and clears unseen.
        XCTAssertEqual(store.chat(id: "c-unseen")?.unseen, true)
        store.markSeen(chatId: "c-unseen")
        let genAfterMark = doc.generation(of: "chats")
        XCTAssertGreaterThan(genAfterMark, genAfterSeed)
        let marked = try XCTUnwrap(store.chat(id: "c-unseen"))
        XCTAssertFalse(marked.unseen)
        XCTAssertGreaterThanOrEqual(marked.lastSeenAt ?? 0, 8_000)

        // Second markSeen on now-seen chat -> pure no-op.
        store.markSeen(chatId: "c-unseen")
        XCTAssertEqual(doc.generation(of: "chats"), genAfterMark)
    }

    func testWorkspaceStoreProjectGuardsAvoidUnrelatedInvalidationsAndPreserveOnProject() {
        let doc = RegistryDoc(deviceId: "ios-phone")
        let config = makeConfig()
        doc.write(
            kind: "devices", id: "mac-1", op: .upsert,
            set: ["id": .string("mac-1"), "name": .string("Mac"), "online": .bool(true), "lastSeen": .int(1_000)])
        doc.write(
            kind: "spaces", id: "space-1", op: .upsert,
            set: [
                "id": .string("space-1"), "deviceId": .string("mac-1"),
                "path": .string("/tmp/repo"), "createdAt": .int(1_000),
            ])
        doc.write(
            kind: "chats", id: "c1", op: .upsert,
            set: [
                "id": .string("c1"), "deviceId": .string("mac-1"), "spaceId": .string("space-1"),
                "archived": .bool(false), "createdAt": .int(1_000), "lastMessageAt": .int(2_000),
            ])
        doc.write(
            kind: "bots", id: "b1", op: .upsert,
            set: [
                "id": .string("b1"), "name": .string("Atlas"), "hostDeviceId": .string("mac-1"),
                "chatId": .string("c1"), "createdAt": .int(1_000),
            ])

        let store = WorkspaceStore(config: config, initialDocument: doc, transport: transport, clock: clock)
        var onProjectCalls = 0
        store.onProject = { onProjectCalls += 1 }
        let initialLeadVersion = store.topicLeadVersion
        _ = store.chatTree

        // 1. No-op re-projection (e.g. ack or unchanged rows) invalidates ZERO observable collections.
        let devicesChanged = OSAllocatedUnfairLock(initialState: false)
        let spacesChanged = OSAllocatedUnfairLock(initialState: false)
        let chatsChanged = OSAllocatedUnfairLock(initialState: false)
        let sessionsChanged = OSAllocatedUnfairLock(initialState: false)
        let botRecordsChanged = OSAllocatedUnfairLock(initialState: false)
        withObservationTracking {
            _ = store.devices
        } onChange: {
            devicesChanged.withLock { $0 = true }
        }
        withObservationTracking {
            _ = store.spaces
        } onChange: {
            spacesChanged.withLock { $0 = true }
        }
        withObservationTracking {
            _ = store.chats
        } onChange: {
            chatsChanged.withLock { $0 = true }
        }
        withObservationTracking {
            _ = store.sessions
        } onChange: {
            sessionsChanged.withLock { $0 = true }
        }
        withObservationTracking {
            _ = store.botRecords
        } onChange: {
            botRecordsChanged.withLock { $0 = true }
        }

        store.project()
        XCTAssertFalse(devicesChanged.withLock { $0 })
        XCTAssertFalse(spacesChanged.withLock { $0 })
        XCTAssertFalse(chatsChanged.withLock { $0 })
        XCTAssertFalse(sessionsChanged.withLock { $0 })
        XCTAssertFalse(botRecordsChanged.withLock { $0 })
        XCTAssertEqual(onProjectCalls, 0)
        XCTAssertEqual(store.topicLeadVersion, initialLeadVersion)

        // 2. Mutating only `botSegments` updates `botRecords`, bumps `topicLeadVersion`,
        // fires `onProject`, and does NOT invalidate `devices`, `spaces`, `chats`, or `sessions`.
        doc.write(
            kind: "botSegments", id: "seg-1", op: .upsert,
            set: [
                "id": .string("seg-1"), "botId": .string("b1"), "chatId": .string("c1"),
                "seq": .int(1), "state": .string("open"), "reason": .string("first"), "openedAt": .int(1_000),
            ])
        store.project()
        XCTAssertFalse(devicesChanged.withLock { $0 }, "botSegments change must not invalidate devices")
        XCTAssertFalse(spacesChanged.withLock { $0 }, "botSegments change must not invalidate spaces")
        XCTAssertFalse(chatsChanged.withLock { $0 }, "botSegments change must not invalidate chats")
        XCTAssertFalse(sessionsChanged.withLock { $0 }, "botSegments change must not invalidate sessions")
        XCTAssertTrue(botRecordsChanged.withLock { $0 })
        XCTAssertEqual(onProjectCalls, 1)
        XCTAssertNotEqual(store.topicLeadVersion, initialLeadVersion)

        // 3. `keysChanged()` still forces `onProject` even when doc generations didn't move.
        store.keysChanged()
        XCTAssertEqual(onProjectCalls, 2)
    }

    // MARK: - Pillar 3: Focus state isolation & ActiveViewedChatBridge

    func testFocusedTopicChangeDoesNotInvalidateHomeOrNonTopicSidebarObservations() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let bot = try XCTUnwrap(model.bots.first)
        let data = try XCTUnwrap(model.data)
        let openTopics = data.allOpenTopics(of: bot.id)
        XCTAssertGreaterThanOrEqual(openTopics.count, 2, "Demo Atlas workspace should have multiple open topics")

        let nonTopicInvalidated = OSAllocatedUnfairLock(initialState: false)
        withObservationTracking {
            let tree = data.chatTree
            _ = model.allChats
            _ = model.bots
            _ = model.botRecords
            _ = data.boardNeedRows(bot, tree: tree)
            _ = data.openTopics(of: bot, primaryChat: nil, tree: tree)
        } onChange: {
            nonTopicInvalidated.withLock { $0 = true }
        }

        // Host ActiveViewedChatBridge and switch focused topic; bridge updates notifications
        // while non-topic Home/sidebar observations stay completely clean.
        let bridgeHost = try HostedWindow(
            ActiveViewedChatBridge(activeRoute: .bot(bot.id))
                .environment(model))
        defer { bridgeHost.close() }

        let targetChatId = openTopics[1].chatId
        model.focusedTopicChatByBot[bot.id] = targetChatId
        try await waitUntil("ActiveViewedChatBridge tracks switched topic") {
            model.notifications.currentChat == targetChatId
        }
        XCTAssertFalse(
            nonTopicInvalidated.withLock { $0 },
            "Switching focusedTopicChatByBot must not invalidate Home/non-topic sidebar reads")
    }

    // MARK: - Pillar 4: Open-topic preloading, eviction protection, releaseWindow, shared catalogs & text memos

    func testPreloadWorkspaceOpenTopicsHydratesSnapshotOnlyWithZeroSocketsAndEvictionProtection() async throws {
        let model = AppModel()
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

        // Seed 8 regular sessions on disk.
        var seq: UInt64 = 2
        var regularIds: [String] = []
        for ix in 1...8 {
            let id = chatId("reg-\(ix)")
            regularIds.append(id)
            try seedSnapshot(
                chatId: id, cursor: UInt64(ix),
                messages: [(id: "m-reg-\(ix)", role: .user, text: "Regular \(ix)")])
            let fields: [String: JSONValue] = [
                "id": .string(id), "deviceId": .string("mac-1"), "title": .string("Reg \(ix)"),
                "archived": .bool(false), "spaceId": .string("space-1"),
                "createdAt": .int(Int64(ix)), "lastMessageAt": .int(Int64(ix * 100)),
            ]
            rows.append(
                RegistryRow(
                    kind: "chats", id: id, seq: seq, deleted: false, delHlc: nil,
                    fields: fields, clocks: fields.mapValues { _ in "0001-000000-x" }))
            seq += 1
        }

        // Seed 1 workspace with 6 open parallel topics (soft cap is 5).
        let botId = "bot-preload"
        var topicIds: [String] = []
        for ix in 1...6 {
            let id = chatId("topic-\(ix)")
            topicIds.append(id)
            try seedSnapshot(
                chatId: id, cursor: UInt64(ix),
                messages: [(id: "m-top-\(ix)", role: .user, text: "Topic \(ix)")])
            let chatFields: [String: JSONValue] = [
                "id": .string(id), "deviceId": .string("mac-1"), "title": .string("Topic \(ix)"),
                "archived": .bool(false), "createdAt": .int(Int64(1000 + ix)),
                "lastMessageAt": .int(Int64(2000 + ix * 100)),
                "bot": .object(["botId": .string(botId), "kind": .string("chat")]),
            ]
            rows.append(
                RegistryRow(
                    kind: "chats", id: id, seq: seq, deleted: false, delHlc: nil,
                    fields: chatFields, clocks: chatFields.mapValues { _ in "0001-000000-x" }))
            seq += 1

            let segFields: [String: JSONValue] = [
                "id": .string(id), "botId": .string(botId), "chatId": .string(id),
                "seq": .int(Int64(ix)), "state": .string("open"), "reason": .string("owner"),
                "openedAt": .int(Int64(1000 + ix)), "lastAt": .int(Int64(2000 + ix * 100)),
            ]
            rows.append(
                RegistryRow(
                    kind: "botSegments", id: id, seq: seq, deleted: false, delHlc: nil,
                    fields: segFields, clocks: segFields.mapValues { _ in "0001-000000-x" }))
            seq += 1
        }

        let botFields: [String: JSONValue] = [
            "id": .string(botId), "name": .string("Preload Workspace"),
            "hostDeviceId": .string("mac-1"), "chatId": .string(topicIds[0]), "createdAt": .int(1),
        ]
        rows.append(
            RegistryRow(
                kind: "bots", id: botId, seq: seq, deleted: false, delHlc: nil,
                fields: botFields, clocks: botFields.mapValues { _ in "0001-000000-x" }))

        doc.applyState(seq: 1, full: true, gcFloor: 0, rows: rows)
        let workspace = WorkspaceStore(config: config, initialDocument: doc, transport: transport, clock: clock)
        workspace.onProject = { [weak model] in model?.reconsiderRooms() }
        model.workspace = workspace
        activeModels.append(model)

        // Preload regular sessions first (8 stores, 0 sockets).
        model.preloadSessions()
        XCTAssertEqual(model.sessionStores.count, AppModel.liveSessionLimit)
        XCTAssertTrue(allChatSockets().isEmpty)

        // Preload workspace open topics: warms up to openTopicsSoftCap (5), opens 0 sockets,
        // and trims back to liveSessionLimit while keeping all 5 active workspace topics warm.
        model.preloadWorkspaceOpenTopics(botId: botId)
        try await waitUntil("sessionStores trimmed to liveSessionLimit") {
            model.sessionStores.count <= AppModel.liveSessionLimit
        }
        let expectedWarmTopics = workspace.openTopics(
            of: try XCTUnwrap(workspace.bot(id: botId)), primaryChat: topicIds[0]
        )
        .prefix(openTopicsSoftCap).map(\.chatId)
        XCTAssertEqual(expectedWarmTopics.count, openTopicsSoftCap)
        for id in expectedWarmTopics {
            let store = try XCTUnwrap(model.sessionStores[id], "Active workspace open topic \(id) must stay protected")
            await store.waitForInitialProjection()
            XCTAssertTrue(store.isHydrated)
            XCTAssertEqual(store.entries.count, 1)
            XCTAssertFalse(store.wantsRoomConnection)
            XCTAssertFalse(store.hasRoomClient)
        }
        XCTAssertTrue(allChatSockets().isEmpty, "Open-topic preloading must open ZERO ChatRoom WebSockets")
    }

    func testSessionStoreReleaseWindowIsNoOpAtTailAndTrimsWhenPaged() {
        let store = SessionStore(chatId: "tail-noop", config: makeConfig(), offline: true)
        store.setEntries(BenchRunner.syntheticEntries(turns: 30))  // 60 entries, tail at 55
        XCTAssertEqual(store.entries.count, SessionStore.openMessages)
        XCTAssertEqual(store.windowRefreshCount, 0)

        // Hold and release without paging: already at tail -> zero refreshWindow() calls.
        store.holdWindow()
        store.releaseWindow()
        XCTAssertEqual(store.windowRefreshCount, 0, "releaseWindow() at tail must be a pure no-op")
        XCTAssertEqual(store.entries.count, SessionStore.openMessages)

        // Hold, page earlier, then release -> trims back to tail.
        store.holdWindow()
        store.loadEarlier()
        XCTAssertEqual(store.windowRefreshCount, 1)
        XCTAssertEqual(store.entries.count, SessionStore.openMessages + SessionStore.pageMessages)
        store.releaseWindow()
        XCTAssertEqual(store.windowRefreshCount, 2)
        XCTAssertEqual(store.entries.count, SessionStore.openMessages)
    }

    func testSharedHostCatalogsAndTranscriptBuilderCacheMemosReuseAndStayBounded() async {
        let model = AppModel()
        let cat1 = model.piCatalog(for: "mac-1")
        let cat2 = model.piCatalog(for: "mac-1")
        XCTAssertTrue(cat1 === cat2, "Same host must share one RemotePiCatalog")

        var fetches = 0
        await cat1.load(deviceId: "mac-1") { _ in
            fetches += 1
            return HarnessCatalog.demoModels
        }
        XCTAssertEqual(fetches, 1)
        XCTAssertEqual(cat1.models(for: "mac-1"), HarnessCatalog.demoModels)

        // Second non-forced load on same host is a pure no-op (0 RPCs, no loading flash).
        var loadingSawTrue = false
        withObservationTracking {
            _ = cat1.loading
        } onChange: {
            loadingSawTrue = true
        }
        await cat1.load(deviceId: "mac-1") { _ in
            fetches += 1
            return HarnessCatalog.demoModels
        }
        XCTAssertEqual(fetches, 1)
        XCTAssertFalse(loadingSawTrue)

        // Background refresh keeps existing models visible without flipping loading = true.
        await cat1.load(deviceId: "mac-1", refresh: true) { _ in
            fetches += 1
            throw RelayError.timeout
        }
        XCTAssertEqual(fetches, 2)
        XCTAssertFalse(cat1.loading)
        XCTAssertNil(cat1.error)
        XCTAssertEqual(cat1.models(for: "mac-1"), HarnessCatalog.demoModels)

        let cmd1 = model.commandCatalog(for: "mac-1", harness: "pi")
        let cmd2 = model.commandCatalog(for: "mac-1", harness: "pi")
        XCTAssertTrue(cmd1 === cmd2)
        model.resetCatalogCaches()
        XCTAssertFalse(model.piCatalog(for: "mac-1") === cat1)
        XCTAssertFalse(model.commandCatalog(for: "mac-1", harness: "pi") === cmd1)

        // Store-owned TranscriptBuilderCache text memos survive remounts and stay bounded.
        let cache = TranscriptBuilderCache()
        let blocks = MarkdownParser.parse("Hello **world** with `code`.").map(\.block)
        let proseA = cache.proseMemo(for: "row-1")
        _ = proseA.resolve(blocks: blocks, muted: false)
        let proseB = cache.proseMemo(for: "row-1")
        XCTAssertTrue(proseA === proseB)
        _ = proseB.resolve(blocks: blocks, muted: false)
        XCTAssertEqual(proseB.builds, 1)

        let bubbleA = cache.userBubbleMemo(for: "user-1")
        _ = bubbleA.resolve("Check @session")
        let bubbleB = cache.userBubbleMemo(for: "user-1")
        XCTAssertTrue(bubbleA === bubbleB)
        _ = bubbleB.resolve("Check @session")
        XCTAssertEqual(bubbleB.builds, 1)

        for ix in 0..<(TranscriptBuilderCache.maxTextMemoEntries + 30) {
            _ = cache.proseMemo(for: "p-\(ix)")
            _ = cache.userBubbleMemo(for: "u-\(ix)")
        }
        XCTAssertLessThanOrEqual(cache.proseMemoCount, TranscriptBuilderCache.maxTextMemoEntries)
        XCTAssertLessThanOrEqual(cache.userBubbleMemoCount, TranscriptBuilderCache.maxTextMemoEntries)
    }

    func testSessionScrollCoordinatorIsolatesScrollStatesAndCarriesInsetBoundary() {
        let coordinator = SessionScrollCoordinator()
        coordinator.updateInsetTop(740)
        coordinator.setStatusRowTrailing(true)

        let (scrollA, mountA1) = coordinator.activeTranscript(for: "topic-a")
        XCTAssertEqual(scrollA.insetTopGlobalY, 740)
        XCTAssertEqual(scrollA.insetTopChangedAt, 0, "Carried inset must not trigger 120ms movement delay")
        XCTAssertTrue(scrollA.statusRowTrailing)
        scrollA.pinned = false
        scrollA.visibleRowIds = ["entry-42"]

        // Re-reading the active topic preserves both ScrollState and MountID.
        let (scrollAAgain, mountA1Again) = coordinator.activeTranscript(for: "topic-a")
        XCTAssertTrue(scrollAAgain === scrollA)
        XCTAssertEqual(mountA1Again, mountA1)

        let (scrollB, mountB) = coordinator.activeTranscript(for: "topic-b")
        XCTAssertFalse(scrollA === scrollB)
        XCTAssertNotEqual(mountB, mountA1)
        XCTAssertEqual(scrollB.insetTopGlobalY, 740)
        XCTAssertEqual(scrollB.insetTopChangedAt, 0)
        XCTAssertTrue(scrollB.pinned)

        // Saving outgoing topic A retrieves scrollA cleanly without disturbing scrollB.
        let savedA = coordinator.takeStateForSaving(chatId: "topic-a")
        XCTAssertTrue(savedA === scrollA)
        XCTAssertEqual(savedA?.visibleRowIds, ["entry-42"])
        XCTAssertNil(coordinator.takeStateForSaving(chatId: "topic-a"))

        // Returning A -> B -> A allocates a strictly new MountID so SwiftUI never
        // revives a still-departing TranscriptView(A) with an unwired ScrollState.
        let (scrollA2, mountA2) = coordinator.activeTranscript(for: "topic-a")
        XCTAssertFalse(scrollA2 === scrollA)
        XCTAssertNotEqual(mountA2, mountA1)
        XCTAssertEqual(mountA2.chatId, "topic-a")
    }

    func testSameWorkspaceTopicSwitchReusesSessionShellComposerAndDuoVerticalRail() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let bot = try XCTUnwrap(model.bots.first)
        let data = try XCTUnwrap(model.data)
        let openTopics = data.allOpenTopics(of: bot.id)
        XCTAssertGreaterThanOrEqual(openTopics.count, 2)
        let topic1 = openTopics[0].chatId
        let topic2 = openTopics[1].chatId
        model.focusedTopicChatByBot[bot.id] = topic1
        model.topicDrafts[topic1] = "Draft for topic one"
        model.topicDrafts[topic2] = "Draft for topic two"

        let shell = TabletShellController()
        shell.update(usableWidth: 883)
        let railHost = DuoVerticalRailHost()
        let duoMetrics = DuoVerticalRailMetrics(
            edge: .trailing,
            laneWidth: 63,
            centerFromEdge: 31.5,
            contentTopY: 160)

        let store1 = try XCTUnwrap(model.demo?.sessionStore(for: topic1))
        let store2 = try XCTUnwrap(model.demo?.sessionStore(for: topic2))
        store1.hasRevealed = false
        store2.hasRevealed = false

        let hosted = try HostedWindow(
            BotTopicSwitchFixture(
                botId: bot.id, model: model, shell: shell, railHost: railHost, duoMetrics: duoMetrics),
            frame: CGRect(x: 0, y: 0, width: 883, height: 669))
        defer { hosted.close() }

        try await waitUntil("initial topic mounted with ComposerUITextView and Duo rail") {
            model.onScreenSessions[topic1] == 1
                && store1.hasRevealed
                && railHost.owner == "bot:\(bot.id)"
                && firstSubview(ComposerUITextView.self, in: hosted.window) != nil
        }
        let initialTextView = try XCTUnwrap(firstSubview(ComposerUITextView.self, in: hosted.window))
        let initialTextViewId = ObjectIdentifier(initialTextView)
        let initialEditorID = initialTextView.accessibilityIdentifier
        try await waitUntil("topic1 draft restored in composer") {
            initialTextView.text == "Draft for topic one"
        }
        let initialPresentCount = railHost.presentCount
        let initialWithdrawCount = railHost.withdrawCount

        // Switch to topic 2 inside the same workspace.
        model.selectWorkspaceTopic(botId: bot.id, chatId: topic2)
        try await waitUntil("topic2 settled with balanced session tracking and restored draft") {
            model.onScreenSessions[topic2] == 1
                && model.onScreenSessions[topic1] == nil
                && store2.hasRevealed
                && firstSubview(ComposerUITextView.self, in: hosted.window)?.text == "Draft for topic two"
        }
        let textViewAfterSwitch = try XCTUnwrap(firstSubview(ComposerUITextView.self, in: hosted.window))
        XCTAssertEqual(
            textViewAfterSwitch.accessibilityIdentifier, initialEditorID,
            "ComposerShell @State editorID must survive parallel topic switch")
        XCTAssertEqual(
            ObjectIdentifier(textViewAfterSwitch), initialTextViewId,
            "Switching parallel topics must reuse ComposerUITextView without tearing down SessionView/ComposerView")
        XCTAssertEqual(railHost.presentCount, initialPresentCount, "Duo vertical rail must not re-present")
        XCTAssertEqual(railHost.withdrawCount, initialWithdrawCount, "Duo vertical rail must not withdraw")
        XCTAssertEqual(model.topicDrafts[topic1], "Draft for topic one")

        // Switch back to topic 1: draft restored, same ComposerUITextView, zero rail churn.
        store1.hasRevealed = false
        model.selectWorkspaceTopic(botId: bot.id, chatId: topic1)
        try await waitUntil(
            "topic1 restored with draft and balanced tracking (onScreen=\(model.onScreenSessions), focused=\(model.focusedTopicChatByBot[bot.id] ?? "nil"), store1Revealed=\(store1.hasRevealed), editorText=\(String(describing: firstSubview(ComposerUITextView.self, in: hosted.window)?.text)))"
        ) {
            model.onScreenSessions[topic1] == 1
                && model.onScreenSessions[topic2] == nil
                && store1.hasRevealed
                && firstSubview(ComposerUITextView.self, in: hosted.window)?.text == "Draft for topic one"
        }
        let textViewAfterReturn = try XCTUnwrap(firstSubview(ComposerUITextView.self, in: hosted.window))
        XCTAssertEqual(ObjectIdentifier(textViewAfterReturn), initialTextViewId)
        XCTAssertEqual(railHost.presentCount, initialPresentCount)
        XCTAssertEqual(railHost.withdrawCount, initialWithdrawCount)
    }

    // MARK: - Pillar 5 + Realistic 55-Archived-Topic Simulator Benchmark

    func testWarmTopicSwitchBenchmarkWith55ArchivedTopics220DecisionsAnd5OpenTopics() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let demo = try XCTUnwrap(model.demo)

        let botId = "bot-bench"
        let (segments, decisions, openIds) = try makeHeavyTopicFixture(
            botId: botId, archivedCount: 55, decisionsPerArchived: 4, openCount: 5)
        let now = nowMs()
        let bot = Bot(
            id: botId, name: "Bench Workspace", hostDeviceId: "dev-mac",
            chatId: openIds[0], createdAt: now - 86_400_000)

        var newChats: [Chat] = []
        for (ix, id) in openIds.enumerated() {
            let chat = Chat(
                id: id, deviceId: "dev-mac", title: "Open Topic \(ix + 1)",
                archived: false, cwd: "/tmp/bench", branch: nil,
                config: ChatConfig(
                    harness: "pi", model: HarnessCatalog.demoModels.first?.id, reasoning: nil,
                    sandbox: "workspace-write"),
                lastMessageAt: now - Int64((5 - ix) * 10_000),
                createdAt: now - Int64((5 - ix) * 60_000),
                spaceId: nil,
                lastSeenAt: now,
                bot: BotChatMarker(botId: botId, origin: .owner, thread: .main))
            newChats.append(chat)
            // Topic 0 has 2 messages (<= openMessages so all 55 archived topic cards sit in TopicLead on frame 0!).
            // Topics 1..4 have 12 messages (24 entries -> exercises warm tail window + markdown prose).
            let turns = ix == 0 ? 1 : 6
            let store = demo.sessionStore(for: id)
            var entries: [MessageEntry] = []
            for t in 0..<turns {
                entries.append(
                    MessageEntry(
                        id: "\(id)-u\(t)", role: .user,
                        parts: [.text(id: "p0", text: "Question \(t) on topic \(ix + 1) about virtualized switching.")],
                        createdAt: now - Int64((turns - t) * 2_000), deviceId: "dev-mac", status: .complete))
                entries.append(
                    MessageEntry(
                        id: "\(id)-a\(t)", role: .assistant,
                        parts: [
                            .text(
                                id: "p0",
                                text:
                                    "Answer \(t) for topic \(ix + 1): **virtualized** `LazyVStack` rows and store-owned `NSAttributedString` caches keep topic transitions crisp."
                            )
                        ],
                        createdAt: now - Int64((turns - t) * 2_000 - 500), deviceId: "dev-mac", status: .complete))
            }
            store.setEntries(entries)
        }

        demo.bots.append(bot)
        demo.chats.append(contentsOf: newChats)
        var records = demo.botRecords
        records.segments.append(contentsOf: segments)
        records.decisions.append(contentsOf: decisions)
        demo.botRecords = records

        model.focusedTopicChatByBot[botId] = openIds[0]
        model.preloadWorkspaceOpenTopics(botId: botId)

        let shell = TabletShellController()
        shell.update(usableWidth: 883)
        let railHost = DuoVerticalRailHost()
        let duoMetrics = DuoVerticalRailMetrics.none

        let abstractBuildsBefore = TopicAbstractCache.shared.builds
        let store0 = demo.sessionStore(for: openIds[0])
        store0.hasRevealed = false

        let hosted = try HostedWindow(
            BotTopicSwitchFixture(
                botId: botId, model: model, shell: shell, railHost: railHost, duoMetrics: duoMetrics),
            frame: CGRect(x: 0, y: 0, width: 393, height: 852))
        defer { hosted.close() }

        try await waitUntil("initial 2-message topic with 55 archived cards settles") {
            store0.hasRevealed
        }
        await nextFrames(4)

        // Pillar 1 virtualization proof: on a 2-message topic with 55 archived cards above it,
        // LazyVStack must NOT materialize and measure all 55 cards on open.
        let abstractBuildsAfterInitial = TopicAbstractCache.shared.builds - abstractBuildsBefore
        XCTAssertLessThan(
            abstractBuildsAfterInitial, 25,
            "LazyVStack virtualization must avoid eager TextKit measurement of all 55 archived cards (measured \(abstractBuildsAfterInitial))"
        )

        // Measure 10 warm topic switches across all 5 open topics (including back onto the 2-msg 55-card topic!).
        let switchSequence = [1, 2, 3, 4, 0, 1, 2, 3, 4, 0]
        var syncStallsMs: [Double] = []
        var revealLatenciesMs: [Double] = []
        let buildsBeforeLoop = TopicAbstractCache.shared.builds

        for targetIndex in switchSequence {
            let targetId = openIds[targetIndex]
            let targetStore = demo.sessionStore(for: targetId)
            targetStore.hasRevealed = false

            let t0 = CFAbsoluteTimeGetCurrent()
            model.selectWorkspaceTopic(botId: botId, chatId: targetId)
            let syncMs = (CFAbsoluteTimeGetCurrent() - t0) * 1000.0
            syncStallsMs.append(syncMs)

            try await waitUntil("topic \(targetIndex) warm reveal") {
                targetStore.hasRevealed
            }
            let revealMs = (CFAbsoluteTimeGetCurrent() - t0) * 1000.0
            revealLatenciesMs.append(revealMs)
        }
        await nextFrames(4)

        let extraAbstractBuildsDuringSwitches = TopicAbstractCache.shared.builds - buildsBeforeLoop
        let sortedSync = syncStallsMs.sorted()
        let sortedReveal = revealLatenciesMs.sorted()
        let medianSync = sortedSync[sortedSync.count / 2]
        let maxSync = sortedSync.last ?? 0
        let medianReveal = sortedReveal[sortedReveal.count / 2]
        let p95Reveal = sortedReveal[min(sortedReveal.count - 1, Int(Double(sortedReveal.count) * 0.95))]
        let maxReveal = sortedReveal.last ?? 0

        let perSwitchDetail = zip(switchSequence, revealLatenciesMs)
            .map { String(format: "t%d=%.1fms", $0, $1) }
            .joined(separator: " ")
        print(
            String(
                format:
                    "[TopicSwitchBenchmark] 55 archived / 220 decisions / 5 open topics | "
                    + "initialAbstractBuilds=%d/55 switchAbstractBuilds=%d | "
                    + "syncDispatch median=%.2fms max=%.2fms | "
                    + "warmReveal median=%.1fms p95=%.1fms max=%.1fms | [%@]",
                abstractBuildsAfterInitial, extraAbstractBuildsDuringSwitches,
                medianSync, maxSync, medianReveal, p95Reveal, maxReveal, perSwitchDetail))

        XCTAssertLessThan(medianSync, 25.0, "Synchronous topic switch dispatch should be < 25ms")
        XCTAssertLessThan(medianReveal, 500.0, "Warm topic reveal median should stay fast even on a loaded simulator")
        XCTAssertLessThan(
            extraAbstractBuildsDuringSwitches, 15,
            "Cached abstracts + virtualization should keep switch TextKit rebuilds tiny")
    }

    func testAmbientScrollIsGatedWhileTranscriptIsUnsettled() async throws {
        let model = AppModel()
        model.enterDemoMode()
        let chat = try XCTUnwrap(model.chat(id: "chat-atlas"))
        let store = try XCTUnwrap(model.sessionStore(for: chat))
        store.hasRevealed = false
        let shell = TabletShellController()
        let scroll = ScrollState()
        // Keep transcript unsettled initially by holding keyboardTransitioning = true.
        scroll.keyboardTransitioning = true
        let initialAmbientY = shell.ambientScroll.scrollY

        let hosted = try HostedWindow(
            TranscriptView(store: store, chatId: chat.id, scroll: scroll)
                .environment(model)
                .environment(\.tabletShell, shell))
        defer { hosted.close() }

        await nextFrames(6)
        XCTAssertFalse(store.hasRevealed, "Should remain unsettled while keyboardTransitioning blocks settle")
        XCTAssertEqual(
            shell.ambientScroll.scrollY, initialAmbientY, accuracy: 0.01,
            "ambientScroll must not jitter while TranscriptView is still unsettled")

        // Releasing keyboardTransitioning lets TranscriptView settle cleanly with 0 pin-guard trips.
        scroll.keyboardTransitioning = false
        try await waitUntil("transcript settles after keyboard transition clears") {
            store.hasRevealed
        }
        await nextFrames(6)
        XCTAssertEqual(scroll.pinGuard.trippedCount, 0)
    }
}

/// Host harness mounting `BotView` with realistic tablet/Duo environment values.
private struct BotTopicSwitchFixture: View {
    let botId: String
    let model: AppModel
    let shell: TabletShellController
    let railHost: DuoVerticalRailHost
    let duoMetrics: DuoVerticalRailMetrics
    @State private var path: [Route]

    init(
        botId: String,
        model: AppModel,
        shell: TabletShellController,
        railHost: DuoVerticalRailHost,
        duoMetrics: DuoVerticalRailMetrics
    ) {
        self.botId = botId
        self.model = model
        self.shell = shell
        self.railHost = railHost
        self.duoMetrics = duoMetrics
        _path = State(initialValue: [.bot(botId)])
    }

    var body: some View {
        BotView(botId: botId, path: $path)
            .environment(model)
            .environment(\.tabletShell, shell)
            .environment(\.adaptiveShellTier, .twoColumn)
            .environment(\.duoVerticalRail, duoMetrics)
            .environment(\.duoVerticalRailHost, railHost)
    }
}
