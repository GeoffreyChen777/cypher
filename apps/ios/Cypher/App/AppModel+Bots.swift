// AppModel's workspace accessors: one path for the screens over the demo or
// the live registry (the actions and derived lists are WorkspaceData's).

import Foundation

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

    /// Currently focused open topic chat id for `bot`, preferring local
    /// parallel-topic selection when it still refers to an open topic, else
    /// falling back to `bot.chatId`.
    func focusedTopicChatId(for bot: Bot) -> String {
        if let focused = focusedTopicChatByBot[bot.id], let data {
            let openIds = Set(data.allOpenTopics(of: bot.id).map(\.chatId))
            if openIds.contains(focused) || (openIds.isEmpty && data.isOpenWorkspaceTopic(chatId: focused, of: bot)),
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
                if openIds.contains(next), data.chat(id: next) != nil {
                    return next
                }
                cur = next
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

    /// Archive an open parallel topic and update local focus cleanly.
    @discardableResult
    func archiveWorkspaceTopic(botId: String, chatId: String) async throws -> ArchiveWorkspaceTopicReply {
        let reply = try await workspaceData().archiveWorkspaceTopic(botId: botId, chatId: chatId)
        topicDrafts[chatId] = nil
        if focusedTopicChatByBot[botId] == chatId || bot(id: botId)?.chatId == chatId {
            if let next = reply.primaryChatId, !next.isEmpty {
                focusedTopicChatByBot[botId] = next
            } else {
                focusedTopicChatByBot[botId] = nil
            }
        }
        if let cap = data?.openTopicsCap(of: botId), !cap.exceeded {
            topicSoftCapNoticeByBot[botId] = nil
        }
        return reply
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
