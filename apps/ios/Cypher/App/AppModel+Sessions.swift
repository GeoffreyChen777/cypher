// AppModel session-store cache: up to `liveSessionLimit` chats stay hydrated
// in memory, while live `ChatRoom` WebSockets connect only for on-screen
// sessions, active grace windows, and unpushed local writes.

import Foundation
import SwiftUI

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

    /// The chat's store, created and hydrated from disk when missing without
    /// dialing its `ChatRoom` WebSocket unless `connectRoom` is true or a
    /// screen is already showing this chat. Doesn't touch recency.
    func warmSessionStore(for chat: Chat, connectRoom: Bool = false) -> SessionStore? {
        guard let config else { return nil }
        let shouldConnect = connectRoom || onScreenSessions[chat.id] != nil
        if let existing = sessionStores[chat.id] {
            existing.hostDeviceId = chat.deviceId
            if shouldConnect {
                if onScreenSessions[chat.id] != nil { cancelIdleDisconnect(chat.id) }
                existing.connectRoom()
            }
            return existing
        }
        let store = SessionStore(
            chatId: chat.id, config: config,
            transport: roomTransport, clock: roomClock)
        store.hostDeviceId = chat.deviceId
        let chatId = chat.id
        store.row = { [weak self] in self?.chat(id: chatId) }
        if let cache = config.e2e?.cache {
            store.keys = { e2e in cache.keys(kind: "chats", id: chatId, e2e: e2e) }
        }
        store.onRoomActivated = { [weak self] in
            self?.handleStoreRoomActivated(chatId: chatId)
        }
        store.onOutboxDrained = { [weak self] in
            self?.handleStoreOutboxDrained(chatId: chatId)
        }
        sessionStores[chat.id] = store
        if !recentSessionIds.contains(chat.id) { recentSessionIds.append(chat.id) }
        store.start(connectRoom: shouldConnect)
        return store
    }

    /// The workspace chat's store a work page reads plan bodies from
    /// (docs/design/plan-body.md §5): warmed, without touching recency.
    func planBodyStore(for chat: Chat) -> SessionStore? {
        if let demo { return demo.sessionStore(for: chat.id) }
        return warmSessionStore(for: chat)
    }

    /// The registry or the key ring changed: stores that currently want a live
    /// room connection (on-screen, active grace, or unpushed updates) look
    /// again at which room their chat names (docs/design/e2e-chats.md §5.3).
    /// Cold/warm off-screen snapshot-only stores are never spontaneously dialed.
    func reconsiderRooms() {
        for (id, store) in sessionStores {
            let wantsLive =
                onScreenSessions[id] != nil
                || idleDisconnectTasks[id] != nil
                || awaitingOutboxDrain.contains(id)
                || store.wantsRoomConnection
                || store.hasRoomClient
                || store.hasLocalPendingWrites
            guard wantsLive else { continue }
            store.reconsiderRoom()
        }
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

    /// A session screen appeared. Its store stays live and connected while any
    /// is up: on iPad another window may show the session past the recency cap.
    func sessionOnScreen(_ chatId: String) {
        onScreenSessions[chatId, default: 0] += 1
        cancelIdleDisconnect(chatId)
        sessionStores[chatId]?.connectRoom()
    }

    func sessionOffScreen(_ chatId: String) {
        let count = (onScreenSessions[chatId] ?? 0) - 1
        if count > 0 {
            onScreenSessions[chatId] = count
            return
        }
        onScreenSessions[chatId] = nil
        guard let store = sessionStores[chatId],
            store.wantsRoomConnection || store.hasRoomClient || store.hasLocalPendingWrites
        else { return }
        scheduleIdleDisconnect(chatId)
    }

    func cancelIdleDisconnect(_ chatId: String) {
        idleDisconnectTasks.removeValue(forKey: chatId)?.task.cancel()
        awaitingOutboxDrain.remove(chatId)
    }

    func cancelAllIdleDisconnects() {
        for entry in idleDisconnectTasks.values { entry.task.cancel() }
        idleDisconnectTasks.removeAll()
        awaitingOutboxDrain.removeAll()
    }

    func scheduleIdleDisconnect(_ chatId: String) {
        idleDisconnectTasks.removeValue(forKey: chatId)?.task.cancel()
        awaitingOutboxDrain.remove(chatId)
        let token = UUID()
        let graceNs = idleDisconnectGraceNs
        let clock = roomClock
        let task = Task { @MainActor [weak self] in
            if graceNs > 0 {
                await clock.sleep(nanoseconds: graceNs)
            }
            guard let self, !Task.isCancelled else { return }
            if self.idleDisconnectTasks[chatId]?.id == token {
                self.idleDisconnectTasks.removeValue(forKey: chatId)
            }
            await self.disconnectIfIdleOrAwaitDrain(chatId: chatId)
        }
        idleDisconnectTasks[chatId] = (token, task)
    }

    private func disconnectIfIdleOrAwaitDrain(chatId: String) async {
        guard onScreenSessions[chatId] == nil,
            let store = sessionStores[chatId],
            store.wantsRoomConnection || store.hasRoomClient
        else {
            awaitingOutboxDrain.remove(chatId)
            return
        }
        // Record awaiting drain BEFORE suspending on actor state so an
        // outboxDrained callback racing our check cannot be missed.
        awaitingOutboxDrain.insert(chatId)
        if await store.disconnectRoom() {
            awaitingOutboxDrain.remove(chatId)
            return
        }
        guard onScreenSessions[chatId] == nil,
            sessionStores[chatId] === store,
            store.wantsRoomConnection || store.hasRoomClient
        else {
            awaitingOutboxDrain.remove(chatId)
            return
        }
        // Re-check once in case the outbox drained right before `disconnectRoom`
        // returned false; otherwise stay in `awaitingOutboxDrain` until drained.
        if awaitingOutboxDrain.contains(chatId),
            !(await store.hasUnpushedUpdates()),
            await store.disconnectRoom()
        {
            awaitingOutboxDrain.remove(chatId)
        }
    }

    private func handleStoreRoomActivated(chatId: String) {
        guard onScreenSessions[chatId] == nil,
            idleDisconnectTasks[chatId] == nil,
            !awaitingOutboxDrain.contains(chatId)
        else { return }
        scheduleIdleDisconnect(chatId)
    }

    private func handleStoreOutboxDrained(chatId: String) {
        guard onScreenSessions[chatId] == nil, let store = sessionStores[chatId] else { return }
        if awaitingOutboxDrain.contains(chatId) {
            Task { @MainActor [weak self] in
                guard let self,
                    self.onScreenSessions[chatId] == nil,
                    self.sessionStores[chatId] === store,
                    self.awaitingOutboxDrain.contains(chatId)
                else { return }
                if await store.disconnectRoom() {
                    self.awaitingOutboxDrain.remove(chatId)
                    self.trimSessionStores()
                }
            }
        } else if idleDisconnectTasks[chatId] == nil,
            store.wantsRoomConnection || store.hasRoomClient
        {
            scheduleIdleDisconnect(chatId)
        } else {
            trimSessionStores()
        }
    }

    /// Warm the most recently active sessions, up to the live limit: stores
    /// hydrate their local snapshots from disk into memory without opening
    /// `ChatRoom` WebSockets, so opening one renders immediately and connects
    /// on demand.
    func preloadSessions() {
        let regular = overviewChats + projectlessChats + quickChats
        if let demo {
            regular.forEach { _ = demo.sessionStore(for: $0.id) }  // offline, no rooms
            if let activeWorkspaceId {
                preloadWorkspaceOpenTopics(botId: activeWorkspaceId)
            }
            return
        }
        if let activeWorkspaceId {
            preloadWorkspaceOpenTopics(botId: activeWorkspaceId)
        }
        let active =
            regular
            .sorted { ($0.lastMessageAt ?? $0.createdAt) > ($1.lastMessageAt ?? $1.createdAt) }
        for chat in active where sessionStores.count < Self.liveSessionLimit {
            _ = warmSessionStore(for: chat, connectRoom: false)
        }
        if sessionStores.count < Self.liveSessionLimit, let data {
            let openTopicChats = workspaceOpenTopicChats(in: data)
            for chat in openTopicChats where sessionStores.count < Self.liveSessionLimit {
                _ = warmSessionStore(for: chat, connectRoom: false)
            }
        }
    }

    /// Warm up to `openTopicsSoftCap` open parallel topics of `botId` using
    /// snapshot-only disk hydration (`connectRoom: false` — zero extra
    /// `ChatRoom` WebSockets) so switching topics renders warm entries at once.
    func preloadWorkspaceOpenTopics(botId: String) {
        activeWorkspaceId = botId
        guard let data, let bot = data.bot(id: botId) else { return }
        let chatsToWarm = openTopicChatsToWarm(for: bot, in: data)
        if let demo {
            chatsToWarm.forEach { _ = demo.sessionStore(for: $0.id) }  // offline, no rooms
            return
        }
        for chat in chatsToWarm {
            _ = warmSessionStore(for: chat, connectRoom: false)
        }
        trimSessionStores()
    }

    private func openTopicChatsToWarm(for bot: Bot, in data: any WorkspaceData) -> [Chat] {
        let openTopics = visibleOpenTopics(of: bot, primaryChat: focusedTopicChatId(for: bot))
        var chats: [Chat] = []
        var seen: Set<String> = []
        for topic in openTopics.prefix(openTopicsSoftCap) {
            if let chat = data.chat(id: topic.chatId), seen.insert(chat.id).inserted {
                chats.append(chat)
            }
        }
        if chats.isEmpty, let primary = data.botChat(bot), seen.insert(primary.id).inserted {
            chats.append(primary)
        }
        return chats
    }

    private func workspaceOpenTopicChats(in data: any WorkspaceData) -> [Chat] {
        var chats: [Chat] = []
        var seen: Set<String> = []
        for bot in data.bots {
            for chat in openTopicChatsToWarm(for: bot, in: data) where seen.insert(chat.id).inserted {
                chats.append(chat)
            }
        }
        return chats.sorted { ($0.lastMessageAt ?? $0.createdAt) > ($1.lastMessageAt ?? $1.createdAt) }
    }

    /// Open topic chat ids of the active workspace protected from premature
    /// eviction while bounded inside `liveSessionLimit`.
    private func protectedWorkspaceTopicIds() -> [String] {
        guard let activeWorkspaceId, let data, let bot = data.bot(id: activeWorkspaceId) else {
            return []
        }
        return openTopicChatsToWarm(for: bot, in: data).map(\.id)
    }

    /// Stores kept warm in memory: every on-screen session, followed by the
    /// active workspace's open topics (up to `openTopicsSoftCap`), followed by
    /// the most recent sessions up to `liveSessionLimit`.
    private func keptSessionIds() -> Set<String> {
        var kept = Set(onScreenSessions.keys.filter { sessionStores[$0] != nil })
        for id in protectedWorkspaceTopicIds() where sessionStores[id] != nil {
            guard kept.count < Self.liveSessionLimit || onScreenSessions[id] != nil else { break }
            kept.insert(id)
        }
        for id in recentSessionIds where sessionStores[id] != nil {
            guard kept.count < Self.liveSessionLimit else { break }
            kept.insert(id)
        }
        return kept
    }

    /// Stop and drop stores beyond the live limit. A store whose local writes
    /// haven't reached the room yet stays until a later trim — its push queue
    /// is in memory only.
    func trimSessionStores() {
        recentSessionIds.removeAll { sessionStores[$0] == nil }
        let kept = keptSessionIds()
        let candidates = sessionStores.keys.filter { !kept.contains($0) }
        for id in candidates {
            guard let store = sessionStores[id] else { continue }
            Task { @MainActor [weak self] in
                guard await !store.hasUnpushedUpdates(), let self,
                    self.sessionStores[id] === store,
                    !self.keptSessionIds().contains(id),
                    self.onScreenSessions[id] == nil
                else { return }
                self.cancelIdleDisconnect(id)
                self.sessionStores.removeValue(forKey: id)
                self.recentSessionIds.removeAll { $0 == id }
                store.stop()
            }
        }
    }
}

