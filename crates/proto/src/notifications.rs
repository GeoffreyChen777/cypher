//! Unified Phase 1 notification semantics: closed-enum event and source
//! classification, APNs lock-screen copy and `projectName` sanitization, and
//! settings/routine gating shared across Engine, Edge, Desktop UI, and iOS
//! (docs/design/notifications.md; pinned by
//! `protocol/vectors/notification-semantics-v1.json`, see `protocol/README.md`).
//!
//! Privacy boundary (Scheme A on APNs):
//! - Allowed on APNs: `eventKind`, `sourceKind`, `itemKind`/`itemId`, legacy
//!   `kind`, and a sanitized plain `spaces.name` (`projectName`) **for project
//!   sessions only**.
//! - Never sent to Edge/APNs: chat titles, workspace names (`bots.name`),
//!   prompts, tool commands/arguments, `SessionAsk.askedBy`, `SessionAsk.goal`
//!   (`objective`/`reason`), plan/routine titles, or model output.

use serde::{Deserialize, Serialize};

use crate::{
    GOAL_ASK_PREFIX, PermissionPromptKind, PermissionTone, RunOutcome, Schedule, SessionAsk,
    WorkState,
};

/// Minimum run duration (milliseconds) for completion alerts when duration is
/// known. `once` reminders (`NotificationEventKind::Reminder`), failures, and
/// action-required alerts are exempt.
pub const NOTIFICATION_SHORT_RUN_MS: u64 = 30_000;

/// Maximum Unicode scalar values kept in a sanitized APNs `projectName`.
pub const NOTIFICATION_PROJECT_NAME_MAX_CHARS: usize = 64;

/// Separator between a sanitized `projectName` and the semantic label in APNs
/// lock-screen titles (`"{projectName} · {label}"`).
pub const NOTIFICATION_TITLE_SEPARATOR: &str = " · ";

/// Backward-compatible APNs alert `kind` (`"completed" | "failed" | "input"`).
/// Badge-only pushes use `kind: "badge"` on a separate wire shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationKind {
    Completed,
    Failed,
    Input,
}

impl NotificationKind {
    pub const ALL: [Self; 3] = [Self::Completed, Self::Failed, Self::Input];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Input => "input",
        }
    }

    /// Legacy lock-screen title used when `eventKind` is absent.
    pub const fn legacy_label(self) -> &'static str {
        match self {
            Self::Completed => "Task completed",
            Self::Failed => "Task failed",
            Self::Input => "Your input is needed",
        }
    }
}

/// Where a notification originated (`sourceKind` on wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationSourceKind {
    /// An ordinary project coding session.
    Session,
    /// A workspace's own chat / open topic, workspace-level approval, or peer
    /// exchange review.
    Topic,
    /// A workspace plan (`botWork`), plan work thread, plan-started session, or
    /// plan-linked approval.
    Plan,
    /// A workspace routine or `once` reminder (`botRoutines`), routine thread,
    /// project routine session, or routine-linked approval.
    Routine,
    /// A subagent child chat (its own outcome, or a subagent ask direct or
    /// mirrored via `fromChatId` in a session/topic).
    Subagent,
}

impl NotificationSourceKind {
    pub const ALL: [Self; 5] = [
        Self::Session,
        Self::Topic,
        Self::Plan,
        Self::Routine,
        Self::Subagent,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Topic => "topic",
            Self::Plan => "plan",
            Self::Routine => "routine",
            Self::Subagent => "subagent",
        }
    }

    /// Whether this source kind is inherently workspace-scoped (so APNs MUST
    /// omit `projectName` because `bots.name` is sealed in E2E).
    pub const fn is_workspace(self) -> bool {
        matches!(self, Self::Topic | Self::Plan | Self::Routine)
    }
}

/// Workspace item routing kind carried in APNs `cypher.itemKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationItemKind {
    Plan,
    Approval,
    Review,
    Asking,
    Routine,
}

