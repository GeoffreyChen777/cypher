//! The plan card (docs/design/agent-bots.md §13.1): a workspace agent's
//! `propose_plan` call in its conversation, drawn from the plan's record
//! rather than the call. The chat only announces the plan: its title, how
//! many steps and where, a line of summary, and Details / level / Reject /
//! Approve while it waits (the level picker stays until the plan ends,
//! [`crate::plan_level`]). Once decided the card says so and nothing more. The
//! steps, the progress and the result live in the detail panel, which the
//! card opens; a result notice ([`RowKind::BotPost`]) tells the chat when
//! the plan ends. A routine the agent saved is announced the same way
//! ([`RowKind::BotRoutine`]).
//!
//! The record is found by the call's id, else by the chat and title (a
//! record written before the call id was known). The row's version carries
//! a hash of the chat's plans ([`plans_key`]), so a decision redraws it.

use std::collections::HashSet;

use super::*;
use cypher_proto::{BotRecords, BotWork, StepState, WorkState};

/// Where a plan stands, as its card says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanPhase {
    /// Proposed; nobody decided yet.
    Awaiting,
    /// Approved here; its host has not started it yet.
    Starting,
    /// Cancelled here; its host has not closed it yet.
    Cancelling,
    Running,
    /// Stop requested; its host has not stopped it yet.
    Stopping,
    Done,
    Failed,
    Stopped,
    Cancelled,
}

impl PlanPhase {
    /// Approve / Cancel apply.
    pub fn awaiting(self) -> bool {
        self == Self::Awaiting
    }

    /// Stop applies.
    pub fn running(self) -> bool {
        self == Self::Running
    }

    /// The orchestration has ended (or never ran): the result shows.
    pub fn ended(self) -> bool {
        matches!(
            self,
            Self::Done | Self::Failed | Self::Stopped | Self::Cancelled
        )
    }

    /// The phase's colour on a card: amber while it waits on the owner,
    /// green done, red failed, quiet otherwise.
    pub fn tint(self, theme: &Theme) -> gpui::Hsla {
        match self {
            Self::Awaiting => theme.warning,
            Self::Done => theme.success,
            Self::Failed => theme.danger,
            Self::Running | Self::Starting | Self::Stopping => theme.text,
            Self::Cancelling | Self::Stopped | Self::Cancelled => theme.text_muted,
        }
    }
}

pub fn plan_phase(work: &BotWork) -> PlanPhase {
    match work.state {
        WorkState::Proposed => match &work.decision {
            None => PlanPhase::Awaiting,
            Some(decision) if decision.approve => PlanPhase::Starting,
            Some(_) => PlanPhase::Cancelling,
        },
        WorkState::Running if work.stop_requested_at.is_some() => PlanPhase::Stopping,
        WorkState::Running => PlanPhase::Running,
        WorkState::Done => PlanPhase::Done,
        WorkState::Failed => PlanPhase::Failed,
        WorkState::Stopped => PlanPhase::Stopped,
        WorkState::Cancelled => PlanPhase::Cancelled,
    }
}

/// A duration in its largest units: "40s", "12m", "1h 5m", "3d".
pub fn format_span(ms: i64) -> String {
    cypher_proto::format_work_span(ms)
}

#[cfg(test)]
fn steps_word(n: usize) -> String {
    format!("{n} step{}", if n == 1 { "" } else { "s" })
}

/// The plan/work item's state in one line, delegating to Step 1's shared
/// single-task-aware helper (`BotWork::phase_summary`):
/// - `Delegate`: `"Running · 12m"`, `"Done · took 25m"` (omits `"step 1 of 1"`).
/// - `Orchestrate`: `"Running · step 2 of 4 · 12m"`, `"Awaiting your approval · 3 steps"`.
pub fn phase_line(work: &BotWork, now_ms: i64) -> String {
    work.phase_summary(now_ms)
}

/// How long a step took, or has been running.
pub fn step_span(step: &cypher_proto::WorkStep, now_ms: i64) -> Option<String> {
    let start = step.started_at?;
    let end = step.ended_at.unwrap_or(now_ms);
    Some(format_span(end - start))
}

/// The record behind a `propose_plan` call: by the call's id, wherever the
/// plan lives now, else the plan of that title in the chat, else in its
/// workspace `bot_id` (a live plan moves on with the current topic, so a
/// closed topic's card finds it there; docs/design/workspace-segments.md
/// §8.2).
pub fn find_plan<'a>(
    records: &'a BotRecords,
    call_id: &str,
    chat_id: Option<&str>,
    bot_id: Option<&str>,
    title: &str,
) -> Option<&'a BotWork> {
    let titled = |w: &&BotWork| w.tool_call_id.is_none() && w.title.trim() == title.trim();
    records
        .work
        .iter()
        .find(|w| w.tool_call_id.as_deref() == Some(call_id))
        .or_else(|| {
            let chat_id = chat_id?;
            records
                .work
                .iter()
                .filter(|w| w.chat_id == chat_id)
                .find(titled)
        })
        .or_else(|| {
            let bot_id = bot_id?;
            records
                .work
                .iter()
                .filter(|w| w.bot_id == bot_id)
                .find(titled)
        })
}

/// A hash of what `chat_id`'s notice cards read from the records: its
/// plans, and the routines of `bot_id` (the workspace whose chat it is) as
/// their cards name them. Folded into those rows' versions.
pub(super) fn plans_key(records: &BotRecords, chat_id: Option<&str>, bot_id: Option<&str>) -> u64 {
    let Some(chat_id) = chat_id else {
        return 0;
    };
    let mut acc: Vec<u8> = Vec::new();
    // The workspace's plans too: a closed topic's cards follow plans that
    // moved on with the current topic.
    for work in records
        .work
        .iter()
        .filter(|w| w.chat_id == chat_id || Some(w.bot_id.as_str()) == bot_id)
    {
        if let Ok(bytes) = serde_json::to_vec(work) {
            acc.extend_from_slice(&bytes);
        }
    }
    for routine in records
        .routines
        .iter()
        .filter(|r| Some(r.bot_id.as_str()) == bot_id)
    {
        for text in [&routine.id, &routine.name, &routine.schedule.describe()] {
            acc.extend_from_slice(text.as_bytes());
            acc.push(0);
        }
    }
    if acc.is_empty() { 0 } else { fnv1a(&acc) }
}

/// Companion hash for worker session metadata (existence, branch, cwd, asking
/// state) read by inline `delegate_work` cards so a worker session landing,
/// switching branches, or asking a question re-renders its inline card.
pub(super) fn work_chats_key(
    records: &BotRecords,
    chats: &[cypher_proto::Chat],
    sessions: &[cypher_proto::Session],
    chat_id: Option<&str>,
    bot_id: Option<&str>,
) -> u64 {
    let Some(chat_id) = chat_id else {
        return 0;
    };
    let mut acc: Vec<u8> = Vec::new();
    for work in records
        .work
        .iter()
        .filter(|w| w.is_delegate() && (w.chat_id == chat_id || Some(w.bot_id.as_str()) == bot_id))
    {
        if let Some(worker_id) = work.steps.first().and_then(|s| s.sessions.first()) {
            acc.extend_from_slice(worker_id.as_bytes());
            acc.push(0);
            if let Some(chat) = chats.iter().find(|c| c.id == *worker_id) {
                acc.push(1);
                if let Some(branch) = &chat.branch {
                    acc.extend_from_slice(branch.as_bytes());
                }
                acc.push(0);
                if let Some(cwd) = &chat.cwd {
                    acc.extend_from_slice(cwd.as_bytes());
                }
                acc.push(0);
            }
            if let Some(session) = sessions.iter().find(|s| s.chat_id == *worker_id) {
                acc.push(2);
                acc.push(session.asking.is_some() as u8);
            }
        }
    }
    if acc.is_empty() { 0 } else { fnv1a(&acc) }
}

/// The plan/work title a `propose_plan` or `delegate_work` call names.
pub(super) fn call_title(call: &ToolCall) -> String {
    match call {
        ToolCall::Unknown {
            input: Some(input), ..
        } => input
            .get("title")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned(),
        _ => String::new(),
    }
}

/// The target project a `delegate_work` call names (used while streaming
/// before its `BotWork` row lands).
pub(super) fn call_project(call: &ToolCall) -> String {
    match call {
        ToolCall::Unknown {
            input: Some(input), ..
        } => input
            .get("project")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned(),
        _ => String::new(),
    }
}

/// How the engine answers a `propose_plan` call it accepted (`The plan
/// "<title>" (work <id>) is waiting for your owner's approval…`, since the
/// tool shipped). Older builds answered a refusal as an ordinary result
/// (not flagged an error), so their transcripts tell a refused call by its
/// answer: anything else.
pub(super) const PLAN_MADE_PREFIX: &str = "The plan \"";

