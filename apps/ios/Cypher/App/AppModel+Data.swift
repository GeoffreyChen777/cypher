// AppModel data accessors: one path for views over the demo dataset or the
// live workspace, plus the chat/space actions behind them.

import Foundation
import Network
import SwiftUI

extension AppModel {
    // MARK: Data accessors (one path for views over demo or live data)

    /// The active workspace: the offline demo, or the live registry mirror.
    var data: (any WorkspaceData)? {
        if let demo { return demo }
        return workspace
    }

    var spaces: [Space] { data?.spaces ?? [] }
    var allChats: [Chat] { data?.chats ?? [] }
    var sessionRows: [String: SessionRow] { data?.sessions ?? [:] }

    func subagents(for parent: Chat, store: SessionStore, now: Int64) -> [SubagentPanelEntry] {
        let session = sessionRows[parent.id]
        let snapshot = session?.deviceId == parent.deviceId ? session?.subagents ?? [] : []
        return SubagentProjection.aggregate(
            parent: parent, transcript: store.entries,
            snapshot: snapshot, chats: allChats, sessions: sessionRows, now: now)
    }

    var connected: Bool { data?.connected == true }

    var overviewChats: [Chat] { data?.overviewChats ?? [] }

    /// Active sessions outside any live project (see WorkspaceData).
    var projectlessChats: [Chat] { data?.projectlessChats ?? [] }

    /// Active quick chats across devices.
    var quickChats: [Chat] { data?.quickChats ?? [] }

    /// Every active session, recency order (Home's list).
    var activeChats: [Chat] { data?.activeChats ?? [] }

    /// Registered devices, online first then by name (the quick-chat
    /// palette's order, minus "this device": the phone isn't one).
    var devices: [DeviceRow] {
        (data?.devices ?? []).sorted { a, b in
            let (oa, ob) = (deviceOnline(a.id), deviceOnline(b.id))
            if oa != ob { return oa }
            return a.name.localizedStandardCompare(b.name) == .orderedAscending
        }
    }

    /// Quick chat's first two steps: the host makes the scratch folder, then
    /// the chat row is minted there without a project. Returns the chat id.
    func createQuickChat(deviceId: String, config: ChatConfig, encrypted: Bool? = nil) async throws -> String {
        guard let data else { throw RelayError.notConnected }
        return try await data.createQuickChat(deviceId: deviceId, config: config, encrypted: encrypted)
    }

    enum ForkOutcome: Equatable {
        case created(chatId: String)
        case failed(String)
    }

    /// Session Fork v1: a new chat from this transcript up to `anchor` —
    /// before a user message (its text comes back as the draft), or after
    /// an assistant reply.
    func forkSession(_ chat: Chat, anchor: MessageEntry) async -> ForkOutcome {
        guard let data else { return .failed("Not connected") }
        let key = "\(chat.id)#\(anchor.id)"
        let requestId = forkRequestIds[key] ?? UUID().uuidString.lowercased()
        forkRequestIds[key] = requestId
        do {
            let response = try await data.fork(chat, anchor: anchor, requestId: requestId)
            forkRequestIds[key] = nil
            switch response {
            case .created(let chatId, _, let composerText):
                if let composerText, !composerText.isEmpty { pendingDrafts[chatId] = composerText }
                return .created(chatId: chatId)
            case .unavailable(let message):
                return .failed(message)
            }
        } catch RelayError.rpc(let message) where message.lowercased().contains("unknown method") {
            forkRequestIds[key] = nil
            return .failed("Forking needs a newer Cypher on \(deviceName(chat.deviceId)).")
        } catch {
            return .failed("Couldn't fork — \(error.localizedDescription)")
        }
    }

    enum RewindOutcome: Equatable {
        /// The notice to show (shell fork.rs: "Conversation restarted — …").
        case rewound(notice: String)
        case failed(String)
    }