impl NotificationItemKind {
    pub const ALL: [Self; 5] = [
        Self::Plan,
        Self::Approval,
        Self::Review,
        Self::Asking,
        Self::Routine,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Approval => "approval",
            Self::Review => "review",
            Self::Asking => "asking",
            Self::Routine => "routine",
        }
    }
}

/// Closed semantic taxonomy for Phase 1 notifications (`eventKind` on wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationEventKind {
    // Action required (`kind: "input"`)
    PermissionWarning,
    PermissionCommand,
    PermissionAccess,
    PermissionNetwork,
    PermissionTool,
    Question,
    GoalBlocked,
    PlanProposed,
    BotApproval,
    PeerReview,
    // Outcomes (`kind: "completed" | "failed"`)
    SessionCompleted,
    SessionFailed,
    SubagentCompleted,
    SubagentFailed,
    TopicReplied,
    TopicFailed,
    PlanCompleted,
    PlanFailed,
    PlanStopped,
    Reminder,
    RoutineCompleted,
    RoutineFailed,
}

impl NotificationEventKind {
    pub const ALL: [Self; 22] = [
        Self::PermissionWarning,
        Self::PermissionCommand,
        Self::PermissionAccess,
        Self::PermissionNetwork,
        Self::PermissionTool,
        Self::Question,
        Self::GoalBlocked,
        Self::PlanProposed,
        Self::BotApproval,
        Self::PeerReview,
        Self::SessionCompleted,
        Self::SessionFailed,
        Self::SubagentCompleted,
        Self::SubagentFailed,
        Self::TopicReplied,
        Self::TopicFailed,
        Self::PlanCompleted,
        Self::PlanFailed,
        Self::PlanStopped,
        Self::Reminder,
        Self::RoutineCompleted,
        Self::RoutineFailed,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PermissionWarning => "permission_warning",
            Self::PermissionCommand => "permission_command",
            Self::PermissionAccess => "permission_access",
            Self::PermissionNetwork => "permission_network",
            Self::PermissionTool => "permission_tool",
            Self::Question => "question",
            Self::GoalBlocked => "goal_blocked",
            Self::PlanProposed => "plan_proposed",
            Self::BotApproval => "bot_approval",
            Self::PeerReview => "peer_review",
            Self::SessionCompleted => "session_completed",
            Self::SessionFailed => "session_failed",
            Self::SubagentCompleted => "subagent_completed",
            Self::SubagentFailed => "subagent_failed",
            Self::TopicReplied => "topic_replied",
            Self::TopicFailed => "topic_failed",
            Self::PlanCompleted => "plan_completed",
            Self::PlanFailed => "plan_failed",
            Self::PlanStopped => "plan_stopped",
            Self::Reminder => "reminder",
            Self::RoutineCompleted => "routine_completed",
            Self::RoutineFailed => "routine_failed",
        }
    }

    /// Backward-compatible legacy `kind` (`"completed" | "failed" | "input"`).
    pub const fn legacy_kind(self) -> NotificationKind {
        match self {
            Self::PermissionWarning
            | Self::PermissionCommand
            | Self::PermissionAccess
            | Self::PermissionNetwork
            | Self::PermissionTool
            | Self::Question
            | Self::GoalBlocked
            | Self::PlanProposed
            | Self::BotApproval
            | Self::PeerReview => NotificationKind::Input,
            Self::SessionCompleted
            | Self::SubagentCompleted
            | Self::TopicReplied
            | Self::PlanCompleted
            | Self::PlanStopped
            | Self::Reminder
            | Self::RoutineCompleted => NotificationKind::Completed,
            Self::SessionFailed
            | Self::SubagentFailed
            | Self::TopicFailed
            | Self::PlanFailed
            | Self::RoutineFailed => NotificationKind::Failed,
        }
    }

    pub const fn is_action_required(self) -> bool {
        matches!(self.legacy_kind(), NotificationKind::Input)
    }

    pub const fn is_permission(self) -> bool {
        matches!(
            self,
            Self::PermissionWarning
                | Self::PermissionCommand
                | Self::PermissionAccess
                | Self::PermissionNetwork
                | Self::PermissionTool
        )
    }

    /// Whether this event kind is exempt from `NOTIFICATION_SHORT_RUN_MS`.
    /// All `input` and `failed` events plus `reminder` (`Schedule::Once`) are
    /// exempt; other `completed` outcomes are filtered when duration < 30s.
    pub const fn is_short_run_exempt(self) -> bool {
        !matches!(self.legacy_kind(), NotificationKind::Completed) || matches!(self, Self::Reminder)
    }

    /// Crisp short semantic label reused by APNs titles, Desktop banners, and
    /// iOS in-app banners.
    pub const fn label(self) -> &'static str {
        match self {
            Self::PermissionWarning => "High-risk approval needed",
            Self::PermissionCommand => "Command approval needed",
            Self::PermissionAccess => "File access approval needed",
            Self::PermissionNetwork => "Network approval needed",
            Self::PermissionTool => "Tool approval needed",
            Self::Question => "Question waiting",
            Self::GoalBlocked => "Goal blocked",
            Self::PlanProposed => "Plan awaiting approval",
            Self::BotApproval => "Workspace approval needed",
            Self::PeerReview => "Peer reply ready for review",
            Self::SessionCompleted => "Session finished",
            Self::SessionFailed => "Session failed",
            Self::SubagentCompleted => "Subagent finished",
            Self::SubagentFailed => "Subagent failed",
            Self::TopicReplied => "Workspace replied",
            Self::TopicFailed => "Workspace reply failed",
            Self::PlanCompleted => "Plan completed",
            Self::PlanFailed => "Plan failed",
            Self::PlanStopped => "Plan stopped",
            Self::Reminder => "Reminder",
            Self::RoutineCompleted => "Routine finished",
            Self::RoutineFailed => "Routine failed",
        }
    }

    /// Canonical source kind when `sourceKind` is omitted.
    pub const fn default_source_kind(self) -> NotificationSourceKind {
        match self {
            Self::PermissionWarning
            | Self::PermissionCommand
            | Self::PermissionAccess
            | Self::PermissionNetwork
            | Self::PermissionTool
            | Self::Question
            | Self::GoalBlocked
            | Self::SessionCompleted
            | Self::SessionFailed => NotificationSourceKind::Session,
            Self::SubagentCompleted | Self::SubagentFailed => NotificationSourceKind::Subagent,
            Self::BotApproval | Self::PeerReview | Self::TopicReplied | Self::TopicFailed => {
                NotificationSourceKind::Topic
            }
            Self::PlanProposed | Self::PlanCompleted | Self::PlanFailed | Self::PlanStopped => {
                NotificationSourceKind::Plan
            }
            Self::Reminder | Self::RoutineCompleted | Self::RoutineFailed => {
                NotificationSourceKind::Routine
            }
        }
    }
}

