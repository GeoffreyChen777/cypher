// Notification wire and persisted types: unified Phase 1 semantics
// (docs/design/notifications.md, protocol/vectors/notification-semantics-v1.json),
// APNs payload, badge, preferences and device registration state.

import Foundation

enum NotificationConstants {
    /// Minimum run duration (ms) for completion alerts when duration is known.
    static let shortRunMs: Int64 = 30_000
    /// Maximum Unicode scalar values kept in a sanitized APNs `projectName`.
    static let projectNameMaxChars = 64
    /// Separator between sanitized `projectName` and semantic label in APNs titles.
    static let titleSeparator = " · "
    /// `SessionAsk.requestId` prefix identifying a blocked goal without leaking text.
    static let goalAskPrefix = "goal:"
}

/// Backward-compatible APNs alert `kind` (`"completed" | "failed" | "input"`).
enum NotificationKind: String, Codable, CaseIterable, Equatable, Hashable, Sendable {
    case completed
    case failed
    case input

    /// Legacy lock-screen title used when `eventKind` is absent.
    var legacyLabel: String {
        switch self {
        case .completed: return "Task completed"
        case .failed: return "Task failed"
        case .input: return "Your input is needed"
        }
    }
}

/// Closed Phase 1 origin kind (`cypher.sourceKind`).
enum NotificationSourceKind: String, Codable, CaseIterable, Equatable, Hashable, Sendable {
    case session
    case topic
    case plan
    case routine
    case subagent

    /// Whether this origin is inherently workspace-scoped (so APNs MUST omit
    /// `projectName` because `bots.name` is sealed in E2E).
    var isWorkspace: Bool {
        self == .topic || self == .plan || self == .routine
    }
}

/// Workspace item routing kind carried in APNs `cypher.itemKind`.
enum NotificationItemKind: String, Codable, CaseIterable, Equatable, Hashable, Sendable {
    case plan
    case approval
    case review
    case asking
    case routine
}

/// Closed Phase 1 semantic taxonomy (`cypher.eventKind`, 22 cases).
enum NotificationEventKind: String, Codable, CaseIterable, Equatable, Hashable, Sendable {
    // Action required (`kind: "input"`)
    case permissionWarning = "permission_warning"
    case permissionCommand = "permission_command"
    case permissionAccess = "permission_access"
    case permissionNetwork = "permission_network"
    case permissionTool = "permission_tool"
    case question = "question"
    case goalBlocked = "goal_blocked"
    case planProposed = "plan_proposed"
    case botApproval = "bot_approval"
    case peerReview = "peer_review"
    // Outcomes (`kind: "completed" | "failed"`)
    case sessionCompleted = "session_completed"
    case sessionFailed = "session_failed"
    case subagentCompleted = "subagent_completed"
    case subagentFailed = "subagent_failed"
    case topicReplied = "topic_replied"
    case topicFailed = "topic_failed"
    case planCompleted = "plan_completed"
    case planFailed = "plan_failed"
    case planStopped = "plan_stopped"
    case reminder = "reminder"
    case routineCompleted = "routine_completed"
    case routineFailed = "routine_failed"

    /// Backward-compatible legacy `kind` (`"completed" | "failed" | "input"`).
    var legacyKind: NotificationKind {
        switch self {
        case .permissionWarning, .permissionCommand, .permissionAccess, .permissionNetwork, .permissionTool,
            .question, .goalBlocked, .planProposed, .botApproval, .peerReview:
            return .input
        case .sessionCompleted, .subagentCompleted, .topicReplied, .planCompleted, .planStopped,
            .reminder, .routineCompleted:
            return .completed
        case .sessionFailed, .subagentFailed, .topicFailed, .planFailed, .routineFailed:
            return .failed
        }
    }

    var isActionRequired: Bool { legacyKind == .input }

    var isPermission: Bool {
        switch self {
        case .permissionWarning, .permissionCommand, .permissionAccess, .permissionNetwork, .permissionTool:
            return true
        default:
            return false
        }
    }

    /// Whether this event kind is exempt from `NotificationConstants.shortRunMs`.
    var isShortRunExempt: Bool {
        legacyKind != .completed || self == .reminder
    }

