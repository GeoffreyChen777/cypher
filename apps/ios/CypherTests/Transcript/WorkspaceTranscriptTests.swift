// The workspace chat's transcript and words: tool chips read as what the
// workspace did (tool_chips.rs), a turn's summary counts its acts, plan
// cards follow their record's phase, held memory writes and routine posts
// become cards, session links open in-app, and the chat's own lines.

import XCTest
@testable import Cypher

@MainActor
final class WorkspaceTranscriptTests: XCTestCase {
    private func call(_ name: String, _ fields: [String: AnyHashable] = [:]) -> RenderToolCall {
        var all = fields
        all["name"] = name
        return RenderToolCall(tag: "unknown", fields: all)
    }

    // MARK: Chips

    func testWorkspaceToolChipsReadAsWhatTheyDid() {
        XCTAssertEqual(call("propose_plan").chipLabel, "Proposed a plan")
        XCTAssertEqual(call("propose_plan").chipDetail, "", "the doc drops the input")
        XCTAssertEqual(call("propose_plan", ["title": " Fix rounding "]).chipDetail, "Fix rounding")
        XCTAssertEqual(call("list_sessions").chipDetail, "all")
        XCTAssertEqual(call("list_sessions", ["status": "active", "since_hours": 6.0]).chipDetail, "active, last 6h")
        XCTAssertEqual(call("list_sessions", ["project": "cypher"]).chipDetail, "in cypher")
        XCTAssertEqual(call("session_activity").chipDetail, "last 24h", "a day by default")
        XCTAssertEqual(call("session_activity", ["since_hours": Int64(72)]).chipDetail, "last 3d")
        XCTAssertEqual(call("session_activity", ["since_hours": 1000.0]).chipDetail, "last 14d", "capped at two weeks")
        XCTAssertEqual(
            call("search_sessions", ["query": "flaky", "project": "cypher"]).chipDetail, "\"flaky\" in cypher")
        XCTAssertEqual(call("start_session", ["title": "Fix it"]).chipLabel, "Started session")
        XCTAssertEqual(call("list_schedule").chipLabel, "Checked routines", "the old name")
        XCTAssertEqual(call("ask_bot", ["bot": "Ledger"]).chipLabel, "Asked workspace")
        XCTAssertEqual(call("memory").chipLabel, "Memory", "no command kept")
        XCTAssertEqual(call("memory", ["command": "view", "path": "/project/testing.md"]).chipLabel, "Read memory")
        XCTAssertEqual(call("memory", ["command": "view", "path": "/project/testing.md"]).chipDetail, "testing.md")
        XCTAssertEqual(call("memory", ["command": "insert"]).chipLabel, "Updated memory")
        XCTAssertEqual(
            call("memory", ["command": "rename", "old_path": "/a.md", "new_path": "/b/c.md"]).chipDetail, "a.md → c.md")
        XCTAssertEqual(call("propose_plan").chipSymbol, "checklist")
        // Not a workspace tool: the ordinary chip.
        XCTAssertNil(call("bash_helper").botToolKind)
        XCTAssertNil(RenderToolCall(tag: "exec", fields: ["name": "propose_plan"]).botToolKind)
    }

    func testEveryWorkspaceToolHasACatalogueRow() {
        var kinds: Set<BotToolKind> = []
        for row in ToolCatalogue.shared.tools {
            for name in row.names ?? [] {
                let command = row.commands?.first
                guard let kind = BotToolKind(name: name, command: command) else { continue }
                kinds.insert(kind)
                var fields: [String: AnyHashable] = [:]
                if let command { fields["command"] = command }
                XCTAssertEqual(call(name, fields).toolDisplay.row, row.key, name)
                XCTAssertFalse(call(name, fields).chipLabel.isEmpty, name)
            }
        }
        XCTAssertEqual(kinds.count, BotToolKind.allCases.count, "every workspace tool is in the catalogue")
    }

