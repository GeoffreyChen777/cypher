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
    /// A workspace-started session (or live project session) opened live in
    /// the right detail panel alongside the workspace chat.
    case session(chatId: String, botId: String)
    /// A read-only hidden workspace thread (work coordinator, routine thread,
    /// peer thread) opened in the right detail panel.
    case thread(chatId: String, botId: String)

    var id: String {
        switch self {
        case .botPage(let botId, let page): "botPage:\(botId):\(page)"
        case .session(let chatId, let botId): "session:\(botId):\(chatId)"
        case .thread(let chatId, let botId): "thread:\(botId):\(chatId)"
        }
    }

    /// The workspace that owns this detail item.
    var botId: String {
        switch self {
        case .botPage(let botId, _), .session(_, let botId), .thread(_, let botId):
            botId
        }
    }
}
