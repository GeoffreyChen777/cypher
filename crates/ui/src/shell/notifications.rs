//! Unified Desktop notification detector, formatter, and delivery gating
//! (Phase 1, `docs/design/notifications.md`).
//!
//! One state machine drives both Desktop chimes (`kit::sound::play`) and system
//! banners (`shell::notify::post`) off the same transitions and baselines:
//!
//! - **Session transitions** (window-scoped, staleness-gated via
//!   [`cypher_proto::view::effective_indicator`], baseline-seeded on first
//!   appearance, `send_pending`-gated for completions only):
//!   - Every new `asking.request_id` even when status stays `AwaitingInput`
//!     (consecutive approvals / mirrored subagent follow-ups).
//!   - `Errored` failures (`session_failed`, `topic_failed`) and async subagent
//!     failure settlement (`subagent_failed`).
//!   - Completions (`Working -> Idle` and async subagent settlement) for
//!     user-facing sessions and all open workspace topics.
//!   - Hidden work/routine threads (`BotThread::Work`, `BotThread::Routine`,
//!     `BotThread::RoutineSession`) and plan-started worker sessions entering
//!     `AwaitingInput` or switching `asking.request_id`, deduplicated against
//!     mirrored root asks so each ask pings once.
//! - **Workspace Needs-you record transitions** (baseline-seeded on first
//!   `BotRecords` hydration):
//!   - `BotWork` entering proposed awaiting approval (`plan_proposed`).
//!   - `BotApproval` entering pending (`bot_approval`).
//!   - `BotExchange` incoming entering `awaitingReview` (`peer_review`).
//! - **Plan & Routine outcome transitions** (baseline-seeded on boot):
//!   - `BotWork` transitioning to `Done` / `Failed` / `Stopped`
//!     (`plan_completed` / `plan_failed` / `plan_stopped`).
//!   - `BotRoutine` finishing a new `last_run` (`Done` / `Failed`): `once`
//!     reminders always notify, routine failures always notify, topic-scoped
//!     routine completions notify, and standing workspace routine completions
//!     stay silent unless opted in via `UiSettings::standing_routine_notifications`.
//!   - Duplicate immediate `topic_replied` banners right after a `plan_*`,
//!     `reminder`, or `routine_*` banner on the same topic chat are suppressed
//!     for 60 seconds (`TOPIC_REPLY_DEDUPE_MS`), mirroring Edge.
//!
//! Pure over [`AppState`] and `DateTime<Utc>` so every transition, formatting,
//! deduplication, and settings rule is unit-tested without AppKit or gpui.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use cypher_proto::view::{Indicator, effective_indicator};
use cypher_proto::{
    Bot, BotApproval, BotExchange, BotOrigin, BotRoutine, BotThread, BotWork, Chat,
    NOTIFICATION_TITLE_SEPARATOR, NotificationAskMeta, NotificationEventKind,
    NotificationGateInput, NotificationKind, NotificationSettings, NotificationSourceKind,
    NotificationTrigger, PermissionPromptKind, PermissionTone, RoutineScope, RunOutcome, RunRecord,
    SegmentState, Session, SessionAsk, SessionStatus, Space, SubagentRun, SubagentRunMode,
    SubagentRunStatus, WorkState, all_open_topics, classify_notification, classify_routine_run,
    classify_session_event, classify_work_state, evaluate_notification_gate, sanitize_project_name,
};

use crate::kit::sound::Sound;
use crate::state::AppState;

/// Window during which a follow-up workspace `topic_replied` turn on the same
/// topic chat is suppressed after a direct `plan_*` / `reminder` / `routine_*`
/// outcome banner (mirrors Edge `TOPIC_REPLY_DEDUPE_MS`).
pub const TOPIC_REPLY_DEDUPE_MS: i64 = 60_000;

/// Freshness bound (ms) when a newly appearing `BotWork` or `BotRoutine` row
/// arrives after boot already in a terminal state (mirrors Edge
/// `OUTCOME_FRESH_MS`).
const OUTCOME_FRESH_MS: i64 = 300_000;

/// Maximum Unicode scalar values kept in a single-line Desktop banner body.
const DESKTOP_BODY_MAX_CHARS: usize = 180;

/// Live Desktop notification preferences sampled per state update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopNotificationSettings {
    pub sound_enabled: bool,
    pub notifications_enabled: bool,
    pub background_only: bool,
    pub standing_routines: bool,
}

impl Default for DesktopNotificationSettings {
    fn default() -> Self {
        Self {
            sound_enabled: true,
            notifications_enabled: true,
            background_only: true,
            standing_routines: false,
        }
    }
}

/// One detected Desktop notification ready to dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopNotification {
    pub event_kind: NotificationEventKind,
    pub source_kind: NotificationSourceKind,
    pub legacy_kind: NotificationKind,
    pub sound: Sound,
    pub title: String,
    pub body: String,
    /// Related chat id when applicable (for logging / diagnostics).
    pub chat_id: Option<String>,
}

/// Concrete outputs after applying Desktop sound/banner/focus preferences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationDelivery {
    pub sound: Option<Sound>,
    pub banner: Option<(String, String)>,
}

/// Resolve whether to play a chime and/or post a system banner for `notice`.
pub fn delivery_for(
    notice: &DesktopNotification,
    settings: DesktopNotificationSettings,
    app_focused: bool,
) -> NotificationDelivery {
    let sound = settings.sound_enabled.then_some(notice.sound);
    let banner = (settings.notifications_enabled && !(settings.background_only && app_focused))
        .then(|| (notice.title.clone(), notice.body.clone()));
    NotificationDelivery { sound, banner }
}

