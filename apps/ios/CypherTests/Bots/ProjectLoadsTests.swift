// The Projects pages' lists (crates/ui/src/shell/bots/board.rs
// `scoped_sessions`, projects.rs): a project's sessions in the workspace's
// scope, the granted projects grouped by device, and a project's work and
// routines.

import XCTest
@testable import Cypher

final class ProjectLoadsTests: XCTestCase {
    private func space(_ id: String, device: String) -> Space {
        Space(id: id, deviceId: device, path: "/p/\(id)", gitDetected: true, createdAt: 0)
    }

    private func chat(_ id: String, space: String?, at: Int64) -> Chat {
        Chat(
            id: id, deviceId: "mac", title: id, archived: false, cwd: nil, branch: nil, checkoutId: nil, config: nil,
            lastMessagePreview: nil, lastMessageAt: at, createdAt: 0, spaceId: space, lastSeenAt: at)
    }

    func testAProjectsSessionsAreTheScopesLiveRootSessions() {
        var archived = chat("archived", space: "a", at: 9)
        archived.archived = true
        var child = chat("child", space: "a", at: 8)
        child.child = ChildChat(parentChatId: "a1", parentRunId: "r", agent: "w", task: "t", mode: .sync)
        var thread = chat("thread", space: "a", at: 7)
        thread.bot = BotChatMarker(botId: "b", origin: .routine, thread: .routineSession(routineId: "r"))
        let chats = [
            chat("a1", space: "a", at: 1), chat("a2", space: "a", at: 5), archived, child, thread,
            chat("excluded", space: "a", at: 6), chat("b1", space: "b", at: 3),
        ]
        let scope = BotScope(projects: .selected(["a"]), excludeSessions: ["excluded"])
        XCTAssertEqual(ProjectLoads.sessions(scope, chats: chats, spaceId: "a").map(\.id), ["a2", "a1"])
        XCTAssertEqual(ProjectLoads.sessions(scope, chats: chats, spaceId: "b").map(\.id), [], "not granted")
    }

    /// The sessions a workspace runs in a project are listed apart: never
    /// among the owner's, and only for the workspace they belong to.
    func testAWorkspacesOwnSessionsAreListedApart() {
        var worker = chat("worker", space: "a", at: 9)
        worker.startedBy = ChatStartedBy(botId: "b", workId: "w")
        var routine = chat("routine", space: "a", at: 7)
        routine.bot = BotChatMarker(botId: "b", origin: .routine, thread: .routineSession(routineId: "r"))
        var thread = chat("thread", space: "a", at: 8)
        thread.bot = BotChatMarker(botId: "b", origin: .owner, thread: .work(workId: "w"))
        var other = chat("other", space: "a", at: 6)
        other.startedBy = ChatStartedBy(botId: "c", workId: nil)
        var archived = chat("archived", space: "a", at: 5)
        archived.startedBy = ChatStartedBy(botId: "b", workId: "w")
        archived.archived = true
        let chats = [chat("mine", space: "a", at: 1), worker, routine, thread, other, archived]
        XCTAssertEqual(
            ProjectLoads.workspaceSessions(botId: "b", chats: chats, spaceId: "a").map(\.id), ["worker", "routine"])
        XCTAssertEqual(ProjectLoads.workspaceSessions(botId: "c", chats: chats, spaceId: "a").map(\.id), ["other"])
        XCTAssertEqual(ProjectLoads.workspaceSessions(botId: "b", chats: chats, spaceId: "b").map(\.id), [])
        let scope = BotScope(projects: .selected(["a"]))
        XCTAssertEqual(ProjectLoads.sessions(scope, chats: chats, spaceId: "a").map(\.id), ["mine"])
        XCTAssertTrue(worker.isHiddenFromSessions)
        XCTAssertFalse(worker.isReadOnlyThread, "it is an ordinary session, opened in its workspace")
        XCTAssertEqual(worker.workspaceSessionOf, "b")
        XCTAssertEqual(routine.workspaceSessionOf, "b")
        XCTAssertNil(thread.workspaceSessionOf)
    }

    func testProjectsGroupByDeviceInProjectOrder() {
        let loads = [
            BoardProjectLoad(space: space("web", device: "mac"), sessions: 2, running: 1),
            BoardProjectLoad(space: space("edge", device: "vps"), sessions: 0),
            BoardProjectLoad(space: space("cypher", device: "mac"), sessions: 1, asking: 1),
        ]
        let groups = ProjectLoads.groups(loads) { $0 == "edge" ? nil : 42 }
        XCTAssertEqual(groups.map(\.deviceId), ["mac", "vps"])
        XCTAssertEqual(groups[0].projects.map(\.id), ["web", "cypher"])
        XCTAssertEqual(groups[0].projects.map(\.lastActivity), [42, 42])
        XCTAssertEqual(groups[1].projects.first?.lastActivity, nil)
        XCTAssertEqual(groups[1].projects.first?.sessionsLine, "No sessions yet")
        XCTAssertEqual(groups[0].projects[1].sessionsLine, "1 session")
        XCTAssertEqual(ProjectLoads.groups([]) { _ in nil }, [])
    }

