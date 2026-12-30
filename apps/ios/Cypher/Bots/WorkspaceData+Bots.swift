// What the workspace screens read, derived once for the live store and the
// demo alike (the desktop's crates/ui/src/shell/bots.rs list helpers): a
// workspace's needs, work, routines, connections and status, in the orders
// the board shows them.

import Foundation

/// What a workspace is doing, for its row in a list: the most pressing
/// first, as the desktop switcher picks it.
enum BotListStatus: Hashable {
    /// Items wait on the owner.
    case needsYou(Int)
    /// Its chat is working.
    case working
    case paused
    /// Its host device is offline.
    case hostOffline
    case idle
}

extension WorkspaceData {
    func bot(id: String) -> Bot? {
        bots.first { $0.id == id }
    }

    /// The workspace's own conversation.
    func botChat(_ bot: Bot) -> Chat? {
        chat(id: bot.chatId)
    }

    /// The workspace a chat belongs to: its own chat or one of its threads.
    func bot(of chat: Chat) -> Bot? {
        chat.bot.flatMap { bot(id: $0.botId) }
    }

    /// The chats by parent, for `planQuestion` (plan_asks.rs `ChatTree`).
    var chatTree: ChatTree { ChatTree(chats) }

    /// The question open in `chatId` or in a subagent's child chat under it,
    /// however old its row (plan_asks.rs `plan_question`): which chat asks,
    /// and whether its device is offline.
    func planQuestion(_ chatId: String, tree: ChatTree? = nil, now: Int64 = nowMs()) -> PlanQuestion? {
        let sessions = sessions
        return findPlanQuestion(
            tree: tree ?? chatTree, chatId: chatId, sessions: { sessions[$0] }, deviceOnline: deviceOnline,
            now: now)
    }

    /// Whether a session waits on an answer: its own question or one in a
    /// child chat under it (bots.rs `chat_asking`, docs/design/plan-asks.md).
    func sessionAsking(_ chatId: String) -> Bool {
        planQuestion(chatId) != nil
    }

    /// What waits on the owner for a workspace, most pressing first: any open
    /// topic chat asking, then approvals, sessions its plans or routines
    /// started/steered that ask, plans and review drafts (bots.rs `bot_needs`).
    func needsYou(botId: String) -> [NeedsYouItem] {
        let tree = chatTree
        let now = nowMs()
        let primary = bot(id: botId)?.chatId
        return Cypher.aggregatedNeedsYou(
            records: botRecords, botId: botId, primaryChat: primary
        ) {
            planQuestion($0, tree: tree, now: now) != nil
        }.map(\.item.needsYouItem)
    }

    /// Aggregated Needs you entries paired with their originating topic context
    /// (`parallel_topics.rs aggregated_needs_you`).
    func aggregatedNeedsYou(of bot: Bot, tree: ChatTree? = nil) -> [AggregatedNeedsYouItem] {
        let resolvedTree = tree ?? chatTree
        let now = nowMs()
        return Cypher.aggregatedNeedsYou(
            records: botRecords, botId: bot.id, primaryChat: bot.chatId
        ) {
            planQuestion($0, tree: resolvedTree, now: now) != nil
        }
    }

    // MARK: Parallel topics projections

    /// Live activity snapshot for one open topic chat.
    func topicActivity(for chatId: String, tree: ChatTree? = nil, now: Int64 = nowMs()) -> TopicActivity {
        let asking = planQuestion(chatId, tree: tree, now: now) != nil
        let chat = chat(id: chatId)
        let status: TopicStatus =
            if asking {
                .awaitingInput
            } else if let chat {
                TopicStatus.of(chatIndicator(chat: chat, live: effectiveStatus(sessions[chatId], now: now)))
            } else if let live = effectiveStatus(sessions[chatId], now: now) {
                switch live {
                case .working: .working
                case .awaitingInput: .awaitingInput
                case .errored, .idle: .idle
                }
            } else {
                .idle
            }
        return TopicActivity(status: status, lastActivityAt: chat?.lastMessageAt ?? 0)
    }

    /// Every deduplicated open whole-doc topic of `botId` in `(seq, id)` order.
    func allOpenTopics(of botId: String) -> [BotSegment] {
        Cypher.allOpenTopics(segments: botRecords.segments, botId: botId)
    }

    /// Soft-cap status for `botId`'s open topics.
    func openTopicsCap(of botId: String) -> OpenTopicsCap {
        Cypher.openTopicsCap(segments: botRecords.segments, botId: botId)
    }

    /// Open topics for `bot` sorted by activity and capped at `openTopicsSoftCap`,
    /// preserving `primaryChat ?? bot.chatId`.
    func openTopics(of bot: Bot, primaryChat: String? = nil, tree: ChatTree? = nil) -> [BotSegment] {
        let resolvedTree = tree ?? chatTree
        let now = nowMs()
        return Cypher.openTopics(
            segments: botRecords.segments,
            botId: bot.id,
            primaryChat: primaryChat ?? bot.chatId
        ) { chatId in
            topicActivity(for: chatId, tree: resolvedTree, now: now)
        }
    }

