// Navigation routes shared by every screen, and the stack-building rules.

import Foundation

enum Route: Hashable {
    case space(String)
    case chat(String)
    case newSession(spaceId: String)
    /// A project-less session on a device (its folder is made on send).
    case quickChat(deviceId: String)
    /// A workspace (bot id): its chat, with its board one tap away.
    case bot(String)
}

enum SessionNavigation {
    /// Reuse an existing ancestor instead of building duplicate/cyclic stacks.
    static func opening(_ chatId: String, in path: [Route]) -> [Route] {
        if let index = path.lastIndex(of: .chat(chatId)) {
            return Array(path.prefix(index + 1))
        }
        return path + [.chat(chatId)]
    }

    /// Notification taps may arrive while that chat is already presented, or
    /// while the stack is empty. Rebuilding `[space, parent, chat]` from
    /// scratch re-inserts an on-screen destination at a new index and
    /// NavigationStack crashes. Only pop-to-existing or append the chat —
    /// or, in the iPad split layout, select it as a sidebar tap would.
    static func openingNotification(_ chatId: String, in path: [Route], split: Bool = false) -> [Route] {
        openingNotification(route: .chat(chatId), in: path, split: split)
    }

    /// The same for any route a notification opens (a workspace is
    /// `.bot(id)`).
    static func openingNotification(route: Route, in path: [Route], split: Bool = false) -> [Route] {
        if split, !path.contains(route) { return [route] }
        if let index = path.lastIndex(of: route) {
            return Array(path.prefix(index + 1))
        }
        return path + [route]
    }

    /// Replace any route pointing at a workspace's closed pre-migration chat
    /// with the workspace route (`.bot(botId)`), avoiding duplicates.
    static func replacingMigratedChat(
        from previousChatId: String, toBotId botId: String, in path: [Route]
    ) -> [Route] {
        var out: [Route] = []
        for route in path {
            let next: Route = route == .chat(previousChatId) ? .bot(botId) : route
            if !out.contains(next) { out.append(next) }
        }
        return out
    }
}