    /// Crisp short semantic label reused by APNs titles, Desktop banners, and
    /// iOS foreground banners.
    var label: String {
        switch self {
        case .permissionWarning: return "High-risk approval needed"
        case .permissionCommand: return "Command approval needed"
        case .permissionAccess: return "File access approval needed"
        case .permissionNetwork: return "Network approval needed"
        case .permissionTool: return "Tool approval needed"
        case .question: return "Question waiting"
        case .goalBlocked: return "Goal blocked"
        case .planProposed: return "Plan awaiting approval"
        case .botApproval: return "Workspace approval needed"
        case .peerReview: return "Peer reply ready for review"
        case .sessionCompleted: return "Session finished"
        case .sessionFailed: return "Session failed"
        case .subagentCompleted: return "Subagent finished"
        case .subagentFailed: return "Subagent failed"
        case .topicReplied: return "Workspace replied"
        case .topicFailed: return "Workspace reply failed"
        case .planCompleted: return "Plan completed"
        case .planFailed: return "Plan failed"
        case .planStopped: return "Plan stopped"
        case .reminder: return "Reminder"
        case .routineCompleted: return "Routine finished"
        case .routineFailed: return "Routine failed"
        }
    }

    /// Canonical source kind when `sourceKind` is omitted.
    var defaultSourceKind: NotificationSourceKind {
        switch self {
        case .permissionWarning, .permissionCommand, .permissionAccess, .permissionNetwork, .permissionTool,
            .question, .goalBlocked, .sessionCompleted, .sessionFailed:
            return .session
        case .subagentCompleted, .subagentFailed:
            return .subagent
        case .botApproval, .peerReview, .topicReplied, .topicFailed:
            return .topic
        case .planProposed, .planCompleted, .planFailed, .planStopped:
            return .plan
        case .reminder, .routineCompleted, .routineFailed:
            return .routine
        }
    }
}

enum NotificationPermissionKind: String, Codable, Equatable, Hashable, Sendable {
    case escalate
    case access
    case network
    case tool
}

enum NotificationPermissionTone: String, Codable, Equatable, Hashable, Sendable {
    case neutral
    case warning
}

enum NotificationScheduleKind: String, Codable, Equatable, Hashable, Sendable {
    case once
    case daily
    case interval
    case manual
}

enum NotificationRoutineOutcome: String, Codable, Equatable, Hashable, Sendable {
    case done
    case failed
}

enum NotificationWorkOutcome: String, Codable, Equatable, Hashable, Sendable {
    case proposed
    case done
    case failed
    case stopped
}

/// Pure non-text metadata extracted from `SessionAsk` for classification.
struct NotificationAskMeta: Codable, Equatable, Hashable, Sendable {
    var requestId: String
    var permission: NotificationPermissionKind? = nil
    var tone: NotificationPermissionTone? = nil
    var fromChatId: String? = nil
    var hasGoal = false
}

enum NotificationTrigger: Equatable, Hashable, Sendable {
    case session(chatRole: NotificationSourceKind, outcome: NotificationKind, ask: NotificationAskMeta? = nil)
    case plan(workState: NotificationWorkOutcome)
    case approval(hasWorkId: Bool = false, fromRoutine: Bool = false)
    case review
    case routine(scheduleKind: NotificationScheduleKind, outcome: NotificationRoutineOutcome)
}

struct ClassifiedNotification: Codable, Equatable, Hashable, Sendable {
    let eventKind: NotificationEventKind
    let sourceKind: NotificationSourceKind
    let legacyKind: NotificationKind
    let itemKind: NotificationItemKind?
}

struct ApnsAlert: Codable, Equatable, Hashable, Sendable {
    let title: String
    let body: String
    let projectName: String?
}

enum NotificationDropReason: String, Codable, Equatable, Hashable, Sendable {
    case muted = "muted"
    case shortRun = "short_run"
    case categoryDisabled = "category_disabled"
    case subagentsDisabled = "subagents_disabled"
    case standingRoutinesDisabled = "standing_routines_disabled"
}

struct NotificationGateInput: Equatable, Hashable, Sendable {
    var eventKind: NotificationEventKind
    var sourceKind: NotificationSourceKind
    var projectId: String
    var child = false
    var standingRoutine = false
    var durationMs: Int64? = nil
}

struct NotificationGateDecision: Codable, Equatable, Hashable, Sendable {
    let allow: Bool
    let reason: NotificationDropReason?

