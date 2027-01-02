// AppModel's workspace accessors: one path for the screens over the demo or
// the live registry (the actions and derived lists are WorkspaceData's).

import Foundation

/// Local optimistic state for a topic whose `ArchiveWorkspaceTopic` RPC is in
/// flight or has succeeded while synced `botRecords.segments` has not yet
/// converged to non-`.open`.
struct OptimisticTopicArchive: Equatable {
    let botId: String
    /// Focus before optimistic switch (non-nil iff this topic was focused).
    let previousFocusedChatId: String?
    /// Focus chosen optimistically (used to avoid clobbering a manual focus
    /// change if the RPC fails and rolls back).
    let optimisticFocusedChatId: String?
    var inFlight: Bool
    let wasLastOpen: Bool
}

extension AppModel {
    /// Every workspace, oldest first.
    var bots: [Bot] { data?.bots ?? [] }

    var botRecords: BotRecords { data?.botRecords ?? BotRecords() }

    func bot(id: String) -> Bot? {
        data?.bot(id: id)
    }

    /// The active workspace data for an action, or why there is none.
    func workspaceData() throws -> any WorkspaceData {
        guard let data else { throw BotActionError("Not connected.") }
        return data
    }

    /// Whether `chat` can be controlled from this device right now (Pi, native
    /// Claude, or Antigravity on a connected, online host, or in demo mode).
    func canControlChat(_ chat: Chat) -> Bool {
        chat.isControllable && (demo != nil || (connected && deviceOnline(chat.deviceId)))
    }

    /// Sends a request into `chat` as if typed (a shortcut, suggested question,
    /// or `/topic`), leaving any composer draft untouched. Routes as a steer
    /// while a turn is live, otherwise starts a new run.
    @discardableResult
    func sendChatRequest(_ text: String, chat: Chat, store: SessionStore? = nil) -> Bool {
        guard canControlChat(chat), let store = store ?? sessionStore(for: chat) else { return false }
        let live = sessionRunLive(sessionRow(chatId: chat.id), now: nowMs())
        return live ? store.sendSteer(prompt: text) : store.sendRun(prompt: text, chat: chat)
    }

    /// Whether `chatId` is still considered open in the synced workspace state
    /// (either via an `.open` whole-doc segment or legacy primary `bot.chatId`).
    private func isSegmentStillOpenInData(botId: String, chatId: String) -> Bool {
        guard let data else { return false }
        if data.allOpenTopics(of: botId).contains(where: { $0.chatId == chatId }) {
            return true
        }
        let hasWholeDocSegments = data.botRecords.segments.contains {
            $0.botId == botId && !$0.isRange
        }
        if !hasWholeDocSegments, let bot = data.bot(id: botId), bot.chatId == chatId {
            return true
        }
        return false
    }

    /// Whether `chatId` is currently hidden locally due to an optimistic
    /// archive (either in flight or awaiting segment sync convergence).
    func isTopicArchiving(_ chatId: String) -> Bool {
        guard let entry = archivingTopics[chatId] else { return false }
        if entry.inFlight { return true }
        return isSegmentStillOpenInData(botId: entry.botId, chatId: chatId)
    }

    /// Remove completed optimistic archive entries whose synced segments have
    /// converged to non-`.open`. Safe to call from `.onChange` or actions.
    func pruneSettledArchivingTopics() {
        guard !archivingTopics.isEmpty else { return }
        let settled = archivingTopics.compactMap { chatId, entry -> String? in
            guard !entry.inFlight else { return nil }
            return isSegmentStillOpenInData(botId: entry.botId, chatId: chatId) ? nil : chatId
        }
        for chatId in settled {
            archivingTopics.removeValue(forKey: chatId)
        }
    }

    /// Open whole-doc topics of `botId`, excluding any optimistically archived
    /// topics.
    func visibleAllOpenTopics(of botId: String) -> [BotSegment] {
        guard let data else { return [] }
        let all = data.allOpenTopics(of: botId)
        guard !archivingTopics.isEmpty else { return all }
        return all.filter { !isTopicArchiving($0.chatId) }
    }

    /// Ranked and capped open topics of `bot`, excluding optimistically
    /// archived topics BEFORE capping so lower-ranked topics promote smoothly.
    func visibleOpenTopics(of bot: Bot, primaryChat: String? = nil, tree: ChatTree? = nil) -> [BotSegment] {
        guard let data else { return [] }
        guard !archivingTopics.isEmpty else {
            return data.openTopics(of: bot, primaryChat: primaryChat, tree: tree)
        }
        let resolvedTree = tree ?? data.chatTree
        let now = nowMs()
        let filteredSegments = data.botRecords.segments.filter { !isTopicArchiving($0.chatId) }
        let resolvedPrimary = (primaryChat ?? bot.chatId)
        let primary = isTopicArchiving(resolvedPrimary) ? nil : resolvedPrimary
        return Cypher.openTopics(
            segments: filteredSegments,
            botId: bot.id,
            primaryChat: primary
        ) { chatId in
            data.topicActivity(for: chatId, tree: resolvedTree, now: now)
        }
    }