    func testAProjectsWorkAndRoutines() {
        func work(_ id: String, _ state: WorkState, project: String, at: Int64) -> BotWork {
            BotWork(
                id: id, botId: "b", title: id, steps: [WorkStep(id: "1", title: "s", project: project)], state: state,
                chatId: "c", createdAt: at)
        }
        let items = [
            work("old", .done, project: "a", at: 1), work("new", .running, project: "a", at: 9),
            work("cancelled", .cancelled, project: "a", at: 10), work("elsewhere", .done, project: "b", at: 5),
        ]
        XCTAssertEqual(ProjectLoads.work(items, spaceId: "a").map(\.id), ["new", "old"])
        XCTAssertEqual(ProjectLoads.work(items, spaceId: "a", limit: 1).map(\.id), ["new"])

        func routine(_ id: String, _ name: String, _ target: RoutineTarget) -> BotRoutine {
            BotRoutine(id: id, botId: "b", name: name, prompt: "p", target: target, createdAt: 0, updatedAt: 0)
        }
        let routines = [
            routine("1", "Tests", .project(spaceId: "a", worktree: true, model: nil)),
            routine("2", "brief", .workspace),
            routine("3", "Audit", .project(spaceId: "a", worktree: false, model: nil)),
        ]
        XCTAssertEqual(ProjectLoads.routines(routines, spaceId: "a").map(\.id), ["3", "1"])
    }

    @MainActor
    func testTheDemoWorkspacesProjects() throws {
        let demo = DemoDataset.standard()
        let atlas = try XCTUnwrap(demo.bot(id: DemoDataset.atlasId))
        let groups = demo.projectGroups(atlas)
        XCTAssertEqual(groups.map(\.deviceId), ["dev-mac"])
        XCTAssertEqual(Set(groups[0].projects.map(\.id)), ["space-cypher", "space-webapp"])
        let cypher = try XCTUnwrap(groups[0].projects.first { $0.id == "space-cypher" })
        XCTAssertGreaterThan(cypher.load.sessions, 0)
        XCTAssertNotNil(cypher.lastActivity)
        let sessions = ProjectLoads.sessions(atlas.scope, chats: demo.chats, spaceId: "space-cypher")
        XCTAssertFalse(sessions.contains { $0.id == "chat-atlas-routine-tests" }, "a routine's session is hidden")
    }

    func testChatIndicatorSettlesWorkspaceSessionsToIdleAndPreservesUserAndTopicChats() {
        let now: Int64 = 1_000_000
        func unseenChat(_ id: String, space: String? = "a") -> Chat {
            Chat(
                id: id, deviceId: "mac", title: id, archived: false, cwd: nil, branch: nil, checkoutId: nil,
                config: nil, lastMessagePreview: nil, lastMessageAt: now, createdAt: now - 10_000, spaceId: space,
                lastSeenAt: nil)
        }
        func liveRow(_ id: String, status: SessionStatus, updatedAt: Int64 = now, asking: SessionAsk? = nil)
            -> SessionRow
        {
            SessionRow(chatId: id, deviceId: "mac", status: status, updatedAt: updatedAt, asking: asking)
        }

        // Ordinary unseen user session still reports .completed until seen.
        var user = unseenChat("user")
        XCTAssertNil(user.workspaceSessionOf)
        XCTAssertEqual(chatIndicator(chat: user, live: nil), .completed)
        XCTAssertEqual(
            chatIndicator(
                chat: user,
                live: effectiveStatus(liveRow("user", status: .working, updatedAt: now - sessionStaleMs - 1), now: now)),
            .completed)
        user.lastSeenAt = user.lastMessageAt
        XCTAssertEqual(chatIndicator(chat: user, live: nil), .idle)

        // Workspace owner Topic chat (BotOrigin.owner, BotThread.main) keeps .completed when unseen.
        var topic = unseenChat("topic", space: nil)
        topic.bot = BotChatMarker(botId: "b", origin: .owner, thread: .main)
        XCTAssertNil(topic.workspaceSessionOf)
        XCTAssertEqual(chatIndicator(chat: topic, live: nil), .completed)
        XCTAssertEqual(chatIndicator(chat: topic, live: .idle), .completed)
        topic.lastSeenAt = topic.lastMessageAt
        XCTAssertEqual(chatIndicator(chat: topic, live: nil), .idle)

        // Workspace-managed project sessions (`startedBy` worker + `BotThread.routineSession`)
        // settle straight to .idle while preserving .working, .awaitingInput, and unseen .errored.
        var worker = unseenChat("worker")
        worker.startedBy = ChatStartedBy(botId: "b", workId: "w1")
        var routineSession = unseenChat("routine-session")
        routineSession.bot = BotChatMarker(botId: "b", origin: .routine, thread: .routineSession(routineId: "r1"))

        for var wsChat in [worker, routineSession] {
            XCTAssertEqual(wsChat.workspaceSessionOf, "b", wsChat.id)
            XCTAssertTrue(wsChat.unseen, wsChat.id)
            XCTAssertEqual(chatIndicator(chat: wsChat, live: nil), .idle, wsChat.id)
            XCTAssertEqual(chatIndicator(chat: wsChat, live: .idle), .idle, wsChat.id)
            let staleWorking = liveRow(wsChat.id, status: .working, updatedAt: now - sessionStaleMs - 1)
            XCTAssertEqual(
                chatIndicator(chat: wsChat, live: effectiveStatus(staleWorking, now: now)), .idle,
                "\(wsChat.id): stale working settles to idle")
            XCTAssertEqual(chatIndicator(chat: wsChat, live: .working), .working, wsChat.id)
            XCTAssertEqual(chatIndicator(chat: wsChat, live: .awaitingInput), .awaitingInput, wsChat.id)
            let askingOnIdle = liveRow(
                wsChat.id, status: .idle, asking: SessionAsk(requestId: "req-1", askedAt: now))
            XCTAssertEqual(
                chatIndicator(chat: wsChat, live: effectiveStatus(askingOnIdle, now: now)), .awaitingInput,
                "\(wsChat.id): open asking wins over idle")
            XCTAssertEqual(chatIndicator(chat: wsChat, live: .errored), .errored, wsChat.id)
            wsChat.lastSeenAt = wsChat.lastMessageAt
            XCTAssertEqual(
                chatIndicator(chat: wsChat, live: .errored), .idle, "\(wsChat.id): seen errored clears to idle")
        }
    }