/// Pure non-text metadata extracted from [`SessionAsk`] for notification
/// classification (never carries `askedBy` or `goal.objective`/`reason`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationAskMeta {
    #[serde(default)]
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<PermissionPromptKind>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::agent::lenient_tone"
    )]
    pub tone: Option<PermissionTone>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_chat_id: Option<String>,
    #[serde(default)]
    pub has_goal: bool,
}

impl From<&SessionAsk> for NotificationAskMeta {
    fn from(ask: &SessionAsk) -> Self {
        Self {
            request_id: ask.request_id.clone(),
            permission: ask.permission,
            tone: ask.tone,
            from_chat_id: ask.from_chat_id.clone(),
            has_goal: ask.goal.is_some(),
        }
    }
}

/// Wire tag of [`Schedule`] used for routine notification classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotificationScheduleKind {
    Once,
    Daily,
    Interval,
    Manual,
}

impl From<&Schedule> for NotificationScheduleKind {
    fn from(schedule: &Schedule) -> Self {
        match schedule {
            Schedule::Once { .. } => Self::Once,
            Schedule::Daily { .. } => Self::Daily,
            Schedule::Interval { .. } => Self::Interval,
            Schedule::Manual => Self::Manual,
        }
    }
}

/// Terminal routine outcome eligible for notification classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotificationRoutineOutcome {
    Done,
    Failed,
}

