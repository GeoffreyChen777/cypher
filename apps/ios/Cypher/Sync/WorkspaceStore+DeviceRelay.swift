// WorkspaceStore's direct host RPCs over the device relay: folder browsing,
// refs, worktrees, model and command catalogs, file search, forks and
// restarts.

import Foundation

extension WorkspaceStore {
    /// ForkSession on the source chat's host (session_forks.rs). The host
    /// builds the new Pi session and mints its row; idempotent per
    /// `requestId`, which is also the new chat's id. The helper can take
    /// ~30s, plus quiescing the source.
    func fork(_ chat: Chat, anchor: MessageEntry, requestId: String) async throws -> ForkResponse {
        try await relayClient(for: chat.deviceId).call(
            method: "ForkSession",
            params: [
                "requestId": requestId,
                "sourceChatId": chat.id,
                "anchorMessageId": anchor.id,
            ], timeoutSeconds: 90)
    }

    /// RewindSession on the chat's host (shell fork.rs `rewind_session`):
    /// truncates the transcript in place and re-points the chat's Pi
    /// session; the doc watch shows the result. Deliberately not retried —
    /// after a lost reply a blind retry would cut at the next boundary.
    func rewind(_ chat: Chat, anchor: MessageEntry) async throws -> RewindResponse {
        try await relayClient(for: chat.deviceId).call(
            method: "RewindSession",
            params: [
                "chatId": chat.id,
                "anchorMessageId": anchor.id,
            ], timeoutSeconds: 90)
    }

    /// A side chat talks to the parent's host directly.
    func sideChat(parent: Chat, quote: String, anchorEntryId: String?, config: AppConfig?) -> SideChatStore? {
        guard let config else { return nil }
        return SideChatStore(
            parent: parent, quote: quote, anchorEntryId: anchorEntryId,
            relay: relayClient(for: parent.deviceId), config: config)
    }

    /// ListFolders on the target device (engine caps at 500 entries, hides
    /// dotfiles, stamps isRepo). nil path = the device's home directory.
    func listFolders(deviceId: String, path: String?) async -> FolderListing? {
        try? await listFoldersDetailed(deviceId: deviceId, path: path)
    }

    func listFoldersDetailed(deviceId: String, path: String?) async throws -> FolderListing {
        var params: [String: Any] = [:]
        if let path { params["path"] = path }
        return try await relayClient(for: deviceId).call(method: "ListFolders", params: params)
    }

    /// Only the file browser and session-scoped read-root RPC set, on the chat's host device.
    func workspaceBrowserCall<T: Decodable & Sendable>(
        deviceId: String, method: String,
        params: [String: Any]
    ) async throws -> T {
        guard
            [
                "ListWorkspaceFiles", "ReadWorkspaceFile", "ReadWorkspaceFileChunk", "GetCheckoutDiff",
                "ListChatFileRoots", "GrantChatReadRoot",
            ].contains(method)
        else {
            throw RelayError.notConnected
        }
        return try await relayClient(for: deviceId).call(method: method, params: params, timeoutSeconds: 30)
    }

    /// ResolveGitRef on the chat's host: what a reply's `#12`, sha or GitHub
    /// link is (a card), or why it can't say.
    func resolveGitRef(deviceId: String, chatId: String, ref: GitRef) async throws -> GitRefResolution {
        try await relayClient(for: deviceId)
            .call(method: "ResolveGitRef", params: ["chatId": chatId, "ref": ref.wire], timeoutSeconds: 20)
    }

    /// ListRefs on the target device — branches with current/worktree markers
    /// (default branch first, per the engine's ordering).
    func listRefs(deviceId: String, repoPath: String) async -> [RepoRef]? {
        try? await relayClient(for: deviceId).call(method: "ListRefs", params: ["repoPath": repoPath])
    }

    /// The phone never resolves a local Runtime or substitutes a model list.
    func piModels(deviceId: String) async throws -> [ModelInfo] {
        #if CYPHER_DEVELOPMENT
            // `-mock-providers` (dev-ios.sh argument): the engine's catalog plus
            // mock providers, or the mocks alone when the engine is unreachable.
            if ProcessInfo.processInfo.arguments.contains("-mock-providers") {
                let real = (try? await listPiModels(deviceId: deviceId)) ?? []
                let mocked = HarnessCatalog.mockProviderModels.filter { mock in !real.contains { $0.id == mock.id } }
                return real + mocked
            }
        #endif
        guard deviceOnline(deviceId) else { throw PiCatalogError.unavailable }
        return try await listPiModels(deviceId: deviceId)
    }

    /// Only the target engine's installed/enabled Pi models may be offered.
    /// Empty catalogs and transport errors are not replaced with static data.
    private func listPiModels(deviceId: String) async throws -> [ModelInfo] {
        let wire: [PiHarnessDescriptor] = try await relayClient(for: deviceId)
            .call(method: "ListHarnesses", params: [:])
        guard wire.contains(where: \.available) else {
            throw PiCatalogError.runtimeUnavailable
        }
        return try await listModels(deviceId: deviceId, harness: "pi")
    }