    /// Pick the best remaining open topic with the same priority as the host
    /// engine's `pick_next_primary`: most recently active descending, then
    /// highest `seq`, then lowest `id`.
    func pickNextPrimaryTopic(of botId: String, excluding excluded: Set<String>) -> String? {
        guard let data else { return nil }
        let remaining = data.allOpenTopics(of: botId).filter { !excluded.contains($0.chatId) }
        guard !remaining.isEmpty else { return nil }
        let activity: (BotSegment) -> Int64 = { seg in
            data.chat(id: seg.chatId)?.lastMessageAt ?? seg.lastAt ?? seg.openedAt
        }
        return remaining.max { lhs, rhs in
            let la = activity(lhs)
            let ra = activity(rhs)
            if la != ra { return la < ra }
            if lhs.seq != rhs.seq { return lhs.seq < rhs.seq }
            // Lower `id` wins ties (so `lhs` is worse when `lhs.id > rhs.id`).
            return lhs.id.utf8.lexicographicallyPrecedes(rhs.id.utf8) == false && lhs.id != rhs.id
        }?.chatId
    }

    /// Currently focused open topic chat id for `bot`, preferring local
    /// parallel-topic selection when it still refers to a non-archiving open
    /// topic, else falling back to `bot.chatId` or the next non-archiving open
    /// topic.
    func focusedTopicChatId(for bot: Bot) -> String {
        if let focused = focusedTopicChatByBot[bot.id], let data, !isTopicArchiving(focused) {
            let openIds = Set(visibleAllOpenTopics(of: bot.id).map(\.chatId))
            if openIds.contains(focused)
                || (openIds.isEmpty && data.isOpenWorkspaceTopic(chatId: focused, of: bot)),
                data.chat(id: focused) != nil
            {
                return focused
            }
            // Follow an in-place Size rollover continuation (`segment.next`)
            // when the focused parallel topic closed and opened a successor.
            let segments = data.botRecords.segments.filter { $0.botId == bot.id }
            var cur = focused
            for _ in 0..<8 {
                guard
                    let next = segments.first(where: { !$0.isRange && $0.chatId == cur })?.next
                else { break }
                if !isTopicArchiving(next), openIds.contains(next), data.chat(id: next) != nil {
                    return next
                }
                cur = next
            }
        }
        if isTopicArchiving(bot.chatId) {
            let excluded = Set(archivingTopics.keys.filter { isTopicArchiving($0) })
            if let fallback = pickNextPrimaryTopic(of: bot.id, excluding: excluded) {
                return fallback
            }
        }
        return bot.chatId
    }

    /// The `Chat` currently focused in the workspace's center canvas.
    func focusedTopicChat(for bot: Bot) -> Chat? {
        data?.chat(id: focusedTopicChatId(for: bot)) ?? data?.botChat(bot)
    }

    /// Open a new parallel topic in `botId`, focusing it immediately and
    /// recording any non-blocking soft-cap notice.
    @discardableResult
    func openWorkspaceTopic(
        botId: String, title: String? = nil, prompt: String? = nil, fromRoutineId: String? = nil,
        model: String? = nil, thinking: String? = nil, fast: Bool? = nil
    ) async throws -> OpenWorkspaceTopicReply {
        pruneSettledArchivingTopics()
        let reply = try await workspaceData().openWorkspaceTopic(
            botId: botId, title: title, prompt: prompt, fromRoutineId: fromRoutineId,
            model: model, thinking: thinking, fast: fast)
        focusedTopicChatByBot[botId] = reply.chatId
        if let warning = reply.softCapWarning, !warning.isEmpty {
            topicSoftCapNoticeByBot[botId] = warning
        } else if reply.openTopicCount <= openTopicsSoftCap {
            topicSoftCapNoticeByBot[botId] = nil
        }
        return reply
    }