impl NotificationRoutineOutcome {
    pub const fn from_run_outcome(outcome: RunOutcome) -> Option<Self> {
        match outcome {
            RunOutcome::Done => Some(Self::Done),
            RunOutcome::Failed => Some(Self::Failed),
            RunOutcome::Running | RunOutcome::Skipped => None,
        }
    }
}

/// Plan state transitions eligible for notification classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotificationWorkOutcome {
    Proposed,
    Done,
    Failed,
    Stopped,
}

impl NotificationWorkOutcome {
    pub const fn from_work_state(state: WorkState) -> Option<Self> {
        match state {
            WorkState::Proposed => Some(Self::Proposed),
            WorkState::Done => Some(Self::Done),
            WorkState::Failed => Some(Self::Failed),
            WorkState::Stopped => Some(Self::Stopped),
            WorkState::Running | WorkState::Cancelled => None,
        }
    }
}

/// Trigger inputs for [`classify_notification`], matching the shared vector
/// schema in `protocol/vectors/notification-semantics-v1.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "trigger", rename_all = "camelCase")]
pub enum NotificationTrigger {
    #[serde(rename_all = "camelCase")]
    Session {
        chat_role: NotificationSourceKind,
        outcome: NotificationKind,
        #[serde(default)]
        ask: Option<NotificationAskMeta>,
    },
    #[serde(rename_all = "camelCase")]
    Plan {
        work_state: NotificationWorkOutcome,
    },
    #[serde(rename_all = "camelCase")]
    Approval {
        #[serde(default)]
        has_work_id: bool,
        #[serde(default)]
        from_routine: bool,
    },
    Review,
    #[serde(rename_all = "camelCase")]
    Routine {
        schedule_kind: NotificationScheduleKind,
        outcome: NotificationRoutineOutcome,
    },
}

/// Output of [`classify_notification`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassifiedNotification {
    pub event_kind: NotificationEventKind,
    pub source_kind: NotificationSourceKind,
    pub legacy_kind: NotificationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_kind: Option<NotificationItemKind>,
}

/// Classify a [`SessionAsk`] into its action-required [`NotificationEventKind`].
pub fn classify_ask(ask: Option<&SessionAsk>) -> NotificationEventKind {
    let meta = ask.map(NotificationAskMeta::from);
    classify_ask_meta(meta.as_ref())
}

/// Classify pure [`NotificationAskMeta`] into an action-required
/// [`NotificationEventKind`].
pub fn classify_ask_meta(ask: Option<&NotificationAskMeta>) -> NotificationEventKind {
    let Some(ask) = ask else {
        return NotificationEventKind::Question;
    };
    if let Some(permission) = ask.permission {
        if ask.tone == Some(PermissionTone::Warning) {
            return NotificationEventKind::PermissionWarning;
        }
        return match permission {
            PermissionPromptKind::Escalate => NotificationEventKind::PermissionCommand,
            PermissionPromptKind::Access => NotificationEventKind::PermissionAccess,
            PermissionPromptKind::Network => NotificationEventKind::PermissionNetwork,
            PermissionPromptKind::Tool => NotificationEventKind::PermissionTool,
        };
    }
    if ask.has_goal || ask.request_id.starts_with(GOAL_ASK_PREFIX) {
        return NotificationEventKind::GoalBlocked;
    }
    NotificationEventKind::Question
}

