// The workspace views read and write: the live registry mirror
// (WorkspaceStore) or the offline demo (DemoDataset). AppModel forwards to
// whichever is active, so no accessor special-cases demo mode; the derived
// session lists are computed once, here, for both.

import Foundation

/// Snapshot of the History-relevant workspace records (`segments` + `work`)
/// paired with their monotonic `historyVersion`. Reading this via
/// `WorkspaceData.historySnapshot()` subscribes SwiftUI `@Observable` tracking
/// ONLY to `historyVersion`, isolating History views from unrelated `chats`,
/// `sessions`, `botActivity`, `botRoutines`, and `botDecisions` writes.
struct HistoryRecordsSnapshot: Sendable {
    var version: UInt64 = 1
    var segments: [BotSegment] = []
    var work: [BotWork] = []
}

@MainActor
protocol WorkspaceData: AnyObject {
    var devices: [DeviceRow] { get }
    var spaces: [Space] { get }
    var chats: [Chat] { get }
    var sessions: [String: SessionRow] { get }
    var connected: Bool { get }
    var chatTree: ChatTree { get }
    /// Monotonic version counter bumped whenever `botRecords.segments` or
    /// `botRecords.decisions` change, enabling O(1) cache validation in
    /// `TopicLeadMemo`. Nil falls back to value equality.
    var topicLeadVersion: UInt64? { get }
    /// Monotonic version counter bumped ONLY when `botRecords.segments` or
    /// `botRecords.work` change (never on unrelated `chats`, `sessions`, or
    /// non-history `BotRecords` fields).
    var historyVersion: UInt64 { get }
    /// Returns the latest `(historyVersion, segments, work)` snapshot while
    /// registering `@Observable` dependency ONLY on `historyVersion`.
    func historySnapshot() -> HistoryRecordsSnapshot
    func deviceOnline(_ deviceId: String) -> Bool

    // MARK: Writes

    /// `encrypted`: the new-session sheet's choice; nil follows the
    /// account's default for new chats (docs/design/e2e-chats.md §3.10).
    @discardableResult
    func createChat(space: Space, config: ChatConfig, branch: String?, cwd: String?, encrypted: Bool?) -> String
    /// Dedups on (device, path) and returns the existing space's id.
    func createSpace(deviceId: String, path: String, gitDetected: Bool) async -> String
    /// Quick chat: a scratch folder on the device, then a chat without a
    /// project there. Returns the chat id.
    func createQuickChat(deviceId: String, config: ChatConfig, encrypted: Bool?) async throws -> String
    func fork(_ chat: Chat, anchor: MessageEntry, requestId: String) async throws -> ForkResponse
    /// Restart the conversation at `anchor` inside the same chat: the host
    /// deletes everything after it (and a user anchor itself).
    func rewind(_ chat: Chat, anchor: MessageEntry) async throws -> RewindResponse
    /// Returns a notice when part of the cleanup couldn't happen.
    func deleteChat(_ chat: Chat, hostOnline: Bool) async -> String?
    func rename(chatId: String, title: String)
    /// "Encrypt this chat": the owner's request, which the host acts on.
    func requestEncryption(chatId: String)
    func cancelEncryptionRequest(chatId: String)
    func setArchived(chatId: String, archived: Bool)
    func setChatConfig(chatId: String, config: ChatConfig)
    func markSeen(chatId: String)

    // MARK: Host calls

    func sideChat(parent: Chat, quote: String, anchorEntryId: String?, config: AppConfig?) -> SideChatStore?
    func listFolders(deviceId: String, path: String?) async -> FolderListing?
    func listRefs(deviceId: String, repoPath: String) async -> [RepoRef]?
    /// `git checkout` in a folder; returns git's error, nil on success.
    func switchRef(deviceId: String, repoPath: String, refName: String) async -> String?
    func createWorktree(deviceId: String, repoPath: String, branch: String) async -> String?
    /// A harness's slash commands on a device, for `chatId` when the menu
    /// belongs to a chat (the host greys what that chat refuses).
    func slashCommands(deviceId: String, harness: String, chatId: String?) async throws -> [SlashCommand]
    func piSessionModes(deviceId: String, chatId: String) async throws -> PiSessionModes
    /// `SetChatFastMode`: a native Claude chat's Fast mode, set on its host.
    func setChatFastMode(deviceId: String, chatId: String, enabled: Bool) async throws
    /// `SetChatGoal`: pause, resume, edit (`objective`), answer (`answer`,
    /// a blocked goal's Needs you card) or clear a chat's goal on its host;
    /// returns the host's reply line and whether it is a refusal.
    func setChatGoal(
        deviceId: String, chatId: String, action: String, objective: String?, answer: String?
    ) async throws -> GoalReply
    /// `NoteComposing`: the owner is typing in the chat (the goal's hold).
    func noteComposing(deviceId: String, chatId: String) async throws
    /// `@` mention candidates in a checkout.
    func searchFiles(_ scope: MentionScope.Files, query: String) async throws -> [FileSearchMatch]
    /// The models a device's installed, enabled Pi offers.
    func piModels(deviceId: String) async throws -> [ModelInfo]
    /// The models the device's Antigravity offers (`ListModels {harness:
    /// "antigravity"}`), or why there are none to pick.
    func antigravityModels(deviceId: String) async -> AntigravityModels
    /// The device's `GetAntigravityStatus` (Settings → Providers → Antigravity, read
    /// only); `probe` asks agy for the sign-in state (no prompt, no quota).
    func antigravityStatus(deviceId: String, probe: Bool) async throws -> AntigravityStatus
    /// The device's `ListPiProviders` (Settings → Providers, read only).
    func piProviders(deviceId: String) async throws -> [PiProviderRow]
    /// A device's permission settings (Settings → Permissions).
    func permissionSettings(deviceId: String) async throws -> PermissionSnapshot
    /// Save them; the engine answers with what it saved.
    func savePermissionSettings(deviceId: String, settings: PermissionSettings) async throws -> PermissionSnapshot

