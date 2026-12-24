import XCTest
@testable import Cypher

final class ProjectSidebarGroupingTests: XCTestCase {
    private let now: Int64 = 1_000_000_000_000
    private let hour: Int64 = 3_600_000

    private func makeSpace(
        _ id: String,
        name: String? = nil,
        path: String? = nil,
        device: String = "mac",
        createdHoursAgo: Int64 = 48
    ) -> Space {
        Space(
            id: id,
            deviceId: device,
            path: path ?? "/repo/\(id)",
            name: name,
            gitDetected: true,
            gitCheckedAt: now,
            checkoutId: nil,
            createdAt: now - createdHoursAgo * hour
        )
    }

    private func makeChat(
        _ id: String,
        title: String? = nil,
        space: String? = nil,
        device: String = "mac",
        cwd: String? = nil,
        branch: String? = nil,
        preview: String? = nil,
        activeHoursAgo: Int64? = 1,
        createdHoursAgo: Int64 = 5,
        archived: Bool = false,
        harness: String = "pi"
    ) -> Chat {
        Chat(
            id: id,
            deviceId: device,
            title: title ?? "Session \(id)",
            archived: archived,
            cwd: cwd,
            branch: branch,
            checkoutId: nil,
            config: ChatConfig(harness: harness, model: nil, reasoning: nil, sandbox: nil),
            lastMessagePreview: preview,
            lastMessageAt: activeHoursAgo.map { now - $0 * hour },
            createdAt: now - createdHoursAgo * hour,
            spaceId: space,
            lastSeenAt: nil
        )
    }

    private func makeScratchChat(
        _ id: String,
        title: String? = nil,
        device: String = "mac",
        activeHoursAgo: Int64 = 1
    ) -> Chat {
        makeChat(
            id,
            title: title,
            space: nil,
            device: device,
            cwd: "/Users/dev/.cypher/cypher-scratch/\(id)",
            branch: nil,
            activeHoursAgo: activeHoursAgo
        )
    }

    // MARK: - Project grouping, hosts, and synthetic cards

    func testProjectGroupingOrdersBusyThenEmptyAndComputesShowDevice() {
        let names = ["mac": "MacBook Pro", "vps": "hetzner"]
        let spaces = [
            makeSpace("s1", name: "zeta", device: "mac", createdHoursAgo: 100),
            makeSpace("s2", name: "alpha", device: "mac", createdHoursAgo: 50),
            makeSpace("empty-b", name: "Beta", device: "mac", createdHoursAgo: 20),
            makeSpace("empty-a", name: "alpha-empty", device: "mac", createdHoursAgo: 10),
        ]
        let chats = [
            makeChat("c1", space: "s1", device: "mac", cwd: "/repo/s1", branch: "main", activeHoursAgo: 5),
            makeChat("c2", space: "s2", device: "mac", cwd: "/repo/s2", branch: "main", activeHoursAgo: 1),
        ]

        // Single host -> showDevice == false.
        let singleHost = ProjectSidebarGrouping.build(
            spaces: spaces,
            activeChats: chats,
            options: SessionListOptions(),
            now: now,
            indicator: { _ in .idle },
            deviceName: { names[$0] ?? $0 },
            deviceOnline: { _ in true }
        )
        XCTAssertFalse(singleHost.showDevice)
        XCTAssertEqual(singleHost.cards.map(\.key), ["s:s2", "s:s1", "s:empty-a", "s:empty-b"])
        XCTAssertEqual(singleHost.orderedSessionIds, ["c2", "c1"])

        // Adding a space on a second host flips showDevice -> true.
        let multiHostSpaces = spaces + [makeSpace("s3", name: "edge", device: "vps", createdHoursAgo: 30)]
        let multiHost = ProjectSidebarGrouping.build(
            spaces: multiHostSpaces,
            activeChats: chats,
            options: SessionListOptions(),
            now: now,
            indicator: { _ in .idle },
            deviceName: { names[$0] ?? $0 },
            deviceOnline: { $0 == "mac" }
        )
        XCTAssertTrue(multiHost.showDevice)
        let edgeCard = multiHost.cards.first { $0.spaceId == "s3" }
        XCTAssertEqual(edgeCard?.deviceName, "hetzner")
        XCTAssertEqual(edgeCard?.isOffline, true)
    }