    /// The host's agy models; no group when it is off, not installed or
    /// doesn't know agy (an older host rejects the id), a note when its
    /// owner must sign in or reconnect on the desktop.
    func antigravityModels(deviceId: String) async -> AntigravityModels {
        guard deviceOnline(deviceId) else { return AntigravityModels() }
        do {
            let models = try await listModels(deviceId: deviceId, harness: HarnessCatalog.antigravity)
            guard !models.isEmpty else { return AntigravityModels() }
            // Whether its chats can start at all (permission control on):
            // said before the first send, not as that send's error.
            struct WireStatus: Decodable, Sendable { var permissionControl: String? }
            let status: WireStatus? = try? await relayClient(for: deviceId)
                .call(method: "GetAntigravityStatus", params: [:])
            return AntigravityModels(models: models, permissionControl: status?.permissionControl)
        } catch {
            return AntigravityModels(note: HarnessCatalog.antigravityNote(forError: RemotePiCatalog.reason(for: error)))
        }
    }

    /// The host's `AgyStatus` (crates/engine/src/rpc/antigravity.rs), read
    /// only: the phone never installs, connects or signs agy in.
    func antigravityStatus(deviceId: String, probe: Bool) async throws -> AntigravityStatus {
        guard deviceOnline(deviceId) else { throw RelayError.hostOffline }
        return try await relayClient(for: deviceId)
            .call(
                method: "GetAntigravityStatus", params: probe ? ["probe": true] : [:],
                timeoutSeconds: probe ? 30 : 10)
    }

    /// The host's Pi providers (`ListPiProviders`), read only: the phone
    /// never connects or signs a provider in.
    func piProviders(deviceId: String) async throws -> [PiProviderRow] {
        guard deviceOnline(deviceId) else { throw RelayError.hostOffline }
        let reply: PiProvidersReply = try await relayClient(for: deviceId)
            .call(method: "ListPiProviders", params: [:], timeoutSeconds: 20)
        return reply.providers
    }

    /// Raw RPC also used by the isolated mock E2E rig. Production UI calls
    /// listPiModels, which applies the installed/enabled Pi gate first.
    func listModels(deviceId: String, harness: String) async throws -> [ModelInfo] {
        struct WireModel: Decodable {
            var id: String
            var label: String
            var description: String?
            var reasoningLevels: [String]?
            var options: [ModelOption]?
            var groupDetail: String?
        }
        // A host with no cached catalog starts Pi and waits for its providers:
        // up to 10s by its own bound (crates/harness/src/pi/discovery.rs), so
        // the default deadline could give up on an answer that was coming. A
        // link that has stopped answering is caught sooner, by the relay
        // client's own watch.
        let wire: [WireModel] = try await relayClient(for: deviceId)
            .call(method: "ListModels", params: ["harness": harness], timeoutSeconds: 20)
        var seen = Set<String>()
        let rows = wire.filter { !$0.id.isEmpty && seen.insert($0.id).inserted }.map {
            ModelInfo(
                id: $0.id, label: $0.label, description: $0.description,
                reasoningLevels: $0.reasoningLevels ?? [], options: $0.options ?? [],
                groupDetail: $0.groupDetail)
        }
        return HarnessCatalog.normalizeModelRows(rows)
    }

    /// A harness's slash commands on the target device (Pi discovers them
    /// by spawning itself — a cold call can take most of 10s, hence the
    /// longer deadline). Forwardable, so the host answers directly. `table:
    /// 1` asks for the engine's whole command table (docs/design/commands.md
    /// §2.4); an older host ignores it and sends its harness's list.
    func slashCommands(deviceId: String, harness: String, chatId: String?) async throws -> [SlashCommand] {
        guard deviceOnline(deviceId) else { throw RelayError.hostOffline }
        return try await relayClient(for: deviceId)
            .call(
                method: "ListCommands", params: Self.listCommandsParams(harness: harness, chatId: chatId),
                timeoutSeconds: 20)
    }

    /// `ListCommands`' params, naming the composer's chat so the host greys
    /// what that chat refuses and offers what only it allows (`/topic` in a
    /// workspace's own chat; composer/slash.rs `list_commands_params`).
    nonisolated static func listCommandsParams(harness: String, chatId: String?) -> [String: Any] {
        var params: [String: Any] = ["harness": harness, "table": 1]
        if let chatId { params["chatId"] = chatId }
        return params
    }

    /// SearchFiles — `@` mention candidates in a chat's or space's checkout
    /// (paths only, never contents). Forwardable, so the host answers.
    func searchFiles(_ scope: MentionScope.Files, query: String) async throws -> [FileSearchMatch] {
        guard deviceOnline(scope.deviceId) else { throw RelayError.hostOffline }
        var params = scope.params
        params["query"] = query
        return try await relayClient(for: scope.deviceId).call(
            method: "SearchFiles", params: params, timeoutSeconds: 15)
    }