    /// Session Rewind: restart `chat` at `anchor` in place. A user anchor's
    /// text comes back as the composer's draft (seeded only into an empty
    /// composer, as on the desktop).
    func rewindSession(_ chat: Chat, anchor: MessageEntry) async -> RewindOutcome {
        guard let data else { return .failed("Not connected") }
        do {
            switch try await data.rewind(chat, anchor: anchor) {
            case .rewound(let composerText, let removed):
                if let composerText, !composerText.isEmpty {
                    pendingDrafts[chat.id] = composerText
                    draftOffers &+= 1
                }
                let count = removed == 1 ? "1 message" : "\(removed) messages"
                return .rewound(notice: "Conversation restarted — \(count) removed")
            case .unavailable(let message):
                return .failed("Can't restart here: \(message)")
            }
        } catch RelayError.rpc(let message) where message.lowercased().contains("unknown method") {
            return .failed("Restarting needs a newer Cypher on \(deviceName(chat.deviceId)).")
        } catch {
            return .failed("Couldn't restart — \(error.localizedDescription)")
        }
    }

    /// The composer's seeded draft for a session, once.
    func takePendingDraft(chatId: String) -> String? {
        pendingDrafts.removeValue(forKey: chatId)
    }

    /// The steers a refused run handed back to this chat's composer
    /// (ReturnedSteers.swift): the live notice's draft, once per notice.
    func takeReturnedDraft(chatId: String, now: Int64 = Int64(Date().timeIntervalSince1970 * 1000)) -> String? {
        guard let notice = sessionRow(chatId: chatId)?.notice, let draft = notice.draft, notice.isLive(now: now) else {
            return nil
        }
        let key = "\(chatId)#\(notice.at)"
        guard !returnedDrafts.contains(key) else { return nil }
        returnedDrafts.insert(key)
        return draft
    }

    /// A side chat about `quote`, on the parent's host.
    func sideChat(parent: Chat, quote: String, anchorEntryId: String?) -> SideChatStore? {
        data?.sideChat(parent: parent, quote: quote, anchorEntryId: anchorEntryId, config: config)
    }

    /// Rename (desktop Rename…): trimmed; an empty title is ignored.
    func renameChat(chatId: String, title: String) {
        let title = title.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty else { return }
        data?.rename(chatId: chatId, title: title)
    }

    /// Permanently delete a session (and its subagent children). Returns a
    /// notice when part of the cleanup couldn't happen.
    func deleteChat(_ chat: Chat) async -> String? {
        guard let data else { return "Not connected" }
        let notice = await data.deleteChat(chat, hostOnline: deviceOnline(chat.deviceId))
        cancelIdleDisconnect(chat.id)
        sessionStores.removeValue(forKey: chat.id)?.stop()
        recentSessionIds.removeAll { $0 == chat.id }
        return notice
    }

    func chats(in spaceId: String) -> [Chat] {
        data?.chats(in: spaceId) ?? []
    }

    /// A list's sessions under the view menu's time filter and sort.
    func listed(_ chats: [Chat], options: SessionListOptions) -> [Chat] {
        options.arrange(chats, now: nowMs(), indicator: indicator(for:))
    }

    /// A project's sessions as its list shows them.
    func listedChats(in spaceId: String, options: SessionListOptions) -> [Chat] {
        listed(chats(in: spaceId), options: options)
    }

    /// Home's search over a session: title, last message, project, device.
    func matches(_ chat: Chat, query: String) -> Bool {
        SessionSearch.matches(
            chat, query: query, project: space(for: chat)?.displayName, device: deviceName(chat.deviceId))
    }

    /// The project cards under the view menu's time filter and sort.
    func listedSpaces(options: SessionListOptions) -> [Space] {
        options.arrange(
            spaces: spaces, activeChats: overviewChats, now: nowMs(),
            indicator: indicator(for:), deviceName: deviceName)
    }

    func chat(id: String) -> Chat? {
        data?.chat(id: id)
    }

    /// state.rs `space_for_chat` — nil for a dangling/missing space_id.
    func space(for chat: Chat) -> Space? {
        guard let spaceId = chat.spaceId else { return nil }
        return spaces.first { $0.id == spaceId }
    }

    func indicator(for chat: Chat) -> ChatIndicator {
        data?.indicator(for: chat) ?? .idle
    }