    // MARK: Workspaces (live: WorkspaceStore+Bots.swift; demo: DemoDataset+Bots.swift)

    /// Every workspace, oldest first.
    var bots: [Bot] { get }
    /// Every workspace record (derived lists: WorkspaceData+Bots.swift).
    var botRecords: BotRecords { get }

    // Owner fields: local registry writes, instant and offline-safe (the
    // host watches the rows and acts on them). Each throws a
    // `BotActionError` with a sentence to show.

    /// Approve or cancel a plan that still awaits approval.
    func resolvePlan(workId: String, approve: Bool) async throws
    /// The owner's choice of a proposed or running plan's permission level
    /// (`sandbox` values, PermissionLevel).
    func setWorkLevel(workId: String, level: String) async throws
    /// Stop running work and every session it started.
    func stopWork(workId: String) async throws
    /// Give a running plan `minutes` more.
    func addWorkTime(workId: String, minutes: Int) async throws
    func resolveApproval(approvalId: String, approve: Bool) async throws
    /// Run a routine once now; `note` is extra instructions for this run.
    func runRoutine(routineId: String, note: String?) async throws
    func setRoutineEnabled(routineId: String, enabled: Bool) async throws
    /// A connection's reply mode and narrowed scope (nil = the workspace's).
    func updateConnection(connectionId: String, replyMode: ReplyMode, scope: BotScope?) async throws
    /// Revoke on both sides (the host tells the other side).
    func revokeConnection(connectionId: String) async throws
    func revokeInvite(inviteId: String) async throws
    /// Send (with the owner's edited `text`, if any) or decline a drafted
    /// answer.
    func reviewExchange(exchangeId: String, send: Bool, text: String?) async throws
    /// The kill switch: no routine runs and no new work starts.
    func setBotPaused(botId: String, paused: Bool) async throws
    func deleteShortcut(shortcutId: String) async throws
    /// Put a workspace's shortcuts in this order (ids, first to last).
    func orderShortcuts(botId: String, ids: [String]) async throws

    // Engine calls over the relay: the workspace's host when it is online,
    // else (for registry writes the engine validates) any online device.

    /// Create a workspace hosted on `deviceId`; returns it.
    func createBot(_ request: CreateBotRequest, on deviceId: String) async throws -> Bot
    /// Move an existing workspace in place onto `targetDeviceId` (`MigrateBot`).
    func migrateBot(
        botId: String, targetDeviceId: String, forceOffline: Bool, scope: BotScope?
    ) async throws -> MigrateBotReply
    /// The settings form's save: every editable field at once (nil clears
    /// an optional one; nil capabilities leave them alone).
    func updateBot(
        botId: String, name: String, icon: String?, color: String?, instructions: String?,
        scope: BotScope, capabilities: BotCapabilities?, plans: PlanSettings?, sessionChoice: SessionChoice?
    ) async throws
    /// Delete a workspace with its chats and records.
    func deleteBot(botId: String) async throws
    /// Create or edit a routine's definition; throws the engine's
    /// validation message.
    func saveRoutine(_ routine: BotRoutine) async throws
    /// Delete a routine with its sessions.
    func deleteRoutine(routineId: String) async throws
    /// Delete ended work and its background session.
    func deleteWork(workId: String) async throws
    /// A one-time invite code (the host publishes the workspace first).
    func createInvite(botId: String) async throws -> InviteCreated
    /// Connect to another user's workspace with their code.
    func redeemInvite(botId: String, code: String) async throws -> BotConnection
    /// One memory store, live: a view per change until cancelled.
    func watchMemory(scope: MemoryScope) -> AsyncThrowingStream<MemoryView, Error>
    /// One edit; returns the engine's one-line result.
    func editMemory(scope: MemoryScope, edit: MemoryEdit) async throws -> String