/// Classify any notification trigger into its `(eventKind, sourceKind,
/// legacyKind, itemKind)` tuple.
pub fn classify_notification(trigger: &NotificationTrigger) -> ClassifiedNotification {
    match trigger {
        NotificationTrigger::Session {
            chat_role,
            outcome,
            ask,
        } => match outcome {
            NotificationKind::Input => {
                let event_kind = classify_ask_meta(ask.as_ref());
                let mirrored_subagent = ask
                    .as_ref()
                    .and_then(|a| a.from_chat_id.as_deref())
                    .is_some_and(|id| !id.is_empty());
                let source_kind = match chat_role {
                    NotificationSourceKind::Plan => NotificationSourceKind::Plan,
                    NotificationSourceKind::Routine => NotificationSourceKind::Routine,
                    NotificationSourceKind::Subagent => NotificationSourceKind::Subagent,
                    NotificationSourceKind::Session | NotificationSourceKind::Topic => {
                        if mirrored_subagent {
                            NotificationSourceKind::Subagent
                        } else {
                            *chat_role
                        }
                    }
                };
                let item_kind = matches!(
                    chat_role,
                    NotificationSourceKind::Plan | NotificationSourceKind::Routine
                )
                .then_some(NotificationItemKind::Asking);
                ClassifiedNotification {
                    event_kind,
                    source_kind,
                    legacy_kind: NotificationKind::Input,
                    item_kind,
                }
            }
            NotificationKind::Completed => {
                let event_kind = match chat_role {
                    NotificationSourceKind::Session => NotificationEventKind::SessionCompleted,
                    NotificationSourceKind::Subagent => NotificationEventKind::SubagentCompleted,
                    NotificationSourceKind::Topic => NotificationEventKind::TopicReplied,
                    NotificationSourceKind::Plan => NotificationEventKind::PlanCompleted,
                    NotificationSourceKind::Routine => NotificationEventKind::RoutineCompleted,
                };
                ClassifiedNotification {
                    event_kind,
                    source_kind: *chat_role,
                    legacy_kind: NotificationKind::Completed,
                    item_kind: None,
                }
            }
            NotificationKind::Failed => {
                let event_kind = match chat_role {
                    NotificationSourceKind::Session => NotificationEventKind::SessionFailed,
                    NotificationSourceKind::Subagent => NotificationEventKind::SubagentFailed,
                    NotificationSourceKind::Topic => NotificationEventKind::TopicFailed,
                    NotificationSourceKind::Plan => NotificationEventKind::PlanFailed,
                    NotificationSourceKind::Routine => NotificationEventKind::RoutineFailed,
                };
                ClassifiedNotification {
                    event_kind,
                    source_kind: *chat_role,
                    legacy_kind: NotificationKind::Failed,
                    item_kind: None,
                }
            }
        },
        NotificationTrigger::Plan { work_state } => {
            let event_kind = match work_state {
                NotificationWorkOutcome::Proposed => NotificationEventKind::PlanProposed,
                NotificationWorkOutcome::Done => NotificationEventKind::PlanCompleted,
                NotificationWorkOutcome::Failed => NotificationEventKind::PlanFailed,
                NotificationWorkOutcome::Stopped => NotificationEventKind::PlanStopped,
            };
            ClassifiedNotification {
                event_kind,
                source_kind: NotificationSourceKind::Plan,
                legacy_kind: event_kind.legacy_kind(),
                item_kind: Some(NotificationItemKind::Plan),
            }
        }
        NotificationTrigger::Approval {
            has_work_id,
            from_routine,
        } => {
            let source_kind = if *has_work_id {
                NotificationSourceKind::Plan
            } else if *from_routine {
                NotificationSourceKind::Routine
            } else {
                NotificationSourceKind::Topic
            };
            ClassifiedNotification {
                event_kind: NotificationEventKind::BotApproval,
                source_kind,
                legacy_kind: NotificationKind::Input,
                item_kind: Some(NotificationItemKind::Approval),
            }
        }
        NotificationTrigger::Review => ClassifiedNotification {
            event_kind: NotificationEventKind::PeerReview,
            source_kind: NotificationSourceKind::Topic,
            legacy_kind: NotificationKind::Input,
            item_kind: Some(NotificationItemKind::Review),
        },
        NotificationTrigger::Routine {
            schedule_kind,
            outcome,
        } => {
            let event_kind = match outcome {
                NotificationRoutineOutcome::Failed => NotificationEventKind::RoutineFailed,
                NotificationRoutineOutcome::Done => match schedule_kind {
                    NotificationScheduleKind::Once => NotificationEventKind::Reminder,
                    NotificationScheduleKind::Daily
                    | NotificationScheduleKind::Interval
                    | NotificationScheduleKind::Manual => NotificationEventKind::RoutineCompleted,
                },
            };
            ClassifiedNotification {
                event_kind,
                source_kind: NotificationSourceKind::Routine,
                legacy_kind: event_kind.legacy_kind(),
                item_kind: Some(NotificationItemKind::Routine),
            }
        }
    }
}