    func testQuickChatsAndNoProjectSyntheticCards() {
        let names = ["mac": "MacBook", "vps": "Linux Box"]
        let space = makeSpace("s1", name: "cypher", device: "mac")
        let inSpace = makeChat("c-space", space: "s1", device: "mac", cwd: "/repo/s1", activeHoursAgo: 4)
        let quickMac = makeScratchChat("q-mac", title: "Scratch mac", device: "mac", activeHoursAgo: 2)
        let quickVps = makeScratchChat("q-vps", title: "Scratch vps", device: "vps", activeHoursAgo: 1)
        let loose = makeChat("c-loose", space: nil, device: "mac", cwd: "/tmp/other", activeHoursAgo: 3)
        let orphan = makeChat("c-orphan", space: "deleted-space", device: "mac", activeHoursAgo: 5)

        // Single-host Quick chats render inline (no redundant device sub-header).
        let singleHostSnapshot = ProjectSidebarGrouping.build(
            spaces: [space],
            activeChats: [inSpace, quickMac, loose, orphan],
            options: SessionListOptions(),
            now: now,
            indicator: { _ in .idle },
            deviceName: { names[$0] ?? $0 },
            deviceOnline: { _ in true }
        )
        XCTAssertFalse(singleHostSnapshot.showDevice)
        XCTAssertEqual(singleHostSnapshot.cards.map(\.kind), [.quickChats, .noProject, .space])
        let singleQuickCard = singleHostSnapshot.cards[0]
        XCTAssertTrue(singleQuickCard.inlineGroups)
        XCTAssertEqual(singleQuickCard.allChats.map(\.id), ["q-mac"])
        let noProjectCard = singleHostSnapshot.cards[1]
        XCTAssertEqual(noProjectCard.title, "No project")
        XCTAssertEqual(noProjectCard.allChats.map(\.id), ["c-loose", "c-orphan"])

        // Multi-host Quick chats group by device and set showDevice = true.
        let multiHostSnapshot = ProjectSidebarGrouping.build(
            spaces: [space],
            activeChats: [inSpace, quickMac, quickVps],
            options: SessionListOptions(),
            now: now,
            indicator: { _ in .idle },
            deviceName: { names[$0] ?? $0 },
            deviceOnline: { _ in true }
        )
        XCTAssertTrue(multiHostSnapshot.showDevice)
        let multiQuickCard = multiHostSnapshot.cards.first { $0.kind == .quickChats }
        XCTAssertNotNil(multiQuickCard)
        XCTAssertEqual(multiQuickCard?.inlineGroups, false)
        XCTAssertEqual(multiQuickCard?.groups.map(\.label), ["Linux Box", "MacBook"])
        XCTAssertEqual(multiQuickCard?.groups.allSatisfy(\.isDeviceGroup), true)
    }

    // MARK: - Branch / worktree sub-grouping & path normalization