    func spaceIndicator(_ spaceId: String) -> ChatIndicator? {
        ChatIndicator.projectSummary(chats(in: spaceId).map { indicator(for: $0) })
    }

    func deviceName(_ deviceId: String) -> String {
        data?.devices.first { $0.id == deviceId }?.name ?? deviceId
    }

    func deviceOnline(_ deviceId: String) -> Bool {
        data?.deviceOnline(deviceId) ?? false
    }

    /// The session row (live status, context usage) behind a chat.
    func sessionRow(chatId: String) -> SessionRow? {
        data?.sessions[chatId]
    }

    /// The slash commands of a harness (the chat's) on its host device, for
    /// `chatId` when the menu belongs to one.
    func listCommands(deviceId: String, harness: String, chatId: String? = nil) async throws -> [SlashCommand] {
        guard let data else { throw RelayError.hostOffline }
        return try await data.slashCommands(deviceId: deviceId, harness: harness, chatId: chatId)
    }

    /// A device's Antigravity status (Settings → Providers → Antigravity,
    /// read only).
    func antigravityStatus(deviceId: String, probe: Bool) async throws -> AntigravityStatus {
        guard let data else { throw RelayError.hostOffline }
        let status = try await data.antigravityStatus(deviceId: deviceId, probe: probe)
        noteAntigravityControl(status.permissionControl, deviceId: deviceId)
        return status
    }

    /// A fresh read of a host's agy permission control reaches every
    /// composer at once (round 6 N3): a composer of an agy chat on that host
    /// shows its control line and Send state from this, not from whenever
    /// its model list was last loaded. Only a host already known to offer
    /// agy is noted.
    func noteAntigravityControl(_ control: String?, deviceId: String) {
        guard antigravityControl[deviceId] != nil || antigravityNotes[deviceId] != nil,
            let control, antigravityControl[deviceId] != control
        else { return }
        antigravityControl[deviceId] = control
    }

    /// A device's Pi providers (Settings → Providers, read only).
    func piProviders(deviceId: String) async throws -> [PiProviderRow] {
        guard let data else { throw RelayError.hostOffline }
        return try await data.piProviders(deviceId: deviceId)
    }

    /// A device's permission settings (Settings → Permissions).
    func permissionSettings(deviceId: String) async throws -> PermissionSnapshot {
        guard let data else { throw RelayError.hostOffline }
        return try await data.permissionSettings(deviceId: deviceId)
    }

    func savePermissionSettings(deviceId: String, settings: PermissionSettings) async throws -> PermissionSnapshot {
        guard let data else { throw RelayError.hostOffline }
        let snapshot = try await data.savePermissionSettings(deviceId: deviceId, settings: settings)
        // Permission control decides whether agy chats can start: the
        // composers follow the save (round 6 N3).
        if antigravityControl[deviceId] != nil {
            _ = try? await antigravityStatus(deviceId: deviceId, probe: false)
        }
        return snapshot
    }

    /// What the chat's Pi switches are set to, for the `/` menu's badges.
    func piSessionModes(deviceId: String, chatId: String) async throws -> PiSessionModes {
        guard let data else { throw RelayError.hostOffline }
        return try await data.piSessionModes(deviceId: deviceId, chatId: chatId)
    }

    /// Switch a native Claude chat's Fast mode on its host.
    func setChatFastMode(deviceId: String, chatId: String, enabled: Bool) async throws {
        guard let data else { throw RelayError.hostOffline }
        try await data.setChatFastMode(deviceId: deviceId, chatId: chatId, enabled: enabled)
    }

    /// The goal strip's Pause / Resume / Clear on the chat's host.
    func setChatGoal(deviceId: String, chatId: String, action: String) async throws -> String {
        guard let data else { throw RelayError.hostOffline }
        return try await data.setChatGoal(deviceId: deviceId, chatId: chatId, action: action)
    }

    /// `SetChatGoal` with an objective (edit) or an answer (a blocked goal's
    /// Needs you card).
    func setChatGoal(
        deviceId: String, chatId: String, action: String, objective: String?, answer: String?
    ) async throws -> GoalReply {
        guard let data else { throw RelayError.hostOffline }
        return try await data.setChatGoal(
            deviceId: deviceId, chatId: chatId, action: action, objective: objective, answer: answer)
    }

