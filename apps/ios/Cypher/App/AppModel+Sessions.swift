// AppModel session-store cache: at most `liveSessionLimit` chats keep their
// rooms; the rest are released.

import Foundation

extension AppModel {
    // MARK: Session stores

    func sessionStore(for chat: Chat) -> SessionStore? {
        if let demo { return demo.sessionStore(for: chat.id) }
        let store = warmSessionStore(for: chat)
        if store != nil, recentSessionIds.first != chat.id {
            recentSessionIds.removeAll { $0 == chat.id }
            recentSessionIds.insert(chat.id, at: 0)
        }
        return store
    }

    /// The chat's store, created (hydrated from disk, room started) when
    /// missing. Doesn't touch recency.
    func warmSessionStore(for chat: Chat) -> SessionStore? {
        guard let config else { return nil }
        if let existing = sessionStores[chat.id] {
            existing.hostDeviceId = chat.deviceId
            return existing
        }
        let store = SessionStore(chatId: chat.id, config: config)
        store.hostDeviceId = chat.deviceId
        let chatId = chat.id
        store.row = { [weak self] in self?.chat(id: chatId) }
        if let cache = config.e2e?.cache {
            store.keys = { e2e in cache.keys(kind: "chats", id: chatId, e2e: e2e) }
        }
        sessionStores[chat.id] = store
        if !recentSessionIds.contains(chat.id) { recentSessionIds.append(chat.id) }
        store.start()
        return store
    }

    /// The workspace chat's store a work page reads plan bodies from
    /// (docs/design/plan-body.md §5): warmed, without touching recency.
    func planBodyStore(for chat: Chat) -> SessionStore? {
        if let demo { return demo.sessionStore(for: chat.id) }
        return warmSessionStore(for: chat)
    }

    /// The registry or the key ring changed: every live store looks again
    /// at which room its chat names (docs/design/e2e-chats.md §5.3).
    func reconsiderRooms() {
        for store in sessionStores.values { store.reconsiderRoom() }
    }

    /// This iPhone's encryption state, as Account › Encryption shows it: the
    /// key ring's status (the demo's under `-demo-e2e`); nil while there is
    /// no ring, and then no chat is marked.
    var encryptionStatus: E2EStatus? {
        if demo != nil { return DemoDataset.e2eDemo ? DemoDataset.e2eStatus : nil }
        return config?.e2e?.status
    }

    /// The mark `chat` carries where chats are listed (EncryptionBadge).
    func encryptionBadge(for chat: Chat) -> EncryptionBadge {
        .forChat(chat, state: encryptionStatus)
    }

    /// The mark in `chat`'s own header (`EncryptionBadge.forHeader`).
    func headerEncryptionBadge(for chat: Chat) -> EncryptionBadge {
        .forHeader(chat, state: encryptionStatus)
    }

    /// What a chat's encryption lets this phone do now, for its screen:
    /// `nil` when nothing stands in the way.
    func encryptionNotice(for chat: Chat, store: SessionStore?) -> EncryptionNotice? {
        if store?.encryption == .locked { return .locked }
        if let keyring = config?.e2e, !chat.isEncrypted, keyring.downgradeSuspect(chat) { return .unconfirmed }
        if let store, store.unreadableRows > 0 { return .unreadableRows }
        return nil
    }

    /// "Encrypt this chat" is offered: the write path is on, this iPhone
    /// holds the key and the chat's host can read encrypted chats (§9.3).
    /// Children inherit their parent's; a request already made waits.
    func canEncrypt(_ chat: Chat) -> Bool {
        guard !chat.isEncrypted, chat.encryptRequestedAt == nil, !chat.isChild else { return false }
        if demo != nil { return DemoDataset.e2eDemo }
        guard let keyring = config?.e2e else { return false }
        return keyring.status.phase == .on && keyring.canEncryptNewChat(on: chat.deviceId)
    }

    /// §3.10: ask a suspect chat's host, over Noise, whether it is
    /// plaintext; a host that says so clears the notice.
    func confirmEncryption(_ chat: Chat) async {
        guard let keyring = config?.e2e, let workspace else { return }
        struct Reply: Decodable, Sendable {
            var encrypted: Bool
        }
        let reply: Reply? = try? await workspace.relayClient(for: chat.deviceId).call(
            method: "GetChatEncryption", params: ["chatId": chat.id], timeoutSeconds: 15)
        if reply?.encrypted == false { keyring.confirmPlain(chat.id) }
    }

    func releaseSessionStore(chatId: String) {
        trimSessionStores()
    }

    /// A session screen appeared. Its store stays live while any is up:
    /// on iPad another window may show the session past the recency cap.
    func sessionOnScreen(_ chatId: String) {
        onScreenSessions[chatId, default: 0] += 1
    }

    func sessionOffScreen(_ chatId: String) {
        let count = (onScreenSessions[chatId] ?? 0) - 1
        onScreenSessions[chatId] = count > 0 ? count : nil
    }

    /// Warm the most recently active sessions, up to the live limit: stores
    /// hydrate from disk instantly and keep their rooms syncing, so opening
    /// one never shows a loading state. Any other chat hydrates from its disk
    /// snapshot on open and catches up over one connection.
    func preloadSessions() {
        let all = overviewChats + projectlessChats + quickChats
        if let demo {
            all.forEach { _ = demo.sessionStore(for: $0.id) }  // offline, no rooms
            return
        }
        let active =
            all
            .sorted { ($0.lastMessageAt ?? $0.createdAt) > ($1.lastMessageAt ?? $1.createdAt) }
        for chat in active where sessionStores.count < Self.liveSessionLimit {
            _ = warmSessionStore(for: chat)
        }
    }

    /// Stop and drop stores beyond the live limit. A store whose local writes
    /// haven't reached the room yet stays until a later trim — its push queue
    /// is in memory only.
    func trimSessionStores() {
        for id in recentSessionIds.dropFirst(Self.liveSessionLimit) {
            guard let store = sessionStores[id] else {
                recentSessionIds.removeAll { $0 == id }
                continue
            }
            Task { @MainActor [weak self] in
                guard await !store.hasUnpushedUpdates(), let self,
                    self.sessionStores[id] === store,
                    let rank = self.recentSessionIds.firstIndex(of: id),
                    rank >= Self.liveSessionLimit,
                    self.onScreenSessions[id] == nil
                else { return }
                self.sessionStores.removeValue(forKey: id)
                self.recentSessionIds.remove(at: rank)
                store.stop()
            }
        }
    }
}