    func testSinglePlainCheckoutInlinesGroupsWhileWorktreeOrMultipleBranchesShowHeaders() {
        let space = makeSpace("s1", name: "cypher", path: "/repo/cypher")

        // 1. Single plain checkout -> inlineGroups == true, inlineBranch == "main".
        let plainChats = [
            makeChat("a", space: "s1", cwd: "/repo/cypher", branch: "main", activeHoursAgo: 1),
            makeChat("b", space: "s1", cwd: "/repo/cypher/", branch: "main", activeHoursAgo: 2),
        ]
        let plainSnap = ProjectSidebarGrouping.build(
            spaces: [space],
            activeChats: plainChats,
            options: SessionListOptions(),
            now: now,
            indicator: { _ in .idle },
            deviceName: { $0 },
            deviceOnline: { _ in true }
        )
        XCTAssertEqual(plainSnap.cards.count, 1)
        XCTAssertTrue(plainSnap.cards[0].inlineGroups)
        XCTAssertEqual(plainSnap.cards[0].inlineBranch, "main")
        XCTAssertEqual(plainSnap.cards[0].groups.count, 1)
        XCTAssertFalse(plainSnap.cards[0].groups[0].isWorktree)

        // 2. Lone linked worktree -> inlineGroups == false, inlineBranch == nil.
        let wtOnlyChats = [
            makeChat("w1", space: "s1", cwd: "/repo/.worktrees/feat", branch: "feat", activeHoursAgo: 1)
        ]
        let wtOnlySnap = ProjectSidebarGrouping.build(
            spaces: [space],
            activeChats: wtOnlyChats,
            options: SessionListOptions(),
            now: now,
            indicator: { _ in .idle },
            deviceName: { $0 },
            deviceOnline: { _ in true }
        )
        XCTAssertFalse(wtOnlySnap.cards[0].inlineGroups)
        XCTAssertNil(wtOnlySnap.cards[0].inlineBranch)
        XCTAssertTrue(wtOnlySnap.cards[0].groups[0].isWorktree)

        // 3. Multiple branches in repo root -> inlineGroups == false.
        let multiBranchChats = [
            makeChat("m1", space: "s1", cwd: "/repo/cypher", branch: "main", activeHoursAgo: 1),
            makeChat("f1", space: "s1", cwd: "/repo/cypher", branch: "feat/ipad", activeHoursAgo: 2),
        ]
        let multiBranchSnap = ProjectSidebarGrouping.build(
            spaces: [space],
            activeChats: multiBranchChats,
            options: SessionListOptions(),
            now: now,
            indicator: { _ in .idle },
            deviceName: { $0 },
            deviceOnline: { _ in true }
        )
        XCTAssertFalse(multiBranchSnap.cards[0].inlineGroups)
        XCTAssertEqual(multiBranchSnap.cards[0].groups.map(\.label), ["main", "feat/ipad"])
    }