    /// The owner is typing in a chat: its goal holds its next message.
    func noteComposing(deviceId: String, chatId: String) async throws {
        guard let data else { throw RelayError.hostOffline }
        try await data.noteComposing(deviceId: deviceId, chatId: chatId)
    }

    /// SearchFiles on the device that owns the checkout, for `@` mentions.
    func searchFiles(_ scope: MentionScope.Files, query: String) async throws -> [FileSearchMatch] {
        guard let data else { throw RelayError.hostOffline }
        return try await data.searchFiles(scope, query: query)
    }

    /// The `@session` references' snapshots, in mention order (composer.rs
    /// send path). Each comes from this phone's synced copy of the session,
    /// so a sleeping laptop's sessions stay referenceable; a copy that has
    /// never synced fails the send rather than dropping the reference.
    func sessionReferences(_ ids: [String]) async throws -> [SessionReference] {
        var references: [SessionReference] = []
        for id in ids {
            guard let chat = chat(id: id) else {
                throw SessionReferenceError(
                    "A referenced session no longer exists — remove the @session reference and try again.")
            }
            references.append(
                SessionReference(
                    title: Mentions.sessionTitle(chat),
                    context: try await referenceContext(chat)))
        }
        return references
    }

    private func referenceContext(_ chat: Chat) async throws -> String {
        if let demo {
            let entries = SessionReferences.entries(demo.sessionStore(for: chat.id).fedEntries)
            return SessionReferences.boundedContext(entries) ?? ""
        }
        guard let store = warmSessionStore(for: chat) else {
            throw SessionReferenceError("Couldn't load the referenced session — check your connection and try again.")
        }
        await store.waitForInitialProjection()
        // A copy that already has content from disk/memory is current enough;
        // a cold empty one connects on demand, waits for its backfill to land
        // and go quiet, and respects idle disconnect afterward.
        if store.entries.isEmpty {
            sessionOnScreen(chat.id)
            defer {
                sessionOffScreen(chat.id)
                releaseSessionStore(chatId: chat.id)
            }
            let clock = roomClock
            let deadline = clock.now() &+ Self.referenceTimeoutNs
            var revision = store.revision
            var quietSince: UInt64?
            while clock.now() < deadline {
                await clock.sleep(nanoseconds: Self.referencePollIntervalNs)
                try Task.checkCancellation()
                if store.revision != revision {
                    revision = store.revision
                    quietSince = store.entries.isEmpty ? nil : clock.now()
                } else if let quietSince, clock.now() - quietSince >= Self.referenceSettleNs {
                    break
                }
            }
            if store.entries.isEmpty, !store.connected {
                throw SessionReferenceError(
                    "This phone has no synced copy of “\(Mentions.sessionTitle(chat))” yet — try again once it loads.")
            }
        }
        return SessionReferences.boundedContext(await store.referenceEntries()) ?? ""
    }

    /// The models the chat's host offers; never a local substitute.
    func listPiModels(deviceId: String) async throws -> [ModelInfo] {
        guard let data else { throw PiCatalogError.unavailable }
        return try await data.piModels(deviceId: deviceId)
    }

    /// A session composer's models: the host's Pi catalog, then its
    /// Antigravity models when it offers them (docs/design/antigravity.md
    /// §Q5; best effort: a host that is off, signed out or too old for agy
    /// leaves Pi's list as it is, and a signed-out one leaves a note).
    func listChatModels(deviceId: String) async throws -> [ModelInfo] {
        guard let data else { throw PiCatalogError.unavailable }
        // Both asks at once; the agy one is never what fails the list.
        let agy = Task { await data.antigravityModels(deviceId: deviceId) }
        let pi: [ModelInfo]
        do {
            pi = try await data.piModels(deviceId: deviceId)
        } catch {
            agy.cancel()
            throw error
        }
        let result = await agy.value
        antigravityNotes[deviceId] = result.note
        antigravityControl[deviceId] = result.permissionControl
        return pi + HarnessCatalog.antigravityRows(result.models)
    }