    func testTurnSummariesLeadWithTheWorkspacesActs() {
        func item(_ id: String, _ call: RenderToolCall) -> ToolItem {
            ToolItem(id: id, call: call, isError: false, resolved: true)
        }
        XCTAssertEqual(
            toolGroupSummary([
                item("a", call("read_session")), item("b", call("propose_plan")), item("c", call("read_session")),
            ]),
            "Proposed a plan · read 2 sessions")
        XCTAssertEqual(
            toolGroupSummary([
                item("a", call("start_session")), item("b", call("start_session")),
                item("c", call("create_worktree")), item("d", call("update_step")),
            ]),
            "Created a worktree · started 2 sessions · updated a step")
        XCTAssertEqual(
            toolGroupSummary([
                item("a", call("list_projects")), item("b", call("search_sessions")),
                item("c", RenderToolCall(tag: "search", fields: [:])),
            ]),
            "Looked over your work · searched 2 times")
        XCTAssertEqual(toolGroupSummary([item("a", call("memory"))]), "Read memory")
        XCTAssertEqual(
            toolGroupSummary([item("a", call("start_session")), item("b", call("wait_for_session"))]),
            "Started a session · called 1 tool")
    }

    // MARK: Plan card

    func testPlanPhasesFollowTheRecordAndPendingDecisions() throws {
        let demo = DemoDataset.standard()
        let phases = try ["work-rounding", "work-flaky", "work-notes", "work-loro", "work-docs"].map {
            try XCTUnwrap(demo.work(id: $0)).phase
        }
        XCTAssertEqual(phases, [.awaiting, .running, .done, .failed, .stopped])
        var work = try XCTUnwrap(demo.work(id: "work-rounding"))
        XCTAssertNil(work.decisionWord, "it waits: the card offers the decision")
        work.decision = PlanDecision(approve: true, at: 1)
        XCTAssertEqual(work.phase, .starting, "approved here, not started yet")
        XCTAssertEqual(work.decisionWord?.word, "Approved")
        work.decision = PlanDecision(approve: false, at: 1)
        XCTAssertEqual(work.phase, .cancelling)
        XCTAssertEqual(work.decisionWord?.word, "Rejected")
        var running = try XCTUnwrap(demo.work(id: "work-flaky"))
        let started = try XCTUnwrap(running.startedAt)
        running.stopRequestedAt = started + 1
        XCTAssertEqual(running.phase, .stopping)
    }

    /// A decided plan's card says the decision, never where the run stands.
    func testADecidedPlanSaysTheDecisionNotTheProgress() throws {
        let demo = DemoDataset.standard()
        for id in ["work-flaky", "work-notes", "work-loro", "work-docs"] {
            let decision = try XCTUnwrap(try XCTUnwrap(demo.work(id: id)).decisionWord, id)
            XCTAssertEqual(decision.word, "Approved", id)
            XCTAssertTrue(decision.approved, id)
        }
        XCTAssertEqual(BotWork.planLine(steps: 1, place: nil), "Plan · 1 step")
        XCTAssertEqual(BotWork.planLine(steps: 2, place: nil, limit: 90), "Plan · 2 steps · up to 1h 30m")
        XCTAssertEqual(
            BotWork.planLine(steps: 4, place: "web-api · Studio"), "Plan · 4 steps · web-api · Studio")
    }

    /// A result notice's card: what ended and how, for a routine and a plan.
    func testResultNoticesNameWhatEndedAndHow() throws {
        let routine = try XCTUnwrap(
            BotPostNotice(.routine(routineId: "r", name: "Brief", outcome: .failed, runAt: 0, threadChatId: nil)))
        XCTAssertEqual(routine.title, "Brief")
        XCTAssertTrue(routine.subtitle.hasPrefix("Routine · "))
        XCTAssertEqual(routine.status, BotStatusLabel("Failed", .failed))
        let plan = try XCTUnwrap(
            BotPostNotice(
                .work(workId: "w", title: "Fix rounding", outcome: .done, startedAt: 0, endedAt: 60 * 60_000)))
        XCTAssertEqual(plan.subtitle, "Plan · took 1h")
        XCTAssertEqual(plan.status, BotStatusLabel("Done", .done))
        let stopped = try XCTUnwrap(
            BotPostNotice(.work(workId: "w", title: "x", outcome: .stopped, startedAt: nil, endedAt: 0)))
        XCTAssertEqual(stopped.status, BotStatusLabel("Stopped", .muted))
        XCTAssertNil(BotPostNotice(.unknown))
    }