/// Convenience helper for Desktop UI / Engine classifying a session transition.
pub fn classify_session_event(
    chat_role: NotificationSourceKind,
    outcome: NotificationKind,
    ask: Option<&SessionAsk>,
) -> ClassifiedNotification {
    classify_notification(&NotificationTrigger::Session {
        chat_role,
        outcome,
        ask: ask.map(NotificationAskMeta::from),
    })
}

/// Convenience helper classifying a `botWork` state transition.
pub fn classify_work_state(state: WorkState) -> Option<ClassifiedNotification> {
    let work_state = NotificationWorkOutcome::from_work_state(state)?;
    Some(classify_notification(&NotificationTrigger::Plan {
        work_state,
    }))
}

/// Convenience helper classifying a `botRoutines` run outcome.
pub fn classify_routine_run(
    schedule: &Schedule,
    outcome: RunOutcome,
) -> Option<ClassifiedNotification> {
    let outcome = NotificationRoutineOutcome::from_run_outcome(outcome)?;
    Some(classify_notification(&NotificationTrigger::Routine {
        schedule_kind: NotificationScheduleKind::from(schedule),
        outcome,
    }))
}

/// Sanitize a plain `spaces.name` for APNs lock-screen titles.
///
/// Rules (identical across Rust, TypeScript, and Swift):
/// 1. Return `None` whenever `workspace` is `true` (`bots.name` is sealed in
///    E2E and must never appear on APNs) or `raw` is `None`.
/// 2. Convert every Unicode `White_Space` scalar (`char::is_whitespace`) to
///    ASCII `' '`, strip remaining Unicode `Cc` control characters
///    (`char::is_control`), collapse consecutive `' '` into one, and trim
///    leading/trailing spaces.
/// 3. Return `None` when empty.
/// 4. Cap at [`NOTIFICATION_PROJECT_NAME_MAX_CHARS`] (64) Unicode scalar
///    values; if longer, take the first 63 scalars, trim trailing space, and
///    append `'…'`.
pub fn sanitize_project_name(raw: Option<&str>, workspace: bool) -> Option<String> {
    if workspace {
        return None;
    }
    let raw = raw?;
    let mut cleaned = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else if ch.is_control() {
            // Drop remaining Cc control characters (U+0000..=U+001F,
            // U+007F..=U+009F) without resetting `prev_space`, so whitespace
            // split by a control char still collapses into a single space.
        } else {
            cleaned.push(ch);
            prev_space = false;
        }
    }
    let trimmed = cleaned.trim_end_matches(' ');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= NOTIFICATION_PROJECT_NAME_MAX_CHARS {
        return Some(trimmed.to_string());
    }
    let mut capped: String = trimmed
        .chars()
        .take(NOTIFICATION_PROJECT_NAME_MAX_CHARS - 1)
        .collect();
    while capped.ends_with(' ') {
        capped.pop();
    }
    capped.push('…');
    Some(capped)
}

/// Formatted APNs lock-screen alert (`aps.alert` + sanitized `cypher.projectName`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApnsAlert {
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
}