    /// The pick a chat's next send carries in place of its row's config.
    func pendingRuntimePick(for chat: Chat) -> ChatConfig? {
        HarnessCatalog.livePendingPick(pendingRuntimePicks[chat.id], row: chat.config)
    }

    /// Refs of the space's repo (git spaces only).
    func listRefs(space: Space) async -> [RepoRef]? {
        await data?.listRefs(deviceId: space.deviceId, repoPath: space.path)
    }

    /// Draft-mode checkout switch: `git checkout` in the SPACE's folder.
    /// Returns an error message, or nil on success.
    func switchSpaceRef(space: Space, refName: String) async -> String? {
        guard let data else { return "Not connected" }
        return await data.switchRef(deviceId: space.deviceId, repoPath: space.path, refName: refName)
    }

    /// CreateWorktree off the base ref; returns the new worktree's path.
    func createWorktree(space: Space, base: String) async -> String? {
        await data?.createWorktree(deviceId: space.deviceId, repoPath: space.path, branch: base)
    }

    @discardableResult
    func createChat(
        space: Space, config chatConfig: ChatConfig,
        branch: String? = nil, cwd: String? = nil, encrypted: Bool? = nil
    ) -> String? {
        data?.createChat(space: space, config: chatConfig, branch: branch, cwd: cwd, encrypted: encrypted)
    }

    /// Browse folders on a remote device (the desktop add-space palette's data
    /// path); nil path = the device's home directory.
    func listFolders(deviceId: String, path: String?) async -> FolderListing? {
        await data?.listFolders(deviceId: deviceId, path: path)
    }

    @discardableResult
    func createSpace(deviceId: String, path: String, gitDetected: Bool = false) async -> String? {
        await data?.createSpace(deviceId: deviceId, path: path, gitDetected: gitDetected)
    }

    /// Archived chats under the same scope as the list above the shelf.
    func archivedChats(in spaceId: String? = nil) -> [Chat] {
        data?.archivedChats(in: spaceId) ?? []
    }

    func archive(chatId: String) { data?.setArchived(chatId: chatId, archived: true) }
    func unarchive(chatId: String) { data?.setArchived(chatId: chatId, archived: false) }

    func setChatConfig(chatId: String, config: ChatConfig) {
        data?.setChatConfig(chatId: chatId, config: config)
        // Signed, so a host that only accepts paired devices launches with
        // it (the composer changes settings inside an open chat).
        sessionStores[chatId]?.recordLaunchConfig(config)
    }

    func markSeen(chatId: String) {
        data?.markSeen(chatId: chatId)
    }

    /// Whether live sync rooms are active (signed in, not offline demo).
    var hasActiveRooms: Bool {
        workspace != nil || sessionStores.values.contains { $0.wantsRoomConnection || $0.hasRoomClient }
    }

    /// Persist every open doc now (app backgrounding and keep-alive expiration).
    func flushDocs() {
        workspace?.flushToDisk()
        sessionStores.values.forEach { $0.flushToDisk() }
    }

    /// Backgrounding hook: persist immediately, then hold a short UIKit
    /// background task (~25-30s) while signed in so WebSockets stay live across
    /// brief app switches. When iOS expires the task before foregrounding,
    /// flush updates synced during the grace window and mark suspension so the
    /// next foreground immediately redials instead of probing dead sockets.
    func didEnterBackground() {
        flushDocs()
        workspace?.snapshotOnlineDevicesForSuspension()
        backgroundKeepAlive.didEnterBackground(hasActiveRooms: hasActiveRooms) { [weak self] in
            guard let self else { return }
            self.workspace?.snapshotOnlineDevicesForSuspension()
            self.flushDocs()
        }
    }