/// Which category of observed session a [`Chat`] belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObservedSessionKind {
    /// Ordinary project or project-less user-facing session.
    Session,
    /// Open workspace owner topic (`BotChat::is_owner_chat`, open segment).
    Topic,
    /// Plan-started worker session (`Chat::started_by`). Notifies on asks only.
    PlanWorker,
    /// Hidden plan orchestration thread (`BotThread::Work`). Notifies on asks only.
    PlanThread,
    /// Hidden routine thread or project routine session. Notifies on asks only.
    RoutineThread,
}

impl ObservedSessionKind {
    const fn asks_only(self) -> bool {
        matches!(
            self,
            Self::PlanWorker | Self::PlanThread | Self::RoutineThread
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionBaseline {
    status: SessionStatus,
    /// Active non-empty `Session.asking.request_id` while `AwaitingInput`.
    ask_request_id: Option<String>,
    /// Whether any `SubagentRunMode::Async` child run is currently `Running`.
    async_live: bool,
    /// `run_id`s seen `Running` during the current active async batch, cleared
    /// once `!async_live` so old failed runs from earlier turns never taint a
    /// later batch.
    async_batch_ids: Vec<String>,
    /// Whether this chat's current live `AwaitingInput` ask was already
    /// announced directly (prevents double-pinging if a root mirrors it on the
    /// next frame).
    announced_live_ask: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WorkBaseline {
    awaiting_approval: bool,
    state: WorkState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RoutineRunBaseline {
    at: i64,
    ended_at: Option<i64>,
    outcome: RunOutcome,
}

impl From<&RunRecord> for RoutineRunBaseline {
    fn from(run: &RunRecord) -> Self {
        Self {
            at: run.at,
            ended_at: run.ended_at,
            outcome: run.outcome,
        }
    }
}

/// Stateful transition detector for Desktop notifications.
#[derive(Default)]
pub struct DesktopNotifications {
    sessions: HashMap<String, SessionBaseline>,
    records_seeded: bool,
    work_states: HashMap<String, WorkBaseline>,
    pending_approvals: HashMap<String, bool>,
    pending_reviews: HashMap<String, bool>,
    routine_runs: HashMap<String, Option<RoutineRunBaseline>>,
    /// Most recent direct `plan_*` / `reminder` / `routine_*` outcome time per
    /// topic chat id, for 60s `topic_replied` deduplication.
    recent_topic_outcomes: HashMap<String, DateTime<Utc>>,
}

impl DesktopNotifications {
    /// Seed baselines from an already-populated [`AppState`] without emitting
    /// any notifications (e.g. newly opened project window or reopened main
    /// window).
    pub fn seed(&mut self, state: &AppState, now: DateTime<Utc>) {
        let _ = self.observe(state, now, false);
    }

    /// Observe the current [`AppState`] snapshot and return all newly triggered
    /// Desktop notifications in deterministic order.
    pub fn observe(
        &mut self,
        state: &AppState,
        now: DateTime<Utc>,
        standing_routines: bool,
    ) -> Vec<DesktopNotification> {
        let mut out = Vec::new();
        self.prune_recent_topic_outcomes(now);
        // Observe workspace records before sessions so an outcome and its
        // follow-up topic summary turn landing in the same tick still dedupe.
        self.observe_records(state, now, standing_routines, &mut out);
        self.observe_sessions(state, now, &mut out);
        out
    }

    fn reset_records(&mut self) {
        self.records_seeded = false;
        self.work_states.clear();
        self.pending_approvals.clear();
        self.pending_reviews.clear();
        self.routine_runs.clear();
        self.recent_topic_outcomes.clear();
    }

    fn prune_recent_topic_outcomes(&mut self, now: DateTime<Utc>) {
        self.recent_topic_outcomes.retain(|_, recorded_at| {
            let delta = now.signed_duration_since(*recorded_at).num_milliseconds();
            (0..=TOPIC_REPLY_DEDUPE_MS).contains(&delta)
        });
    }

    fn record_topic_outcome(&mut self, topic_chat_id: Option<String>, now: DateTime<Utc>) {
        let Some(chat_id) = topic_chat_id else {
            return;
        };
        match self.recent_topic_outcomes.get(&chat_id) {
            Some(prev) if *prev >= now => {}
            _ => {
                self.recent_topic_outcomes.insert(chat_id, now);
            }
        }
    }

    fn suppressed_by_recent_outcome(&self, chat_id: &str, now: DateTime<Utc>) -> bool {
        self.recent_topic_outcomes.get(chat_id).is_some_and(|last| {
            let delta = now.signed_duration_since(*last).num_milliseconds();
            (0..=TOPIC_REPLY_DEDUPE_MS).contains(&delta)
        })
    }

    fn observe_records(
        &mut self,
        state: &AppState,
        now: DateTime<Utc>,
        standing_routines: bool,
        out: &mut Vec<DesktopNotification>,
    ) {
        if !state.bot_records_synced {
            if self.records_seeded {
                self.reset_records();
            }
            return;
        }

        let records = &state.bot_records;
        if !self.records_seeded {
            for work in &records.work {
                self.work_states.insert(
                    work.id.clone(),
                    WorkBaseline {
                        awaiting_approval: work.awaiting_approval(),
                        state: work.state,
                    },
                );
            }
            for approval in &records.approvals {
                self.pending_approvals
                    .insert(approval.id.clone(), approval.awaiting());
            }
            for exchange in &records.exchanges {
                self.pending_reviews
                    .insert(exchange.id.clone(), exchange.awaiting_review());
            }
            for routine in &records.routines {
                self.routine_runs.insert(
                    routine.id.clone(),
                    routine.last_run.as_ref().map(RoutineRunBaseline::from),
                );
            }
            self.records_seeded = true;
            return;
        }

        // Main window owns workspace notifications; project windows still track
        // record baselines silently.
        let in_scope = state.project_scope().only.is_none();
        let now_ms = now.timestamp_millis();

        // 1. Plans (`BotWork`): proposed awaiting approval + terminal outcomes.
        let mut live_work = HashSet::with_capacity(records.work.len());
        for work in &records.work {
            live_work.insert(work.id.clone());
            let cur = WorkBaseline {
                awaiting_approval: work.awaiting_approval(),
                state: work.state,
            };
            let prev = self.work_states.insert(work.id.clone(), cur);
            if !in_scope {
                continue;
            }
            let Some(bot) = find_bot(state, &work.bot_id) else {
                continue;
            };
            if cur.awaiting_approval && prev.is_none_or(|p| !p.awaiting_approval) {
                if let Some(classified) = classify_work_state(WorkState::Proposed) {
                    out.push(DesktopNotification {
                        event_kind: classified.event_kind,
                        source_kind: classified.source_kind,
                        legacy_kind: classified.legacy_kind,
                        sound: Sound::for_event(classified.event_kind),
                        title: format_title(Some(&bot.name), classified.event_kind),
                        body: format_plan_proposed_body(work),
                        chat_id: workspace_topic_chat_id(state, bot, Some(&work.chat_id)),
                    });
                }
                continue;
            }
            let transitioned_terminal = is_notifiable_work_terminal(cur.state)
                && match prev {
                    Some(p) => !is_terminal_work_state(p.state),
                    None => {
                        work.is_unread()
                            && work
                                .ended_at
                                .is_some_and(|ended| (now_ms - ended).abs() <= OUTCOME_FRESH_MS)
                    }
                };
            if transitioned_terminal && let Some(classified) = classify_work_state(cur.state) {
                let topic_chat_id = workspace_topic_chat_id(state, bot, Some(&work.chat_id));
                self.record_topic_outcome(topic_chat_id.clone(), now);
                out.push(DesktopNotification {
                    event_kind: classified.event_kind,
                    source_kind: classified.source_kind,
                    legacy_kind: classified.legacy_kind,
                    sound: Sound::for_event(classified.event_kind),
                    title: format_title(Some(&bot.name), classified.event_kind),
                    body: format_plan_outcome_body(work),
                    chat_id: topic_chat_id,
                });
            }
        }
        self.work_states.retain(|id, _| live_work.contains(id));

        // 2. Workspace approvals (`BotApproval`).
        let mut live_approvals = HashSet::with_capacity(records.approvals.len());
        for approval in &records.approvals {
            live_approvals.insert(approval.id.clone());
            let awaiting = approval.awaiting();
            let was_awaiting = self
                .pending_approvals
                .insert(approval.id.clone(), awaiting)
                .unwrap_or(false);
            if !in_scope || !awaiting || was_awaiting {
                continue;
            }
            let Some(bot) = find_bot(state, &approval.bot_id) else {
                continue;
            };
            let (has_work_id, from_routine, preferred_topic) = approval_origin(state, approval);
            let classified = classify_notification(&NotificationTrigger::Approval {
                has_work_id,
                from_routine,
            });
            out.push(DesktopNotification {
                event_kind: classified.event_kind,
                source_kind: classified.source_kind,
                legacy_kind: classified.legacy_kind,
                sound: Sound::for_event(classified.event_kind),
                title: format_title(Some(&bot.name), classified.event_kind),
                body: format_approval_body(state, approval),
                chat_id: workspace_topic_chat_id(state, bot, preferred_topic.as_deref()),
            });
        }
        self.pending_approvals
            .retain(|id, _| live_approvals.contains(id));

        // 3. Peer exchanges awaiting review (`BotExchange`).
        let mut live_reviews = HashSet::with_capacity(records.exchanges.len());
        for exchange in &records.exchanges {
            live_reviews.insert(exchange.id.clone());
            let awaiting = exchange.awaiting_review();
            let was_awaiting = self
                .pending_reviews
                .insert(exchange.id.clone(), awaiting)
                .unwrap_or(false);
            if !in_scope || !awaiting || was_awaiting {
                continue;
            }
            let Some(bot) = find_bot(state, &exchange.bot_id) else {
                continue;
            };
            let classified = classify_notification(&NotificationTrigger::Review);
            out.push(DesktopNotification {
                event_kind: classified.event_kind,
                source_kind: classified.source_kind,
                legacy_kind: classified.legacy_kind,
                sound: Sound::for_event(classified.event_kind),
                title: format_title(Some(&bot.name), classified.event_kind),
                body: format_review_body(state, exchange),
                chat_id: Some(bot.chat_id.clone()),
            });
        }
        self.pending_reviews
            .retain(|id, _| live_reviews.contains(id));

        // 4. Routines and one-time reminders (`BotRoutine`).
        let mut live_routines = HashSet::with_capacity(records.routines.len());
        for routine in &records.routines {
            live_routines.insert(routine.id.clone());
            let cur_run = routine.last_run.as_ref().map(RoutineRunBaseline::from);
            let prev_entry = self.routine_runs.insert(routine.id.clone(), cur_run);
            if !in_scope {
                continue;
            }
            let Some(run) = routine.last_run.as_ref() else {
                continue;
            };
            if !matches!(run.outcome, RunOutcome::Done | RunOutcome::Failed) {
                continue;
            }
            let is_new_finish = match prev_entry {
                Some(Some(prev)) => {
                    if run.at < prev.at {
                        false
                    } else {
                        !(matches!(prev.outcome, RunOutcome::Done | RunOutcome::Failed)
                            && prev.at == run.at
                            && prev.ended_at == run.ended_at)
                    }
                }
                Some(None) => true,
                None => {
                    let event_at = run.ended_at.unwrap_or(run.at);
                    routine.has_unread_run() && (now_ms - event_at).abs() <= OUTCOME_FRESH_MS
                }
            };
            if !is_new_finish {
                continue;
            }
            let Some(bot) = find_bot(state, &routine.bot_id) else {
                continue;
            };
            let Some(classified) = classify_routine_run(&routine.schedule, run.outcome) else {
                continue;
            };
            let standing_routine = routine.scope() == RoutineScope::Workspace;
            let gate = evaluate_notification_gate(
                &NotificationGateInput {
                    event_kind: classified.event_kind,
                    source_kind: classified.source_kind,
                    project_id: routine.bot_id.clone(),
                    child: false,
                    standing_routine,
                    duration_ms: None,
                },
                &NotificationSettings {
                    standing_routines,
                    ..NotificationSettings::default()
                },
            );
            if !gate.allow {
                continue;
            }
            let topic_chat_id =
                workspace_topic_chat_id(state, bot, routine.topic_chat_id.as_deref());
            self.record_topic_outcome(topic_chat_id.clone(), now);
            out.push(DesktopNotification {
                event_kind: classified.event_kind,
                source_kind: classified.source_kind,
                legacy_kind: classified.legacy_kind,
                sound: Sound::for_event(classified.event_kind),
                title: format_title(Some(&bot.name), classified.event_kind),
                body: format_routine_outcome_body(routine, run, classified.event_kind),
                chat_id: topic_chat_id,
            });
        }
        self.routine_runs.retain(|id, _| live_routines.contains(id));
    }

    fn observe_sessions(
        &mut self,
        state: &AppState,
        now: DateTime<Utc>,
        out: &mut Vec<DesktopNotification>,
    ) {
        let chats_by_id: HashMap<&str, &Chat> =
            state.chats.iter().map(|c| (c.id.as_str(), c)).collect();

        // Chat ids currently mirrored onto another asking session's `from_chat_id`.
        let mut mirrored_sources: HashSet<&str> = HashSet::new();
        // Chat ids whose current live ask was already announced directly on a
        // previous tick (with the same ask_request_id).
        let mut already_announced_sources: HashSet<String> = HashSet::new();

        for session in &state.sessions {
            let cur_status = effective_status(session, now);
            let cur_ask_id = active_ask_id(session, cur_status);
            if cur_status == SessionStatus::AwaitingInput {
                if let Some(from) = session
                    .asking
                    .as_ref()
                    .and_then(|a| a.from_chat_id.as_deref())
                    && !from.is_empty()
                    && from != session.chat_id
                {
                    mirrored_sources.insert(from);
                }
                if let Some(prev) = self.sessions.get(&session.chat_id)
                    && prev.announced_live_ask
                    && prev.status == SessionStatus::AwaitingInput
                    && prev.ask_request_id == cur_ask_id
                {
                    already_announced_sources.insert(session.chat_id.clone());
                }
            }
        }

        let mut observed_ids = HashSet::with_capacity(state.sessions.len());

        for session in &state.sessions {
            let Some(chat) = chats_by_id.get(session.chat_id.as_str()).copied() else {
                // Unknown chat metadata: drop any existing baseline so late
                // metadata never replays a suppressed edge.
                self.sessions.remove(&session.chat_id);
                continue;
            };
            let Some(kind) = classify_observed_chat(state, chat) else {
                self.sessions.remove(&session.chat_id);
                continue;
            };
            observed_ids.insert(session.chat_id.clone());

            let cur_status = effective_status(session, now);
            let cur_ask_id = active_ask_id(session, cur_status);
            let cur_async_live = has_live_async_children(&session.subagents);
            let prev = self.sessions.get(&session.chat_id).cloned();

            let next_batch_ids = next_async_batch_ids(
                prev.as_ref().map(|p| p.async_batch_ids.as_slice()),
                &session.subagents,
                cur_async_live,
            );

            let Some(prev) = prev else {
                // First appearance of this chat: seed baseline silently so boot
                // and newly visible rows never flood.
                self.sessions.insert(
                    session.chat_id.clone(),
                    SessionBaseline {
                        status: cur_status,
                        ask_request_id: cur_ask_id,
                        async_live: cur_async_live,
                        async_batch_ids: next_batch_ids,
                        announced_live_ask: false,
                    },
                );
                continue;
            };

            let in_scope = session_in_scope(state, chat, kind);
            let send_pending = state.send_pending(&session.chat_id, now);
            let is_mirrored_above = mirrored_sources.contains(session.chat_id.as_str());

            let mut announced_live_ask = prev.announced_live_ask
                && cur_status == SessionStatus::AwaitingInput
                && prev.status == SessionStatus::AwaitingInput
                && cur_ask_id == prev.ask_request_id;

            let entered_awaiting = cur_status == SessionStatus::AwaitingInput
                && prev.status != SessionStatus::AwaitingInput;
            let new_ask_id = cur_status == SessionStatus::AwaitingInput
                && cur_ask_id.is_some()
                && cur_ask_id != prev.ask_request_id;

            if entered_awaiting || new_ask_id {
                let mirrored_from = session
                    .asking
                    .as_ref()
                    .and_then(|a| a.from_chat_id.as_deref())
                    .filter(|id| !id.is_empty() && *id != session.chat_id);
                let duplicate_of_source =
                    mirrored_from.is_some_and(|src| already_announced_sources.contains(src));

                if is_mirrored_above {
                    announced_live_ask = false;
                } else if !duplicate_of_source {
                    announced_live_ask = true;
                    if in_scope {
                        let notice = build_session_ask_notification(
                            state,
                            chat,
                            kind,
                            session.asking.as_ref(),
                        );
                        out.push(notice);
                    }
                }
            } else if !kind.asks_only() {
                let entered_errored =
                    cur_status == SessionStatus::Errored && prev.status != SessionStatus::Errored;
                // Guard against stale crash age-out: `effective_indicator`
                // drops a stale `Working` row to `None`, while the row itself
                // still reports `SessionStatus::Working`. Only a real `Idle`
                // row produces a completion.
                let genuinely_idle =
                    cur_status == SessionStatus::Idle && session.status == SessionStatus::Idle;
                let completed_turn =
                    genuinely_idle && prev.status == SessionStatus::Working && !cur_async_live;
                let children_settled = genuinely_idle
                    && prev.status == SessionStatus::Idle
                    && prev.async_live
                    && !cur_async_live;

                if entered_errored {
                    if in_scope {
                        out.push(build_session_outcome_notification(
                            state,
                            chat,
                            kind,
                            NotificationKind::Failed,
                            None,
                        ));
                    }
                } else if children_settled || completed_turn {
                    let failed_async = if children_settled || prev.async_live {
                        settled_failed_async_runs(&session.subagents, &prev.async_batch_ids)
                    } else {
                        Vec::new()
                    };
                    if !failed_async.is_empty() {
                        if in_scope {
                            out.push(build_subagent_failed_notification(
                                state,
                                chat,
                                kind,
                                &failed_async,
                            ));
                        }
                    } else if !send_pending && in_scope {
                        let settled_async = if children_settled {
                            settled_async_runs(&session.subagents, &prev.async_batch_ids)
                        } else {
                            Vec::new()
                        };
                        let notice = build_session_outcome_notification(
                            state,
                            chat,
                            kind,
                            NotificationKind::Completed,
                            (!settled_async.is_empty()).then_some(settled_async.as_slice()),
                        );
                        if !(notice.event_kind == NotificationEventKind::TopicReplied
                            && self.suppressed_by_recent_outcome(&session.chat_id, now))
                        {
                            out.push(notice);
                        }
                    }
                }
            }

            self.sessions.insert(
                session.chat_id.clone(),
                SessionBaseline {
                    status: cur_status,
                    ask_request_id: cur_ask_id,
                    async_live: cur_async_live,
                    async_batch_ids: next_batch_ids,
                    announced_live_ask,
                },
            );
        }

        self.sessions.retain(|id, _| observed_ids.contains(id));
    }
}

// ---------------------------------------------------------------------------
// Classification & scope helpers
// ---------------------------------------------------------------------------

fn effective_status(session: &Session, now: DateTime<Utc>) -> SessionStatus {
    match effective_indicator(Some(session), now) {
        Indicator::Working => SessionStatus::Working,
        Indicator::AwaitingInput => SessionStatus::AwaitingInput,
        Indicator::Errored => SessionStatus::Errored,
        Indicator::None => SessionStatus::Idle,
    }
}

fn active_ask_id(session: &Session, status: SessionStatus) -> Option<String> {
    if status != SessionStatus::AwaitingInput {
        return None;
    }
    session
        .asking
        .as_ref()
        .map(|a| a.request_id.trim())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn classify_observed_chat(state: &AppState, chat: &Chat) -> Option<ObservedSessionKind> {
    if chat.archived || chat.is_memory_pass() || chat.is_child() {
        return None;
    }
    if chat.is_workspace_session() {
        return Some(ObservedSessionKind::PlanWorker);
    }
    if let Some(marker) = &chat.bot {
        if marker.is_owner_chat() {
            let explicitly_closed = state.bot_records.segments.iter().any(|seg| {
                seg.bot_id == marker.bot_id
                    && !seg.is_range()
                    && seg.chat_id == chat.id
                    && seg.state != SegmentState::Open
            });
            return (!explicitly_closed).then_some(ObservedSessionKind::Topic);
        }
        if matches!(marker.origin, BotOrigin::Owner | BotOrigin::Routine) {
            return match marker.thread {
                BotThread::Work { .. } => Some(ObservedSessionKind::PlanThread),
                BotThread::Routine { .. } | BotThread::RoutineSession { .. } => {
                    Some(ObservedSessionKind::RoutineThread)
                }
                BotThread::Main
                | BotThread::Peer { .. }
                | BotThread::Segment
                | BotThread::Unknown => None,
            };
        }
        return None;
    }
    Some(ObservedSessionKind::Session)
}

fn session_in_scope(state: &AppState, chat: &Chat, kind: ObservedSessionKind) -> bool {
    let scope = state.project_scope();
    match kind {
        ObservedSessionKind::Session => scope.chat_visible(chat),
        ObservedSessionKind::Topic
        | ObservedSessionKind::PlanThread
        | ObservedSessionKind::RoutineThread => scope.only.is_none(),
        ObservedSessionKind::PlanWorker => {
            let live_bot = chat
                .started_by
                .as_ref()
                .and_then(|by| find_bot(state, &by.bot_id))
                .is_some();
            if live_bot {
                scope.only.is_none()
            } else {
                scope.chat_visible(chat)
            }
        }
    }
}

fn find_bot<'a>(state: &'a AppState, bot_id: &str) -> Option<&'a Bot> {
    state.bots.iter().find(|b| b.id == bot_id)
}

fn workspace_topic_chat_id(state: &AppState, bot: &Bot, preferred: Option<&str>) -> Option<String> {
    if let Some(preferred) = preferred.map(str::trim).filter(|id| !id.is_empty()) {
        let is_open = bot.chat_id == preferred
            || all_open_topics(&state.bot_records.segments, &bot.id)
                .into_iter()
                .any(|seg| seg.chat_id == preferred);
        let archived = state
            .chats
            .iter()
            .find(|c| c.id == preferred)
            .is_some_and(|c| c.archived);
        if is_open && !archived {
            return Some(preferred.to_string());
        }
    }
    Some(bot.chat_id.clone())
}

fn is_notifiable_work_terminal(state: WorkState) -> bool {
    matches!(
        state,
        WorkState::Done | WorkState::Failed | WorkState::Stopped
    )
}

fn is_terminal_work_state(state: WorkState) -> bool {
    matches!(
        state,
        WorkState::Done | WorkState::Failed | WorkState::Stopped | WorkState::Cancelled
    )
}

fn approval_origin(state: &AppState, approval: &BotApproval) -> (bool, bool, Option<String>) {
    let thread = state
        .chats
        .iter()
        .find(|c| c.id == approval.thread_chat_id)
        .and_then(|c| c.bot.as_ref());
    let work_id = approval
        .work_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .or_else(|| match thread.map(|m| &m.thread) {
            Some(BotThread::Work { work_id }) if !work_id.is_empty() => Some(work_id.as_str()),
            _ => None,
        });
    if let Some(work_id) = work_id {
        let topic = state
            .bot_records
            .work
            .iter()
            .find(|w| w.id == work_id && w.bot_id == approval.bot_id)
            .map(|w| w.chat_id.clone())
            .or_else(|| Some(approval.thread_chat_id.clone()));
        return (true, false, topic);
    }
    if let Some(BotThread::Routine { routine_id } | BotThread::RoutineSession { routine_id }) =
        thread.map(|m| &m.thread)
    {
        let topic = state
            .bot_records
            .routines
            .iter()
            .find(|r| &r.id == routine_id && r.bot_id == approval.bot_id)
            .and_then(|r| r.topic_chat_id.clone());
        return (false, true, topic);
    }
    (false, false, Some(approval.thread_chat_id.clone()))
}

fn has_live_async_children(subagents: &[SubagentRun]) -> bool {
    subagents
        .iter()
        .take(32)
        .any(|run| run.mode == SubagentRunMode::Async && run.status == SubagentRunStatus::Running)
}

fn next_async_batch_ids(
    prev_ids: Option<&[String]>,
    subagents: &[SubagentRun],
    cur_async_live: bool,
) -> Vec<String> {
    if !cur_async_live {
        return Vec::new();
    }
    let mut ids: Vec<String> = prev_ids.map(|slice| slice.to_vec()).unwrap_or_default();
    for run in subagents.iter().take(32) {
        if run.mode == SubagentRunMode::Async
            && run.status == SubagentRunStatus::Running
            && !ids.iter().any(|id| id == &run.run_id)
        {
            ids.push(run.run_id.clone());
        }
    }
    ids
}

fn settled_async_runs<'a>(
    subagents: &'a [SubagentRun],
    batch_ids: &[String],
) -> Vec<&'a SubagentRun> {
    subagents
        .iter()
        .take(32)
        .filter(|run| {
            run.mode == SubagentRunMode::Async
                && run.status != SubagentRunStatus::Running
                && (batch_ids.is_empty() || batch_ids.iter().any(|id| id == &run.run_id))
        })
        .collect()
}

fn settled_failed_async_runs<'a>(
    subagents: &'a [SubagentRun],
    batch_ids: &[String],
) -> Vec<&'a SubagentRun> {
    settled_async_runs(subagents, batch_ids)
        .into_iter()
        .filter(|run| run.status == SubagentRunStatus::Error)
        .collect()
}