    static let allowed = Self(allow: true, reason: nil)
    static func dropped(_ reason: NotificationDropReason) -> Self {
        Self(allow: false, reason: reason)
    }
}

/// Pure Swift port of `crates/proto/src/notifications.rs` and
/// `apps/edge/src/notifications/notifications-model.ts`, validated directly
/// against `protocol/vectors/notification-semantics-v1.json`.
enum NotificationSemantics {
    static func classifyAsk(_ ask: NotificationAskMeta?) -> NotificationEventKind {
        guard let ask else { return .question }
        if let permission = ask.permission {
            if ask.tone == .warning { return .permissionWarning }
            switch permission {
            case .escalate: return .permissionCommand
            case .access: return .permissionAccess
            case .network: return .permissionNetwork
            case .tool: return .permissionTool
            }
        }
        if ask.hasGoal || ask.requestId.hasPrefix(NotificationConstants.goalAskPrefix) {
            return .goalBlocked
        }
        return .question
    }

    static func classify(_ trigger: NotificationTrigger) -> ClassifiedNotification {
        switch trigger {
        case .session(let chatRole, let outcome, let ask):
            switch outcome {
            case .input:
                let eventKind = classifyAsk(ask)
                let mirroredSubagent = ask?.fromChatId.map { !$0.isEmpty } ?? false
                let sourceKind: NotificationSourceKind
                switch chatRole {
                case .plan, .routine, .subagent:
                    sourceKind = chatRole
                case .session, .topic:
                    sourceKind = mirroredSubagent ? .subagent : chatRole
                }
                let itemKind: NotificationItemKind? = (chatRole == .plan || chatRole == .routine) ? .asking : nil
                return ClassifiedNotification(
                    eventKind: eventKind, sourceKind: sourceKind, legacyKind: .input, itemKind: itemKind)
            case .completed:
                let eventKind: NotificationEventKind
                switch chatRole {
                case .session: eventKind = .sessionCompleted
                case .subagent: eventKind = .subagentCompleted
                case .topic: eventKind = .topicReplied
                case .plan: eventKind = .planCompleted
                case .routine: eventKind = .routineCompleted
                }
                return ClassifiedNotification(
                    eventKind: eventKind, sourceKind: chatRole, legacyKind: .completed, itemKind: nil)
            case .failed:
                let eventKind: NotificationEventKind
                switch chatRole {
                case .session: eventKind = .sessionFailed
                case .subagent: eventKind = .subagentFailed
                case .topic: eventKind = .topicFailed
                case .plan: eventKind = .planFailed
                case .routine: eventKind = .routineFailed
                }
                return ClassifiedNotification(
                    eventKind: eventKind, sourceKind: chatRole, legacyKind: .failed, itemKind: nil)
            }
        case .plan(let workState):
            let eventKind: NotificationEventKind
            switch workState {
            case .proposed: eventKind = .planProposed
            case .done: eventKind = .planCompleted
            case .failed: eventKind = .planFailed
            case .stopped: eventKind = .planStopped
            }
            return ClassifiedNotification(
                eventKind: eventKind, sourceKind: .plan, legacyKind: eventKind.legacyKind, itemKind: .plan)
        case .approval(let hasWorkId, let fromRoutine):
            let sourceKind: NotificationSourceKind = hasWorkId ? .plan : (fromRoutine ? .routine : .topic)
            return ClassifiedNotification(
                eventKind: .botApproval, sourceKind: sourceKind, legacyKind: .input, itemKind: .approval)
        case .review:
            return ClassifiedNotification(
                eventKind: .peerReview, sourceKind: .topic, legacyKind: .input, itemKind: .review)
        case .routine(let scheduleKind, let outcome):
            let eventKind: NotificationEventKind
            switch outcome {
            case .failed:
                eventKind = .routineFailed
            case .done:
                eventKind = scheduleKind == .once ? .reminder : .routineCompleted
            }
            return ClassifiedNotification(
                eventKind: eventKind, sourceKind: .routine, legacyKind: eventKind.legacyKind, itemKind: .routine)
        }
    }