    // Topics (docs/design/workspace-segments.md; live: WorkspaceStore+Bots.swift
    // and +DeviceRelay.swift). The demo has none: the defaults below refuse.

    /// The owner's rewording of a decision (its `edit` field).
    func editDecision(decisionId: String, text: String) async throws
    /// Undo a decision, or restore it (its `undo` field).
    func undoDecision(decisionId: String, undone: Bool) async throws
    /// "New topic after" (`Bot.topics`).
    func setTopicSettings(botId: String, settings: TopicSettings) async throws
    /// "Summarize again" on a fallback summary (the host's close pass).
    func retryTopicSummary(botId: String, segmentId: String) async throws
    /// The host's search over every topic of the workspace chat.
    func searchWorkspaceHistory(bot: Bot, query: String, limit: Int) async throws -> TopicSearchReply
    /// The frozen digest a topic's agent started with; nil for none.
    func topicDigest(bot: Bot, chatId: String) async throws -> String?
    /// Open a new parallel topic in workspace `botId` (`OpenWorkspaceTopic`).
    func openWorkspaceTopic(
        botId: String, title: String?, prompt: String?, fromRoutineId: String?,
        model: String?, thinking: String?, fast: Bool?
    ) async throws -> OpenWorkspaceTopicReply
    /// Close/archive an open parallel topic (`ArchiveWorkspaceTopic`).
    func archiveWorkspaceTopic(botId: String, chatId: String) async throws -> ArchiveWorkspaceTopicReply
    /// Focus an open parallel topic as the workspace's primary chat (`FocusWorkspaceTopic`).
    func focusWorkspaceTopic(botId: String, chatId: String) async throws -> FocusWorkspaceTopicReply
    /// Mark a finished work item seen by the owner (`Mutate markBotWorkSeen`).
    func markBotWorkSeen(workId: String, at: Int64?) async throws
    /// Mark a routine's latest finished run seen by the owner (`Mutate markBotRoutineSeen`).
    func markBotRoutineSeen(routineId: String, at: Int64?) async throws
    /// Send a live steer prompt to a running work item (`SteerBotWork` RPC,
    /// docs/design/work-v2.md §7). Never writes steer prose to `BotWork`.
    func steerBotWork(workId: String, prompt: String, messageId: String?) async throws -> SteerBotWorkReply
}

extension Chat {
    /// A root session the lists show: not a subagent child, a workspace's
    /// chat or thread, or a memory pass.
    var isListedSession: Bool { !isChild && !isHiddenFromSessions }
}

/// `SetChatGoal`'s answer: the host's reply line, and whether it refused.
struct GoalReply: Equatable, Sendable {
    var reply: String
    var warning = false
}

/// `ListModels {harness: "antigravity"}`'s outcome on the phone.
struct AntigravityModels: Equatable, Sendable {
    var models: [ModelInfo] = []
    /// A read-only line for the picker (HarnessCatalog.antigravityNote).
    var note: String?
    /// The host's `AgyStatus.permissionControl` (`on`, `off`,
    /// `unavailable`); nil from a host that doesn't say.
    var permissionControl: String? = nil
}

extension WorkspaceData {
    var topicLeadVersion: UInt64? { nil }
    var historyVersion: UInt64 { 0 }

    func historySnapshot() -> HistoryRecordsSnapshot {
        HistoryRecordsSnapshot(
            version: historyVersion,
            segments: botRecords.segments,
            work: botRecords.work)
    }

    /// A data source without hosts (demo) has no Antigravity.
    func antigravityModels(deviceId: String) async -> AntigravityModels { AntigravityModels() }
    func antigravityStatus(deviceId: String, probe: Bool) async throws -> AntigravityStatus {
        throw RelayError.hostOffline
    }
    func piProviders(deviceId: String) async throws -> [PiProviderRow] {
        throw RelayError.hostOffline
    }