// ---------------------------------------------------------------------------
// Notification construction & rich local formatting
// ---------------------------------------------------------------------------

fn build_session_ask_notification(
    state: &AppState,
    chat: &Chat,
    kind: ObservedSessionKind,
    ask: Option<&SessionAsk>,
) -> DesktopNotification {
    let chat_role = source_role_for_chat(state, chat, kind);
    // Avoid misclassifying a chat's own ask as a subagent if `from_chat_id`
    // matches `chat.id`.
    let ask_meta = ask.map(|ask| {
        let mut meta = NotificationAskMeta::from(ask);
        if meta.from_chat_id.as_deref() == Some(chat.id.as_str()) {
            meta.from_chat_id = None;
        }
        meta
    });
    let classified = classify_notification(&NotificationTrigger::Session {
        chat_role,
        outcome: NotificationKind::Input,
        ask: ask_meta,
    });
    let place = place_name_for_chat(state, chat, kind);
    let subject = subject_for_chat(state, chat, kind);
    let detail = ask_detail(classified.event_kind, ask);

    DesktopNotification {
        event_kind: classified.event_kind,
        source_kind: classified.source_kind,
        legacy_kind: classified.legacy_kind,
        sound: Sound::for_event(classified.event_kind),
        title: format_title(place, classified.event_kind),
        body: join_body(&subject, detail.as_deref()),
        chat_id: Some(chat.id.clone()),
    }
}

