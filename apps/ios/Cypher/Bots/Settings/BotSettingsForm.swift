// The settings form's state and rules (crates/ui/src/shell/bots/dialog.rs
// `BotDialog`): the whole definition edited at once, a new workspace's
// starting look, the devices that may host one, and the access summary
// under the permissions.

import Foundation

/// Which projects the workspace is granted: the form's three-way pick.
enum ProjectAccess: String, CaseIterable, Identifiable {
    case none, all, selected

    var id: Self { self }

    var label: String {
        switch self {
        case .none: "None"
        case .all: "All projects"
        case .selected: "Selected"
        }
    }
}

/// A device the form offers as a host.
struct BotHostOption: Identifiable, Equatable {
    var id: String
    var name: String
    var online: Bool
    var laptop: Bool
}

struct BotSettingsDraft: Equatable {
    var name = ""
    var icon: String?
    var color: String?
    /// The host to create on, or the workspace's current host when editing.
    var hostDeviceId: String?
    var access: ProjectAccess = .selected
    var selected: [String] = []
    /// Kept as they were: the form doesn't edit single-session overrides.
    var includeSessions: [String] = []
    var excludeSessions: [String] = []
    var includeArchived = false
    var transcripts = true
    var capabilities = BotCapabilities.newBot
    var instructions = ""
    /// A new workspace's chat model; nil = the host's default.
    var model: String?
    /// How its plans run.
    var plans = PlanSettings()
    /// The model, thinking and Fast mode of the sessions it starts.
    var sessionChoice = SessionChoice()
    /// When its chat starts a new topic (an existing workspace's only).
    var topics = TopicSettings()

    /// An existing workspace, as saved.
    init(bot: Bot) {
        topics = bot.topics
        name = bot.name
        icon = bot.icon
        color = bot.color
        hostDeviceId = bot.hostDeviceId
        switch bot.scope.projects {
        case .noProjects: access = .none
        case .all: access = .all
        case .selected(let ids):
            access = .selected
            selected = ids
        }
        includeSessions = bot.scope.includeSessions
        excludeSessions = bot.scope.excludeSessions
        includeArchived = bot.scope.includeArchived
        transcripts = bot.scope.transcripts
        capabilities = bot.capabilities
        instructions = bot.instructions ?? ""
        plans = bot.plans
        sessionChoice = bot.sessionChoice
    }

    /// A new workspace: the next robot face and colour, so a few made in a
    /// row tell apart without any picking; "Selected" with nothing chosen;
    /// a new workspace's capabilities.
    init(existingCount: Int, host: String?) {
        let faces = BotFace.allCases
        icon = faces[existingCount % faces.count].rawValue
        color = BotStyle.colors[existingCount % BotStyle.colors.count].key
        hostDeviceId = host
    }

    var scope: BotScope {
        BotScope(
            projects: {
                switch access {
                case .none: .noProjects
                case .all: .all
                case .selected: .selected(selected)
                }
            }(),
            includeSessions: includeSessions, excludeSessions: excludeSessions,
            includeArchived: includeArchived, transcripts: transcripts)
    }

    var trimmedName: String { name.trimmingCharacters(in: .whitespacesAndNewlines) }

    /// The instructions to save: trimmed, nil when empty.
    var savedInstructions: String? {
        let text = instructions.trimmingCharacters(in: .whitespacesAndNewlines)
        return text.isEmpty ? nil : text
    }

    /// Why it can't be saved yet, or nil.
    var problem: String? {
        if let error = Bot.nameError(name) { return error }
        if instructions.count > BotLimits.instructionsMaxChars {
            return "Instructions must be \(BotLimits.instructionsMaxChars) characters or fewer."
        }
        return scope.validationError ?? plans.validationError
    }

    /// The time limit as the picker sets it: the default stored as none,
    /// so it follows a later default.
    var timeLimit: Int {
        get { plans.timeLimit }
        set { plans.timeLimitMinutes = newValue == PlanSettings.defaultTimeLimit ? nil : newValue }
    }

    var runningMax: Int {
        get { plans.running }
        set { plans.runningMax = newValue == PlanSettings.defaultRunning ? nil : newValue }
    }

    var sessionsMax: Int {
        get { plans.sessions }
        set { plans.sessionsMax = newValue == PlanSettings.defaultSessions ? nil : newValue }
    }

    /// The level new plans are proposed at; Edit project, the default, is
    /// stored as none.
    var planLevel: PermissionLevel {
        get { plans.planLevel }
        set { plans.level = newValue == PermissionLevel.of(sandbox: nil) ? nil : newValue.sandbox }
    }

    /// The limits the picker offers, and this workspace's own.
    var timeLimitOptions: [Int] {
        Array(Set(PlanSettings.timeLimitChoices + [plans.timeLimit])).sorted()
    }

    var createRequest: CreateBotRequest {
        CreateBotRequest(
            name: trimmedName, icon: icon, color: color, instructions: savedInstructions, scope: scope, model: model,
            capabilities: capabilities)
    }

    mutating func toggle(_ spaceId: String) {
        if let ix = selected.firstIndex(of: spaceId) {
            selected.remove(at: ix)
        } else {
            selected.append(spaceId)
        }
    }

    /// Nothing beyond reading.
    var readOnly: Bool { !(capabilities.workDirectly || capabilities.coordinate || capabilities.steer) }