/// Format an APNs lock-screen alert (`{title, body}`) and sanitized optional
/// `projectName`. Workspace notices always omit `projectName`.
pub fn format_apns_alert(
    kind: NotificationKind,
    event_kind: Option<NotificationEventKind>,
    source_kind: Option<NotificationSourceKind>,
    workspace: bool,
    raw_project_name: Option<&str>,
) -> ApnsAlert {
    let effective_workspace = workspace
        || source_kind.is_some_and(NotificationSourceKind::is_workspace)
        || event_kind.is_some_and(|e| e.default_source_kind().is_workspace());
    let project_name = sanitize_project_name(raw_project_name, effective_workspace);
    let (label, body) = match event_kind {
        Some(event_kind) => {
            let source = source_kind.unwrap_or_else(|| event_kind.default_source_kind());
            (event_kind.label(), apns_body(event_kind, source))
        }
        None => (
            kind.legacy_label(),
            if effective_workspace {
                "Open Cypher to view the workspace."
            } else {
                "Open Cypher to view the session."
            },
        ),
    };
    let title = match &project_name {
        Some(project) => format!("{project}{NOTIFICATION_TITLE_SEPARATOR}{label}"),
        None => label.to_string(),
    };
    ApnsAlert {
        title,
        body: body.to_string(),
        project_name,
    }
}

const fn apns_body(
    event_kind: NotificationEventKind,
    source_kind: NotificationSourceKind,
) -> &'static str {
    match event_kind {
        NotificationEventKind::PermissionWarning
        | NotificationEventKind::PermissionCommand
        | NotificationEventKind::PermissionAccess
        | NotificationEventKind::PermissionNetwork
        | NotificationEventKind::PermissionTool => match source_kind {
            NotificationSourceKind::Session => "A session is waiting for your approval.",
            NotificationSourceKind::Subagent => "A subagent is waiting for your approval.",
            NotificationSourceKind::Topic => "A workspace topic is waiting for your approval.",
            NotificationSourceKind::Plan => "A workspace plan is waiting for your approval.",
            NotificationSourceKind::Routine => "A workspace routine is waiting for your approval.",
        },
        NotificationEventKind::Question => match source_kind {
            NotificationSourceKind::Session => "A session has a question for you.",
            NotificationSourceKind::Subagent => "A subagent has a question for you.",
            NotificationSourceKind::Topic => "A workspace topic has a question for you.",
            NotificationSourceKind::Plan => "A workspace plan has a question for you.",
            NotificationSourceKind::Routine => "A workspace routine has a question for you.",
        },
        NotificationEventKind::GoalBlocked => match source_kind {
            NotificationSourceKind::Session => "A session goal needs your help to continue.",
            NotificationSourceKind::Subagent => "A subagent goal needs your help to continue.",
            NotificationSourceKind::Topic => "A workspace goal needs your help to continue.",
            NotificationSourceKind::Plan => "A plan goal needs your help to continue.",
            NotificationSourceKind::Routine => "A routine goal needs your help to continue.",
        },
        NotificationEventKind::PlanProposed => "Open Cypher to review the proposed plan.",
        NotificationEventKind::BotApproval => "Open Cypher to review the approval request.",
        NotificationEventKind::PeerReview => "Open Cypher to review the drafted peer reply.",
        NotificationEventKind::SessionCompleted | NotificationEventKind::SessionFailed => {
            "Open Cypher to view the session."
        }
        NotificationEventKind::SubagentCompleted | NotificationEventKind::SubagentFailed => {
            "Open Cypher to view the subagent."
        }
        NotificationEventKind::TopicReplied | NotificationEventKind::TopicFailed => {
            "Open Cypher to view the workspace."
        }
        NotificationEventKind::PlanCompleted
        | NotificationEventKind::PlanFailed
        | NotificationEventKind::PlanStopped => "Open Cypher to view the plan.",
        NotificationEventKind::Reminder => "Open Cypher to view your reminder.",
        NotificationEventKind::RoutineCompleted | NotificationEventKind::RoutineFailed => {
            "Open Cypher to view the routine."
        }
    }
}

fn default_true() -> bool {
    true
}