fn build_session_outcome_notification(
    state: &AppState,
    chat: &Chat,
    kind: ObservedSessionKind,
    outcome: NotificationKind,
    settled_async: Option<&[&SubagentRun]>,
) -> DesktopNotification {
    let chat_role = source_role_for_chat(state, chat, kind);
    let classified = classify_session_event(chat_role, outcome, None);
    let place = place_name_for_chat(state, chat, kind);
    let subject = subject_for_chat(state, chat, kind);
    let detail = match outcome {
        NotificationKind::Failed => chat
            .last_message_preview
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
            .or_else(|| Some("Run ended with an error".to_string())),
        NotificationKind::Completed => {
            if let Some(runs) = settled_async {
                Some(match runs {
                    [only] => format!("Subagent {} finished", clean_inline(&only.agent)),
                    many => format!("{} subagents finished", many.len()),
                })
            } else {
                chat.last_message_preview
                    .as_deref()
                    .map(clean_inline)
                    .filter(|s| !s.is_empty())
            }
        }
        NotificationKind::Input => None,
    };

    DesktopNotification {
        event_kind: classified.event_kind,
        source_kind: classified.source_kind,
        legacy_kind: classified.legacy_kind,
        sound: Sound::for_event(classified.event_kind),
        title: format_title(place, classified.event_kind),
        body: join_body(&subject, detail.as_deref()),
        chat_id: Some(chat.id.clone()),
    }
}