    /// A saved routine's card is named by the call's answer.
    func testASavedRoutineIsNamedByItsAnswer() throws {
        let saved = try XCTUnwrap(
            SavedRoutine(
                output: "Saved routine \"Morning brief\" (id 2974bf05-4a69): Manual. It runs in the background."))
        XCTAssertEqual(saved.name, "Morning brief")
        XCTAssertEqual(saved.id, "2974bf05-4a69")
        XCTAssertNil(SavedRoutine(output: "No routine \"x\"."))
        XCTAssertNil(SavedRoutine(output: "Saved routine \"x\" (id )"))
        XCTAssertNil(SavedRoutine(output: nil))
        var call = RenderToolCall(tag: "unknown", fields: ["name": "save_routine"])
        call.fields[SavedRoutine.outputField] = "Saved routine \"Brief\" (id r1): Manual."
        let entry = MessageEntry.fixture(
            "a",
            parts: [
                .tool(id: "saved", call: call, isError: false, resolved: true),
                .tool(id: "refused", call: call, isError: true, resolved: true),
            ])
        var parsers: [String: IncrementalMarkdownParser] = [:]
        var completed: [String: CompletedParse] = [:]
        let rows = TranscriptRowBuilder.rows(
            entries: [entry], pendingSends: [], parsers: &parsers, completed: &completed, memoryCards: [])
        let cards = rows.compactMap { row -> String? in
            if case .botRoutine(let name, let id) = row.kind { return "\(name)|\(id)" }
            return nil
        }
        XCTAssertEqual(cards, ["Brief|r1"], "a refused call stays a chip")
    }