    func testWorktreePathNormalizationAndIdentityRules() {
        XCTAssertEqual(ProjectSidebarGrouping.normalizeWorktreePath("/repo/wt///"), "/repo/wt")
        XCTAssertEqual(ProjectSidebarGrouping.normalizeWorktreePath("/repo/wt\\\\"), "/repo/wt")
        // Trailing space is valid path content and must NOT be stripped.
        XCTAssertEqual(ProjectSidebarGrouping.normalizeWorktreePath("/repo/wt "), "/repo/wt ")
        XCTAssertFalse(ProjectSidebarGrouping.isWorktreeCwd("/repo/", spacePath: "/repo"))
        XCTAssertTrue(ProjectSidebarGrouping.isWorktreeCwd("/repo/.wt/a", spacePath: "/repo"))
        XCTAssertFalse(ProjectSidebarGrouping.isWorktreeCwd(nil, spacePath: "/repo"))

        // Trailing-slash worktree folds into one group, while trailing space stays distinct;
        // same-label detached worktrees at different paths stay distinct; ordinary vs worktree
        // with the same branch name never merge; blank branch falls back to "Current checkout".
        let chats = [
            makeChat("root-main", cwd: "/repo", branch: "main", activeHoursAgo: 1),
            makeChat("wt-main", cwd: "/repo/.wt/main", branch: "main", activeHoursAgo: 2),
            makeChat("wt-main-slash", cwd: "/repo/.wt/main/", branch: "main", activeHoursAgo: 3),
            makeChat("wt-detached-1", cwd: "/repo/.wt/one", branch: "detached", activeHoursAgo: 4),
            makeChat("wt-detached-2", cwd: "/repo/.wt/two", branch: "detached", activeHoursAgo: 5),
            makeChat("wt-space", cwd: "/repo/.wt/one ", branch: "detached", activeHoursAgo: 6),
            makeChat("blank-a", cwd: "/repo", branch: nil, activeHoursAgo: 7),
            makeChat("blank-b", cwd: "/repo", branch: "   ", activeHoursAgo: 8),
        ]
        let groups = ProjectSidebarGrouping.groupChats(chats, cardKey: "s:s1", spacePath: "/repo")
        XCTAssertEqual(groups.count, 6)

        XCTAssertEqual(groups[0].label, "main")
        XCTAssertFalse(groups[0].isWorktree)
        XCTAssertEqual(groups[0].chats.map(\.id), ["root-main"])

        XCTAssertEqual(groups[1].label, "main")
        XCTAssertTrue(groups[1].isWorktree)
        XCTAssertEqual(groups[1].worktreePath, "/repo/.wt/main")
        XCTAssertEqual(groups[1].chats.map(\.id), ["wt-main", "wt-main-slash"])

        XCTAssertEqual(groups[2].label, "detached")
        XCTAssertEqual(groups[2].worktreePath, "/repo/.wt/one")
        XCTAssertEqual(groups[2].chats.map(\.id), ["wt-detached-1"])

        XCTAssertEqual(groups[3].label, "detached")
        XCTAssertEqual(groups[3].worktreePath, "/repo/.wt/two")
        XCTAssertEqual(groups[3].chats.map(\.id), ["wt-detached-2"])

        XCTAssertEqual(groups[4].label, "detached")
        XCTAssertEqual(groups[4].worktreePath, "/repo/.wt/one ")
        XCTAssertEqual(groups[4].chats.map(\.id), ["wt-space"])

        XCTAssertEqual(groups[5].label, "Current checkout")
        XCTAssertNil(groups[5].branch)
        XCTAssertFalse(groups[5].isWorktree)
        XCTAssertEqual(groups[5].chats.map(\.id), ["blank-a", "blank-b"])
    }

    // MARK: - Search filtering (title, branch, project name, archived inclusion)