    /// Stable collision-avoiding palette index map (`chatId -> 0..<6`) for all
    /// open topics of `botId`.
    func openTopicColours(of botId: String) -> [String: Int] {
        Cypher.openTopicColours(allOpenTopics(of: botId))
    }

    /// Shallow 2-level child spine under one open topic (`Work` + topic-scoped
    /// `Routine` only).
    func topicSpineChildren(of topicChatId: String, tree: ChatTree? = nil, now: Int64 = nowMs()) -> [TopicSpineChild] {
        let resolvedTree = tree ?? chatTree
        return Cypher.topicSpineChildren(
            topicChatId: topicChatId,
            works: botRecords.work,
            routines: botRecords.routines
        ) { chatId in
            planQuestion(chatId, tree: resolvedTree, now: now) != nil
        }
    }

    /// Standing workspace routines for `botId` shown in the lower Workspace Base.
    func standingRoutines(of botId: String) -> [BotRoutine] {
        let openIds = allOpenTopics(of: botId).map(\.chatId)
        return Cypher.standingRoutines(botRecords.routines, botId: botId, openTopicIds: openIds)
    }

    /// Whole-doc topic segment for `chatId` in `botId`, if any.
    func topicSegment(chatId: String, botId: String) -> BotSegment? {
        botRecords.segments
            .filter { $0.botId == botId && $0.chatId == chatId && !$0.isRange }
            .min { ($0.seq, $0.id) < ($1.seq, $1.id) }
    }

    /// Originating topic context (`chatId`, title, open-topic palette index)
    /// for any topic chat id in `botId`.
    func topicContext(chatId: String?, botId: String) -> NeedsYouTopicContext {
        let trimmed = chatId?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard !trimmed.isEmpty else { return NeedsYouTopicContext() }
        let colours = openTopicColours(of: botId)
        if let seg = topicSegment(chatId: trimmed, botId: botId) {
            return NeedsYouTopicContext(
                topicChatId: seg.chatId,
                topicTitle: seg.cardTitle,
                topicColourIndex: colours[seg.chatId])
        }
        return NeedsYouTopicContext(topicChatId: trimmed, topicTitle: nil, topicColourIndex: nil)
    }

    /// Archived (non-open) topics for `botId`, newest first.
    func archivedTopics(of botId: String) -> [BotSegment] {
        botRecords.segments
            .filter { $0.botId == botId && $0.state != .open }
            .sorted { lhs, rhs in
                let lAt = lhs.closedAt ?? lhs.lastAt ?? lhs.openedAt
                let rAt = rhs.closedAt ?? rhs.lastAt ?? rhs.openedAt
                if lAt != rAt { return lAt > rAt }
                if lhs.seq != rhs.seq { return lhs.seq > rhs.seq }
                return lhs.id < rhs.id
            }
    }

    /// Non-cancelled works executed under `topicChatId`, newest activity first.
    func executedWorks(in topicChatId: String) -> [BotWork] {
        Cypher.topicExecutedWorks(topicChatId: topicChatId, works: botRecords.work)
    }

    /// Non-cancelled Work deliverables spawned from `topicChatId` in `botId`
    /// (`parallel_topics.rs topic_works`).
    func topicWorks(of botId: String, in topicChatId: String) -> [BotWork] {
        Cypher.topicWorks(works: botRecords.work, botId: botId, topicChatId: topicChatId)
    }

    /// Topic-grouped Work deliverables for `botId` (`parallel_topics.rs topic_work_groups`).
    func topicWorkGroups(
        of botId: String,
        query: String = "",
        includeCancelled: Bool = false
    ) -> [TopicWorkGroup] {
        Cypher.topicWorkGroups(
            works: botRecords.work, segments: botRecords.segments, botId: botId,
            query: query, includeCancelled: includeCancelled)
    }

    /// Global flat "All Work" entries for `botId` with parent Topic context
    /// (`parallel_topics.rs all_work_entries`).
    func allWorkEntries(
        of botId: String,
        query: String = "",
        includeCancelled: Bool = false
    ) -> [WorkHistoryEntry] {
        Cypher.allWorkEntries(
            works: botRecords.work, segments: botRecords.segments, botId: botId,
            query: query, includeCancelled: includeCancelled)
    }

    func needsYouCount(botId: String) -> Int {
        needsYou(botId: botId).count
    }

    /// Everything that needs the owner across every workspace.
    var needsYouTotal: Int {
        bots.reduce(0) { $0 + needsYouCount(botId: $1.id) }
    }