fn build_subagent_failed_notification(
    state: &AppState,
    chat: &Chat,
    kind: ObservedSessionKind,
    failed_runs: &[&SubagentRun],
) -> DesktopNotification {
    let classified = classify_session_event(
        NotificationSourceKind::Subagent,
        NotificationKind::Failed,
        None,
    );
    let place = place_name_for_chat(state, chat, kind);
    let subject = subject_for_chat(state, chat, kind);
    let detail = match failed_runs {
        [only] => {
            let agent = clean_inline(&only.agent);
            let task = clean_inline(&only.task);
            match (agent.is_empty(), task.is_empty()) {
                (false, false) => format!("{agent} failed: {task}"),
                (false, true) => format!("Subagent {agent} failed"),
                (true, false) => task,
                (true, true) => "Subagent run ended with an error".to_string(),
            }
        }
        many => format!("{} subagents failed", many.len()),
    };

    DesktopNotification {
        event_kind: classified.event_kind,
        source_kind: classified.source_kind,
        legacy_kind: classified.legacy_kind,
        sound: Sound::for_event(classified.event_kind),
        title: format_title(place, classified.event_kind),
        body: join_body(&subject, Some(&detail)),
        chat_id: Some(chat.id.clone()),
    }
}

fn source_role_for_chat(
    state: &AppState,
    chat: &Chat,
    kind: ObservedSessionKind,
) -> NotificationSourceKind {
    match kind {
        ObservedSessionKind::Session => NotificationSourceKind::Session,
        ObservedSessionKind::Topic => NotificationSourceKind::Topic,
        ObservedSessionKind::PlanThread => NotificationSourceKind::Plan,
        ObservedSessionKind::RoutineThread => NotificationSourceKind::Routine,
        ObservedSessionKind::PlanWorker => {
            let live_bot = chat
                .started_by
                .as_ref()
                .and_then(|by| find_bot(state, &by.bot_id))
                .is_some();
            if live_bot {
                NotificationSourceKind::Plan
            } else {
                NotificationSourceKind::Session
            }
        }
    }
}