    func testSearchFiltersByTitleBranchProjectNameAndIncludesArchived() {
        let names = ["mac": "MacBook", "vps": "Hetzner"]
        let sCypher = makeSpace("s-cypher", name: "cypher", device: "mac")
        let sBilling = makeSpace("s-billing", name: "billing-api", device: "vps")
        let sEmpty = makeSpace("s-empty", name: "design-kit", device: "mac")

        let c1 = makeChat(
            "c1", title: "Fix sidebar fold", space: "s-cypher", device: "mac",
            cwd: "/repo/s-cypher", branch: "duo-ipad-layout", activeHoursAgo: 1)
        let c2 = makeChat(
            "c2", title: "Invoice totals", space: "s-billing", device: "vps",
            cwd: "/repo/s-billing", branch: "tax-fix", activeHoursAgo: 200)
        let archived1 = makeChat(
            "a1", title: "Old layout audit", space: "s-cypher", device: "mac",
            cwd: "/repo/s-cypher", branch: "duo-ipad-layout", activeHoursAgo: 400, archived: true)
        let archived2 = makeChat(
            "a2", title: "Stripe webhook", space: "s-billing", device: "vps",
            cwd: "/repo/s-billing", branch: "main", activeHoursAgo: 500, archived: true)

        // Search by branch matches c1 even though "duo-ipad-layout" isn't in title.
        let byBranch = ProjectSidebarGrouping.build(
            spaces: [sCypher, sBilling, sEmpty],
            activeChats: [c1, c2],
            options: SessionListOptions(activeWithinMins: 60),
            query: "duo-ipad-layout",
            now: now,
            indicator: { _ in .idle },
            deviceName: { names[$0] ?? $0 },
            deviceOnline: { _ in true }
        )
        XCTAssertEqual(byBranch.orderedSessionIds, ["c1"])
        XCTAssertEqual(byBranch.cards.map(\.spaceId), ["s-cypher"])

        // Search by project name ignores recency cutoff and finds c2 (200h old).
        let byProject = ProjectSidebarGrouping.build(
            spaces: [sCypher, sBilling, sEmpty],
            activeChats: [c1, c2],
            options: SessionListOptions(activeWithinMins: 60),
            query: "billing",
            now: now,
            indicator: { _ in .idle },
            deviceName: { names[$0] ?? $0 },
            deviceOnline: { _ in true }
        )
        XCTAssertEqual(byProject.orderedSessionIds, ["c2"])

        // Empty project matching query by name stays visible.
        let byEmptyProject = ProjectSidebarGrouping.build(
            spaces: [sCypher, sBilling, sEmpty],
            activeChats: [c1, c2],
            options: SessionListOptions(),
            query: "design-kit",
            now: now,
            indicator: { _ in .idle },
            deviceName: { names[$0] ?? $0 },
            deviceOnline: { _ in true }
        )
        XCTAssertEqual(byEmptyProject.cards.map(\.spaceId), ["s-empty"])

        // Archived search matches by branch, title, project name, and respects device filter.
        let archivedByBranch = ProjectSidebarGrouping.archivedMatches(
            archivedChats: [archived1, archived2],
            spaces: [sCypher, sBilling],
            query: "duo-ipad-layout",
            deviceName: { names[$0] ?? $0 }
        )
        XCTAssertEqual(archivedByBranch.map(\.id), ["a1"])

        let archivedByProject = ProjectSidebarGrouping.archivedMatches(
            archivedChats: [archived1, archived2],
            spaces: [sCypher, sBilling],
            query: "billing-api",
            deviceName: { names[$0] ?? $0 }
        )
        XCTAssertEqual(archivedByProject.map(\.id), ["a2"])

        let archivedDeviceFiltered = ProjectSidebarGrouping.archivedMatches(
            archivedChats: [archived1, archived2],
            spaces: [sCypher, sBilling],
            query: "",
            deviceFilter: "mac",
            deviceName: { names[$0] ?? $0 }
        )
        XCTAssertEqual(archivedDeviceFiltered.map(\.id), ["a1"])
    }

    func testStatusSummaryCountsAwaitingWorkingAndCompleted() {
        let empty = SidebarStatusSummary.of([.idle, .errored])
        XCTAssertTrue(empty.isEmpty)

        let summary = SidebarStatusSummary.of([.awaitingInput, .working, .completed, .awaitingInput, .completed, .idle])
        XCTAssertFalse(summary.isEmpty)
        XCTAssertEqual(summary.awaiting, 2)
        XCTAssertTrue(summary.working)
        XCTAssertEqual(summary.completed, 2)
    }

    // MARK: - BoardShortList in-place slicing

    func testBoardShortListKeepsAllLiveAndFirstNSettledInOrder() {
        struct Row: Equatable {
            let id: String
            let live: Bool
        }
        let rows = [
            Row(id: "a", live: false),
            Row(id: "b", live: true),
            Row(id: "c", live: false),
            Row(id: "d", live: false),
            Row(id: "e", live: false),
            Row(id: "f", live: true),
            Row(id: "g", live: false),
        ]

        // Collapsed: keeps every live row (b, f) and first 3 settled (a, c, d), hiding e & g.
        let collapsed = BoardShortList.slice(rows, shortLimit: 3, expanded: false, isLive: \.live)
        XCTAssertEqual(collapsed.visible.map(\.id), ["a", "b", "c", "d", "f"])
        XCTAssertEqual(collapsed.hiddenCount, 2)
        XCTAssertTrue(collapsed.showsToggle)
        XCTAssertEqual(collapsed.toggleLabel, "2 more")

        // Expanded: returns all rows while keeping hiddenCount == 2 so "Show less" displays.
        let expanded = BoardShortList.slice(rows, shortLimit: 3, expanded: true, isLive: \.live)
        XCTAssertEqual(expanded.visible.map(\.id), ["a", "b", "c", "d", "e", "f", "g"])
        XCTAssertEqual(expanded.hiddenCount, 2)
        XCTAssertTrue(expanded.showsToggle)
        XCTAssertEqual(expanded.toggleLabel, "Show less")

        // Within cap: 0 hidden, no toggle even if expanded is toggled.
        let short = BoardShortList.slice(Array(rows.prefix(4)), shortLimit: 3, expanded: false, isLive: \.live)
        XCTAssertEqual(short.visible.map(\.id), ["a", "b", "c", "d"])
        XCTAssertEqual(short.hiddenCount, 0)
        XCTAssertFalse(short.showsToggle)
        XCTAssertNil(short.toggleLabel)

        // Empty list.
        let empty = BoardShortList.slice([Row](), shortLimit: 3, expanded: false, isLive: \.live)
        XCTAssertTrue(empty.visible.isEmpty)
        XCTAssertEqual(empty.hiddenCount, 0)
        XCTAssertFalse(empty.showsToggle)
        XCTAssertNil(empty.toggleLabel)
    }