/// How the engine answers a `delegate_work` call it accepted (`Delegated work
/// "<title>" (work <id>) in <project> is …`).
pub(super) const DELEGATE_MADE_PREFIX: &str = "Delegated work \"";

/// The `propose_plan` calls a plan record was written for, by call id: such
/// a call is a card whatever its answer said.
#[derive(Debug, Default)]
pub struct PlanCalls {
    ids: HashSet<String>,
}

impl PlanCalls {
    pub(super) fn of(records: &BotRecords) -> Self {
        Self {
            ids: records
                .work
                .iter()
                .filter_map(|work| work.tool_call_id.clone())
                .collect(),
        }
    }

    /// A hash of `entry`'s calls that have a plan, for its row cache: a
    /// record that arrives later turns its call into a card.
    pub(super) fn entry_key(&self, entry: &SessionMessageEntry) -> u64 {
        if self.ids.is_empty() {
            return 0;
        }
        entry
            .parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::Tool { id, .. } if self.ids.contains(id) => Some(fnv1a(id.as_bytes())),
                _ => None,
            })
            .fold(0, |acc, h| acc.rotate_left(7) ^ h)
    }
}

/// Whether a tool part is drawn as a plan card: a `propose_plan` call with
/// a plan record, else one that did not fail. A refused call stays an
/// ordinary chip: flagged an error, or (from builds before that) answered
/// with anything but [`PLAN_MADE_PREFIX`]. A twin of iOS
/// `TranscriptRowBuilder.isPlanCard`.
pub(super) fn is_plan_call(part: &MessagePart, plans: &PlanCalls) -> bool {
    let MessagePart::Tool {
        id,
        call,
        is_error,
        resolved,
        output,
        ..
    } = part
    else {
        return false;
    };
    if cypher_proto::view::bot_tool_kind(call) != Some(cypher_proto::view::BotToolKind::ProposePlan)
    {
        return false;
    }
    if plans.ids.contains(id) {
        return true;
    }
    let made = !*resolved
        || output
            .as_deref()
            .is_some_and(|text| text.trim_start().starts_with(PLAN_MADE_PREFIX));
    !is_error && made
}

/// Whether a tool part is drawn as an inline delegated Work card: a
/// `delegate_work` call with a `BotWork` record, else one that did not fail.
/// A refused `delegate_work` call stays an ordinary failed chip.
pub(super) fn is_delegate_call(part: &MessagePart, plans: &PlanCalls) -> bool {
    let MessagePart::Tool {
        id,
        call,
        is_error,
        resolved,
        output,
        ..
    } = part
    else {
        return false;
    };
    if cypher_proto::view::bot_tool_kind(call)
        != Some(cypher_proto::view::BotToolKind::DelegateWork)
    {
        return false;
    }
    if plans.ids.contains(id) {
        return true;
    }
    let made = !*resolved
        || output
            .as_deref()
            .is_some_and(|text| text.trim_start().starts_with(DELEGATE_MADE_PREFIX));
    !is_error && made
}

/// The routine a tool part saved: `Some` for a `save_routine` call that went
/// through, whose answer names the routine (a refused or still running
/// call, or an answer this build can't read, stays an ordinary chip).
pub(super) fn saved_routine(part: &MessagePart) -> Option<SavedRoutine> {
    match part {
        MessagePart::Tool {
            call,
            is_error: false,
            resolved: true,
            output: Some(output),
            ..
        } if cypher_proto::view::bot_tool_kind(call)
            == Some(cypher_proto::view::BotToolKind::SaveRoutine) =>
        {
            parse_saved_routine(output)
        }
        _ => None,
    }
}

/// A routine as its `save_routine` answer names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SavedRoutine {
    pub name: String,
    pub id: String,
}

/// Read `Saved routine "<name>" (id <id>): …`, the tool's answer (the doc
/// keeps a tool's first lines but not its input).
fn parse_saved_routine(output: &str) -> Option<SavedRoutine> {
    let rest = output.trim_start().strip_prefix("Saved routine \"")?;
    let (name, rest) = rest.split_once("\" (id ")?;
    let (id, _) = rest.split_once(')')?;
    let (name, id) = (name.trim(), id.trim());
    (!name.is_empty() && !id.is_empty() && !id.contains(char::is_whitespace)).then(|| {
        SavedRoutine {
            name: name.to_owned(),
            id: id.to_owned(),
        }
    })
}

/// The card's corner radius.
const PLAN_RADIUS: f32 = 14.0;

/// The card's glass, the composer pill's like a routine's result card: its
/// fill, border and frost, with its soft lift drawn only outside the shape.
pub(super) fn plan_surface(theme: &Theme, body: gpui::Div) -> AnyElement {
    let reach = crate::kit::soft_shadow::Reach {
        top: 3.0,
        side: 8.0,
        bottom: 14.0,
    };
    let face = div()
        .w_full()
        .rounded(px(PLAN_RADIUS))
        .bg(theme.input_glass_bg())
        .border_1()
        .border_color(theme.border)
        .flex()
        .flex_col()
        .child(body);
    div()
        .relative()
        .w_full()
        .child(crate::kit::frost::frosted(PLAN_RADIUS, 16.0, face))
        .child(
            div()
                .absolute()
                .top(px(-reach.top))
                .bottom(px(-reach.bottom))
                .left(px(-reach.side))
                .right(px(-reach.side))
                .child(
                    crate::kit::soft_shadow::outside_shadow(
                        PLAN_RADIUS,
                        reach,
                        theme.lift_shadow(),
                    )
                    .size_full(),
                ),
        )
        .into_any_element()
}

/// A hairline between the card's sections.
pub(super) fn plan_rule() -> gpui::Div {
    div()
        .mx(px(16.0))
        .h(px(1.0))
        .bg(crate::kit::theme::hairline(0.07))
}

/// A notice card's corner radius.
const NOTICE_RADIUS: f32 = 12.0;

/// The quiet box the chat's notices share (a plan, a result): a hairline
/// and a faint fill, no glass and no lift, so it reads as a note in the
/// conversation rather than a panel of its own.
fn notice_surface(theme: &Theme) -> gpui::Div {
    div()
        .w_full()
        .rounded(px(NOTICE_RADIUS))
        .border_1()
        .border_color(theme.border)
        .bg(crate::kit::theme::ink(0.025))
        .flex()
        .flex_col()
}

/// A notice's head: a small tile in its tone, the title over one quiet
/// line, and whatever closes the row (a status, a way in).
fn notice_head(
    glyph: &'static str,
    tone: gpui::Hsla,
    title: SharedString,
    sub: SharedString,
    theme: &Theme,
) -> gpui::Div {
    div()
        .px(px(12.0))
        .py(px(9.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .flex_none()
                .size(px(26.0))
                .rounded(px(7.0))
                .bg(tone.opacity(0.13))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    crate::kit::icons::icon(glyph)
                        .size(px(13.0))
                        .text_color(tone),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.0))
                        .line_height(px(17.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(title),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .line_height(px(15.0))
                        .text_color(theme.text_muted)
                        .child(sub),
                ),
        )
}