    /// Sanitize a plain `spaces.name` for APNs lock-screen titles (Scheme A).
    /// Always returns `nil` for workspace notices (`bots.name` is sealed in E2E).
    static func sanitizeProjectName(_ raw: String?, workspace: Bool) -> String? {
        guard !workspace, let raw else { return nil }
        var cleaned = String.UnicodeScalarView()
        var prevSpace = true
        for scalar in raw.unicodeScalars {
            if scalar.properties.isWhitespace {
                if !prevSpace {
                    cleaned.append(" ")
                    prevSpace = true
                }
            } else if scalar.properties.generalCategory == .control {
                // Drop remaining Cc control chars without resetting prevSpace so
                // whitespace split by a control char still collapses to one space.
            } else {
                cleaned.append(scalar)
                prevSpace = false
            }
        }
        while cleaned.last == " " {
            cleaned.removeLast()
        }
        guard !cleaned.isEmpty else { return nil }
        if cleaned.count <= NotificationConstants.projectNameMaxChars {
            return String(cleaned)
        }
        var capped = String.UnicodeScalarView(cleaned.prefix(NotificationConstants.projectNameMaxChars - 1))
        while capped.last == " " {
            capped.removeLast()
        }
        capped.append("\u{2026}")
        return String(capped)
    }

    static func apnsBody(eventKind: NotificationEventKind, sourceKind: NotificationSourceKind) -> String {
        switch eventKind {
        case .permissionWarning, .permissionCommand, .permissionAccess, .permissionNetwork, .permissionTool:
            switch sourceKind {
            case .session: return "A session is waiting for your approval."
            case .subagent: return "A subagent is waiting for your approval."
            case .topic: return "A workspace topic is waiting for your approval."
            case .plan: return "A workspace plan is waiting for your approval."
            case .routine: return "A workspace routine is waiting for your approval."
            }
        case .question:
            switch sourceKind {
            case .session: return "A session has a question for you."
            case .subagent: return "A subagent has a question for you."
            case .topic: return "A workspace topic has a question for you."
            case .plan: return "A workspace plan has a question for you."
            case .routine: return "A workspace routine has a question for you."
            }
        case .goalBlocked:
            switch sourceKind {
            case .session: return "A session goal needs your help to continue."
            case .subagent: return "A subagent goal needs your help to continue."
            case .topic: return "A workspace goal needs your help to continue."
            case .plan: return "A plan goal needs your help to continue."
            case .routine: return "A routine goal needs your help to continue."
            }
        case .planProposed:
            return "Open Cypher to review the proposed plan."
        case .botApproval:
            return "Open Cypher to review the approval request."
        case .peerReview:
            return "Open Cypher to review the drafted peer reply."
        case .sessionCompleted, .sessionFailed:
            return "Open Cypher to view the session."
        case .subagentCompleted, .subagentFailed:
            return "Open Cypher to view the subagent."
        case .topicReplied, .topicFailed:
            return "Open Cypher to view the workspace."
        case .planCompleted, .planFailed, .planStopped:
            return "Open Cypher to view the plan."
        case .reminder:
            return "Open Cypher to view your reminder."
        case .routineCompleted, .routineFailed:
            return "Open Cypher to view the routine."
        }
    }

    static func formatApnsAlert(
        kind: NotificationKind,
        eventKind: NotificationEventKind?,
        sourceKind: NotificationSourceKind?,
        workspace: Bool,
        projectName rawProjectName: String?
    ) -> ApnsAlert {
        let effectiveWorkspace =
            workspace
            || sourceKind?.isWorkspace == true
            || eventKind?.defaultSourceKind.isWorkspace == true
        let projectName = sanitizeProjectName(rawProjectName, workspace: effectiveWorkspace)
        let label: String
        let body: String
        if let eventKind {
            let source = sourceKind ?? eventKind.defaultSourceKind
            label = eventKind.label
            body = apnsBody(eventKind: eventKind, sourceKind: source)
        } else {
            label = kind.legacyLabel
            body =
                effectiveWorkspace
                ? "Open Cypher to view the workspace."
                : "Open Cypher to view the session."
        }
        let title = projectName.map { "\($0)\(NotificationConstants.titleSeparator)\(label)" } ?? label
        return ApnsAlert(title: title, body: body, projectName: projectName)
    }