fn place_name_for_chat<'a>(
    state: &'a AppState,
    chat: &'a Chat,
    kind: ObservedSessionKind,
) -> Option<&'a str> {
    match kind {
        ObservedSessionKind::Session => chat
            .space_id
            .as_deref()
            .and_then(|id| state.space_row(id))
            .map(Space::display_name),
        ObservedSessionKind::Topic
        | ObservedSessionKind::PlanThread
        | ObservedSessionKind::RoutineThread => chat
            .bot
            .as_ref()
            .and_then(|marker| find_bot(state, &marker.bot_id))
            .map(|bot| bot.name.as_str()),
        ObservedSessionKind::PlanWorker => chat
            .started_by
            .as_ref()
            .and_then(|by| find_bot(state, &by.bot_id))
            .map(|bot| bot.name.as_str())
            .or_else(|| {
                chat.space_id
                    .as_deref()
                    .and_then(|id| state.space_row(id))
                    .map(Space::display_name)
            }),
    }
}

fn subject_for_chat(state: &AppState, chat: &Chat, kind: ObservedSessionKind) -> String {
    let chat_title = chat
        .title
        .as_deref()
        .map(clean_inline)
        .filter(|s| !s.is_empty());

    match kind {
        ObservedSessionKind::Session => chat_title.unwrap_or_else(|| "New session".to_string()),
        ObservedSessionKind::Topic => {
            let bot_id = chat.bot.as_ref().map(|m| m.bot_id.as_str());
            let segment_title = bot_id.and_then(|bot_id| {
                state
                    .bot_records
                    .segments
                    .iter()
                    .find(|s| s.bot_id == bot_id && !s.is_range() && s.chat_id == chat.id)
                    .and_then(|s| s.title.as_deref())
                    .map(clean_inline)
                    .filter(|s| !s.is_empty())
            });
            segment_title
                .or(chat_title)
                .unwrap_or_else(|| "Workspace chat".to_string())
        }
        ObservedSessionKind::PlanWorker => {
            let work_title = state
                .bot_records
                .started_by(&chat.id)
                .map(|(work, _)| clean_inline(&work.title))
                .or_else(|| {
                    chat.started_by
                        .as_ref()
                        .and_then(|by| by.work_id.as_deref())
                        .and_then(|id| state.bot_records.work.iter().find(|w| w.id == id))
                        .map(|work| clean_inline(&work.title))
                })
                .filter(|s| !s.is_empty());
            match (work_title, chat_title) {
                (Some(work), Some(session)) if work != session => format!("{work} › {session}"),
                (Some(work), _) => work,
                (None, Some(session)) => session,
                (None, None) => "Plan session".to_string(),
            }
        }
        ObservedSessionKind::PlanThread => {
            let work_id = match chat.bot.as_ref().map(|m| &m.thread) {
                Some(BotThread::Work { work_id }) => Some(work_id.as_str()),
                _ => None,
            };
            work_id
                .and_then(|id| state.bot_records.work.iter().find(|w| w.id == id))
                .map(|w| clean_inline(&w.title))
                .filter(|s| !s.is_empty())
                .or(chat_title)
                .unwrap_or_else(|| "Plan".to_string())
        }
        ObservedSessionKind::RoutineThread => {
            let routine_id = match chat.bot.as_ref().map(|m| &m.thread) {
                Some(
                    BotThread::Routine { routine_id } | BotThread::RoutineSession { routine_id },
                ) => Some(routine_id.as_str()),
                _ => None,
            };
            routine_id
                .and_then(|id| state.bot_records.routines.iter().find(|r| r.id == id))
                .map(|r| clean_inline(&r.name))
                .filter(|s| !s.is_empty())
                .or(chat_title)
                .unwrap_or_else(|| "Routine".to_string())
        }
    }
}