    /// GetPiPermissionSettings — the device's permissions.json and whether it
    /// can sandbox (the engine runs `landstrip doctor`, so it gets time).
    /// Forwardable, so the device answers.
    func permissionSettings(deviceId: String) async throws -> PermissionSnapshot {
        guard deviceOnline(deviceId) else { throw RelayError.hostOffline }
        return try await relayClient(for: deviceId).call(
            method: "GetPiPermissionSettings", params: [:], timeoutSeconds: 20)
    }

    /// SetPiPermissionSettings — the whole settings object back, fields this
    /// app does not show included; the engine keeps the rest of the file.
    func savePermissionSettings(deviceId: String, settings: PermissionSettings) async throws -> PermissionSnapshot {
        guard deviceOnline(deviceId) else { throw RelayError.hostOffline }
        return try await relayClient(for: deviceId).call(
            method: "SetPiPermissionSettings", params: try settings.params(), timeoutSeconds: 20)
    }

    /// PiSessionModes — the Pi plugins' switches for one chat (Fast mode,
    /// Scripts, orchestration, the goal), read from its Pi session file on
    /// the host. Forwardable, so the host answers directly.
    func piSessionModes(deviceId: String, chatId: String) async throws -> PiSessionModes {
        guard deviceOnline(deviceId) else { throw RelayError.hostOffline }
        return try await relayClient(for: deviceId).call(method: "PiSessionModes", params: ["chatId": chatId])
    }

    /// SetChatFastMode — a native Claude chat's Fast mode, set on its host
    /// (the driver gets `level {fastMode}`, or the next start carries it).
    func setChatFastMode(deviceId: String, chatId: String, enabled: Bool) async throws {
        struct Reply: Decodable, Sendable { var applied: Bool? }
        guard deviceOnline(deviceId) else { throw RelayError.hostOffline }
        let _: Reply = try await relayClient(for: deviceId).call(
            method: "SetChatFastMode", params: ["chatId": chatId, "enabled": enabled])
    }

    /// SetChatGoal — the goal strip's Pause / Resume / Clear on the chat's
    /// host (docs/design/commands.md §3.8).
    func setChatGoal(
        deviceId: String, chatId: String, action: String, objective: String?, answer: String?
    ) async throws -> GoalReply {
        struct Reply: Decodable, Sendable {
            var reply: String?
            var warning: Bool?
        }
        guard deviceOnline(deviceId) else { throw RelayError.hostOffline }
        var params = ["chatId": chatId, "action": action]
        if let objective { params["objective"] = objective }
        if let answer { params["answer"] = answer }
        let reply: Reply = try await relayClient(for: deviceId).call(method: "SetChatGoal", params: params)
        return GoalReply(reply: reply.reply ?? "", warning: reply.warning ?? false)
    }

    /// SearchWorkspaceHistory — a search over every topic of a workspace
    /// chat, answered by its host (docs/design/workspace-segments.md §8.3).
    func searchWorkspaceHistory(bot: Bot, query: String, limit: Int = 30) async throws -> TopicSearchReply {
        guard deviceOnline(bot.hostDeviceId) else { throw RelayError.hostOffline }
        return try await relayClient(for: bot.hostDeviceId).call(
            method: "SearchWorkspaceHistory", params: ["botId": bot.id, "query": query, "limit": limit])
    }

    /// GetTopicDigest — the frozen digest a topic's agent started with.
    func topicDigest(bot: Bot, chatId: String) async throws -> String? {
        struct Reply: Decodable, Sendable { var text: String? }
        guard deviceOnline(bot.hostDeviceId) else { throw RelayError.hostOffline }
        let reply: Reply = try await relayClient(for: bot.hostDeviceId).call(
            method: "GetTopicDigest", params: ["chatId": chatId])
        return reply.text.flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
    }

    /// NoteComposing — the owner is typing in the chat's composer.
    func noteComposing(deviceId: String, chatId: String) async throws {
        struct Reply: Decodable, Sendable {}
        guard deviceOnline(deviceId) else { throw RelayError.hostOffline }
        let _: Reply = try await relayClient(for: deviceId).call(
            method: "NoteComposing", params: ["chatId": chatId])
    }

    /// SwitchRef — `git checkout` in the given folder on the target device.
    /// Returns git's error message on failure (dirty tree, held ref, …).
    func switchRef(deviceId: String, repoPath: String, refName: String) async -> String? {
        struct Reply: Decodable { var branch: String? }
        do {
            let _: Reply = try await relayClient(for: deviceId)
                .call(method: "SwitchRef", params: ["repoPath": repoPath, "refName": refName])
            return nil
        } catch {
            return error.localizedDescription
        }
    }

    /// CreateWorktree — a fresh isolated worktree off the base ref; returns
    /// its path.
    func createWorktree(deviceId: String, repoPath: String, branch: String) async -> String? {
        struct Reply: Decodable { var path: String }
        let reply: Reply? = try? await relayClient(for: deviceId)
            .call(method: "CreateWorktree", params: ["repoPath": repoPath, "branch": branch])
        return reply?.path
    }
}