/// A notice's status at the end of its head: a small mark and a word.
fn notice_status(glyph: Option<&'static str>, word: &'static str, color: gpui::Hsla) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .text_size(px(11.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(color)
        .children(glyph.map(|glyph| {
            crate::kit::icons::icon(glyph)
                .size(px(11.0))
                .text_color(color)
        }))
        .child(SharedString::from(word))
}

/// "Details ›": the way from a notice into the detail panel.
fn details_link(key: SharedString, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    div()
        .id(key.clone())
        .flex_none()
        .h(px(24.0))
        .pl(px(8.0))
        .pr(px(5.0))
        .rounded(px(7.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(3.0))
        .cursor_pointer()
        .text_size(px(12.0))
        .text_color(motion::hover_blend(&key, theme.text_muted, theme.text))
        .bg(motion::hover_blend(
            &key,
            crate::kit::theme::wash(0.0),
            crate::kit::theme::wash(0.08),
        ))
        .on_hover(motion::hover_listener(key.clone()))
        .child(SharedString::from("Details"))
        .child(
            crate::kit::icons::icon(crate::kit::icons::ALT_ARROW_RIGHT)
                .size(px(10.0))
                .text_color(motion::hover_blend(&key, theme.text_faint, theme.text)),
        )
}

/// How a decided plan reads on its card: the owner's decision, never the
/// run's progress (that is the panel's).
pub fn decision_word(phase: PlanPhase) -> Option<(&'static str, bool)> {
    match phase {
        PlanPhase::Awaiting => None,
        PlanPhase::Cancelling | PlanPhase::Cancelled => Some(("Rejected", false)),
        _ => Some(("Approved", true)),
    }
}

/// A plan card's one quiet line: "Plan · 4 steps · web-api · Studio",
/// and its time limit when it asked for its own: "· up to 8h".
#[cfg(test)]
pub fn plan_sub(steps: usize, place: Option<&str>, limit: Option<u32>) -> String {
    let mut sub = format!("Plan · {}", steps_word(steps));
    if let Some(place) = place {
        sub.push_str(&format!(" · {place}"));
    }
    if let Some(minutes) = limit {
        sub.push_str(&format!(" · up to {}", limit_words(minutes)));
    }
    sub
}

/// A time limit in hours and minutes: "8h", "1h 30m", "45m", "36h".
pub fn limit_words(minutes: u32) -> String {
    cypher_proto::format_work_limit(minutes)
}

/// A work item's own time limit, when it differs from its workspace default
/// (`workspace_minutes.min(60)` for `Delegate`, `workspace_minutes` for
/// `Orchestrate`).
pub fn own_limit(work: &BotWork, workspace_minutes: u32) -> Option<u32> {
    let default = if work.is_delegate() {
        workspace_minutes.min(60)
    } else {
        workspace_minutes
    };
    work.time_limit_minutes
        .map(cypher_proto::clamp_time_limit)
        .filter(|minutes| *minutes != default)
}

/// Live phase shown on an inline `delegate_work` card (auto-dispatched
/// single-session Work: never shows `Awaiting approval` or Approve/Reject).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelegateCardPhase {
    Starting,
    Running,
    Asking,
    Stopping,
    Done,
    Failed,
    Stopped,
}

impl DelegateCardPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "Starting…",
            Self::Running => "Running",
            Self::Asking => "Asking",
            Self::Stopping => "Stopping…",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
        }
    }
}

/// Pure lifecycle phase for an inline `delegate_work` card.
pub fn delegate_card_phase(work: &BotWork, session_asking: bool) -> DelegateCardPhase {
    match work.state {
        WorkState::Proposed => match &work.decision {
            Some(decision) if !decision.approve => DelegateCardPhase::Stopped,
            _ => DelegateCardPhase::Starting,
        },
        WorkState::Running if work.stop_requested_at.is_some() => DelegateCardPhase::Stopping,
        WorkState::Running
            if session_asking || work.steps.iter().any(|s| s.state == StepState::Asking) =>
        {
            DelegateCardPhase::Asking
        }
        WorkState::Running => DelegateCardPhase::Running,
        WorkState::Done => DelegateCardPhase::Done,
        WorkState::Failed => DelegateCardPhase::Failed,
        WorkState::Stopped | WorkState::Cancelled => DelegateCardPhase::Stopped,
    }
}

/// Pure view model for an inline `delegate_work` card (pinned by unit tests
/// and mirrored by iOS Step 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegateCardModel {
    pub work_id: String,
    pub title: String,
    pub subtitle: String,
    pub summary: Option<String>,
    pub phase: DelegateCardPhase,
    pub worker_chat_id: Option<String>,
    /// Auto-dispatched Delegate cards NEVER show approval buttons/chrome.
    pub show_approval_controls: bool,
}

/// Build the pure inline `delegate_work` card model using Step 1's shared
/// single-task-aware `BotWork::card_subtitle`.
pub fn delegate_card_model(
    work: &BotWork,
    place: Option<&str>,
    branch: Option<&str>,
    limit: Option<u32>,
    session_asking: bool,
) -> DelegateCardModel {
    let place_clean = place.map(str::trim).filter(|s| !s.is_empty());
    let branch_clean = branch.map(str::trim).filter(|s| !s.is_empty());
    let combined_place = match (place_clean, branch_clean) {
        (Some(p), Some(b)) => Some(format!("{p} · {b}")),
        (Some(p), None) => Some(p.to_string()),
        (None, Some(b)) => Some(b.to_string()),
        (None, None) => None,
    };
    let title = single_line(&work.title);
    let summary = work
        .summary
        .as_deref()
        .map(single_line)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&title));
    let worker_chat_id = work
        .steps
        .first()
        .and_then(|s| s.sessions.first())
        .map(String::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    DelegateCardModel {
        work_id: work.id.clone(),
        title,
        subtitle: work.card_subtitle(combined_place.as_deref(), limit),
        summary,
        phase: delegate_card_phase(work, session_asking),
        worker_chat_id,
        show_approval_controls: false,
    }
}

/// Fallback title & subtitle for a `delegate_work` card before its `BotWork`
/// record lands (or after it was pruned).
pub fn delegate_pending_copy(title: &str, project: &str, resolved: bool) -> (String, String) {
    let title = {
        let clean = single_line(title);
        if clean.is_empty() {
            "Delegated work".to_string()
        } else {
            clean
        }
    };
    let project = single_line(project);
    let subtitle = if resolved {
        "This work is no longer available.".to_string()
    } else if project.is_empty() {
        "Work · Starting…".to_string()
    } else {
        format!("Work · {project} · Starting…")
    };
    (title, subtitle)
}

