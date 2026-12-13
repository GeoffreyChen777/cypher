import XCTest
import Loro
@testable import Cypher

final class SubagentsTests: XCTestCase {
    private let now: Int64 = 100_000

    private func parent(_ id: String = "parent") -> Chat {
        Chat(
            id: id, deviceId: "host", title: nil, archived: false, cwd: "/project",
            branch: "main", checkoutId: nil,
            config: ChatConfig(harness: "pi", model: "provider/model", reasoning: nil, sandbox: nil),
            lastMessagePreview: nil, lastMessageAt: nil, createdAt: 1, spaceId: "project", lastSeenAt: nil)
    }

    private func child(_ id: String = "child") -> Chat {
        var chat = parent(id)
        chat.child = ChildChat(
            parentChatId: "parent", parentRunId: "run", agent: "planner",
            task: "Plan", mode: .async, toolCallId: "tool")
        return chat
    }

    private func makeRun(
        status: SubagentRunStatus = .running, mode: SubagentMode = .async,
        updated: Int64 = 100_000
    ) -> SubagentRun {
        SubagentRun(
            runId: "run", toolCallId: "tool", agent: "planner", model: "provider/model",
            task: "Plan", mode: mode, status: status, progress: "Progress",
            startedAt: 10, updatedAt: updated, childChatId: "child")
    }

    private func message(
        async: Bool, resolved: Bool, error: Bool = false,
        status: MessageStatus = .complete
    ) -> MessageEntry {
        var call = RenderToolCall(tag: "unknown", fields: ["name": "subagent"])
        call.subagent = SubagentCallMetadata(agent: "planner", task: "Plan", isAsync: async)
        return MessageEntry(
            id: "message", role: .assistant,
            parts: [.tool(id: "tool", call: call, isError: error, resolved: resolved)],
            createdAt: 20, deviceId: "host", status: status)
    }

    private func aggregate(
        _ messages: [MessageEntry] = [], runs: [SubagentRun] = [],
        children: [Chat] = [], sessions: [String: SessionRow] = [:]
    ) -> [SubagentPanelEntry] {
        SubagentProjection.aggregate(
            parent: parent(), transcript: messages, snapshot: runs,
            chats: children, sessions: sessions, now: now)
    }

    func testWireSnapshotMatchesRustCamelCaseAndSkipsMalformedRuns() throws {
        let value = try JSONDecoder().decode(
            JSONValue.self,
            from: Data(
                """
                [
                  {"runId":"run","toolCallId":"tool","agent":"planner","model":"provider/model","task":"Plan",
                   "mode":"async","status":"running","progress":"ok","startedAt":10,"updatedAt":100000,"childChatId":"child"},
                  {"runId":"broken","mode":"future"},
                  {"runId":"run","agent":"duplicate","task":"","mode":"sync","status":"done","startedAt":1,"updatedAt":1}
                ]
                """.utf8))
        let runs = SubagentProjection.snapshot(value)
        XCTAssertEqual(runs.count, 1)
        XCTAssertEqual(runs.first?.childChatId, "child")
        XCTAssertEqual(runs.first?.status, .running)
        XCTAssertTrue(SubagentProjection.snapshot(nil).isEmpty)
    }