fn ask_detail(event_kind: NotificationEventKind, ask: Option<&SessionAsk>) -> Option<String> {
    let asked_by = ask
        .and_then(|a| a.asked_by.as_deref())
        .map(clean_inline)
        .filter(|s| !s.is_empty());

    if event_kind == NotificationEventKind::GoalBlocked {
        if let Some(goal) = ask.and_then(|a| a.goal.as_ref()) {
            let reason = goal
                .reason
                .as_deref()
                .map(clean_inline)
                .filter(|s| !s.is_empty());
            if reason.is_some() {
                return reason;
            }
            let objective = clean_inline(&goal.objective);
            if !objective.is_empty() {
                return Some(objective);
            }
        }
        return Some("Goal needs your help to continue".to_string());
    }

    if event_kind.is_permission() {
        let noun = match ask.and_then(|a| a.permission) {
            Some(PermissionPromptKind::Escalate) => "command execution",
            Some(PermissionPromptKind::Access) => "file access",
            Some(PermissionPromptKind::Network) => "network access",
            Some(PermissionPromptKind::Tool) => "tool access",
            None => "action",
        };
        let high_risk = ask.and_then(|a| a.tone) == Some(PermissionTone::Warning);
        return Some(match (asked_by, high_risk) {
            (Some(agent), true) => format!("{agent} requested high-risk {noun}"),
            (Some(agent), false) => format!("{agent} requested {noun}"),
            (None, true) => format!("High-risk {noun} requires approval"),
            (None, false) => format!("Waiting for {noun} approval"),
        });
    }

    Some(match asked_by {
        Some(agent) => format!("{agent} has a question"),
        None => "Waiting on your reply".to_string(),
    })
}