    func editDecision(decisionId: String, text: String) async throws { throw BotActionError.topicsUnavailable }
    func undoDecision(decisionId: String, undone: Bool) async throws { throw BotActionError.topicsUnavailable }
    func setTopicSettings(botId: String, settings: TopicSettings) async throws {
        throw BotActionError.topicsUnavailable
    }
    func retryTopicSummary(botId: String, segmentId: String) async throws { throw BotActionError.topicsUnavailable }
    func searchWorkspaceHistory(bot: Bot, query: String, limit: Int) async throws -> TopicSearchReply {
        throw BotActionError.topicsUnavailable
    }
    func topicDigest(bot: Bot, chatId: String) async throws -> String? { nil }
    func openWorkspaceTopic(
        botId: String, title: String? = nil, prompt: String? = nil, fromRoutineId: String? = nil
    ) async throws -> OpenWorkspaceTopicReply {
        try await openWorkspaceTopic(
            botId: botId, title: title, prompt: prompt, fromRoutineId: fromRoutineId,
            model: nil, thinking: nil, fast: nil)
    }
    func markBotWorkSeen(workId: String) async throws {
        try await markBotWorkSeen(workId: workId, at: nil)
    }
    func markBotRoutineSeen(routineId: String) async throws {
        try await markBotRoutineSeen(routineId: routineId, at: nil)
    }
    @discardableResult
    func steerBotWork(workId: String, prompt: String) async throws -> SteerBotWorkReply {
        try await steerBotWork(workId: workId, prompt: prompt, messageId: nil)
    }
    /// Pause, resume or clear (the goal strip's buttons).
    func setChatGoal(deviceId: String, chatId: String, action: String) async throws -> String {
        try await setChatGoal(deviceId: deviceId, chatId: chatId, action: action, objective: nil, answer: nil).reply
    }

    func runRoutine(routineId: String) async throws {
        try await runRoutine(routineId: routineId, note: nil)
    }

    func migrateBot(
        botId: String, targetDeviceId: String, forceOffline: Bool = false
    ) async throws -> MigrateBotReply {
        try await migrateBot(botId: botId, targetDeviceId: targetDeviceId, forceOffline: forceOffline, scope: nil)
    }

    func updateBot(
        botId: String, name: String, icon: String?, color: String?, instructions: String?,
        scope: BotScope, capabilities: BotCapabilities?
    ) async throws {
        try await updateBot(
            botId: botId, name: name, icon: icon, color: color, instructions: instructions, scope: scope,
            capabilities: capabilities, plans: nil, sessionChoice: nil)
    }

    func chat(id: String) -> Chat? {
        chats.first { $0.id == id }
    }

    /// state.rs `overview_chats`: every non-archived chat of a live space,
    /// attention-sorted.
    var overviewChats: [Chat] {
        let liveSpaceIds = Set(spaces.map(\.id))
        let live = chats.filter {
            $0.isListedSession && !$0.archived && $0.spaceId.map(liveSpaceIds.contains) == true
        }
        return sortActive(live)
    }

    /// Every active session — projects, project-less and quick chats — in
    /// recency order: Home's list.
    var activeChats: [Chat] {
        sortActive(chats.filter { $0.isListedSession && !$0.archived })
    }

    /// A space's sessions, in the sidebar's Sessions order (recency).
    ///
    /// NOT desktop's `chats_in_space`, which is creation order because there
    /// the rows are TABS and activity must never reorder tabs. The phone has
    /// no tabs — a space opens into the same list, with the same rows, as the
    /// Sessions section — so it follows that list's ordering instead.
    func chats(in spaceId: String) -> [Chat] {
        sortActive(chats.filter { $0.isListedSession && !$0.archived && $0.spaceId == spaceId })
    }

    /// Active sessions outside any live project (desktop "No project"
    /// groups: project-less chats, or ones whose project was removed).
    /// Quick chats are listed on their own.
    var projectlessChats: [Chat] {
        let liveSpaceIds = Set(spaces.map(\.id))
        return sortActive(
            chats.filter {
                $0.isListedSession && !$0.archived && !$0.isScratch
                    && !($0.spaceId.map(liveSpaceIds.contains) ?? false)
            })
    }

    /// Active quick chats, every device merged (state.rs merge_scratch_groups).
    var quickChats: [Chat] {
        sortActive(chats.filter { $0.isListedSession && !$0.archived && $0.isScratch })
    }

    /// Archived chats under an optional space scope, recency order — feeds the
    /// Archived shelf (shell/spaces.rs `render_archived_section`). Unlike
    /// `overviewChats`, a live space is not required: an archived session of a
    /// deleted space should still be reachable for unarchive.
    func archivedChats(in spaceId: String? = nil) -> [Chat] {
        sortActive(chats.filter { $0.isListedSession && $0.archived && (spaceId == nil || $0.spaceId == spaceId) })
    }

    func indicator(for chat: Chat) -> ChatIndicator {
        chatIndicator(chat: chat, live: effectiveStatus(sessions[chat.id], now: nowMs()))
    }

    /// Aggregate active sessions for the project's trailing status indicator.
    func spaceIndicator(_ spaceId: String) -> ChatIndicator? {
        ChatIndicator.projectSummary(chats(in: spaceId).map { indicator(for: $0) })
    }
}