    /// protocol/vectors/subagent-status-v1.json: every snapshot of the shared board, which both
    /// runtimes publish since Pi's subagents moved onto the Cypher tool (D5,
    /// docs/design/runtimes.md §15.15), projects run for run, `childChatId` included, so the
    /// inspector opens each child chat.
    func testTheSharedBoardsSnapshotsProjectRunForRun() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/subagent-status-v1.json")
        let root = try JSONDecoder().decode(JSONValue.self, from: Data(contentsOf: url))
        guard case .object(let fields) = root, case .array(let rows)? = fields["snapshots"] else {
            return XCTFail("snapshots")
        }
        var linked = 0
        var checked = 0
        for row in rows {
            guard case .object(let row) = row, case .string(let name)? = row["name"],
                case .array(let expected)? = row["runs"]
            else { continue }
            let runs = SubagentProjection.snapshot(.array(expected))
            XCTAssertEqual(runs.count, expected.count, name)
            for (run, value) in zip(runs, expected) {
                guard case .object(let wire) = value else { return XCTFail(name) }
                XCTAssertEqual(.string(run.runId), wire["runId"], name)
                XCTAssertEqual(run.childChatId.map(JSONValue.string), wire["childChatId"], name)
                XCTAssertEqual(run.toolCallId.map(JSONValue.string), wire["toolCallId"], name)
                XCTAssertEqual(.string(run.status.rawValue), wire["status"], name)
                XCTAssertEqual(run.progress.map(JSONValue.string), wire["progress"], name)
                if run.childChatId != nil { linked += 1 }
            }
            checked += 1
        }
        XCTAssertGreaterThanOrEqual(checked, 9)
        XCTAssertGreaterThan(linked, 0)
    }

    func testChildWireIgnoresProfileWithoutRequiringIt() throws {
        let value = try JSONDecoder().decode(
            JSONValue.self,
            from: Data(
                """
                {"parentChatId":"parent","parentRunId":"run","agent":"planner","task":"Plan","mode":"async",
                 "toolCallId":"tool","profile":{"systemPrompt":"not part of the inspector"}}
                """.utf8))
        let relation = SubagentProjection.decode(value, as: ChildChat.self)
        XCTAssertEqual(relation, child().child)
        XCTAssertTrue(child().isChild)
        XCTAssertFalse(parent().isChild)
    }

    func testAsyncAcknowledgementIsNotDoneOrRunning() {
        XCTAssertTrue(aggregate([message(async: true, resolved: true)]).isEmpty)
        XCTAssertEqual(aggregate([message(async: true, resolved: true, error: true)]).first?.status, .error)
    }

    func testUnresolvedOnlyStartsWhileAssistantStillStreams() {
        XCTAssertEqual(aggregate([message(async: false, resolved: false, status: .streaming)]).first?.status, .starting)
        XCTAssertTrue(aggregate([message(async: false, resolved: false)]).isEmpty)
        XCTAssertTrue(aggregate([message(async: true, resolved: false, status: .aborted)]).isEmpty)
    }

    func testSyncTerminalTruthWinsOverRunningSnapshot() {
        let entries = aggregate([message(async: false, resolved: true)], runs: [makeRun(mode: .sync)])
        XCTAssertEqual(entries.count, 1)
        XCTAssertEqual(entries[0].status, .done)
        XCTAssertEqual(entries[0].model, "provider/model")
        XCTAssertEqual(entries[0].progress, "Progress")
        XCTAssertEqual(entries[0].id, "run")
    }

    func testAsyncSnapshotWinsAndDisappearingSnapshotNeverResurrectsAck() {
        let doc = [message(async: true, resolved: true)]
        XCTAssertEqual(aggregate(doc, runs: [makeRun()]).first?.status, .running)
        XCTAssertEqual(aggregate(doc, runs: [makeRun(status: .error)]).first?.status, .error)
        XCTAssertTrue(aggregate(doc).isEmpty)
    }

    func testStalenessBoundaryAndCountsAreDistinct() {
        XCTAssertEqual(aggregate(runs: [makeRun(updated: now - 45_000)]).first?.status, .running)
        let entries = aggregate(runs: [makeRun(updated: now - 45_001)])
        XCTAssertEqual(entries.first?.status, .stale)
        let counts = SubagentProjection.counts(entries)
        XCTAssertEqual(counts.running, 0)
        XCTAssertEqual(counts.stale, 1)
        XCTAssertEqual(counts.done, 0)
        XCTAssertEqual(counts.total, 1)
        XCTAssertEqual(SubagentProjection.snapshotStatus(makeRun(updated: Int64.min), now: Int64.max), .stale)
    }

    func testDurableChildSurvivesEmptySnapshotAndLinksDocByToolId() {
        let sessions = [
            "child": SessionRow(
                chatId: "child", deviceId: "host",
                status: .idle, startedAt: nil, updatedAt: now)
        ]
        let entries = aggregate([message(async: false, resolved: true)], children: [child()], sessions: sessions)
        XCTAssertEqual(entries.count, 1)
        XCTAssertEqual(entries[0].childChatId, "child")
        XCTAssertEqual(entries[0].id, "run")
        XCTAssertEqual(entries[0].status, .done)
        XCTAssertEqual(aggregate(children: [child()], sessions: sessions).first?.status, .done)
    }

    func testChildSessionOwnStatusOverridesParentAndAwaitingInputIsLive() {
        for status in [SessionStatus.working, .awaitingInput, .errored, .idle] {
            let expected: SubagentPanelStatus = status == .errored ? .error : status == .idle ? .done : .running
            let entries = aggregate(
                runs: [makeRun(status: .done)], children: [child()],
                sessions: [
                    "child": SessionRow(
                        chatId: "child", deviceId: "host", status: status,
                        startedAt: nil, updatedAt: now)
                ])
            XCTAssertEqual(entries.first?.status, expected)
        }
        XCTAssertEqual(aggregate(children: [child()]).first?.status, .starting)
    }

    func testNavigationRequiresDurableSameParentAndDeviceRelation() {
        let entry = aggregate(runs: [makeRun()])[0]
        XCTAssertNil(SubagentProjection.navigableChild(entry, parent: parent(), chats: []))
        XCTAssertNotNil(SubagentProjection.navigableChild(entry, parent: parent(), chats: [child()]))
        var foreign = child()
        foreign.deviceId = "other-host"
        XCTAssertNil(SubagentProjection.navigableChild(entry, parent: parent(), chats: [foreign]))
        foreign = child()
        foreign.child?.parentChatId = "other-parent"
        XCTAssertNil(SubagentProjection.navigableChild(entry, parent: parent(), chats: [foreign]))
        XCTAssertTrue(aggregate(children: [foreign]).isEmpty)
    }

    func testDuplicateSnapshotsAreNotDoubleCounted() {
        XCTAssertEqual(aggregate(runs: [makeRun(), makeRun()]).count, 1)
    }

    func testMessageModeWithoutToolPartAndOrdering() {
        var messageRun = makeRun()
        messageRun.runId = "message-run"
        messageRun.toolCallId = nil
        messageRun.mode = .message
        messageRun.childChatId = nil
        let entries = aggregate(runs: [makeRun(status: .done), messageRun])
        XCTAssertEqual(entries.count, 2)
        XCTAssertEqual(entries.first?.id, "message-run")
        XCTAssertEqual(SubagentProjection.counts(entries).done, 1)
    }

    func testProgressIsBounded() {
        let progress = (0..<20).map { "line \($0)" }.joined(separator: "\n")
        XCTAssertEqual(SubagentProjection.boundedProgress(progress)?.components(separatedBy: "\n").count, 8)
        XCTAssertEqual(SubagentProjection.boundedProgress(String(repeating: "a", count: 9000))?.count, 4096)
    }

    func testNestedNavigationAndReturningToParentReuseStack() {
        let root: [Route] = [.space("project"), .chat("parent")]
        let child = SessionNavigation.opening("child", in: root)
        let grandchild = SessionNavigation.opening("grandchild", in: child)
        XCTAssertEqual(grandchild, root + [.chat("child"), .chat("grandchild")])
        XCTAssertEqual(SessionNavigation.opening("parent", in: grandchild), root)
        XCTAssertEqual(SessionNavigation.opening("child", in: child), child)
    }

    func testNotificationTapDoesNotRebuildASpaceParentChatStack() {
        // The crashing assignment was `path = [.space, .parent, .chat]` even
        // when `.chat` was already on screen. Notification open may only
        // pop-to-existing or append that one chat.
        XCTAssertEqual(SessionNavigation.openingNotification("chat", in: []), [.chat("chat")])
        XCTAssertEqual(
            SessionNavigation.openingNotification("chat", in: [.chat("chat")]),
            [.chat("chat")])
        XCTAssertEqual(
            SessionNavigation.openingNotification("chat", in: [.space("project"), .chat("chat")]),
            [.space("project"), .chat("chat")]
        )
        XCTAssertEqual(
            SessionNavigation.openingNotification("child", in: [.chat("parent")]),
            [.chat("parent"), .chat("child")]
        )
        XCTAssertFalse(
            SessionNavigation.openingNotification("chat", in: [.chat("chat")])
                .contains(.space("project"))
        )
    }

    func testSplitLayoutNotificationSelectsTheChat() {
        // iPad: `path.first` is the sidebar's selection. A chat elsewhere
        // becomes the new selection; one already in the detail stack is
        // popped to, as on the phone.
        XCTAssertEqual(
            SessionNavigation.openingNotification("chat", in: [.chat("other")], split: true),
            [.chat("chat")])
        XCTAssertEqual(
            SessionNavigation.openingNotification("chat", in: [.space("project"), .chat("other")], split: true),
            [.chat("chat")])
        XCTAssertEqual(
            SessionNavigation.openingNotification(
                "parent", in: [.chat("parent"), .chat("child")], split: true),
            [.chat("parent")])
        XCTAssertEqual(
            SessionNavigation.openingNotification("chat", in: [], split: true),
            [.chat("chat")])
    }

    @MainActor
    func testWorkspaceProjectsChildrenAndSnapshotsWithoutPollutingRootLists() throws {
        let doc = RegistryDoc(deviceId: "ios-test")
        doc.write(
            kind: "spaces", id: "project", op: .upsert,
            set: [
                "deviceId": .string("host"), "path": .string("/project"),
            ])
        doc.write(
            kind: "chats", id: "parent", op: .upsert,
            set: [
                "deviceId": .string("host"), "spaceId": .string("project"),
            ])
        let relation: JSONValue = .object([
            "parentChatId": .string("parent"), "parentRunId": .string("run"),
            "agent": .string("planner"), "task": .string("Plan"), "mode": .string("async"),
            "toolCallId": .string("tool"), "profile": .object(["systemPrompt": .string("keep")]),
        ])
        doc.write(
            kind: "chats", id: "child", op: .upsert,
            set: [
                "deviceId": .string("host"), "spaceId": .string("project"), "child": relation,
            ])
        doc.write(
            kind: "chats", id: "broken", op: .upsert,
            set: [
                "deviceId": .string("host"), "spaceId": .string("project"), "child": .object([:]),
            ])
        let runs = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode([makeRun()]))
        doc.write(
            kind: "sessions", id: "parent", op: .upsert,
            set: [
                "chatId": .string("parent"), "deviceId": .string("host"),
                "status": .string("working"), "updatedAt": .int(now), "subagents": runs,
            ])
        let config = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
            userId: "test", orgId: "test", deviceId: "ios-test", deviceName: "Test")
        // Never start the store: no network, no disk, no Runtime/LLM.
        let store = WorkspaceStore(config: config, initialDocument: doc)
        XCTAssertEqual(store.chats(in: "project").map(\.id), ["parent"])
        XCTAssertEqual(store.overviewChats.map(\.id), ["parent"])
        XCTAssertNotNil(store.chats.first { $0.id == "child" })
        XCTAssertNil(store.chats.first { $0.id == "broken" })
        XCTAssertEqual(store.sessions["parent"]?.subagents.first?.runId, "run")
        store.setArchived(chatId: "child", archived: true)
        XCTAssertTrue(store.archivedChats(in: "project").isEmpty)
        store.setChatConfig(
            chatId: "child",
            config: ChatConfig(
                harness: "pi", model: "provider/new", reasoning: "high", sandbox: nil))
        XCTAssertEqual(
            doc.overlayRow(kind: "chats", id: "child")?.fields["child"], relation,
            "Editing run config must never rewrite the persisted child profile")
    }

    func testRealDocDecoderRetainsOnlySubagentDisplayMetadata() throws {
        let doc = LoroDoc()
        let message = try doc.getList(id: "messages").pushContainer(child: LoroMap())
        try message.insert(key: "id", v: "m")
        try message.insert(key: "role", v: "assistant")
        try message.insert(key: "status", v: "streaming")
        try message.insert(
            key: "parts",
            v: LoroValue.fromJSON([
                [
                    "id": "tool", "kind": "tool", "progress": "Checking…",
                    "call": [
                        "kind": "unknown", "name": "subagent",
                        "input": ["agent": "planner", "task": "Plan", "async": true, "privateField": "not displayed"],
                    ],
                ]
            ]))
        doc.commit()
        let entries = try XCTUnwrap(SessionStore.decodeEntries(from: doc))
        guard case .tool(_, let call, _, _) = entries[0].parts[0] else { return XCTFail("tool missing") }
        XCTAssertEqual(call.subagent?.agent, "planner")
        XCTAssertEqual(call.subagent?.isAsync, true)
        XCTAssertNil(call.fields["input"])
        XCTAssertEqual(aggregate(entries).first?.progress, "Checking…")
    }

    /// One settled subagent is singular (audit A14b), by the tool catalogue's
    /// `subagent` group words, as on the desktop's trigger.
    func testTheSettledCountAgreesInNumber() {
        XCTAssertEqual(SubagentCounts(done: 1).compact, "1 subagent")
        XCTAssertEqual(SubagentCounts(done: 3).compact, "3 subagents")
    }

    /// protocol/vectors/subagent-pill-v1.json, which the desktop's
    /// `trigger_label_follows_the_shared_pill_cases` runs too (round 6 N2).
    func testThePillFollowsTheSharedCases() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/subagent-pill-v1.json")
        let vector = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let cases = try XCTUnwrap(vector["cases"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(cases.count, 5)
        let leads: [String: SubagentPanelStatus] = [
            "running": .running, "starting": .starting, "stale": .stale, "failed": .error, "done": .done,
        ]
        for item in cases {
            let name = try XCTUnwrap(item["name"] as? String)
            let raw = try XCTUnwrap(item["counts"] as? [String: Int])
            let counts = SubagentCounts(
                running: raw["running"] ?? 0, starting: raw["starting"] ?? 0, stale: raw["stale"] ?? 0,
                done: raw["done"] ?? 0, failed: raw["failed"] ?? 0)
            XCTAssertEqual(counts.compact, item["label"] as? String, name)
            XCTAssertEqual(counts.lead, leads[item["lead"] as? String ?? ""], name)
        }
    }
}