    /// The post wire shape (bot_records.rs `BotPost`): a plan's end decodes,
    /// and a kind from a newer engine reads as unknown.
    func testPostsDecodeAPlansEndAndUnknownKinds() throws {
        let decode = { (json: String) in try JSONDecoder().decode(BotPost.self, from: Data(json.utf8)) }
        XCTAssertEqual(
            try decode(#"{"kind":"work","workId":"w","title":"Fix","outcome":"failed","endedAt":9}"#),
            .work(workId: "w", title: "Fix", outcome: .failed, startedAt: nil, endedAt: 9))
        XCTAssertEqual(try decode(#"{"kind":"later"}"#), .unknown)
        let work = BotPost.work(workId: "w", title: "Fix", outcome: .done, startedAt: 1, endedAt: 9)
        XCTAssertEqual(try JSONDecoder().decode(BotPost.self, from: JSONEncoder().encode(work)), work)
    }

    func testPlanCardsFindTheirPlanByCallElseByTitle() {
        var records = BotRecords()
        let demo = DemoDataset.standard()
        records.work = demo.botRecords.work
        XCTAssertEqual(records.plan(forCall: "call-plan-flaky", chatId: "chat-atlas")?.id, "work-flaky")
        // Written before its call id was known: the chat's plan of that title.
        if let ix = records.work.firstIndex(where: { $0.id == "work-notes" }) { records.work[ix].toolCallId = nil }
        XCTAssertEqual(
            records.plan(forCall: "call-x", chatId: "chat-atlas", title: " Draft the 0.9 release notes ")?.id,
            "work-notes")
        XCTAssertNil(records.plan(forCall: "call-x", chatId: "chat-other", title: "Draft the 0.9 release notes"))
        XCTAssertNil(records.plan(forCall: "call-x", chatId: nil))
    }

    func testTheDemoChatShowsAPlanCardInEveryPhase() {
        let entries = DemoDataset.standard().sessionStore(for: "chat-atlas").fedEntries
        let plans = entries.flatMap(\.parts).compactMap { part -> String? in
            if case .tool(let id, let call, _, _) = part, call.botToolKind == .proposePlan { return id }
            return nil
        }
        XCTAssertEqual(
            plans, ["call-plan-docs", "call-plan-loro", "call-plan-notes", "call-plan-rounding", "call-plan-flaky"])
        XCTAssertEqual(entries.map(\.createdAt), entries.map(\.createdAt).sorted(), "in time order")
    }

    // MARK: Rows

    func testPlansHeldWritesAndRoutinePostsBecomeCards() {
        let entry = MessageEntry.fixture(
            "a",
            parts: [
                .tool(id: "r1", call: call("read_session"), isError: false, resolved: true),
                .tool(
                    id: "plan", call: call("propose_plan", [SavedRoutine.outputField: "The plan \"Fix\" is waiting."]),
                    isError: false, resolved: true),
                .tool(id: "held", call: call("memory"), isError: false, resolved: true),
                .tool(id: "plain", call: call("memory"), isError: false, resolved: true),
                .tool(id: "refused", call: call("propose_plan"), isError: true, resolved: true),
            ])
        let post = MessageEntry.fixture(
            "p",
            parts: [
                .post(
                    id: "x", text: "**Morning**",
                    from: .routine(routineId: "r", name: "Brief", outcome: .done, runAt: 1, threadChatId: "t"))
            ], createdAt: 2)
        let unknown = MessageEntry.fixture("u", parts: [.post(id: "y", text: "Hello", from: .unknown)], createdAt: 3)
        // The turn that tells the workspace's agent draws nothing.
        let told = MessageEntry.fixture(
            "\(BotPost.eventPrefix)p", role: .user,
            parts: [.text(id: "t", text: "[Routine \"Brief\" finished]", agentText: nil)],
            createdAt: 4)
        var parsers: [String: IncrementalMarkdownParser] = [:]
        var completed: [String: CompletedParse] = [:]
        let rows = TranscriptRowBuilder.rows(
            entries: [entry, post, unknown, told], pendingSends: [], parsers: &parsers, completed: &completed,
            memoryCards: ["held"])
        var plans: [String] = []
        var memory: [String] = []
        var notices: [String] = []
        var prose = 0
        for row in rows {
            switch row.kind {
            case .botPlan(let id, let resolved):
                plans.append(id)
                XCTAssertTrue(resolved)
            case .memoryWrite(let id): memory.append(id)
            case .botPost(let entryId, _): notices.append(entryId)
            case .prose, .markdown: prose += 1
            case .user: XCTFail("the notice's turn draws no message")
            default: break
            }
        }
        XCTAssertEqual(plans, ["plan"], "a refused plan stays a chip")
        XCTAssertEqual(memory, ["held"], "a write nobody held stays a chip")
        XCTAssertEqual(notices, ["p"], "a notice is one card, named by its entry")
        XCTAssertEqual(prose, 1, "its text is not drawn; an unknown source is plain text")
    }

    /// A card can be written long after its job ended (a host that slept):
    /// the strip under it says when the plan ended, and the entry keeps its
    /// own time. The same table as bot_plan.rs
    /// `a_notices_strip_shows_when_its_job_ended`; the rule is on the shared
    /// vectors (`ResultNoticeVectorTests`).
    func testANoticesStripShowsWhenItsJobEnded() {
        let hour: Int64 = 3_600_000
        let (ended, written) = (100 * hour, 120 * hour)
        func post(_ from: BotPost) -> MessageEntry {
            .fixture("post", parts: [.post(id: "p0", text: "Migrated invoices.", from: from)], createdAt: written)
        }
        func work(_ endedAt: Int64) -> BotPost {
            .work(workId: "w", title: "Fix invoice rounding", outcome: .done, startedAt: ended - hour, endedAt: endedAt)
        }
        func strip(_ entry: MessageEntry) -> Int64? {
            let rows = buildRows([entry])
            XCTAssertEqual(rows.count, 1)
            return rows.first?.timestamp
        }
        // A plan that ended 20 hours before its card was written.
        let late = post(work(ended))
        XCTAssertEqual(strip(late), ended)
        XCTAssertEqual(late.createdAt, written, "the entry keeps its own time")
        // An end time after the card, or none at all: the entry's time.
        XCTAssertEqual(strip(post(work(written + 1))), written)
        XCTAssertEqual(strip(post(work(0))), written)
        // A routine's payload has no end time, an unknown source no job.
        let routine = BotPost.routine(
            routineId: "r", name: "Morning brief", outcome: .done, runAt: ended, threadChatId: nil)
        XCTAssertEqual(strip(post(routine)), written)
        XCTAssertEqual(strip(post(.unknown)), written)
        // An ordinary answer is on its own time, as ever.
        XCTAssertEqual(strip(.fixture("a", parts: [.text(id: "t0", text: "Done.")], createdAt: written)), written)
    }

    /// A refused call from a build that answered it as an ordinary result:
    /// told by its answer, it stays a chip, so only the plan that was made
    /// is a card. A call with a plan record is a card whatever it answered.
    /// The same table as bot_plan.rs `a_refused_plan_call_stays_a_chip`.
    func testARefusedPlanCallStaysAChip() {
        let refusal = "Step 1's detail has 1735 characters; a step's detail holds at most 1500."
        let made = "The plan \"Fix\" (work w) is waiting for your owner's approval in a card."
        func card(_ id: String, _ isError: Bool, _ resolved: Bool, _ output: String?, _ plans: Set<String> = [])
            -> Bool
        {
            TranscriptRowBuilder.isPlanCard(
                callId: id, isError: isError, resolved: resolved, output: output, planCalls: plans)
        }
        XCTAssertFalse(card("old", false, true, refusal))
        XCTAssertFalse(card("old", false, true, nil), "no answer is no plan")
        XCTAssertFalse(card("new", true, true, refusal))
        XCTAssertFalse(card("new", true, true, made), "flagged: never a card without its record")
        XCTAssertFalse(card("lost", true, true, "Propose a plan failed: Engine IPC request timed out"))
        XCTAssertTrue(card("made", false, true, made))
        XCTAssertTrue(card("made", false, true, "\n  " + made))
        XCTAssertTrue(card("live", false, false, nil), "still running: the card waits for its record")
        XCTAssertFalse(
            card("quoted", false, true, "Not proposed: The plan \"x\""), "only an answer that starts with it")
        // The engine wrote the plan, but its answer was lost (the call timed
        // out): the record makes it the card.
        let timedOut = "Propose a plan failed: Engine IPC request timed out"
        XCTAssertTrue(card("call-1", true, true, timedOut, ["call-1"]))
        XCTAssertTrue(card("call-1", false, true, "Proposed.", ["call-1"]))
        XCTAssertFalse(card("call-2", false, true, refusal, ["call-1"]))
        XCTAssertTrue(DemoDataset.standard().botRecords.planCallIds.contains("call-plan-flaky"))

        // In a chat: the refused call and its retry are one chip and one card.
        func plan(_ output: String) -> RenderToolCall {
            var plan = call("propose_plan", ["title": "Fix rounding"])
            plan.fields[SavedRoutine.outputField] = output
            return plan
        }
        let entry = MessageEntry.fixture(
            "a",
            parts: [
                .tool(id: "refused", call: plan(refusal), isError: false, resolved: true),
                .tool(id: "call-1", call: plan(made), isError: false, resolved: true),
            ])
        func kinds(_ plans: Set<String>) -> [String] {
            var parsers: [String: IncrementalMarkdownParser] = [:]
            var completed: [String: CompletedParse] = [:]
            return TranscriptRowBuilder.rows(
                entries: [entry], pendingSends: [], parsers: &parsers, completed: &completed, planCalls: plans
            ).compactMap { row -> String? in
                switch row.kind {
                case .botPlan(let id, _): "plan \(id)"
                // The refused call reads as failed, flagged or not.
                case .toolGroup(let tools, _):
                    "group " + tools.map { $0.isError ? "failed" : "ok" }.joined(separator: " ")
                default: nil
                }
            }
        }
        XCTAssertEqual(kinds([]), ["group failed", "plan call-1"])
        XCTAssertEqual(kinds(["call-1"]), ["group failed", "plan call-1"])
    }

    func testMemoryCardsShowHeldThenDecidedWrites() throws {
        let records = DemoDataset.standard().botRecords
        XCTAssertTrue(records.memoryCardIds.isSuperset(of: ["call-memory-held", "call-memory-saved"]))
        guard case .held(_, let write)? = records.memoryCard("call-memory-held") else {
            return XCTFail("held")
        }
        XCTAssertFalse(write.path.isEmpty)
        XCTAssertEqual(records.memoryCard("call-memory-saved"), .decided(saved: true))
        XCTAssertNil(records.memoryCard("call-nothing"))
        XCTAssertEqual(MemoryWriteCard.fileName("/project/decisions/rounding.md/"), "rounding.md")
        XCTAssertEqual(MemoryWriteCard.reasonLine(""), "Held because this session read untrusted content")
        XCTAssertEqual(
            MemoryWriteCard.reasonLine(" read an answer from Harbor. "),
            "Held because this session read an answer from Harbor")
        XCTAssertEqual(MemoryWriteCard.previewLines("a\nb").1, false)
        XCTAssertEqual(MemoryWriteCard.previewLines((1...9).map(String.init).joined(separator: "\n")).1, true)
    }

    func testSessionLinksNameAChat() throws {
        XCTAssertEqual(SessionLink.chatId("cypher://session/chat-atlas-w2/"), "chat-atlas-w2")
        XCTAssertNil(SessionLink.chatId("cypher://session/"))
        XCTAssertNil(SessionLink.chatId("cypher://session/a b"))
        XCTAssertNil(SessionLink.chatId("https://example.com/session/x"))
        XCTAssertTrue(SessionLink.isSessionLink(try XCTUnwrap(URL(string: "cypher://session/%20"))))
    }

    // MARK: The chat's words

    func testAccessSummariesSayWhatAWorkspaceSeesAndDoes() {
        let names = ["a": "invoice-demo", "b": "cypher", "c": "webapp"]
        var bot = Bot(id: "b", name: "B", hostDeviceId: "d", chatId: "c", createdAt: 0)
        func summary() -> String { WorkspaceChatText.accessSummary(bot) { names[$0] } }
        XCTAssertEqual(summary(), "No access yet")
        XCTAssertFalse(WorkspaceChatText.hasAccess(bot))
        bot.scope = BotScope(projects: .selected(["a", "b"]))
        bot.capabilities = .newBot
        XCTAssertEqual(summary(), "invoice-demo and cypher · works directly · starts sessions")
        bot.capabilities = BotCapabilities()
        XCTAssertEqual(summary(), "invoice-demo and cypher · reads conversations")
        bot.scope = BotScope(projects: .selected(["a", "b", "c", "gone"]), transcripts: false)
        XCTAssertEqual(summary(), "3 projects · titles and status only")
        bot.scope = BotScope(projects: .all)
        bot.capabilities = BotCapabilities(workDirectly: false, coordinate: true, steer: true)
        XCTAssertEqual(summary(), "All projects · starts and steers sessions")
        XCTAssertEqual(WorkspaceChatText.needsYou(1), "1 needs you")
        XCTAssertEqual(WorkspaceChatText.needsYou(3), "3 need you")
        XCTAssertEqual(WorkspaceChatText.suggestions(firstProject: "cypher").count, 4)
        XCTAssertEqual(WorkspaceChatText.suggestions(firstProject: nil).count, 3)
    }

    func testShortcutsMoveOnePlaceAndStopAtTheEnds() {
        XCTAssertEqual(WorkspaceChatText.moved(["a", "b", "c"], "b", by: -1), ["b", "a", "c"])
        XCTAssertEqual(WorkspaceChatText.moved(["a", "b", "c"], "b", by: 1), ["a", "c", "b"])
        XCTAssertNil(WorkspaceChatText.moved(["a", "b"], "a", by: -1))
        XCTAssertNil(WorkspaceChatText.moved(["a", "b"], "b", by: 1))
        XCTAssertNil(WorkspaceChatText.moved(["a"], "z", by: 1))
        let shortcut = BotShortcut(
            id: "s", botId: "b", label: "Explain", request: "Explain {input} simply", createdAt: 0, updatedAt: 0)
        XCTAssertTrue(shortcut.wantsInput)
        XCTAssertEqual(shortcut.request(with: " the diff "), "Explain the diff simply")
    }

    func testHiddenChatsNameWhatTheyBelongTo() throws {
        let demo = DemoDataset.standard()
        func chat(_ id: String) throws -> Chat { try XCTUnwrap(demo.chats.first { $0.id == id }) }
        XCTAssertEqual(
            ThreadOrigin.of(try chat("chat-atlas-thread-flaky"), in: demo)?.text,
            "Plan · Stabilise the flaky sync tests")
        XCTAssertEqual(ThreadOrigin.of(try chat("chat-atlas-thread-flaky"), in: demo)?.page, .workItem("work-flaky"))
        XCTAssertEqual(ThreadOrigin.of(try chat("chat-atlas-routine-brief"), in: demo)?.text, "Routine · Morning brief")
        XCTAssertEqual(ThreadOrigin.of(try chat("chat-atlas-peer-ledger"), in: demo)?.text, "Question from Ledger")
        XCTAssertNil(ThreadOrigin.of(try chat("chat-atlas"), in: demo))
        // A session one of its plans started names the plan, like the
        // plan's own thread; the owner's own session names nothing.
        XCTAssertEqual(
            ThreadOrigin.of(try chat("chat-atlas-w2"), in: demo)?.text, "Plan · Stabilise the flaky sync tests")
        XCTAssertEqual(ThreadOrigin.of(try chat("chat-atlas-w2"), in: demo)?.page, .workItem("work-flaky"))
        XCTAssertNil(ThreadOrigin.of(try XCTUnwrap(demo.chats(in: "space-cypher").first), in: demo))
        // Read-only: the workspace's threads and memory passes; its chat, a
        // project routine's session and a plan's sessions stay writable.
        XCTAssertTrue(try chat("chat-atlas-thread-flaky").isReadOnlyThread)
        XCTAssertTrue(try chat("chat-memory-pass").isReadOnlyThread)
        XCTAssertFalse(try chat("chat-atlas").isReadOnlyThread)
        XCTAssertFalse(try chat("chat-atlas-routine-tests").isReadOnlyThread)
        XCTAssertFalse(try chat("chat-atlas-w2").isReadOnlyThread)
        // Their subtitles name the workspace, not its folder; sessions in a
        // project keep the project.
        XCTAssertEqual(WorkspaceChatText.threadOwner(try chat("chat-atlas-thread-flaky"), in: demo), "Atlas")
        XCTAssertEqual(WorkspaceChatText.threadOwner(try chat("chat-atlas"), in: demo), "Atlas")
        XCTAssertEqual(WorkspaceChatText.threadOwner(try chat("chat-memory-pass"), in: demo), "Memory")
        XCTAssertNil(WorkspaceChatText.threadOwner(try chat("chat-atlas-routine-tests"), in: demo))
        XCTAssertNil(WorkspaceChatText.threadOwner(try chat("chat-atlas-w2"), in: demo))
    }

    func testTheBoardSheetOpensFullHeightForFormsAndDecisions() {
        XCTAssertFalse(BotPage.overview.wantsFullHeight)
        XCTAssertFalse(BotPage.needsYou.wantsFullHeight)
        XCTAssertFalse(BotPage.activity.wantsFullHeight)
        for page: BotPage in [
            .approval("a"), .exchange("e"), .routineForm(routineId: nil), .connect, .workItem("w"),
            .post(entryId: "p"),
        ] {
            XCTAssertTrue(page.wantsFullHeight, "\(page)")
        }
    }

    func testEmberOpensOnItsStartScreen() throws {
        let demo = DemoDataset.standard()
        let ember = try XCTUnwrap(demo.bot(id: DemoDataset.emberId))
        XCTAssertTrue(demo.sessionStore(for: ember.chatId).fedEntries.isEmpty)
        XCTAssertTrue(WorkspaceChatText.hasAccess(ember))
        XCTAssertEqual(demo.accessSummary(of: ember), "webapp · reads conversations")
        XCTAssertFalse(demo.activeChats.contains { $0.id == ember.chatId }, "its chat stays out of the lists")
    }
}