    /// The sessions this scope reads (bot.rs `visible_chats`): listed root
    /// sessions of granted projects or named outright, minus excluded and
    /// (unless included) archived ones.
    static func visibleSessions(_ scope: BotScope, chats: [Chat]) -> [Chat] {
        chats.filter { chat in
            guard chat.isListedSession, !scope.excludeSessions.contains(chat.id) else { return false }
            guard scope.includeArchived || !chat.archived else { return false }
            return chat.spaceId.map(scope.seesSpace) == true || scope.includeSessions.contains(chat.id)
        }
    }

    /// "Access to 12 sessions in 2 projects. Read-only." (dialog.rs).
    func accessSummary(chats: [Chat], spaces: [Space]) -> String {
        let scope = self.scope
        let sessions = Self.visibleSessions(scope, chats: chats).count
        let projects = spaces.filter { scope.seesSpace($0.id) }.count
        if sessions == 0 && projects == 0 { return "No access to any sessions yet." }
        return
            "Access to \(MemoryFormat.count(sessions, "session", "sessions")) in \(MemoryFormat.count(projects, "project", "projects")).\(readOnly ? " Read-only." : "")"
    }

    /// The counter under the instructions, once they near the limit.
    var instructionsCounter: String? {
        let count = instructions.count
        guard count >= BotLimits.instructionsMaxChars - 500 else { return nil }
        return "\(count.formatted()) / \(BotLimits.instructionsMaxChars.formatted())"
    }

    /// Devices that can host a workspace: desktop engines, not phones;
    /// online ones first, then by name.
    static func hosts(_ devices: [DeviceRow], online: (String) -> Bool) -> [BotHostOption] {
        devices.filter { !["ios", "android"].contains($0.platform.lowercased()) }
            .map {
                BotHostOption(
                    id: $0.id, name: $0.name, online: online($0.id),
                    laptop: ["macos", "darwin"].contains($0.platform.lowercased()))
            }
            .sorted { ($0.online ? 0 : 1, $0.name.lowercased()) < ($1.online ? 0 : 1, $1.name.lowercased()) }
    }

    /// Desktop engines eligible as migration destinations: excludes mobile
    /// devices and `currentHostId`, sorted online first then by name.
    static func migrationHosts(
        _ devices: [DeviceRow], currentHostId: String, online: (String) -> Bool
    ) -> [BotHostOption] {
        hosts(devices, online: online).filter { $0.id != currentHostId }
    }
}

/// Pure state and validation for moving a workspace to another desktop host.
struct BotMigrationDraft: Equatable {
    var currentHostId: String
    var targetDeviceId: String?
    /// Explicit user confirmation when moving away from an offline host.
    var confirmOfflineTakeover = false
    /// Set when the destination engine answers `migrate_bot_offline_host` even
    /// if local presence initially showed the previous host as online.
    var serverRequiresOfflineConfirmation = false

    init(currentHostId: String, hosts: [BotHostOption] = []) {
        self.currentHostId = currentHostId
        targetDeviceId = hosts.first { $0.online }?.id
    }

    /// Whether explicit offline-takeover confirmation is required.
    func needsOfflineConfirmation(currentHostOnline: Bool) -> Bool {
        !currentHostOnline || serverRequiresOfflineConfirmation
    }

    /// Whether `MigrateBot` should be sent with `forceOffline: true`.
    func forceOffline(currentHostOnline: Bool) -> Bool {
        needsOfflineConfirmation(currentHostOnline: currentHostOnline) && confirmOfflineTakeover
    }

    /// Reconciles `targetDeviceId` against the current eligible host list,
    /// selecting the first online host if none is chosen or the choice left.
    mutating func syncTarget(with hosts: [BotHostOption]) {
        if let selected = targetDeviceId, hosts.contains(where: { $0.id == selected }) {
            return
        }
        targetDeviceId = hosts.first { $0.online }?.id
    }

    /// Records a `migrate_bot_offline_host` refusal so the sheet requires an
    /// explicit confirmation before retrying with `forceOffline: true`.
    mutating func noteOfflineHostError() {
        serverRequiresOfflineConfirmation = true
        confirmOfflineTakeover = false
    }

    /// Why migration cannot start yet, or nil when ready.
    func problem(hosts: [BotHostOption], currentHostOnline: Bool) -> String? {
        guard let targetId = targetDeviceId,
            let target = hosts.first(where: { $0.id == targetId })
        else {
            return hosts.contains(where: \.online)
                ? "Pick an online destination device."
                : "No other online desktop device is available."
        }
        if target.id == currentHostId {
            return "This workspace is already hosted on that device."
        }
        if !target.online {
            return "\(target.name) is offline."
        }
        if needsOfflineConfirmation(currentHostOnline: currentHostOnline), !confirmOfflineTakeover {
            return "Confirm offline takeover before moving from an offline host."
        }
        return nil
    }

    func canMigrate(hosts: [BotHostOption], currentHostOnline: Bool) -> Bool {
        problem(hosts: hosts, currentHostOnline: currentHostOnline) == nil
    }

    /// Whether Workspace Settings should enable "Move to another device…":
    /// matches desktop `move_entry_disabled_reason` by requiring at least one
    /// online desktop destination.
    static func canOpenMigration(hosts: [BotHostOption]) -> Bool {
        hosts.contains(where: \.online)
    }

    /// Projects granted via `ProjectGrant.selected` that reside on the old host
    /// (and won't be local for `Work directly` on the new host).
    static func oldHostSelectedProjects(
        scope: BotScope, currentHostId: String, spaces: [Space]
    ) -> [Space] {
        guard case .selected(let ids) = scope.projects else { return [] }
        return spaces.filter { ids.contains($0.id) && $0.deviceId == currentHostId }
    }
}