    @MainActor
    func testProjectPageStatusSlotDropsForSettledWorkspaceSessionsAndKeepsUserSessions() {
        let model = AppModel()
        let demo = DemoDataset.standard()
        model.demo = demo
        let now = nowMs()

        func unseen(_ id: String, at: Int64) -> Chat {
            Chat(
                id: id, deviceId: "dev-mac", title: id, archived: false, cwd: nil, branch: nil, checkoutId: nil,
                config: nil, lastMessagePreview: nil, lastMessageAt: at, createdAt: at - 1_000, spaceId: "space-test",
                lastSeenAt: nil)
        }

        var worker = unseen("ws-worker", at: now - 3_000)
        worker.startedBy = ChatStartedBy(botId: "b", workId: "w1")
        var routine = unseen("ws-routine", at: now - 2_000)
        routine.bot = BotChatMarker(botId: "b", origin: .routine, thread: .routineSession(routineId: "r1"))
        let user = unseen("user-done", at: now - 1_000)

        demo.chats = [worker, routine, user]
        demo.sessions = [:]

        let wsSessions = ProjectLoads.workspaceSessions(botId: "b", chats: demo.chats, spaceId: "space-test")
        XCTAssertEqual(wsSessions.map(\.id), ["ws-routine", "ws-worker"])
        XCTAssertEqual(wsSessions.map { model.indicator(for: $0) }, [.idle, .idle])
        XCTAssertFalse(
            ChatRow.needsStatusSlot(wsSessions, in: model),
            "all settled workspace sessions drop the empty status gutter")

        let scope = BotScope(projects: .selected(["space-test"]))
        let readSessions = ProjectLoads.sessions(scope, chats: demo.chats, spaceId: "space-test")
        XCTAssertEqual(readSessions.map(\.id), ["user-done"])
        XCTAssertEqual(readSessions.map { model.indicator(for: $0) }, [.completed])
        XCTAssertTrue(
            ChatRow.needsStatusSlot(readSessions, in: model),
            "Your sessions it reads still shows completed checkmarks")

        // When a workspace session is actively working, asking, or unseen errored, the slot returns.
        demo.sessions["ws-worker"] = SessionRow(
            chatId: "ws-worker", deviceId: "dev-mac", status: .working, updatedAt: now)
        XCTAssertTrue(ChatRow.needsStatusSlot(wsSessions, in: model))

        demo.sessions["ws-worker"] = SessionRow(
            chatId: "ws-worker", deviceId: "dev-mac", status: .awaitingInput, updatedAt: now)
        XCTAssertTrue(ChatRow.needsStatusSlot(wsSessions, in: model))

        demo.sessions["ws-worker"] = SessionRow(
            chatId: "ws-worker", deviceId: "dev-mac", status: .errored, updatedAt: now)
        XCTAssertTrue(ChatRow.needsStatusSlot(wsSessions, in: model))
    }

    func testRoutinePageSessionMarkTreatsCompletedAndIdleAsSettled() {
        XCTAssertFalse(RoutinePage.showsLiveSessionMark(.idle))
        XCTAssertFalse(
            RoutinePage.showsLiveSessionMark(.completed),
            "hidden workspace routine threads settle to the quiet chat glyph instead of a checkmark or dot")
        XCTAssertTrue(RoutinePage.showsLiveSessionMark(.working))
        XCTAssertTrue(RoutinePage.showsLiveSessionMark(.awaitingInput))
        XCTAssertTrue(RoutinePage.showsLiveSessionMark(.errored))
    }
}