    /// Foreground hook: end any active background task and wake active rooms.
    /// - Case A (returned before keep-alive expiration / short switch): sockets
    ///   stayed live — lightweight non-disruptive kick on workspace and active
    ///   (on-screen or unpushed) sessions with zero teardown.
    /// - Case B (after suspension): immediately tear down suspended sockets and
    ///   redial workspace plus on-screen / unpushed sessions, while clean
    ///   off-screen grace stores disconnect instead of redialing.
    @discardableResult
    func foregrounded() -> BackgroundKeepAlive.ForegroundResult {
        let resume = backgroundKeepAlive.didBecomeActive()
        trimSessionStores()
        kickActiveRooms(
            afterSuspension: resume.afterSuspension,
            disconnectCleanOffScreenGrace: resume.afterSuspension)
        return resume
    }

    /// Network path recovery / interface handover hook (called by `NWPathMonitor`
    /// and directly by tests): kicks workspace plus on-screen/pending sessions,
    /// and disconnects clean off-screen grace stores instead of redialing them.
    func handleNetworkPathRecovery(key: String) {
        roomLog.info("network path recovered (\(key, privacy: .public)); kicking active rooms")
        kickActiveRooms(afterSuspension: false, disconnectCleanOffScreenGrace: true)
    }

    private func kickActiveRooms(afterSuspension: Bool, disconnectCleanOffScreenGrace: Bool) {
        workspace?.kickRoom(afterSuspension: afterSuspension)
        for (id, store) in sessionStores {
            if onScreenSessions[id] != nil {
                store.kickRoom(afterSuspension: afterSuspension)
                continue
            }
            let hasLiveOrGrace =
                store.wantsRoomConnection
                || store.hasRoomClient
                || idleDisconnectTasks[id] != nil
                || awaitingOutboxDrain.contains(id)
            guard hasLiveOrGrace || store.hasLocalPendingWrites else { continue }
            Task { @MainActor [weak self] in
                guard let self, self.sessionStores[id] === store else { return }
                if self.onScreenSessions[id] != nil {
                    store.kickRoom(afterSuspension: afterSuspension)
                    return
                }
                let hasUnpushed = await store.hasUnpushedUpdates()
                guard self.sessionStores[id] === store else { return }
                if self.onScreenSessions[id] != nil {
                    store.kickRoom(afterSuspension: afterSuspension)
                    return
                }
                if hasUnpushed {
                    store.connectRoom()
                    store.kickRoom(afterSuspension: afterSuspension)
                    return
                }
                guard disconnectCleanOffScreenGrace else { return }
                if await store.disconnectRoom() {
                    self.cancelIdleDisconnect(id)
                } else if self.onScreenSessions[id] == nil, self.sessionStores[id] === store {
                    // A local write raced in and blocked disconnect; revive it
                    // and keep idle disconnect armed.
                    store.kickRoom(afterSuspension: afterSuspension)
                    if self.idleDisconnectTasks[id] == nil && !self.awaitingOutboxDrain.contains(id) {
                        self.scheduleIdleDisconnect(id)
                    }
                }
            }
        }
    }

    /// Kick rooms the moment the network path recovers or hops interfaces
    /// (wifi drop-and-return while foregrounded, wifi→cellular handover).
    /// Without this the clients sleep out their full reconnect backoff — up
    /// to 30s of dead sidebar on exactly the flaky networks (airplane wifi)
    /// where the OS knows recovery happened the instant it did. Kicks are
    /// idempotent: fresh backoff + immediate redial or a deadline-checked
    /// probe on a session that looks alive.
    func startPathMonitor() {
        guard pathMonitor == nil else { return }
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { [weak self] path in
            // Interface set is part of the key: a satisfied→satisfied hop
            // (wifi→cellular) silently kills established sockets too.
            let key =
                path.status == .satisfied
                ? "up:" + path.availableInterfaces.map(\.name).sorted().joined(separator: ",")
                : "down"
            Task { @MainActor [weak self] in
                guard let self else { return }
                let previous = self.lastPathKey
                self.lastPathKey = key
                // First callback reports the initial state — nothing to revive.
                guard let previous, previous != key, path.status == .satisfied else { return }
                self.handleNetworkPathRecovery(key: key)
            }
        }
        monitor.start(queue: DispatchQueue(label: "cypher.path-monitor"))
        pathMonitor = monitor
    }
}