    static func evaluateGate(
        _ input: NotificationGateInput,
        settings: NotificationPreferences
    ) -> NotificationGateDecision {
        if settings.mutedProjects.contains(input.projectId) {
            return .dropped(.muted)
        }
        if input.eventKind == .reminder {
            return .allowed
        }
        let legacy = input.eventKind.legacyKind
        if input.eventKind == .routineCompleted && input.standingRoutine {
            if !settings.standingRoutines {
                return .dropped(.standingRoutinesDisabled)
            }
        } else {
            let categoryOn: Bool
            switch legacy {
            case .completed: categoryOn = settings.completed
            case .failed: categoryOn = settings.failed
            case .input: categoryOn = settings.input
            }
            if !categoryOn {
                return .dropped(.categoryDisabled)
            }
        }
        let isSubagentOutcome =
            legacy != .input
            && (input.child
                || input.sourceKind == .subagent
                || input.eventKind == .subagentCompleted
                || input.eventKind == .subagentFailed)
        if isSubagentOutcome && !settings.subagents {
            return .dropped(.subagentsDisabled)
        }
        if !input.eventKind.isShortRunExempt,
            let durationMs = input.durationMs,
            durationMs < NotificationConstants.shortRunMs
        {
            return .dropped(.shortRun)
        }
        return .allowed
    }
}

struct NotificationBadge: Decodable, Equatable {
    let scope: String
    let badgeCount: Int
    let badgeRevision: Int

    var valid: Bool {
        scope.range(of: "^[a-f0-9]{64}$", options: .regularExpression) != nil && badgeCount >= 0
            && badgeCount <= Int(Int32.max) && badgeRevision >= 0 && badgeRevision <= 9_007_199_254_740_991
    }
    static func parse(_ userInfo: [AnyHashable: Any]) -> NotificationBadge? {
        guard let fields = userInfo["cypher"] as? [String: Any], fields["version"] as? Int == 1,
            let data = try? JSONSerialization.data(withJSONObject: fields),
            let badge = try? JSONDecoder().decode(Self.self, from: data), badge.valid
        else { return nil }
        return badge
    }
}

enum NotificationMode: String, Codable, CaseIterable, Identifiable {
    case smart
    case actionable
    case always
    case off

    var id: String { rawValue }
    var label: String {
        switch self {
        case .smart: return "Smart"
        case .actionable: return "Needs my attention"
        case .always: return "Always notify"
        case .off: return "Off"
        }
    }
}

struct NotificationPreferences: Codable, Equatable {
    var mode: NotificationMode = .always
    var completed = true
    var failed = true
    var input = true
    var subagents = false
    /// Opt-in toggle for standing workspace routine completions (`topicChatId == nil`).
    var standingRoutines = false
    var mutedProjects: [String] = []

    init(
        mode: NotificationMode = .always,
        completed: Bool = true,
        failed: Bool = true,
        input: Bool = true,
        subagents: Bool = false,
        standingRoutines: Bool = false,
        mutedProjects: [String] = []
    ) {
        self.mode = mode
        self.completed = completed
        self.failed = failed
        self.input = input
        self.subagents = subagents
        self.standingRoutines = standingRoutines
        self.mutedProjects = mutedProjects
    }

    private enum CodingKeys: String, CodingKey {
        case mode
        case completed
        case failed
        case input
        case subagents
        case standingRoutines
        case mutedProjects
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        mode = try c.decodeIfPresent(NotificationMode.self, forKey: .mode) ?? .always
        completed = try c.decodeIfPresent(Bool.self, forKey: .completed) ?? true
        failed = try c.decodeIfPresent(Bool.self, forKey: .failed) ?? true
        input = try c.decodeIfPresent(Bool.self, forKey: .input) ?? true
        subagents = try c.decodeIfPresent(Bool.self, forKey: .subagents) ?? false
        standingRoutines = try c.decodeIfPresent(Bool.self, forKey: .standingRoutines) ?? false
        mutedProjects = try c.decodeIfPresent([String].self, forKey: .mutedProjects) ?? []
    }

