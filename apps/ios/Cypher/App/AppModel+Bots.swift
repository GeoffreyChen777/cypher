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

    /// Sends a shortcut request to a workspace's active conversation chat.
    @discardableResult
    func sendWorkspaceShortcutRequest(_ text: String, bot: Bot) -> Bool {
        guard let chat = data?.botChat(bot) else { return false }
        return sendChatRequest(text, chat: chat)
    }
}