    /// A workspace's work as the Work list sorts it (work.rs `work_lists`):
    /// running (newest start first), then awaiting approval (newest first),
    /// then ended work, newest end first.
    func work(of botId: String) -> [BotWork] {
        let mine = botRecords.work.filter { $0.botId == botId }
        let running = mine.filter { $0.state == .running }
            .sorted { ($0.startedAt ?? $0.createdAt) > ($1.startedAt ?? $1.createdAt) }
        let proposed = mine.filter { $0.state == .proposed }.sorted { $0.createdAt > $1.createdAt }
        let ended = mine.filter { !$0.isLive }
            .sorted { ($0.endedAt ?? $0.createdAt) > ($1.endedAt ?? $1.createdAt) }
        return running + proposed + ended
    }

    func work(id: String) -> BotWork? {
        botRecords.work.first { $0.id == id }
    }

    /// A workspace's routines in order of next run; those with none (manual,
    /// disabled, done) last, by name.
    func routines(of botId: String) -> [BotRoutine] {
        botRecords.routines.filter { $0.botId == botId }.sorted { a, b in
            switch (a.nextRunAt, b.nextRunAt) {
            case (let x?, let y?) where x != y: return x < y
            case (.some, .none): return true
            case (.none, .some): return false
            default: return (a.name.lowercased(), a.createdAt, a.id) < (b.name.lowercased(), b.createdAt, b.id)
            }
        }
    }

    func routine(id: String) -> BotRoutine? {
        botRecords.routines.first { $0.id == id }
    }

    /// A workspace's shortcuts, in their order.
    func shortcuts(of botId: String) -> [BotShortcut] {
        botRecords.shortcuts(of: botId)
    }

    /// Live connections, most recently active first (network.rs
    /// `live_connections`).
    func connections(of botId: String) -> [BotConnection] {
        botRecords.connections.filter { $0.botId == botId && $0.isLive }.sorted {
            ($0.lastExchangeAt ?? $0.createdAt, $0.id) > ($1.lastExchangeAt ?? $1.createdAt, $1.id)
        }
    }

    func connection(id: String) -> BotConnection? {
        botRecords.connections.first { $0.id == id }
    }

    /// Invites still open, newest first.
    func openInvites(of botId: String, now: Int64 = nowMs()) -> [BotInvite] {
        botRecords.invites.filter { $0.botId == botId && $0.isOpen(nowMs: now) }
            .sorted { $0.createdAt > $1.createdAt }
    }

    /// Questions to and from a workspace (one connection's, when named),
    /// newest first.
    func exchanges(of botId: String, connectionId: String? = nil) -> [BotExchange] {
        botRecords.exchanges.filter { $0.botId == botId && (connectionId == nil || $0.connectionId == connectionId) }
            .sorted { $0.askedAt > $1.askedAt }
    }

    func exchange(id: String) -> BotExchange? {
        botRecords.exchanges.first { $0.id == id }
    }

    func approval(id: String) -> BotApproval? {
        botRecords.approvals.first { $0.id == id }
    }

    /// The audit log, newest first, one group's when named.
    func activity(of botId: String, group: ActivityGroup? = nil) -> [BotActivity] {
        botRecords.activity.filter { $0.botId == botId && (group == nil || $0.kind.group == group) }
            .sorted { ($0.at, $0.id) > ($1.at, $1.id) }
    }

    func memoryStore(scope: MemoryScope) -> MemoryStore? {
        botRecords.memoryStore(scope: scope)
    }

    /// The work item and step that started a session, when a workspace did
    /// ("by Atlas" on its row).
    func startedBy(chatId: String) -> (work: BotWork, step: WorkStep)? {
        botRecords.startedBy(chatId: chatId)
    }

    /// The projects a workspace's scope sees, in the projects' order.
    func grantedSpaces(of bot: Bot) -> [Space] {
        spaces.filter { bot.scope.seesSpace($0.id) }
    }

    func botHostOnline(_ bot: Bot) -> Bool {
        deviceOnline(bot.hostDeviceId)
    }

    /// The device's name, or its id for a device this replica doesn't list.
    func botDeviceName(_ deviceId: String) -> String {
        devices.first { $0.id == deviceId }?.name ?? deviceId
    }

    /// What a workspace is doing, most pressing first (picker.rs): what needs
    /// the owner, any open topic working, a pause, an offline host.
    func botStatus(_ bot: Bot) -> BotListStatus {
        let needs = needsYouCount(botId: bot.id)
        if needs > 0 { return .needsYou(needs) }
        if let chat = botChat(bot), indicator(for: chat) == .working { return .working }
        if allOpenTopics(of: bot.id).contains(where: { seg in
            chat(id: seg.chatId).map { indicator(for: $0) == .working } ?? false
        }) {
            return .working
        }
        if bot.paused { return .paused }
        if !botHostOnline(bot) { return .hostOffline }
        return .idle
    }
}