/// "Session ›": direct jump from a delegated Work card to its worker session.
fn session_link(key: SharedString, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    div()
        .id(key.clone())
        .flex_none()
        .h(px(24.0))
        .pl(px(7.0))
        .pr(px(5.0))
        .rounded(px(7.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .cursor_pointer()
        .text_size(px(12.0))
        .text_color(motion::hover_blend(&key, theme.text_muted, theme.text))
        .bg(motion::hover_blend(
            &key,
            crate::kit::theme::wash(0.0),
            crate::kit::theme::wash(0.08),
        ))
        .on_hover(motion::hover_listener(key.clone()))
        .child(
            crate::kit::icons::icon(crate::kit::icons::CHAT_ROUND_LINE)
                .size(px(11.0))
                .text_color(motion::hover_blend(&key, theme.text_muted, theme.text)),
        )
        .child(SharedString::from("Session"))
        .child(
            crate::kit::icons::icon(crate::kit::icons::ALT_ARROW_RIGHT)
                .size(px(10.0))
                .text_color(motion::hover_blend(&key, theme.text_faint, theme.text)),
        )
}

/// When a notice happened, as its card says it: "Today 09:00", "Nov 3, 09:00".
pub fn notice_when(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| {
            let local = at.with_timezone(&chrono::Local);
            if local.date_naive() == chrono::Local::now().date_naive() {
                format!("Today {}", local.format("%H:%M"))
            } else {
                local.format("%b %-d, %H:%M").to_string()
            }
        })
        .unwrap_or_default()
}

impl Transcript {
    /// The plan card for the `propose_plan` call `call_id` (see the module
    /// docs).
    pub(super) fn render_bot_plan(
        &mut self,
        row_id: &SharedString,
        kind: &RowKind,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RowKind::BotPlan {
            call_id,
            title,
            resolved,
        } = kind
        else {
            return gpui::Empty.into_any_element();
        };
        let found = {
            let state = self.state.read(cx);
            let bot_id = state.selected_bot().map(|bot| bot.id.clone());
            find_plan(
                &state.bot_records,
                call_id,
                self.chat_id.as_deref(),
                bot_id.as_deref(),
                title,
            )
            .map(|work| {
                // Where it works, named when every step shares the project.
                let places: Vec<Option<String>> = work
                    .steps
                    .iter()
                    .map(|step| {
                        let space = state.space_row(step.project.as_deref()?)?;
                        Some(match state.device_name(&space.device_id) {
                            Some(device) => format!("{} · {device}", space.display_name()),
                            None => space.display_name().to_string(),
                        })
                    })
                    .collect();
                let common =
                    places.first().cloned().flatten().filter(|first| {
                        places.iter().all(|p| p.as_deref() == Some(first.as_str()))
                    });
                let workspace_limit = state
                    .bots
                    .iter()
                    .find(|b| b.id == work.bot_id)
                    .map_or(240, |b| b.plans.time_limit_minutes());
                (work.clone(), common, own_limit(work, workspace_limit))
            })
        };
        let Some((work, place, limit)) = found else {
            // Its record has not landed (or is gone): the title, and why
            // there is nothing more.
            let note = if *resolved {
                "This plan is no longer available."
            } else {
                "Writing the plan…"
            };
            let title = if title.is_empty() {
                SharedString::from("Plan")
            } else {
                title.clone()
            };
            return notice_surface(theme)
                .child(notice_head(
                    crate::kit::icons::CHECKLIST,
                    theme.text_muted,
                    title,
                    note.into(),
                    theme,
                ))
                .into_any_element();
        };
        let phase = plan_phase(&work);
        let tone = if phase.awaiting() {
            theme.warning
        } else {
            theme.text_muted
        };
        let open_id = work.id.clone();
        let details = details_link(format!("{row_id}-details").into(), theme).on_click(
            cx.listener(move |_, _, _, cx| {
                cx.emit(super::TranscriptEvent::OpenBotWork {
                    work_id: open_id.clone(),
                })
            }),
        );
        let head = notice_head(
            crate::kit::icons::CHECKLIST,
            tone,
            single_line(&work.title).into(),
            work.card_subtitle(place.as_deref(), limit).into(),
            theme,
        );
        let Some((word, approved)) = decision_word(phase) else {
            // Waiting on the owner: a line of what it is for, and the
            // decision.
            let summary = work
                .summary
                .as_deref()
                .map(single_line)
                .filter(|s| !s.is_empty());
            let (approve, reject) = (work.id.clone(), work.id.clone());
            let approve_button = crate::kit::popover::btn_primary(theme, "Approve")
                .id(SharedString::from(format!("{row_id}-approve")))
                .py(px(4.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    // With the level picked on the card, if one was.
                    let held = this.state.read(cx).plan_level_picks.get(&approve).copied();
                    this.bot_mutate(crate::plan_level::approve_params(&approve, held), cx)
                }));
            let level_quote = crate::plan_level::quote(&work).map(|quote| {
                div()
                    .px(px(12.0))
                    .pb(px(8.0))
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(theme.text_muted)
                    .line_clamp(2)
                    .child(SharedString::from(format!(
                        "You asked: \u{201c}{}\u{201d}",
                        single_line(quote)
                    )))
            });
            let picker = self.plan_level_picker(row_id, &work, theme, cx);
            let reject_button =
                crate::kit::popover::btn_ghost(theme, "Reject", format!("{row_id}-reject"))
                    .id(SharedString::from(format!("{row_id}-reject")))
                    .py(px(4.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.bot_mutate(
                            serde_json::json!({
                                "op": "resolveBotPlan", "workId": reject, "approve": false,
                            }),
                            cx,
                        )
                    }));
            let card_sel = format!("bot-plan-card-{}", work.id);
            let await_sel = format!("bot-plan-awaiting-{}", work.id);
            return notice_surface(theme)
                .debug_selector(move || card_sel.clone())
                .child(
                    head.child(
                        notice_status(None, "Work · Awaiting approval", theme.warning)
                            .debug_selector(move || await_sel.clone()),
                    ),
                )
                .children(summary.map(|summary| {
                    div()
                        .px(px(12.0))
                        .pb(px(8.0))
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .text_color(theme.text.opacity(0.85))
                        .line_clamp(2)
                        .child(SharedString::from(summary))
                }))
                .children(level_quote)
                .child(plan_rule())
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(7.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(details)
                        .child(div().flex_1())
                        .children(picker)
                        .child(reject_button)
                        .child(approve_button),
                )
                .into_any_element();
        };
        let (glyph, color) = if approved {
            (crate::kit::icons::CHECK, theme.text_muted)
        } else {
            (crate::kit::icons::CROSS, theme.text_muted)
        };
        // Until it ends its level can still change, here as on its page.
        let picker = self.plan_level_picker(row_id, &work, theme, cx);
        let card_sel = format!("bot-plan-card-{}", work.id);
        notice_surface(theme)
            .debug_selector(move || card_sel.clone())
            .child(
                head.pr(px(8.0))
                    .children(picker)
                    .child(notice_status(Some(glyph), word, color))
                    .child(details),
            )
            .into_any_element()
    }

    /// The inline Work card for a `delegate_work` call ([`RowKind::BotDelegate`]):
    /// auto-dispatched single-session background work with title, target
    /// project/branch, live phase (`Running`/`Asking`/`Done`/`Failed`/`Stopped`),
    /// quick action to open Work detail, and (when `steps[0].sessions[0]`
    /// exists) a direct jump to the worker session. No approval chrome.
    pub(super) fn render_bot_delegate(
        &mut self,
        row_id: &SharedString,
        kind: &RowKind,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RowKind::BotDelegate {
            call_id,
            title,
            project,
            resolved,
        } = kind
        else {
            return gpui::Empty.into_any_element();
        };
        let found = {
            let state = self.state.read(cx);
            let bot_id = state.selected_bot().map(|bot| bot.id.clone());
            find_plan(
                &state.bot_records,
                call_id,
                self.chat_id.as_deref(),
                bot_id.as_deref(),
                title,
            )
            .map(|work| {
                let space = work
                    .steps
                    .first()
                    .and_then(|step| step.project.as_deref())
                    .and_then(|id| state.space_row(id));
                let place = space.map(|space| match state.device_name(&space.device_id) {
                    Some(device) => format!("{} · {device}", space.display_name()),
                    None => space.display_name().to_string(),
                });
                let worker_chat = work
                    .steps
                    .first()
                    .and_then(|step| step.sessions.first())
                    .and_then(|cid| state.chats.iter().find(|c| c.id == *cid));
                let branch = worker_chat.and_then(|chat| {
                    chat.branch
                        .as_deref()
                        .map(str::trim)
                        .filter(|b| !b.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            let cwd = chat.cwd.as_deref()?.trim();
                            let differs = space.is_none_or(|s| s.path.as_str() != cwd);
                            if !differs {
                                return None;
                            }
                            cwd.trim_end_matches(['/', '\\'])
                                .rsplit(['/', '\\'])
                                .next()
                                .filter(|part| !part.is_empty())
                                .map(str::to_string)
                        })
                });
                let session_asking = worker_chat.is_some_and(|chat| {
                    let tree = state.chat_tree();
                    state
                        .plan_question_in(&tree, &chat.id, chrono::Utc::now())
                        .is_some()
                });
                let workspace_limit = state
                    .bots
                    .iter()
                    .find(|b| b.id == work.bot_id)
                    .map_or(240, |b| b.plans.time_limit_minutes());
                delegate_card_model(
                    work,
                    place.as_deref(),
                    branch.as_deref(),
                    own_limit(work, workspace_limit),
                    session_asking,
                )
            })
        };
        let Some(model) = found else {
            let (fallback_title, fallback_sub) = delegate_pending_copy(title, project, *resolved);
            let pending_sel = format!("bot-delegate-pending-{call_id}");
            return notice_surface(theme)
                .debug_selector(move || pending_sel.clone())
                .child(notice_head(
                    crate::kit::icons::PLAY,
                    theme.text_muted,
                    fallback_title.into(),
                    fallback_sub.into(),
                    theme,
                ))
                .into_any_element();
        };
        let tile_tone = match model.phase {
            DelegateCardPhase::Asking => theme.warning,
            _ => theme.text_muted,
        };
        let (status_glyph, status_color) = match model.phase {
            DelegateCardPhase::Starting | DelegateCardPhase::Running => (None, theme.text),
            DelegateCardPhase::Asking => (Some(crate::kit::icons::QUESTION_CIRCLE), theme.warning),
            DelegateCardPhase::Stopping | DelegateCardPhase::Stopped => (None, theme.text_muted),
            DelegateCardPhase::Done => (Some(crate::kit::icons::CHECK), theme.text_muted),
            DelegateCardPhase::Failed => (Some(crate::kit::icons::DANGER_TRIANGLE), theme.danger),
        };
        let open_id = model.work_id.clone();
        let details_sel = format!("bot-delegate-details-{}", model.work_id);
        let details = details_link(format!("{row_id}-details").into(), theme)
            .debug_selector(move || details_sel.clone())
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(super::TranscriptEvent::OpenBotWork {
                    work_id: open_id.clone(),
                })
            }));
        let session_btn = model.worker_chat_id.as_ref().map(|chat_id| {
            let chat_id = chat_id.clone();
            let sess_sel = format!("bot-delegate-session-{}", model.work_id);
            session_link(format!("{row_id}-session").into(), theme)
                .debug_selector(move || sess_sel.clone())
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(super::TranscriptEvent::OpenBotSession {
                        chat_id: chat_id.clone(),
                    })
                }))
        });
        let head = notice_head(
            crate::kit::icons::PLAY,
            tile_tone,
            model.title.into(),
            model.subtitle.into(),
            theme,
        )
        .child(notice_status(
            status_glyph,
            model.phase.label(),
            status_color,
        ));
        let card_sel = format!("bot-delegate-card-{}", model.work_id);
        notice_surface(theme)
            .debug_selector(move || card_sel.clone())
            .child(head)
            .children(model.summary.map(|summary| {
                div()
                    .px(px(12.0))
                    .pb(px(8.0))
                    .text_size(px(12.5))
                    .line_height(px(18.0))
                    .text_color(theme.text.opacity(0.82))
                    .line_clamp(2)
                    .child(SharedString::from(summary))
            }))
            .child(plan_rule())
            .child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(details)
                    .child(div().flex_1())
                    .children(session_btn),
            )
            .into_any_element()
    }

    /// A saved routine's card ([`RowKind::BotRoutine`]): its name over where
    /// and when it runs, and the way to its page. Read from the routine's
    /// record; one that is gone keeps the name the call gave.
    pub(super) fn render_bot_routine(
        &mut self,
        row_id: &SharedString,
        kind: &RowKind,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RowKind::BotRoutine {
            name, routine_id, ..
        } = kind
        else {
            return gpui::Empty.into_any_element();
        };
        let found = {
            let state = self.state.read(cx);
            state
                .bot_records
                .routines
                .iter()
                .find(|r| r.id == routine_id.as_ref())
                .map(|routine| {
                    let place = routine
                        .target
                        .space_id()
                        .and_then(|id| state.space_row(id))
                        .map(|space| space.display_name().to_string());
                    let mut sub = format!("Routine · {}", routine.schedule.describe());
                    if let Some(place) = place {
                        sub.push_str(&format!(" · in {place}"));
                    }
                    (routine.id.clone(), single_line(&routine.name), sub)
                })
        };
        let Some((id, title, sub)) = found else {
            return notice_surface(theme)
                .child(notice_head(
                    crate::kit::icons::CLOCK,
                    theme.text_muted,
                    name.clone(),
                    "Routine · no longer here".into(),
                    theme,
                ))
                .into_any_element();
        };
        let key: SharedString = format!("{row_id}-open").into();
        let arrow = crate::kit::icons::icon(crate::kit::icons::ALT_ARROW_RIGHT)
            .size(px(10.0))
            .flex_none()
            .text_color(motion::hover_blend(&key, theme.text_faint, theme.text));
        notice_surface(theme)
            .id(key.clone())
            .cursor_pointer()
            .bg(motion::hover_blend(
                &key,
                crate::kit::theme::ink(0.025),
                crate::kit::theme::ink(0.05),
            ))
            .on_hover(motion::hover_listener(key.clone()))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(super::TranscriptEvent::OpenBotRoutine {
                    routine_id: id.clone(),
                })
            }))
            .child(
                notice_head(
                    crate::kit::icons::CLOCK,
                    theme.text_muted,
                    title.into(),
                    sub.into(),
                    theme,
                )
                .child(notice_status(
                    Some(crate::kit::icons::CHECK),
                    "Saved",
                    theme.text_muted,
                ))
                .child(arrow),
            )
            .into_any_element()
    }

    /// A result notice's card ([`RowKind::BotPost`]): what ended, how, and
    /// the way to its details. The whole card opens them.
    pub(super) fn render_bot_post(
        &mut self,
        row_id: &SharedString,
        kind: &RowKind,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RowKind::BotPost {
            entry,
            title,
            source,
            outcome,
            at,
            took_ms,
        } = kind
        else {
            return gpui::Empty.into_any_element();
        };
        use crate::kit::icons::{CHECK, CHECKLIST, CLOCK, DANGER_TRIANGLE};
        let (status_glyph, word, color) = match outcome {
            PostOutcome::Done => (Some(CHECK), "Done", theme.success),
            PostOutcome::Failed => (Some(DANGER_TRIANGLE), "Failed", theme.danger),
            PostOutcome::Stopped => (None, "Stopped", theme.text_muted),
        };
        let (glyph, sub) = match source {
            PostSource::Routine => (CLOCK, format!("Routine · {}", notice_when(*at))),
            PostSource::Plan => (
                CHECKLIST,
                match took_ms {
                    Some(ms) => format!("Plan · took {}", format_span(*ms)),
                    None => format!("Plan · {}", notice_when(*at)),
                },
            ),
        };
        let tone = match outcome {
            PostOutcome::Done => theme.success,
            PostOutcome::Failed => theme.danger,
            PostOutcome::Stopped => theme.text_muted,
        };
        let key: SharedString = format!("{row_id}-open").into();
        let entry_id = entry.to_string();
        let arrow = crate::kit::icons::icon(crate::kit::icons::ALT_ARROW_RIGHT)
            .size(px(10.0))
            .flex_none()
            .text_color(motion::hover_blend(&key, theme.text_faint, theme.text));
        notice_surface(theme)
            .id(key.clone())
            .cursor_pointer()
            .bg(motion::hover_blend(
                &key,
                crate::kit::theme::ink(0.025),
                crate::kit::theme::ink(0.05),
            ))
            .on_hover(motion::hover_listener(key.clone()))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(super::TranscriptEvent::OpenBotPost {
                    entry_id: entry_id.clone(),
                })
            }))
            .child(
                notice_head(glyph, tone, title.clone(), sub.into(), theme)
                    .child(notice_status(status_glyph, word, color))
                    .child(arrow),
            )
            .into_any_element()
    }

    /// A plan card's permission level picker (`None` once the plan is past
    /// changing it): held until Approve on a plan still to approve, sent at
    /// once on one that runs ([`crate::plan_level`]).
    fn plan_level_picker(
        &mut self,
        row_id: &SharedString,
        work: &BotWork,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !crate::plan_level::pickable(work) {
            return None;
        }
        let held = self.state.read(cx).plan_level_picks.get(&work.id).copied();
        let level = crate::plan_level::shown(work, held);
        let key = format!("{row_id}-level");
        let (pressed, opened) = (row_id.clone(), row_id.clone());
        let mut trigger = crate::plan_level::trigger(key.clone(), level, theme)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, _, _| {
                    this.level_menu
                        .note_trigger_press_matching(|open| *open == pressed)
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.level_menu.take_press_was_open() {
                    this.close_level_menu(cx);
                } else {
                    this.level_menu.open(opened.clone());
                    cx.notify();
                }
            }));
        if self.level_menu.get() == Some(row_id) {
            let closing = self.level_menu.closing_since();
            let work = work.clone();
            trigger = trigger.child(crate::plan_level::menu(
                &key,
                level,
                closing,
                theme,
                cx,
                move |this: &mut Self, level, cx| {
                    if let Some(params) = crate::plan_level::pick(&this.state, &work, level, cx) {
                        this.bot_mutate(params, cx);
                    }
                    this.close_level_menu(cx);
                },
                |this: &mut Self, cx| this.close_level_menu(cx),
            ));
        }
        Some(trigger.into_any_element())
    }

    fn close_level_menu(&mut self, cx: &mut Context<Self>) {
        if self.level_menu.begin_close() {
            crate::kit::popover::reap_popup(cx, |this: &mut Self| &mut this.level_menu);
        }
        cx.notify();
    }

    /// Fire an owner op on a bot record; its row update redraws the card.
    fn bot_mutate(&mut self, params: serde_json::Value, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        cx.spawn(async move |_, _| {
            if let Err(err) = engine
                .client()
                .call(cypher_rpc::methods::MUTATE, params)
                .await
            {
                tracing::warn!(error = %err, "bot plan action failed");
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cypher_proto::{PlanDecision, StepState, WorkStep};

    fn step(state: StepState) -> WorkStep {
        WorkStep {
            id: "s".into(),
            title: "Step".into(),
            project: None,
            detail: None,
            state,
            sessions: vec![],
            note: None,
            started_at: None,
            ended_at: None,
            session_choice: Default::default(),
        }
    }

    fn work(state: WorkState, steps: Vec<WorkStep>) -> BotWork {
        BotWork {
            steered: Vec::new(),
            id: "w".into(),
            bot_id: "b".into(),
            kind: cypher_proto::WorkKind::Orchestrate,
            context_entry_id: None,
            worktree: None,
            title: "Fix invoice rounding".into(),
            instruction: String::new(),
            summary: None,
            steps,
            state,
            chat_id: "chat".into(),
            tool_call_id: Some("call-1".into()),
            thread_chat_id: None,
            created_at: 0,
            started_at: None,
            ended_at: None,
            result: None,
            decision: None,
            stop_requested_at: None,
            notify: false,
            time_limit_minutes: None,
            time_added_minutes: None,
            warned_at: None,
            coordinator_choice: Default::default(),
            body_rev: None,
            result_rev: None,
            level: None,
            proposed_level: None,
            level_quote: None,
            applied_level: None,
            last_seen_at: None,
        }
    }

    #[test]
    fn phases_follow_the_record_and_the_owner_fields() {
        let mut plan = work(WorkState::Proposed, vec![step(StepState::Pending)]);
        assert_eq!(plan_phase(&plan), PlanPhase::Awaiting);
        assert_eq!(phase_line(&plan, 0), "Awaiting your approval · 1 step");
        plan.decision = Some(PlanDecision {
            approve: true,
            at: 1,
        });
        assert_eq!(plan_phase(&plan), PlanPhase::Starting);
        plan.decision = Some(PlanDecision {
            approve: false,
            at: 1,
        });
        assert_eq!(plan_phase(&plan), PlanPhase::Cancelling);

        let mut running = work(
            WorkState::Running,
            vec![
                step(StepState::Done),
                step(StepState::Asking),
                step(StepState::Pending),
            ],
        );
        running.started_at = Some(0);
        assert_eq!(plan_phase(&running), PlanPhase::Running);
        assert_eq!(
            phase_line(&running, 12 * 60_000),
            "Running · step 2 of 3 · 12m"
        );
        running.stop_requested_at = Some(5);
        assert_eq!(plan_phase(&running), PlanPhase::Stopping);

        let mut done = work(WorkState::Done, vec![step(StepState::Done)]);
        done.started_at = Some(0);
        done.ended_at = Some(65 * 60_000);
        assert_eq!(phase_line(&done, 0), "Done · took 1h 5m");
        assert!(plan_phase(&done).ended());
        assert_eq!(phase_line(&work(WorkState::Failed, vec![]), 0), "Failed");
    }

    #[test]
    fn a_plan_call_is_a_card_of_its_own() {
        let tool = |id: &str, name: &str, is_error: bool| MessagePart::Tool {
            id: id.into(),
            call: ToolCall::Unknown {
                name: name.into(),
                input: Some(serde_json::json!({ "title": "Fix invoice rounding" })),
            },
            is_error,
            resolved: true,
            output: Some("The plan \"Fix invoice rounding\" (work w) is waiting.".into()),
            progress: None,
            diff: None,
            output_ref: None,
            output_bytes: None,
            diff_ref: None,
            diff_stats: None,
            permission: None,
        };
        let entry = SessionMessageEntry {
            role: MessageRole::Assistant,
            parts: vec![
                tool("read", "list_projects", false),
                tool("call-1", "propose_plan", false),
                tool("refused", "propose_plan", true),
            ],
            ..crate::test_fixtures::entry()
        };
        let rows = rows_for_entry(&entry, false, &mut |_, text| Arc::new(parse_full(text)));
        let kinds: Vec<&str> = rows
            .iter()
            .map(|row| match &row.kind {
                RowKind::ToolGroup { .. } => "group",
                RowKind::Activity { .. } => "activity",
                RowKind::BotPlan { call_id, title, .. } => {
                    assert_eq!(call_id.as_ref(), "call-1");
                    assert_eq!(title.as_ref(), "Fix invoice rounding");
                    "plan"
                }
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["group", "plan", "group"]);
    }

    /// A refused call from a build that answered it as an ordinary result:
    /// told by its answer, it stays a chip, so only the plan that was made
    /// is a card. A call with a plan record is a card whatever it answered.
    /// The same table as iOS `testARefusedPlanCallStaysAChip`.
    #[test]
    fn a_refused_plan_call_stays_a_chip() {
        let tool =
            |id: &str, is_error: bool, resolved: bool, output: Option<&str>| MessagePart::Tool {
                id: id.into(),
                call: ToolCall::Unknown {
                    name: "propose_plan".into(),
                    input: Some(serde_json::json!({ "title": "Fix invoice rounding" })),
                },
                is_error,
                resolved,
                output: output.map(String::from),
                progress: None,
                diff: None,
                output_ref: None,
                output_bytes: None,
                diff_ref: None,
                diff_stats: None,
                permission: None,
            };
        let card =
            |id: &str, is_error: bool, resolved: bool, output: Option<&str>, plans: &PlanCalls| {
                is_plan_call(&tool(id, is_error, resolved, output), plans)
            };
        let refusal = "Step 1's detail has 1735 characters; a step's detail holds at most 1500.";
        let made = "The plan \"Fix\" (work w) is waiting for your owner's approval in a card.";
        let none = PlanCalls::default();
        assert!(!card("old", false, true, Some(refusal), &none));
        assert!(
            !card("old", false, true, None, &none),
            "no answer is no plan"
        );
        assert!(!card("new", true, true, Some(refusal), &none));
        assert!(
            !card("new", true, true, Some(made), &none),
            "flagged: never a card without its record"
        );
        assert!(!card(
            "lost",
            true,
            true,
            Some("Propose a plan failed: Engine IPC request timed out"),
            &none
        ));
        assert!(card("made", false, true, Some(made), &none));
        assert!(card(
            "made",
            false,
            true,
            Some(&format!("\n  {made}")),
            &none
        ));
        assert!(
            card("live", false, false, None, &none),
            "still running: the card waits for its record"
        );
        assert!(
            !card(
                "quoted",
                false,
                true,
                Some("Not proposed: The plan \"x\""),
                &none
            ),
            "only an answer that starts with it"
        );

        // The engine wrote the plan, but its answer was lost (the call
        // timed out): the record makes it the card.
        let records = BotRecords {
            work: vec![work(WorkState::Proposed, vec![step(StepState::Pending)])],
            ..Default::default()
        };
        let plans = PlanCalls::of(&records);
        let timed_out = "Propose a plan failed: Engine IPC request timed out";
        assert!(card("call-1", true, true, Some(timed_out), &plans));
        assert!(card("call-1", false, true, Some("Proposed."), &plans));
        assert!(!card("call-2", false, true, Some(refusal), &plans));

        // In a chat: the refused call and its retry are one chip and one card.
        let entry = SessionMessageEntry {
            role: MessageRole::Assistant,
            parts: vec![
                tool("refused", false, true, Some(refusal)),
                tool("call-1", false, true, Some(made)),
            ],
            ..crate::test_fixtures::entry()
        };
        let mut parse = |_: &str, text: &str| Arc::new(parse_full(text));
        let kinds = |plans: &PlanCalls, parse: &mut dyn FnMut(&str, &str) -> Arc<BlockTree>| {
            entry_rows(&entry, false, &Default::default(), plans, parse)
                .iter()
                .map(|row| match &row.kind {
                    // The refused call reads as failed, flagged or not.
                    RowKind::ToolGroup { tools, .. } => format!(
                        "group {}",
                        tools
                            .iter()
                            .map(|t| if t.is_error { "failed" } else { "ok" })
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                    RowKind::BotPlan { call_id, .. } => format!("plan {call_id}"),
                    _ => "other".to_owned(),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(kinds(&none, &mut parse), ["group failed", "plan call-1"]);
        assert_eq!(kinds(&plans, &mut parse), ["group failed", "plan call-1"]);
        // A record arriving changes the entry's row-cache key.
        assert_eq!(none.entry_key(&entry), 0);
        assert_ne!(plans.entry_key(&entry), 0);
    }

    #[test]
    fn a_decided_plan_says_the_decision_not_the_progress() {
        use PlanPhase::*;
        assert_eq!(decision_word(Awaiting), None);
        for phase in [Starting, Running, Stopping, Done, Failed, Stopped] {
            assert_eq!(decision_word(phase), Some(("Approved", true)), "{phase:?}");
        }
        for phase in [Cancelling, Cancelled] {
            assert_eq!(decision_word(phase), Some(("Rejected", false)), "{phase:?}");
        }
        assert_eq!(plan_sub(1, None, None), "Plan · 1 step");
        assert_eq!(plan_sub(2, None, Some(90)), "Plan · 2 steps · up to 1h 30m");
        assert_eq!(
            plan_sub(4, Some("web-api · Studio"), None),
            "Plan · 4 steps · web-api · Studio"
        );
    }

    #[test]
    fn a_result_notice_is_one_card_and_its_turn_draws_nothing() {
        let post = |id: &str, text: &str, from: cypher_proto::BotPost| SessionMessageEntry {
            id: id.into(),
            role: MessageRole::Assistant,
            parts: vec![MessagePart::Post {
                id: "p0".into(),
                text: text.into(),
                from,
            }],
            ..crate::test_fixtures::entry()
        };
        let mut parse = |_: &str, text: &str| Arc::new(parse_full(text));
        // A routine's run: one card, however long its output.
        let routine = post(
            "routine-r-5",
            "# Report\n\nThree sessions moved.\n\n- one\n- two",
            cypher_proto::BotPost::Routine {
                routine_id: "r".into(),
                name: "Morning brief".into(),
                outcome: cypher_proto::RunOutcome::Failed,
                run_at: 5,
                thread_chat_id: None,
                ended_at: None,
            },
        );
        let rows = rows_for_entry(&routine, false, &mut parse);
        assert_eq!(rows.len(), 1);
        assert!(matches!(
            &rows[0].kind,
            RowKind::BotPost { entry, title, source: PostSource::Routine, outcome: PostOutcome::Failed, at: 5, took_ms: None }
                if entry.as_ref() == "routine-r-5" && title.as_ref() == "Morning brief"
        ));
        // A plan's end, with how long it took.
        let plan = post(
            "work-w-ended",
            "Migrated invoices.",
            cypher_proto::BotPost::Work {
                work_id: "w".into(),
                title: "Fix invoice rounding".into(),
                outcome: WorkState::Done,
                started_at: Some(1_000),
                ended_at: 61_000,
            },
        );
        let rows = rows_for_entry(&plan, false, &mut parse);
        assert!(matches!(
            &rows[..],
            [Row {
                kind: RowKind::BotPost {
                    source: PostSource::Plan,
                    outcome: PostOutcome::Done,
                    took_ms: Some(60_000),
                    ..
                },
                ..
            }]
        ));
        // A source this build doesn't know reads as the text it carries.
        let unknown = post("x", "Plain words.", cypher_proto::BotPost::Unknown);
        let rows = rows_for_entry(&unknown, false, &mut parse);
        assert!(matches!(&rows[0].kind, RowKind::Markdown { .. }));
        // The turn that tells the agent draws nothing, sent or still pending.
        let told = SessionMessageEntry {
            id: format!("{}work-w-ended", cypher_proto::BOT_EVENT_PREFIX),
            role: MessageRole::User,
            parts: vec![MessagePart::Text {
                id: "t0".into(),
                text: "[Plan \"Fix invoice rounding\" finished]".into(),
                agent_text: None,
            }],
            ..crate::test_fixtures::entry()
        };
        assert!(rows_for_entry(&told, false, &mut parse).is_empty());
        assert!(rows_for_entry(&told, true, &mut parse).is_empty());
    }

    /// A card can be written long after its job ended (a host that slept):
    /// the strip under it says when the plan ended, and the entry keeps its
    /// own time. `protocol/vectors/result-notices-v1.json` holds the rule;
    /// the phone's twin is `testANoticesStripShowsWhenItsJobEnded`.
    #[test]
    fn a_notices_strip_shows_when_its_job_ended() {
        const HOUR: i64 = 3_600_000;
        let (ended, written) = (100 * HOUR, 120 * HOUR);
        let post = |from: cypher_proto::BotPost| SessionMessageEntry {
            id: "post".into(),
            role: MessageRole::Assistant,
            parts: vec![MessagePart::Post {
                id: "p0".into(),
                text: "Migrated invoices.".into(),
                from,
            }],
            created_at: written,
            completed_at: Some(written),
            status: Some(cypher_doc::MessageStatus::Complete),
            ..crate::test_fixtures::entry()
        };
        let work = |ended_at: i64| cypher_proto::BotPost::Work {
            work_id: "w".into(),
            title: "Fix invoice rounding".into(),
            outcome: WorkState::Done,
            started_at: Some(ended - HOUR),
            ended_at,
        };
        let mut parse = |_: &str, text: &str| Arc::new(parse_full(text));
        let mut strip = |entry: &SessionMessageEntry| {
            let rows = rows_for_entry(entry, false, &mut parse);
            assert_eq!(rows.len(), 1);
            rows[0].timestamp
        };
        // A plan that ended 20 hours before its card was written.
        let late = post(work(ended));
        assert_eq!(strip(&late), Some(ended));
        assert_eq!(late.created_at, written, "the entry keeps its own time");
        // An end time after the card, or none at all: the entry's time.
        assert_eq!(strip(&post(work(written + 1))), Some(written));
        assert_eq!(strip(&post(work(0))), Some(written));
        // An older engine's routine payload has no end time, an unknown
        // source no job.
        let routine = |ended_at: Option<i64>| cypher_proto::BotPost::Routine {
            routine_id: "r".into(),
            name: "Morning brief".into(),
            outcome: cypher_proto::RunOutcome::Done,
            run_at: ended - 60_000,
            thread_chat_id: None,
            ended_at,
        };
        assert_eq!(strip(&post(routine(None))), Some(written));
        // One that says when its run ended: the strip and the card's own
        // time are that, not when the card was written.
        assert_eq!(strip(&post(routine(Some(ended)))), Some(ended));
        assert!(matches!(
            crate::transcript::rows::post_card("routine-r", &routine(Some(ended))),
            Some(RowKind::BotPost { at, .. }) if at == ended
        ));
        assert!(matches!(
            crate::transcript::rows::post_card("routine-r", &routine(None)),
            Some(RowKind::BotPost { at, .. }) if at == ended - 60_000
        ));
        assert_eq!(strip(&post(cypher_proto::BotPost::Unknown)), Some(written));
        // An ordinary answer is on its own time, as ever.
        let answer = SessionMessageEntry {
            parts: vec![MessagePart::Text {
                id: "t0".into(),
                text: "Done.".into(),
                agent_text: None,
            }],
            ..post(work(ended))
        };
        assert_eq!(strip(&answer), Some(written));
    }

    #[test]
    fn spans_read_in_their_largest_units() {
        assert_eq!(format_span(40_000), "40s");
        assert_eq!(format_span(12 * 60_000), "12m");
        assert_eq!(format_span(2 * 3_600_000), "2h");
        assert_eq!(format_span(3 * 86_400_000), "3d");
        assert_eq!(format_span(-5), "0s");
    }

    /// A live plan moves on with the current topic (`work.chatId` = the new
    /// topic): a closed topic's card still finds it, by call id, and by
    /// title within the workspace for a call that has none; its key follows
    /// the plan's record there too.
    #[test]
    fn a_closed_topics_plan_card_finds_its_moved_plan() {
        let mut records = BotRecords::default();
        let mut moved = work(WorkState::Running, vec![]);
        moved.chat_id = "topic-2".into();
        let mut untracked = work(WorkState::Running, vec![]);
        untracked.id = "u".into();
        untracked.tool_call_id = None;
        untracked.title = "Old plan".into();
        untracked.chat_id = "topic-2".into();
        records.work = vec![moved, untracked];
        let found = |call: &str, title: &str, bot: Option<&str>| {
            find_plan(&records, call, Some("topic-1"), bot, title).map(|w| w.id.clone())
        };
        assert_eq!(found("call-1", "x", None).as_deref(), Some("w"));
        assert_eq!(found("call-9", "Old plan", Some("b")).as_deref(), Some("u"));
        assert_eq!(found("call-9", "Old plan", None), None);
        assert_eq!(found("call-9", "Old plan", Some("other")), None);
        let before = plans_key(&records, Some("topic-1"), Some("b"));
        assert_ne!(before, 0);
        records.work[0].state = WorkState::Done;
        assert_ne!(plans_key(&records, Some("topic-1"), Some("b")), before);
    }

    #[test]
    fn plans_are_found_by_call_then_by_title() {
        let mut records = BotRecords::default();
        let mut by_title = work(WorkState::Proposed, vec![]);
        by_title.id = "t".into();
        by_title.tool_call_id = None;
        by_title.title = "Other plan".into();
        records.work = vec![work(WorkState::Proposed, vec![]), by_title];
        assert_eq!(
            find_plan(&records, "call-1", Some("chat"), None, "x").map(|w| w.id.as_str()),
            Some("w")
        );
        assert_eq!(
            find_plan(&records, "call-2", Some("chat"), None, " Other plan").map(|w| w.id.as_str()),
            Some("t")
        );
        assert!(find_plan(&records, "call-2", Some("elsewhere"), None, "Other plan").is_none());
        assert_ne!(plans_key(&records, Some("chat"), None), 0);
        assert_eq!(plans_key(&records, Some("elsewhere"), None), 0);
        // A workspace's routines count in its own chat's key, so a routine's
        // card follows a rename or a new schedule.
        let mut routine = crate::test_fixtures::bot_routine("r", "b");
        records.routines = vec![routine.clone()];
        let before = plans_key(&records, Some("elsewhere"), Some("b"));
        assert_ne!(before, 0);
        assert_eq!(plans_key(&records, Some("elsewhere"), Some("other")), 0);
        routine.name = "Renamed".into();
        records.routines = vec![routine];
        assert_ne!(plans_key(&records, Some("elsewhere"), Some("b")), before);
    }

    #[test]
    fn a_saved_routine_is_a_card_named_by_its_answer() {
        assert_eq!(
            parse_saved_routine(
                "Saved routine \"Morning brief\" (id 2974bf05-4a69): Manual. It runs in the background."
            ),
            Some(SavedRoutine {
                name: "Morning brief".into(),
                id: "2974bf05-4a69".into(),
            })
        );
        assert_eq!(parse_saved_routine("No routine \"x\"."), None);
        assert_eq!(parse_saved_routine("Saved routine \"x\" (id )"), None);
        // The doc keeps a workspace tool's answer, not its input.
        let tool = |is_error: bool, resolved: bool, output: Option<&str>| MessagePart::Tool {
            id: "call".into(),
            call: ToolCall::Unknown {
                name: "save_routine".into(),
                input: None,
            },
            is_error,
            resolved,
            output: output.map(str::to_owned),
            progress: None,
            diff: None,
            output_ref: None,
            output_bytes: None,
            diff_ref: None,
            diff_stats: None,
            permission: None,
        };
        let saved = Some("Saved routine \"Morning brief\" (id r1): Manual.");
        assert!(saved_routine(&tool(false, true, saved)).is_some());
        assert_eq!(
            saved_routine(&tool(true, true, saved)),
            None,
            "a refused call"
        );
        assert_eq!(
            saved_routine(&tool(false, false, saved)),
            None,
            "one still running"
        );
        assert_eq!(
            saved_routine(&tool(false, true, None)),
            None,
            "an answer not kept"
        );
        let entry = SessionMessageEntry {
            role: MessageRole::Assistant,
            parts: vec![tool(false, true, saved), tool(true, true, saved)],
            ..crate::test_fixtures::entry()
        };
        let rows = rows_for_entry(&entry, false, &mut |_, text| Arc::new(parse_full(text)));
        assert!(matches!(
            &rows[..],
            [
                Row { kind: RowKind::BotRoutine { name, routine_id, .. }, .. },
                Row { kind: RowKind::ToolGroup { .. }, .. },
            ] if name.as_ref() == "Morning brief" && routine_id.as_ref() == "r1"
        ));
    }

    #[test]
    fn delegate_work_tool_call_becomes_inline_card_and_refused_stays_chip() {
        let tool =
            |id: &str, is_error: bool, resolved: bool, output: Option<&str>| MessagePart::Tool {
                id: id.into(),
                call: ToolCall::Unknown {
                    name: "delegate_work".into(),
                    input: Some(serde_json::json!({
                        "title": "Add webhook retry backoff",
                        "project": "web-api",
                    })),
                },
                is_error,
                resolved,
                output: output.map(String::from),
                progress: None,
                diff: None,
                output_ref: None,
                output_bytes: None,
                diff_ref: None,
                diff_stats: None,
                permission: None,
            };
        let made =
            "Delegated work \"Add webhook retry backoff\" (work w-del) in web-api is starting now.";
        let refusal = "delegate_work always runs at the workspace default permission level.";
        let none = PlanCalls::default();

        assert!(is_delegate_call(&tool("c-live", false, false, None), &none));
        assert!(is_delegate_call(
            &tool("c-ok", false, true, Some(made)),
            &none
        ));
        assert!(!is_delegate_call(
            &tool("c-err", true, true, Some(refusal)),
            &none
        ));
        assert!(!is_delegate_call(
            &tool("c-old-refusal", false, true, Some(refusal)),
            &none
        ));
        assert!(!is_delegate_call(
            &tool("c-empty", false, true, None),
            &none
        ));

        let mut del = work(WorkState::Running, vec![step(StepState::Running)]);
        del.id = "w-del".into();
        del.kind = cypher_proto::WorkKind::Delegate;
        del.tool_call_id = Some("c-timeout".into());
        let plans = PlanCalls::of(&BotRecords {
            work: vec![del],
            ..Default::default()
        });
        assert!(
            is_delegate_call(
                &tool("c-timeout", true, true, Some("IPC timed out")),
                &plans
            ),
            "record matched by tool_call_id turns into inline card even after timeout"
        );

        let entry = SessionMessageEntry {
            role: MessageRole::Assistant,
            parts: vec![
                tool("refused", false, true, Some(refusal)),
                tool("c-ok", false, true, Some(made)),
            ],
            ..crate::test_fixtures::entry()
        };
        let mut parse = |_: &str, text: &str| Arc::new(parse_full(text));
        let rows = entry_rows(&entry, false, &Default::default(), &none, &mut parse);
        assert!(matches!(
            &rows[..],
            [
                Row { kind: RowKind::ToolGroup { tools, .. }, .. },
                Row {
                    kind: RowKind::BotDelegate { call_id, title, project, resolved: true },
                    ..
                },
            ] if tools.len() == 1
                && tools[0].is_error
                && call_id.as_ref() == "c-ok"
                && title.as_ref() == "Add webhook retry backoff"
                && project.as_ref() == "web-api"
        ));
    }

    #[test]
    fn delegate_card_model_has_no_approval_chrome_and_tracks_live_phases() {
        let mut del = work(WorkState::Proposed, vec![step(StepState::Pending)]);
        del.id = "w-del".into();
        del.kind = cypher_proto::WorkKind::Delegate;
        del.title = "Add webhook retry backoff".into();
        del.summary = Some("Add exponential backoff with jitter and unit tests.".into());
        del.decision = Some(cypher_proto::PlanDecision {
            approve: true,
            at: 100,
        });
        del.time_limit_minutes = Some(60);

        // Default Delegate limit is workspace.min(60), so 60m is omitted; 90m is shown.
        assert_eq!(own_limit(&del, 240), None);
        del.time_limit_minutes = Some(90);
        assert_eq!(own_limit(&del, 240), Some(90));

        // Queued / starting before worker session lands: no approval controls, no session jump yet.
        let starting = delegate_card_model(&del, Some("web-api"), None, Some(90), false);
        assert!(!starting.show_approval_controls);
        assert_eq!(starting.phase, DelegateCardPhase::Starting);
        assert_eq!(starting.phase.label(), "Starting…");
        assert_eq!(starting.subtitle, "Work · web-api · up to 1h 30m");
        assert!(!starting.subtitle.contains("1 step"));
        assert_eq!(starting.worker_chat_id, None);

        // Running with worker session and branch: exposes direct session jump and branch subtitle.
        del.state = WorkState::Running;
        del.steps[0].state = StepState::Running;
        del.steps[0].sessions = vec!["sess-1".into()];
        let running = delegate_card_model(&del, Some("web-api"), Some("fix/retry"), None, false);
        assert!(!running.show_approval_controls);
        assert_eq!(running.phase, DelegateCardPhase::Running);
        assert_eq!(running.phase.label(), "Running");
        assert_eq!(running.subtitle, "Work · web-api · fix/retry");
        assert_eq!(running.worker_chat_id.as_deref(), Some("sess-1"));

        // Asking via session question OR step state.
        assert_eq!(delegate_card_phase(&del, true), DelegateCardPhase::Asking);
        del.steps[0].state = StepState::Asking;
        assert_eq!(delegate_card_phase(&del, false), DelegateCardPhase::Asking);

        // Stopping, Done, Failed, Stopped.
        del.stop_requested_at = Some(200);
        assert_eq!(
            delegate_card_phase(&del, false),
            DelegateCardPhase::Stopping
        );
        del.stop_requested_at = None;
        del.state = WorkState::Done;
        assert_eq!(delegate_card_phase(&del, false), DelegateCardPhase::Done);
        del.state = WorkState::Failed;
        assert_eq!(delegate_card_phase(&del, false), DelegateCardPhase::Failed);
        del.state = WorkState::Stopped;
        assert_eq!(delegate_card_phase(&del, false), DelegateCardPhase::Stopped);

        // Streaming / pruned fallback copy before BotWork lands.
        assert_eq!(
            delegate_pending_copy("Add retry", "web-api", false),
            ("Add retry".into(), "Work · web-api · Starting…".into())
        );
        assert_eq!(
            delegate_pending_copy("", "", false),
            ("Delegated work".into(), "Work · Starting…".into())
        );
        assert_eq!(
            delegate_pending_copy("Add retry", "web-api", true),
            (
                "Add retry".into(),
                "This work is no longer available.".into()
            )
        );

        // Orchestrate Plan Card preserves multi-step subtitle & approval decision states.
        let orch = work(
            WorkState::Proposed,
            vec![step(StepState::Pending), step(StepState::Pending)],
        );
        assert_eq!(
            orch.card_subtitle(Some("web-api"), None),
            "Plan · 2 steps · web-api"
        );
        assert_eq!(decision_word(plan_phase(&orch)), None);

        // Worker metadata changes bump work_chats_key so the inline card redraws.
        let records = BotRecords {
            work: vec![del],
            ..Default::default()
        };
        let mut chat = crate::test_fixtures::chat();
        chat.id = "sess-1".into();
        chat.branch = Some("fix/retry".into());
        let k1 = work_chats_key(&records, &[chat.clone()], &[], Some("chat"), Some("b"));
        chat.branch = Some("fix/retry-v2".into());
        let k2 = work_chats_key(&records, &[chat], &[], Some("chat"), Some("b"));
        assert_ne!(k1, k2);
    }
}