    // MARK: - WorkspaceBoardCard focused-card mapping

    func testWorkspaceBoardCardMappingCoversEveryCardAndThreadKind() {
        let botId = "bot-atlas"

        // Needs you
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .needsYou)), .needs)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .approval("a1"))), .needs)
        XCTAssertEqual(
            WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .asking(chatId: "c1", workId: "w1"))), .needs)

        // Active Topics spine owns Work, Activity, and topic-scoped Routines
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .work)), .topics)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .workItem("w1"))), .topics)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .post(entryId: "work-e1"))), .topics)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .activity)), .topics)
        XCTAssertEqual(
            WorkspaceBoardCard.cardOf(
                .botPage(botId: botId, page: .routine("r-scoped")),
                isScopedRoutine: { $0 == "r-scoped" }),
            .topics)

        // Standing Routines
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .routines)), .routines)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .routine("r1"))), .routines)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .routineForm(routineId: nil))), .routines)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .post(entryId: "routine-e1"))), .routines)

        // Projects & workspace-started sessions
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .projects)), .projects)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .project("s1"))), .projects)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.session(chatId: "c-ws", botId: botId)), .projects)

        // Connections
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .connections)), .connections)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .connection("conn1"))), .connections)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .exchange("ex1"))), .connections)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .connect)), .connections)

        // History & archived topics
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.history(botId: botId)), .history)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .history)), .history)
        XCTAssertEqual(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .topic("seg1"))), .history)

        // Chat-owned pages (Memory, Decisions) float no sidebar card per desktop `board.rs`
        XCTAssertNil(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .memory(.workspace(botId: botId)))))
        XCTAssertNil(
            WorkspaceBoardCard.cardOf(
                .botPage(botId: botId, page: .memoryFile(.workspace(botId: botId), path: "MEMORY.md"))))
        XCTAssertNil(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .decisions(segmentId: nil))))

        // Hidden threads resolve via threadKind (including topic-scoped routines)
        XCTAssertEqual(
            WorkspaceBoardCard.cardOf(
                .thread(chatId: "t1", botId: botId), threadKind: { _ in .routine(routineId: "r1") }),
            .routines)
        XCTAssertEqual(
            WorkspaceBoardCard.cardOf(
                .thread(chatId: "t1s", botId: botId),
                threadKind: { _ in .routine(routineId: "r-scoped") },
                isScopedRoutine: { $0 == "r-scoped" }),
            .topics)
        XCTAssertEqual(
            WorkspaceBoardCard.cardOf(
                .thread(chatId: "t2", botId: botId), threadKind: { _ in .routineSession(routineId: "r1") }),
            .routines)
        XCTAssertEqual(
            WorkspaceBoardCard.cardOf(
                .thread(chatId: "t3", botId: botId), threadKind: { _ in .peer(connectionId: "p1") }),
            .connections)
        XCTAssertEqual(
            WorkspaceBoardCard.cardOf(.thread(chatId: "t4", botId: botId), threadKind: { _ in .work(workId: "w1") }),
            .topics)
        XCTAssertEqual(
            WorkspaceBoardCard.cardOf(.thread(chatId: "t5", botId: botId), threadKind: { _ in nil }),
            .topics)
        XCTAssertEqual(
            WorkspaceBoardCard.cardOf(.thread(chatId: "t6", botId: botId), threadKind: { _ in .segment }),
            .history)

        // Non-card / closed targets
        XCTAssertNil(WorkspaceBoardCard.cardOf(nil))
        XCTAssertNil(WorkspaceBoardCard.cardOf(.botPage(botId: botId, page: .overview)))

        // focusedCard filters against drawn cards
        let drawn: Set<WorkspaceBoardCard> = [.topics, .routines, .connections, .history]
        XCTAssertEqual(WorkspaceBoardCard.focusedCard(wanted: .topics, drawn: drawn), .topics)
        XCTAssertEqual(WorkspaceBoardCard.focusedCard(wanted: .history, drawn: drawn), .history)
        XCTAssertNil(WorkspaceBoardCard.focusedCard(wanted: .needs, drawn: drawn))
        XCTAssertNil(WorkspaceBoardCard.focusedCard(wanted: nil, drawn: drawn))
    }

    func testWorkCardSnapshotMatchesDesktopWorkRsRules() {
        let awaiting = BotWork(
            id: "w-await", botId: "bot-atlas", title: "Awaiting plan", state: .proposed,
            chatId: "c1", createdAt: 100)
        let waitingApproved = BotWork(
            id: "w-wait", botId: "bot-atlas", title: "Approved waiting", state: .proposed,
            chatId: "c1", createdAt: 110, decision: PlanDecision(approve: true, at: 120))
        let running = BotWork(
            id: "w-run", botId: "bot-atlas", title: "Running work", state: .running,
            chatId: "c1", createdAt: 90, startedAt: 200)
        let done1 = BotWork(
            id: "w-d1", botId: "bot-atlas", title: "Done 1", state: .done,
            chatId: "c1", createdAt: 50, endedAt: 500)
        let done2 = BotWork(
            id: "w-d2", botId: "bot-atlas", title: "Done 2", state: .failed,
            chatId: "c1", createdAt: 40, endedAt: 400)
        let done3 = BotWork(
            id: "w-d3", botId: "bot-atlas", title: "Done 3", state: .stopped,
            chatId: "c1", createdAt: 30, endedAt: 300)
        let done4 = BotWork(
            id: "w-d4", botId: "bot-atlas", title: "Done 4", state: .done,
            chatId: "c1", createdAt: 20, endedAt: 200)
        let cancelled = BotWork(
            id: "w-cancel", botId: "bot-atlas", title: "Rejected plan", state: .cancelled,
            chatId: "c1", createdAt: 10, endedAt: 600)

        let items = [awaiting, waitingApproved, running, done1, done2, done3, done4, cancelled]

        // Short view: awaiting plan excluded (lives in Needs you); cancelled hidden until expanded.
        let short = WorkspaceWorkCardSnapshot.build(items, shortLimit: 3, expanded: false)
        XCTAssertEqual(short.live.map(\.id), ["w-run", "w-wait"])
        XCTAssertEqual(short.ended.map(\.id), ["w-d1", "w-d2", "w-d3"])
        XCTAssertEqual(short.hiddenCount, 2)
        XCTAssertEqual(short.toggleLabel, "2 more")

        // Expanded view reveals all ended items including cancelled, newest end first.
        let full = WorkspaceWorkCardSnapshot.build(items, shortLimit: 3, expanded: true)
        XCTAssertEqual(full.live.map(\.id), ["w-run", "w-wait"])
        XCTAssertEqual(full.ended.map(\.id), ["w-cancel", "w-d1", "w-d2", "w-d3", "w-d4"])
        XCTAssertEqual(full.toggleLabel, "Show less")
    }
}