fn format_plan_proposed_body(work: &BotWork) -> String {
    let title = clean_inline(&work.title);
    let subject = if title.is_empty() {
        "Proposed plan"
    } else {
        title.as_str()
    };
    let steps = match work.steps.len() {
        0 => None,
        1 => Some("1 step".to_string()),
        n => Some(format!("{n} steps")),
    };
    let summary = work
        .summary
        .as_deref()
        .map(clean_inline)
        .filter(|s| !s.is_empty());
    let detail = match (steps, summary) {
        (Some(steps), Some(summary)) => Some(format!("{steps} · {summary}")),
        (Some(steps), None) => Some(steps),
        (None, Some(summary)) => Some(summary),
        (None, None) => None,
    };
    join_body(subject, detail.as_deref())
}

fn format_plan_outcome_body(work: &BotWork) -> String {
    let title = clean_inline(&work.title);
    let subject = if title.is_empty() {
        "Plan"
    } else {
        title.as_str()
    };
    let detail = work
        .result
        .as_deref()
        .map(clean_inline)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let (done, total) = work.progress();
            (total > 0).then(|| format!("{done}/{total} steps done"))
        });
    join_body(subject, detail.as_deref())
}

fn format_approval_body(state: &AppState, approval: &BotApproval) -> String {
    let action = clean_inline(&approval.action);
    let subject = if action.is_empty() {
        "Approval request"
    } else {
        action.as_str()
    };
    let reason = clean_inline(&approval.reason);
    let detail = if !reason.is_empty() {
        Some(reason)
    } else {
        approval
            .work_id
            .as_deref()
            .and_then(|id| state.bot_records.work.iter().find(|w| w.id == id))
            .map(|w| clean_inline(&w.title))
            .filter(|s| !s.is_empty())
    };
    join_body(subject, detail.as_deref())
}

fn format_review_body(state: &AppState, exchange: &BotExchange) -> String {
    let peer_name = state
        .bot_records
        .connections
        .iter()
        .find(|c| c.id == exchange.connection_id)
        .map(|c| clean_inline(&c.peer.name))
        .filter(|s| !s.is_empty());
    let subject = match peer_name {
        Some(peer) => format!("Reply to {peer}"),
        None => "Peer reply".to_string(),
    };
    let question = clean_inline(&exchange.question);
    let detail = if !question.is_empty() {
        Some(question)
    } else {
        exchange
            .answer
            .as_deref()
            .map(clean_inline)
            .filter(|s| !s.is_empty())
    };
    join_body(&subject, detail.as_deref())
}

fn format_routine_outcome_body(
    routine: &BotRoutine,
    run: &RunRecord,
    event_kind: NotificationEventKind,
) -> String {
    let name = clean_inline(&routine.name);
    let subject = if !name.is_empty() {
        name.as_str()
    } else if event_kind == NotificationEventKind::Reminder {
        "Reminder"
    } else {
        "Routine"
    };
    let summary = run
        .summary
        .as_deref()
        .map(clean_inline)
        .filter(|s| !s.is_empty());
    let detail = summary.or_else(|| {
        (event_kind == NotificationEventKind::Reminder)
            .then(|| clean_inline(&routine.prompt))
            .filter(|s| !s.is_empty())
    });
    join_body(subject, detail.as_deref())
}

/// Format the local Desktop banner title:
/// `"{place} · {label}"` when a project or workspace name is available, else
/// `"{label}"`.
pub fn format_title(place_name: Option<&str>, event_kind: NotificationEventKind) -> String {
    let label = event_kind.label();
    match sanitize_project_name(place_name, false) {
        Some(place) => format!("{place}{NOTIFICATION_TITLE_SEPARATOR}{label}"),
        None => label.to_string(),
    }
}

fn clean_inline(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else if ch.is_control() {
            // Strip Cc control characters without resetting whitespace folding.
        } else {
            cleaned.push(ch);
            prev_space = false;
        }
    }
    cleaned.trim_end_matches(' ').to_string()
}

fn clip_single_line(text: &str, max_chars: usize) -> String {
    let cleaned = clean_inline(text);
    if cleaned.chars().count() <= max_chars {
        return cleaned;
    }
    let mut out: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
    while out.ends_with(' ') {
        out.pop();
    }
    out.push('…');
    out
}

fn join_body(subject: &str, detail: Option<&str>) -> String {
    let subject = clean_inline(subject);
    let detail = detail.map(clean_inline).filter(|s| !s.is_empty());
    let combined = match (subject.is_empty(), detail) {
        (false, Some(detail)) if detail != subject => format!("{subject} — {detail}"),
        (false, _) => subject,
        (true, Some(detail)) => detail,
        (true, None) => String::new(),
    };
    clip_single_line(&combined, DESKTOP_BODY_MAX_CHARS)
}

#[cfg(test)]
mod tests;