/// Account notification preferences shared between Edge and clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationSettings {
    #[serde(default = "default_true")]
    pub completed: bool,
    #[serde(default = "default_true")]
    pub failed: bool,
    #[serde(default = "default_true")]
    pub input: bool,
    #[serde(default)]
    pub subagents: bool,
    /// Opt-in toggle for standing workspace routine completions
    /// (`topicChatId == None`); defaults to `false`.
    #[serde(default)]
    pub standing_routines: bool,
    #[serde(default)]
    pub muted_projects: Vec<String>,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            completed: true,
            failed: true,
            input: true,
            subagents: false,
            standing_routines: false,
            muted_projects: Vec::new(),
        }
    }
}

/// Input to [`evaluate_notification_gate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationGateInput {
    pub event_kind: NotificationEventKind,
    pub source_kind: NotificationSourceKind,
    pub project_id: String,
    #[serde(default)]
    pub child: bool,
    /// `true` for a standing workspace routine (`topicChatId == None`), `false`
    /// for topic-scoped routines and non-routine events.
    #[serde(default)]
    pub standing_routine: bool,
    /// Run duration in milliseconds when known.
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

/// Why [`evaluate_notification_gate`] suppressed an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationDropReason {
    Muted,
    ShortRun,
    CategoryDisabled,
    SubagentsDisabled,
    StandingRoutinesDisabled,
}

/// Result of [`evaluate_notification_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationGateDecision {
    pub allow: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<NotificationDropReason>,
}

impl NotificationGateDecision {
    pub const fn allowed() -> Self {
        Self {
            allow: true,
            reason: None,
        }
    }

    pub const fn dropped(reason: NotificationDropReason) -> Self {
        Self {
            allow: false,
            reason: Some(reason),
        }
    }
}

/// Evaluate the shared notification settings and routine/reminder policy.
///
/// Order:
/// 1. Muted project/workspace drops everything (including `once` reminders).
/// 2. `once` reminders (`Reminder`) always notify (exempt from `SHORT_RUN_MS`
///    and category toggles).
/// 3. Category / opt-in toggles (`standingRoutines` for standing workspace
///    routine completions; `completed`/`failed`/`input` for everything else).
/// 4. Subagent outcome toggle (`subagents`) gates non-input subagent notices
///    only; subagent asks still notify under `input`.
/// 5. `NOTIFICATION_SHORT_RUN_MS` (30 s) skips completions with known duration
///    `< 30_000` ms.
pub fn evaluate_notification_gate(
    input: &NotificationGateInput,
    settings: &NotificationSettings,
) -> NotificationGateDecision {
    if settings
        .muted_projects
        .iter()
        .any(|id| id == &input.project_id)
    {
        return NotificationGateDecision::dropped(NotificationDropReason::Muted);
    }

    if input.event_kind == NotificationEventKind::Reminder {
        return NotificationGateDecision::allowed();
    }

    let legacy = input.event_kind.legacy_kind();

    if input.event_kind == NotificationEventKind::RoutineCompleted && input.standing_routine {
        if !settings.standing_routines {
            return NotificationGateDecision::dropped(
                NotificationDropReason::StandingRoutinesDisabled,
            );
        }
    } else {
        let category_on = match legacy {
            NotificationKind::Completed => settings.completed,
            NotificationKind::Failed => settings.failed,
            NotificationKind::Input => settings.input,
        };
        if !category_on {
            return NotificationGateDecision::dropped(NotificationDropReason::CategoryDisabled);
        }
    }

    let is_subagent_outcome = legacy != NotificationKind::Input
        && (input.child
            || input.source_kind == NotificationSourceKind::Subagent
            || matches!(
                input.event_kind,
                NotificationEventKind::SubagentCompleted | NotificationEventKind::SubagentFailed
            ));
    if is_subagent_outcome && !settings.subagents {
        return NotificationGateDecision::dropped(NotificationDropReason::SubagentsDisabled);
    }

    if !input.event_kind.is_short_run_exempt()
        && input
            .duration_ms
            .is_some_and(|ms| ms < NOTIFICATION_SHORT_RUN_MS)
    {
        return NotificationGateDecision::dropped(NotificationDropReason::ShortRun);
    }

    NotificationGateDecision::allowed()
}