    /// Evaluate whether a received foreground push is permitted by these
    /// settings, matching `protocol/vectors/notification-semantics-v1.json`.
    /// When `standingRoutine` is known for a `routine_completed` push (from
    /// local `WorkspaceData`), standing routines check `standingRoutines` and
    /// topic-scoped routines check `completed`; when `nil` (unhydrated),
    /// either toggle permits it (Edge already applied the authoritative gate).
    func permits(_ payload: PushPayload, standingRoutine: Bool? = nil) -> Bool {
        guard !mutedProjects.contains(payload.projectId) else { return false }
        guard let eventKind = payload.resolvedEventKind else { return false }
        if eventKind == .routineCompleted && standingRoutine == nil {
            return completed || standingRoutines
        }
        let sourceKind = payload.resolvedSourceKind
        let isChild = sourceKind == .subagent || eventKind == .subagentCompleted || eventKind == .subagentFailed
        let gateInput = NotificationGateInput(
            eventKind: eventKind,
            sourceKind: sourceKind,
            projectId: payload.projectId,
            child: isChild,
            standingRoutine: standingRoutine ?? false,
            durationMs: nil)
        return NotificationSemantics.evaluateGate(gateInput, settings: self).allow
    }
}

/// The workspace item a notice names for tap routing (`itemKind` / `itemId`):
/// active Needs-you items (`plan`, `approval`, `review`, `asking`) and finished
/// plan/routine outcomes (`plan`, `routine`).
enum PushItem: Equatable, Sendable {
    /// A proposed or finished plan (work id).
    case plan(String)
    /// An action awaiting approval (approval id).
    case approval(String)
    /// A peer's answer awaiting review (exchange id).
    case review(String)
    /// One of the workspace's hidden threads asking (its chat id): a plan's
    /// work thread, a routine's thread or a project routine's session; or a
    /// session one of its plans started, for its own question or one in a
    /// subagent's chat under it.
    case asking(String)
    /// A workspace routine or one-time reminder (routine id).
    case routine(String)

    var itemKind: NotificationItemKind {
        switch self {
        case .plan: return .plan
        case .approval: return .approval
        case .review: return .review
        case .asking: return .asking
        case .routine: return .routine
        }
    }

    var itemId: String {
        switch self {
        case .plan(let id), .approval(let id), .review(let id), .asking(let id), .routine(let id):
            return id
        }
    }

    /// nil for a kind this build doesn't know: the tap opens the workspace.
    init?(kind: String, id: String) {
        switch kind {
        case "plan": self = .plan(id)
        case "approval": self = .approval(id)
        case "review": self = .review(id)
        case "asking": self = .asking(id)
        case "routine": self = .routine(id)
        default: return nil
        }
    }
}

struct PushPayload: Identifiable, Equatable, Sendable {
    let eventId: String
    let scope: String
    let chatId: String
    /// A session's project; for a workspace topic chat, the workspace (bot
    /// id), so it mutes like a project.
    let projectId: String
    let kind: String
    /// Set (a bot id) when the notice belongs to a workspace topic chat.
    var workspaceId: String? = nil
    /// What workspace item the notice links to (`plan`, `approval`, `review`,
    /// `asking`, `routine`).
    var item: PushItem? = nil
    /// Additive Phase 1 semantic event kind; nil from older Edge Workers or
    /// unknown future values.
    var eventKind: NotificationEventKind? = nil
    /// Additive Phase 1 source kind; nil from older Edge Workers or unknown
    /// future values.
    var sourceKind: NotificationSourceKind? = nil
    /// Optional sanitized `spaces.name` for project sessions only (never set
    /// for workspace notices).
    var projectName: String? = nil

    var id: String { eventId }

    var legacyKind: NotificationKind? { NotificationKind(rawValue: kind) }

    /// Semantic event kind: wire `eventKind` when present, else gracefully
    /// derived from legacy `kind` + `item` + `workspaceId` for older Edge Workers.
    var resolvedEventKind: NotificationEventKind? {
        if let eventKind { return eventKind }
        guard let legacyKind else { return nil }
        switch legacyKind {
        case .input:
            switch item {
            case .plan: return .planProposed
            case .approval: return .botApproval
            case .review: return .peerReview
            case .asking, .routine, nil: return .question
            }
        case .completed:
            switch item {
            case .plan: return .planCompleted
            case .routine: return .routineCompleted
            case .approval, .review, .asking, nil:
                if sourceKind == .subagent { return .subagentCompleted }
                return workspaceId != nil ? .topicReplied : .sessionCompleted
            }
        case .failed:
            switch item {
            case .plan: return .planFailed
            case .routine: return .routineFailed
            case .approval, .review, .asking, nil:
                if sourceKind == .subagent { return .subagentFailed }
                return workspaceId != nil ? .topicFailed : .sessionFailed
            }
        }
    }