/// Keeps `AppModel.sessionOnScreen` / `sessionOffScreen` balanced across view
/// appearance, dynamic `chatId` switches, and disappearance.
private struct SessionScreenTracking: ViewModifier {
    @Environment(AppModel.self) private var model
    let chatId: String?
    let releaseOnLeave: Bool
    @State private var visible = false
    @State private var trackedChatId: String?

    func body(content: Content) -> some View {
        content
            .onAppear {
                visible = true
                syncTracking(to: chatId)
            }
            .onChange(of: chatId) { _, next in
                if visible { syncTracking(to: next) }
            }
            .onDisappear {
                visible = false
                syncTracking(to: nil)
            }
    }

    private func syncTracking(to next: String?) {
        guard trackedChatId != next else { return }
        if let previous = trackedChatId {
            trackedChatId = nil
            model.sessionOffScreen(previous)
            if releaseOnLeave { model.releaseSessionStore(chatId: previous) }
        }
        if let next {
            trackedChatId = next
            model.sessionOnScreen(next)
        }
    }
}

extension View {
    /// Marks `chatId` on screen while this view is visible, cleanly handling
    /// `chatId` changes and releasing off-screen stores on exit.
    func trackSessionOnScreen(_ chatId: String?, releaseOnLeave: Bool = true) -> some View {
        modifier(SessionScreenTracking(chatId: chatId, releaseOnLeave: releaseOnLeave))
    }
}