    /// Archive an open parallel topic with immediate optimistic hiding,
    /// instant local focus switch, non-blocking concurrent multi-archive
    /// support, and full rollback on RPC failure.
    @discardableResult
    func archiveWorkspaceTopic(botId: String, chatId: String) async throws -> ArchiveWorkspaceTopicReply {
        pruneSettledArchivingTopics()
        // Ignore duplicate tap for a topic already being archived.
        if isTopicArchiving(chatId) {
            return ArchiveWorkspaceTopicReply(
                closedChatId: chatId,
                promotedRoutineIds: [],
                primaryChatId: focusedTopicChatByBot[botId])
        }

        let currentFocused = bot(id: botId).map { focusedTopicChatId(for: $0) } ?? focusedTopicChatByBot[botId]
        let wasFocused = (currentFocused == chatId)
        let previousFocused = wasFocused ? chatId : nil

        var excluded = Set(archivingTopics.keys.filter { isTopicArchiving($0) })
        excluded.insert(chatId)
        let nextPrimary = pickNextPrimaryTopic(of: botId, excluding: excluded)
        let wasLastOpen = (nextPrimary == nil)
        let optimisticFocused: String? = wasFocused ? nextPrimary : nil

        // 1. Immediately hide `chatId` and switch local focus before awaiting RPC.
        archivingTopics[chatId] = OptimisticTopicArchive(
            botId: botId,
            previousFocusedChatId: previousFocused,
            optimisticFocusedChatId: optimisticFocused,
            inFlight: true,
            wasLastOpen: wasLastOpen)
        if wasFocused, let nextPrimary {
            focusedTopicChatByBot[botId] = nextPrimary
        }
        if !OpenTopicsCap.of(visibleAllOpenTopics(of: botId).count).exceeded {
            topicSoftCapNoticeByBot[botId] = nil
        }

        // 2. Dispatch RPC; on success keep hidden until synced segments converge;
        //    on failure roll back immediately and rethrow so the UI shows an error.
        do {
            let reply = try await workspaceData().archiveWorkspaceTopic(botId: botId, chatId: chatId)
            topicDrafts[chatId] = nil
            archivingTopics[chatId]?.inFlight = false
            if let next = reply.primaryChatId, !next.isEmpty, !isTopicArchiving(next) {
                let current = focusedTopicChatByBot[botId]
                let shouldAdopt =
                    wasLastOpen
                    || current == nil
                    || current == chatId
                    || (wasFocused && current == optimisticFocused)
                if shouldAdopt {
                    focusedTopicChatByBot[botId] = next
                }
            }
            if !OpenTopicsCap.of(visibleAllOpenTopics(of: botId).count).exceeded {
                topicSoftCapNoticeByBot[botId] = nil
            }
            pruneSettledArchivingTopics()
            return reply
        } catch {
            if let rolledBack = archivingTopics.removeValue(forKey: chatId),
                let prev = rolledBack.previousFocusedChatId
            {
                let current = focusedTopicChatByBot[botId]
                let unchanged =
                    (current == rolledBack.optimisticFocusedChatId)
                    || (rolledBack.wasLastOpen && (current == nil || current == prev))
                if unchanged {
                    focusedTopicChatByBot[botId] = prev
                }
            }
            throw error
        }
    }

    /// Focus an open topic in `botId` (`FocusWorkspaceTopic`), updating local
    /// focus immediately for zero-latency switching.
    @discardableResult
    func focusWorkspaceTopic(botId: String, chatId: String) async throws -> FocusWorkspaceTopicReply {
        let previous = focusedTopicChatByBot[botId]
        focusedTopicChatByBot[botId] = chatId
        do {
            let reply = try await workspaceData().focusWorkspaceTopic(botId: botId, chatId: chatId)
            focusedTopicChatByBot[botId] = reply.primaryChatId
            return reply
        } catch {
            if focusedTopicChatByBot[botId] == chatId {
                focusedTopicChatByBot[botId] = previous
            }
            throw error
        }
    }

    /// Immediate local topic switch with background `FocusWorkspaceTopic` sync
    /// (so reading a cached open topic works smoothly even while offline).
    func selectWorkspaceTopic(botId: String, chatId: String) {
        pruneSettledArchivingTopics()
        focusedTopicChatByBot[botId] = chatId
        Task { @MainActor in
            _ = try? await data?.focusWorkspaceTopic(botId: botId, chatId: chatId)
        }
    }

    /// Mark a finished work item seen (`markBotWorkSeen`).
    func markBotWorkSeen(workId: String, at: Int64? = nil) async throws {
        try await workspaceData().markBotWorkSeen(workId: workId, at: at)
    }

    /// Mark a routine's latest finished run seen (`markBotRoutineSeen`).
    func markBotRoutineSeen(routineId: String, at: Int64? = nil) async throws {
        try await workspaceData().markBotRoutineSeen(routineId: routineId, at: at)
    }

    /// Send a live steer prompt to a running work item (`SteerBotWork` RPC,
    /// docs/design/work-v2.md §7). Never stores steer prose on `BotWork`.
    @discardableResult
    func steerBotWork(workId: String, prompt: String, messageId: String? = nil) async throws -> SteerBotWorkReply {
        let id = messageId ?? UUID().uuidString.lowercased()
        return try await workspaceData().steerBotWork(workId: workId, prompt: prompt, messageId: id)
    }

    /// Sends a shortcut request to a workspace's currently focused topic chat.
    @discardableResult
    func sendWorkspaceShortcutRequest(_ text: String, bot: Bot) -> Bool {
        guard let chat = focusedTopicChat(for: bot) else { return false }
        return sendChatRequest(text, chat: chat)
    }
}