    /// Semantic source kind: wire `sourceKind` when present, else gracefully
    /// derived from `item`, `eventKind`, and `workspaceId`.
    var resolvedSourceKind: NotificationSourceKind {
        if let sourceKind { return sourceKind }
        if let item {
            switch item {
            case .plan: return .plan
            case .routine: return .routine
            case .approval, .review: return eventKind?.defaultSourceKind ?? .topic
            case .asking: return .topic
            }
        }
        if let eventKind {
            let fallback = eventKind.defaultSourceKind
            if workspaceId != nil && fallback == .session {
                return .topic
            }
            return fallback
        }
        return workspaceId != nil ? .topic : .session
    }

    var legacyTitle: String {
        legacyKind?.legacyLabel ?? "Your input is needed"
    }

    var title: String {
        resolvedEventKind?.label ?? legacyTitle
    }

    static func parse(_ userInfo: [AnyHashable: Any]) -> PushPayload? {
        guard let data = userInfo["cypher"] as? [String: Any],
            data["version"] as? Int == 1,
            let scope = data["scope"] as? String, scope.range(of: "^[a-f0-9]{64}$", options: .regularExpression) != nil,
            let event = data["eventId"] as? String, UUID(uuidString: event) != nil,
            let chat = data["chatId"] as? String, validID(chat),
            let project = data["projectId"] as? String, validID(project),
            let kind = data["kind"] as? String, ["completed", "failed", "input"].contains(kind)
        else { return nil }
        // A workspace id that isn't a plain id is a foreign shape, not a
        // session notice: routing it as a session would open the wrong place.
        var workspace: String?
        if let value = data["workspaceId"] {
            guard let id = value as? String, validID(id) else { return nil }
            workspace = id
        }
        // The item only narrows where a workspace tap lands: a kind this
        // build doesn't know, or a malformed id, still opens the workspace.
        var item: PushItem?
        if workspace != nil, let itemKind = data["itemKind"] as? String, let id = data["itemId"] as? String,
            validID(id)
        {
            item = PushItem(kind: itemKind, id: id)
        }
        // Additive Phase 1 fields are parsed leniently so unknown future values
        // or malformed types never drop a valid push.
        let eventKind = (data["eventKind"] as? String).flatMap(NotificationEventKind.init(rawValue:))
        let sourceKind = (data["sourceKind"] as? String).flatMap(NotificationSourceKind.init(rawValue:))
        let isWorkspaceNotice =
            workspace != nil
            || sourceKind?.isWorkspace == true
            || eventKind?.defaultSourceKind.isWorkspace == true
        let projectName = NotificationSemantics.sanitizeProjectName(
            data["projectName"] as? String,
            workspace: isWorkspaceNotice)
        return PushPayload(
            eventId: event, scope: scope, chatId: chat, projectId: project, kind: kind,
            workspaceId: workspace, item: item, eventKind: eventKind, sourceKind: sourceKind,
            projectName: projectName)
    }
    private static func validID(_ id: String) -> Bool {
        id.range(of: "^[A-Za-z0-9_-]{1,128}$", options: .regularExpression) != nil
    }
}

struct PushBinding: Codable {
    var account: String
    var baseURL: URL
    var scope: String
    var bindingId: String
    var lease: String
    var epoch: Int
    var token: String? = nil
    var environment: String? = nil
}
struct PushRevocation: Codable, Identifiable {
    var id = UUID()
    var binding: PushBinding
    var epoch: Int
}
struct PushRegistrationState: Codable {
    var installationId = UUID().uuidString.lowercased()
    var epoch = 0
    /// Optional for compatibility with installations saved before read ACKs.
    /// The server keys activity by installation, so sequence must survive
    /// relaunch/account rebind instead of restarting at one.
    var activitySequence: Int?
    var token: String?
    var binding: PushBinding?
    var revocations: [PushRevocation] = []

    mutating func nextEpoch() -> Int {
        epoch += 1
        return epoch
    }
    mutating func retire() {
        guard let binding else { return }
        let epoch = nextEpoch()
        revocations.append(PushRevocation(binding: binding, epoch: epoch))
        self.binding = nil
        // Revocations are capabilities, not auth tokens; keep them across
        // logout for retry without refreshing the signed-out account.
        revocations = Array(revocations.suffix(32))
    }
}
