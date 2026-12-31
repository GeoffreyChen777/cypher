// Selection model for the tablet shell's Right Detail Panel, bridged through
// `TabletShellController` so Step 2's Workspace Mode sidebar and Step 3's
// unified `RightDetailHost` share one deterministic target contract.

import Foundation

/// What the tablet shell's Right Detail Panel currently displays outside the
/// session-owned `DetailInspector` (Files, Changes, Side Chat).
enum RightDetailTarget: Hashable, Identifiable, Sendable {
    /// A workspace board page (`NeedsYou`, `WorkItem`, `Approval`, `Asking`,
    /// `Routine`, `RoutineForm`, `Project`, `Activity`, `Connection`,
    /// `Exchange`, `Connect`, `Memory`, `Decisions`, `Topic`, `Post`, …).
    case botPage(botId: String, page: BotPage)
    /// Workspace chat history search hosted directly in the right detail panel.
    case history(botId: String)
    /// A workspace-started session (or live project session) opened live in
    /// the right detail panel alongside the workspace chat.
    case session(chatId: String, botId: String)
    /// A read-only hidden workspace thread (work coordinator, routine thread,
    /// peer thread) opened in the right detail panel.
    case thread(chatId: String, botId: String)
    /// An HTML or SVG artifact/preview page opened alongside the center canvas
    /// chat (regular session or workspace chat).
    case artifact(ArtifactPage)

    var id: String {
        switch self {
        case .botPage(let botId, let page): "botPage:\(botId):\(page)"
        case .history(let botId): "history:\(botId)"
        case .session(let chatId, let botId): "session:\(botId):\(chatId)"
        case .thread(let chatId, let botId): "thread:\(botId):\(chatId)"
        case .artifact(let page): "artifact:\(page.id.uuidString)"
        }
    }

    /// The workspace that owns this detail item (empty for session-owned
    /// artifacts so they never match a workspace's sidebar focus or reopen state).
    var botId: String {
        switch self {
        case .botPage(let botId, _), .history(let botId), .session(_, let botId), .thread(_, let botId):
            botId
        case .artifact:
            ""
        }
    }

    var isArtifact: Bool {
        if case .artifact = self { true } else { false }
    }
}

/// Pure routing decision for opening a chat by id on tablet/Duo tiers (from
/// board pages or `cypher://session/<id>` links).
enum TabletChatOpenAction: Equatable, Sendable {
    /// Target is the currently active workspace's own chat (already on canvas).
    case focusCurrentWorkspaceChat
    /// Target is another workspace's own chat: switch to it in the center canvas.
    case openWorkspaceInCanvas(botId: String)
    /// Target is a workspace-started live session or hidden read-only thread:
    /// open beside the workspace chat in `RightDetailHost`.
    case openInRightPanel(RightDetailTarget)
    /// Target is a regular user session: open in the center canvas.
    case openSessionInCanvas(chatId: String)

    /// Pure classification shared by board pages, `cypher://session/<id>` links,
    /// and unit tests.
    static func resolve(
        chatId: String,
        isWorkspaceChat: Bool,
        isReadOnlyThread: Bool,
        botId: String?,
        workspaceSessionBotId: String?,
        activeBotId: String?,
        activeBotChatId: String? = nil
    ) -> TabletChatOpenAction {
        if let activeBotChatId, chatId == activeBotChatId {
            return .focusCurrentWorkspaceChat
        }
        if isWorkspaceChat, let botId {
            return botId == activeBotId ? .focusCurrentWorkspaceChat : .openWorkspaceInCanvas(botId: botId)
        }
        if isReadOnlyThread {
            return .openInRightPanel(.thread(chatId: chatId, botId: botId ?? activeBotId ?? ""))
        }
        if let ownerBotId = workspaceSessionBotId {
            return .openInRightPanel(.session(chatId: chatId, botId: ownerBotId))
        }
        return .openSessionInCanvas(chatId: chatId)
    }
}
