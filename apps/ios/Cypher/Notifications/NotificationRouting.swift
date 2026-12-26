// Where a tapped notification lands: a session, or a workspace's open topic
// chat with the board page that settles the item the notice names. Pure, so
// the rules are tested without a screen (HomeView applies the result).

import Foundation

enum NotificationTarget: Equatable {
    /// A project's session.
    case session(chatId: String)
    /// A workspace (bot id), its open topic chat on screen; `page`, when set,
    /// is the board page to open over it.
    case workspace(botId: String, chatId: String, page: BotPage?)

    /// The route the stack opens.
    var route: Route {
        switch self {
        case .session(let chatId): .chat(chatId)
        case .workspace(let botId, _, _): .bot(botId)
        }
    }

    /// The chat the screen shows: reported as viewed once it opens.
    var chatId: String {
        switch self {
        case .session(let chatId), .workspace(_, let chatId, _): chatId
        }
    }
}

/// A board page a workspace notice asked for, opened by that workspace's
/// screen once it is frontmost (it owns the board's sheet and inspector).
struct NotificationBoardRequest: Equatable, Identifiable {
    let id = UUID()
    let botId: String
    let page: BotPage
    let at = Date()

    /// Too old to act on: the workspace never came up for it, and opening
    /// the board on a later, unrelated visit would be a surprise.
    func expired(now: Date = Date()) -> Bool {
        now.timeIntervalSince(at) > 10
    }
}

extension WorkspaceData {
    /// Whether `chatId` is an open owner topic chat of `bot`:
    /// - the workspace's primary `bot.chatId`, or
    /// - an open non-range `BotSegment` of `bot.id` (unless its chat is archived), or
    /// - a live non-archived owner `.main` chat belonging to `bot.id` when no
    ///   closed/closing whole-doc segment exists for it.
    func isOpenWorkspaceTopic(chatId: String, of bot: Bot) -> Bool {
        if bot.chatId == chatId { return true }
        let wholeSegments = botRecords.segments.filter {
            $0.botId == bot.id && !$0.isRange && $0.chatId == chatId
        }
        if !wholeSegments.isEmpty {
            guard wholeSegments.contains(where: { $0.state == .open }) else { return false }
            return chat(id: chatId)?.archived != true
        }
        guard let chat = chat(id: chatId),
            !chat.archived,
            chat.memory == nil,
            chat.startedBy == nil,
            let marker = chat.bot,
            marker.botId == bot.id,
            marker.origin == .owner,
            marker.isMain
        else { return false }
        return true
    }

    /// Where the notice opens, or nil while its chat (or workspace) isn't
    /// known here — not yet synced, or another account's. Only an actual
    /// chat of the notice's project, or an open owner topic chat of the
    /// workspace, opens.
    func notificationTarget(_ payload: PushPayload) -> NotificationTarget? {
        guard let botId = payload.workspaceId else {
            guard let chat = chat(id: payload.chatId), chat.spaceId == payload.projectId else { return nil }
            return .session(chatId: chat.id)
        }
        guard let bot = bot(id: botId), isOpenWorkspaceTopic(chatId: payload.chatId, of: bot) else { return nil }
        return .workspace(
            botId: bot.id, chatId: payload.chatId, page: payload.item.flatMap { page(for: $0, of: bot.id) })
    }

    /// The board page of a workspace item of `botId`'s; nil once the item
    /// is gone (deleted, or not this workspace's), which leaves the tap on
    /// the workspace's topic chat. A decided or finished item still opens:
    /// its page says how it ended.
    private func page(for item: PushItem, of botId: String) -> BotPage? {
        switch item {
        case .plan(let id):
            return botRecords.work.contains { $0.id == id && $0.botId == botId } ? .workItem(id) : nil
        case .approval(let id):
            return botRecords.approvals.contains { $0.id == id && $0.botId == botId } ? .approval(id) : nil
        case .review(let id):
            return botRecords.exchanges.contains { $0.id == id && $0.botId == botId } ? .exchange(id) : nil
        case .asking(let chatId):
            // A session one of its plans started (docs/design/plan-asks.md):
            // its question waits in the workspace's Needs you too.
            if let session = chat(id: chatId), let startedBy = session.startedBy, startedBy.botId == botId {
                return .asking(chatId: chatId, workId: startedBy.workId)
            }
            guard let thread = chat(id: chatId), let marker = thread.bot, marker.botId == botId, !marker.isMain
            else { return nil }
            if case .work(let workId) = marker.thread { return .asking(chatId: chatId, workId: workId) }
            return .asking(chatId: chatId, workId: nil)
        case .routine(let id):
            return botRecords.routines.contains { $0.id == id && $0.botId == botId } ? .routine(id) : nil
        }
    }
}
