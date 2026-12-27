//! The **Work** card (§13.1): running orchestrations with their progress
//! ring, current step and elapsed time, approved plans waiting to start,
//! then the last few that ended; "N more" brings the rest in, in place. The
//! panel holds no list of work: a row opens the orchestration. Its page has
//! every control at the very top beside its status, then its title; under
//! them what was asked, the result once it ended, and the steps on one rail
//! (each with its state, duration and what it reported, its sessions under
//! the step that is under way). Its thread opens read-only in the panel.
//!
//! A long plan's row holds previews (docs/design/plan-body.md): while the
//! page shows a row with `bodyRev` or `resultRev` it watches the workspace
//! chat's `planBodies` entry ([`PlanBodyWatch`], `WatchPlanBody`) and reads
//! every text through [`PlanText::of`]: the full text once its rev matches,
//! else the preview (its cut marked by "…") with one quiet line saying the
//! rest is on its way. Approve does not wait for it (D5). The sidebar's
//! card and Needs you keep to the row.

use super::items::{
    arrow_in, mark_cell, project_label, section_head, section_rule, session_mark, session_word,
    step_mark, trailing, work_mark,
};
use super::panel::{PanelHead, PanelItem};
use super::*;
use crate::transcript::bot_plan::{PlanPhase, format_span, phase_line, plan_phase, step_span};
use cypher_proto::{BotWork, PlanText, StepState, WorkBodies, WorkState};

#[cfg(test)]
use super::board::CARD_SHORT;

/// The line under a preview whose full plan is on its way.
const PLAN_LOADING: &str = "Loading the full plan…";
/// The same under a result's preview.
const RESULT_LOADING: &str = "Loading the full result…";
/// How long the watch waits before asking again after its stream ended
/// (an engine restart, an engine too old to answer).
const PLAN_BODY_RETRY: Duration = Duration::from_secs(2);

/// The work page's watch on one plan's `planBodies` entry
/// (`WatchPlanBody`), kept while the page shows that work item and its row
/// names a body. The entry stays for the panel's slide once it shuts; the
/// stream does not.
pub(in crate::shell) struct PlanBodyWatch {
    work_id: String,
    /// The workspace chat whose doc holds the entry.
    chat_id: String,
    /// The entry as last received; `None` until the first frame.
    bodies: Option<WorkBodies>,
    /// The stream being followed; `None` without an engine, or once the
    /// panel shut.
    task: Option<Task<()>>,
}

impl PlanBodyWatch {
    pub(super) fn work_id(&self) -> &str {
        &self.work_id
    }

    /// Stop following the stream, keeping what came.
    pub(super) fn stop(&mut self) {
        self.task = None;
    }
}

/// Bottom live-steer input bar state for the currently open running Work item
/// (docs/design/work-v2.md §7).
///
/// **E2E invariant:** Steer prose is NEVER written to `BotWork`; it goes
/// strictly through `SteerBotWork` RPC (`SessionCommandPayload::Steer`).
pub(in crate::shell) struct WorkSteerUi {
    work_id: String,
    input: Entity<TextInput>,
    busy: bool,
    error: Option<String>,
    sent_note: Option<String>,
    sent_clear: Option<Task<()>>,
    _events: Subscription,
}

impl WorkSteerUi {
    pub(super) fn work_id(&self) -> &str {
        &self.work_id
    }
}

/// How long the quiet "Steer sent" confirmation lingers before clearing.
const STEER_SENT_CLEAR: Duration = Duration::from_millis(2500);

/// Which Work Detail layout a `BotWork` renders (single-task `Delegate` vs
/// multi-step `Orchestrate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::shell) enum WorkDetailLayout {
    Delegate,
    Orchestrate,
}

pub(in crate::shell) fn work_detail_layout(work: &BotWork) -> WorkDetailLayout {
    if work.is_delegate() {
        WorkDetailLayout::Delegate
    } else {
        WorkDetailLayout::Orchestrate
    }
}

/// Whether the live Steer bar should show at the foot of the Work Detail panel
/// (docs/design/work-v2.md §7): ONLY while the work item is actively running,
/// not stopping, and has a live `steer_target_chat_id()`.
pub(in crate::shell) fn can_steer_work(work: &BotWork) -> bool {
    work.state == WorkState::Running
        && work.stop_requested_at.is_none()
        && work.steer_target_chat_id().is_some()
}

/// Exact `SteerBotWork` RPC request params (using Step 2's
/// `SteerBotWorkRequest` contract verbatim plus optional `targetDeviceId`
/// forwarding to the workspace's host device).
pub(in crate::shell) fn steer_work_params(
    work_id: &str,
    prompt: &str,
    message_id: &str,
    target_device_id: Option<&str>,
) -> serde_json::Value {
    let req = cypher_proto::SteerBotWorkRequest {
        work_id: work_id.to_string(),
        prompt: prompt.to_string(),
        message_id: Some(message_id.to_string()),
    };
    let mut params = serde_json::to_value(&req).unwrap_or_default();
    if let Some(target) = target_device_id.map(str::trim).filter(|id| !id.is_empty())
        && let Some(obj) = params.as_object_mut()
    {
        obj.insert(
            "targetDeviceId".into(),
            serde_json::Value::String(target.into()),
        );
    }
    params
}

/// Fallback time limit in minutes when a `BotWork` row omits
/// `time_limit_minutes` (`workspace_minutes.min(60)` for `Delegate`,
/// `workspace_minutes` for `Orchestrate`).
pub(super) fn work_time_fallback(work: &BotWork, workspace_minutes: u32) -> u32 {
    if work.is_delegate() {
        workspace_minutes.min(60)
    } else {
        workspace_minutes
    }
}

/// Concise elapsed / limit summary for single-task `Delegate` Work Detail:
/// - Running with `started_at`: `"12m / 1h"`
/// - Running/Starting before `started_at`: `"up to 1h"`
/// - Ended with `started_at` and `ended_at`: `"Took 14m"`
pub(in crate::shell) fn delegate_time_summary(
    work: &BotWork,
    workspace_minutes: u32,
    now_ms: i64,
) -> Option<String> {
    let fallback = work_time_fallback(work, workspace_minutes);
    let limit = cypher_proto::format_work_limit(work.limit_minutes(fallback));
    match plan_phase(work) {
        PlanPhase::Running | PlanPhase::Stopping => match work.started_at {
            Some(start) => Some(format!("{} / {limit}", format_span(now_ms - start))),
            None => Some(format!("up to {limit}")),
        },
        PlanPhase::Awaiting | PlanPhase::Starting => Some(format!("up to {limit}")),
        PlanPhase::Done | PlanPhase::Failed | PlanPhase::Stopped => work
            .started_at
            .zip(work.ended_at)
            .map(|(start, end)| format!("Took {}", format_span(end - start))),
        PlanPhase::Cancelling | PlanPhase::Cancelled => None,
    }
}

/// Pure single-task model for `WorkKind::Delegate` detail panel: omits
/// multi-step rail & coordinator chrome and projects session, brief, and
/// live steer gating cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::shell) struct DelegateDetailView {
    pub worker_chat_id: Option<String>,
    pub live_note: Option<String>,
    pub summary: Option<String>,
    pub brief: Option<String>,
    pub brief_loading: bool,
    pub shows_step_rail: bool,
    pub shows_coordinator_link: bool,
    pub shows_steer_bar: bool,
}

pub(in crate::shell) fn delegate_detail_view(
    work: &BotWork,
    text: &PlanText,
) -> DelegateDetailView {
    let worker_chat_id = work
        .steps
        .first()
        .and_then(|s| s.sessions.first())
        .map(String::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let live_note = work
        .steps
        .first()
        .and_then(|s| s.note.as_deref())
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    let step_prompt = text
        .detail(0)
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_string);
    let request_fallback = shows_request(work)
        .then(|| text.instruction.trim().to_string())
        .filter(|t| !t.is_empty());
    let brief = step_prompt.or(request_fallback);
    let summary = work
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|s| {
            brief
                .as_deref()
                .is_none_or(|b| !b.trim().eq_ignore_ascii_case(s))
        })
        .filter(|s| !s.eq_ignore_ascii_case(work.title.trim()))
        .map(str::to_string);
    let brief_loading = text.plan.is_preview() && brief.as_deref().is_some_and(is_cut);
    DelegateDetailView {
        worker_chat_id,
        live_note,
        summary,
        brief,
        brief_loading,
        shows_step_rail: false,
        shows_coordinator_link: false,
        shows_steer_bar: can_steer_work(work),
    }
}

/// Worker session metadata resolved from `state.chats` for a `Delegate` work item.
struct DelegateWorkerRow {
    chat_id: String,
    title: String,
    status: ChatIndicator,
    branch: Option<String>,
    listed: bool,
}

/// Whether the page needs `work`'s body: its row was cut to previews.
fn names_a_body(work: &BotWork) -> bool {
    work.body_rev.is_some() || work.result_rev.is_some()
}

/// Whether a text the page shows ends where the row cut it.
fn is_cut(text: &str) -> bool {
    text.trim_end().ends_with('…')
}

/// Where the page says the full plan is still on its way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanLoading {
    /// Under the quoted request.
    Request,
    /// Under this step's detail.
    Step(usize),
}

/// The one place for "Loading the full plan…": under the first cut text
/// the page shows in full, the request first, then the steps' details in
/// order (`detail_shown`: whether step `ix` shows its detail open). `None`
/// when the full text is here, or nothing shown was cut (a folded step,
/// a phase that shows none of the plan's text).
fn plan_loading_at(
    text: &PlanText,
    request_shown: bool,
    detail_shown: impl Fn(usize) -> bool,
) -> Option<PlanLoading> {
    if !text.plan.is_preview() {
        return None;
    }
    if request_shown && is_cut(&text.instruction) {
        return Some(PlanLoading::Request);
    }
    (0..text.details.len())
        .find(|&ix| detail_shown(ix) && text.detail(ix).is_some_and(is_cut))
        .map(PlanLoading::Step)
}

/// The phases that show the plan as proposed: numbered steps with what
/// each will do.
fn shows_plan(phase: PlanPhase) -> bool {
    matches!(
        phase,
        PlanPhase::Awaiting | PlanPhase::Starting | PlanPhase::Cancelling | PlanPhase::Cancelled
    )
}

/// The quiet line under a preview.
fn loading_line(text: &'static str, theme: &Theme) -> gpui::Div {
    div()
        .debug_selector(|| "bot-work-loading".into())
        .pt(px(4.0))
        .text_size(px(11.5))
        .line_height(px(16.0))
        .text_color(theme.text_faint)
        .child(text)
}

/// A bot's work as its card lists it (kept for unit-test coverage of sorting).
#[cfg(test)]
pub(super) struct WorkCard<'a> {
    /// Under way, always shown: running plans (newest start first), then
    /// approved plans that have not started yet (oldest approval first,
    /// the order they start in). A plan still awaiting approval is in
    /// Needs you, not here.
    pub live: Vec<&'a BotWork>,
    /// Ended, newest end first: the last [`CARD_SHORT`] that ran, or
    /// every one (rejected plans included) once the card is expanded.
    pub ended: Vec<&'a BotWork>,
    /// How many ended items the short list leaves out.
    pub hidden: usize,
}

#[cfg(test)]
pub(super) fn work_card<'a>(
    records: &'a cypher_proto::BotRecords,
    bot_id: &'a str,
    expanded: bool,
) -> WorkCard<'a> {
    let mut running: Vec<&BotWork> = Vec::new();
    let mut waiting: Vec<&BotWork> = Vec::new();
    let mut ended: Vec<&BotWork> = Vec::new();
    for work in records.work_of(bot_id) {
        match work.state {
            WorkState::Running => running.push(work),
            WorkState::Proposed => {
                if work.decision.as_ref().is_some_and(|d| d.approve) {
                    waiting.push(work)
                }
            }
            _ => ended.push(work),
        }
    }
    running.sort_by_key(|w| std::cmp::Reverse(w.started_at.unwrap_or(w.created_at)));
    waiting.sort_by_key(|w| w.decision.as_ref().map_or(w.created_at, |d| d.at));
    ended.sort_by_key(|w| std::cmp::Reverse(w.ended_at.unwrap_or(w.created_at)));
    let total = ended.len();
    let short: Vec<&BotWork> = ended
        .iter()
        .copied()
        .filter(|w| w.state != WorkState::Cancelled)
        .take(CARD_SHORT)
        .collect();
    let hidden = total - short.len();
    running.extend(waiting);
    WorkCard {
        live: running,
        ended: if expanded { ended } else { short },
        hidden,
    }
}

/// A running item's second line, reusing Step 1's single-task-aware
/// `BotWork::running_step_summary` (`Delegate` omits `"Step 1 of 1"`).
pub(super) fn current_step_line(work: &BotWork) -> String {
    work.running_step_summary()
}

/// A finished item's one line: its result's first paragraph, else how it
/// ended.
pub(super) fn result_line(work: &BotWork) -> String {
    // Its first paragraph: a list or detail after it would run on.
    work.result
        .as_deref()
        .and_then(|r| r.split("\n\n").map(str::trim).find(|p| !p.is_empty()))
        .map(|r| transcript::single_line(&super::items::plain_markdown(r)))
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| phase_line(work, 0))
}

/// A step as the flow draws it: its project, and its sessions (id, then
/// title and status when this device lists the chat).
type FlowStep = (
    Option<super::items::ProjectLabel>,
    Vec<(String, Option<(String, ChatIndicator)>)>,
);

/// Whether the page shows the request: there is one, and it says more
/// than the title.
fn shows_request(work: &BotWork) -> bool {
    let norm = |t: &str| t.trim().trim_end_matches('.').to_lowercase();
    !work.instruction.trim().is_empty() && norm(&work.instruction) != norm(&work.title)
}

/// The one project every step that names a project works in (its space
/// id): the page names it once, in its header.
fn shared_project(work: &BotWork) -> Option<&str> {
    let mut projects = work.steps.iter().filter_map(|s| s.project.as_deref());
    let first = projects.next()?;
    projects.all(|p| p == first).then_some(first)
}

/// A work item's state in a word, in its tone, for the page's header.
fn phase_word(phase: PlanPhase, theme: &Theme) -> (&'static str, gpui::Hsla) {
    let word = match phase {
        PlanPhase::Awaiting => "Awaiting approval",
        PlanPhase::Starting => "Waiting to start",
        PlanPhase::Cancelling | PlanPhase::Cancelled => "Rejected",
        PlanPhase::Running => "Running",
        PlanPhase::Stopping => "Stopping",
        PlanPhase::Done => "Done",
        PlanPhase::Failed => "Failed",
        PlanPhase::Stopped => "Stopped",
    };
    (word, phase.tint(theme))
}

/// A request as its tooltip shows it: at most a few lines' worth.
fn clip_request(text: &str) -> String {
    const MAX: usize = 400;
    let text = text.trim();
    match text.char_indices().nth(MAX) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_string(),
    }
}

/// Whether a step shows its details before anyone clicked it: every step
/// of a plan still to read, else only one that is under way or went wrong.
fn step_opens(state: StepState, numbered: bool) -> bool {
    numbered
        || matches!(
            state,
            StepState::Running | StepState::Asking | StepState::Failed
        )
}

/// The hover card of a work item's status: when it was proposed, approved,
/// started and ended, and how long it took or has run. The page itself
/// shows none of these; the status word and the steps say where it is.
#[derive(Clone)]
struct WorkStatusTip {
    times: Vec<(&'static str, String)>,
}

impl WorkStatusTip {
    fn of(work: &BotWork) -> Self {
        let now = Utc::now().timestamp_millis();
        let when = parts::past_full_ms;
        let created_label = if work.is_delegate() {
            "Delegated"
        } else {
            "Proposed"
        };
        let mut times = vec![(created_label, when(work.created_at))];
        if !work.is_delegate()
            && let Some(decision) = &work.decision
        {
            times.push((
                if decision.approve {
                    "Approved"
                } else {
                    "Cancelled"
                },
                when(decision.at),
            ));
        }
        if let Some(start) = work.started_at {
            times.push(("Started", when(start)));
        }
        if let Some(end) = work.ended_at {
            times.push(("Ended", when(end)));
        }
        if let Some(start) = work.started_at {
            let (label, until) = match work.ended_at {
                Some(end) => ("Took", end),
                None => ("Running", now),
            };
            times.push((label, format_span(until - start)));
        }
        Self { times }
    }
}

impl Render for WorkStatusTip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let rows = self.times.iter().map(|(label, value)| {
            div()
                .flex()
                .flex_row()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(64.0))
                        .flex_none()
                        .text_color(theme.text_muted)
                        .child(SharedString::from(*label)),
                )
                .child(
                    div()
                        .text_color(theme.text)
                        .child(SharedString::from(value.clone())),
                )
        });
        motion::fade_quick(
            "bot-work-status-tip",
            div()
                .w(px(240.0))
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border_strong)
                .bg(theme.surface_raised)
                .shadow_md()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .text_size(px(11.5))
                .line_height(px(16.0))
                .children(rows),
        )
    }
}

/// What the owner asked, on hover over the page's title once the plan is
/// under way: wrapped, where the one-line tooltip would run off.
#[derive(Clone)]
struct RequestTip(SharedString);

impl Render for RequestTip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        motion::fade_quick(
            "bot-work-request-tip",
            div()
                .w(px(280.0))
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border_strong)
                .bg(theme.surface_raised)
                .shadow_md()
                .text_size(px(11.5))
                .line_height(px(16.0))
                .text_color(theme.text_muted)
                .child(self.0.clone()),
        )
    }
}

/// A step's fold chevron, and the gap before it in the title row.
const CHEVRON_W: f32 = 10.0;
const TITLE_GAP: f32 = 8.0;

/// The rail's 18px cell a node's mark sits centred in.
fn flow_cell() -> gpui::Div {
    div()
        .size(px(18.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
}

/// A step's number while the plan waits, as the chat's plan card draws it:
/// an even ring, the digit nudged to its optical middle.
fn flow_number(n: usize, theme: &Theme) -> AnyElement {
    div()
        .size(px(18.0))
        .rounded_full()
        .border_1()
        .border_color(crate::kit::theme::hairline(0.16))
        .pr(px(1.0))
        .pb(px(1.0))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(10.0))
        .line_height(px(10.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.text_muted)
        .child(SharedString::from(n.to_string()))
        .into_any_element()
}

impl Shell {
    /// The detail panel for this card's items; `None` when the item no
    /// longer resolves.
    pub(super) fn render_work_panel(
        &mut self,
        item: &PanelItem,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<(PanelHead, gpui::Div)> {
        match item {
            PanelItem::WorkItem(id) => self.render_work_item(id, theme, window, cx),
            PanelItem::Thread(id) => self.render_thread(id, theme, cx),
            _ => None,
        }
    }

    /// One work item in every phase, the plan to approve included.
    ///
    /// The page says each thing once and nothing it can leave out. Its
    /// header holds every control at the very top beside a word of how it
    /// stands (the times on hover), then its title. The body is the result
    /// once it ended, then the steps ([`Self::work_flow`]); a plan still to
    /// approve also quotes what was asked and gives its approach.
    pub(super) fn render_work_item(
        &mut self,
        work_id: &str,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<(PanelHead, gpui::Div)> {
        let now = Utc::now();
        let (work, steps, worker_row, thread_listed, shared, workspace_limit) = {
            let state = self.state.read(cx);
            let work = state
                .bot_records
                .work
                .iter()
                .find(|w| w.id == work_id)?
                .clone();
            let steps: Vec<_> = work
                .steps
                .iter()
                .map(|step| {
                    let project = step
                        .project
                        .as_deref()
                        .and_then(|id| project_label(state, id, theme));
                    let sessions: Vec<(String, Option<(String, ChatIndicator)>)> = step
                        .sessions
                        .iter()
                        .map(|id| {
                            let chat = state.chats.iter().find(|c| c.id == *id).map(|chat| {
                                (
                                    // A title an agent wrote may carry markdown.
                                    transcript::single_line(
                                        super::items::plain_markdown(
                                            chat.title.as_deref().unwrap_or("New session"),
                                        )
                                        .trim_start_matches(['-', '*', '#', '>', ' ']),
                                    ),
                                    state.display_status_for(chat, now),
                                )
                            });
                            (id.clone(), chat)
                        })
                        .collect();
                    (project, sessions)
                })
                .collect();
            let worker_row = work
                .is_delegate()
                .then(|| {
                    let chat_id = work
                        .steps
                        .first()
                        .and_then(|s| s.sessions.first())
                        .map(String::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())?;
                    let space_path = work
                        .steps
                        .first()
                        .and_then(|s| s.project.as_deref())
                        .and_then(|id| state.space_row(id))
                        .map(|s| s.path.as_str());
                    match state.chats.iter().find(|c| c.id == chat_id) {
                        Some(chat) => {
                            let title = transcript::single_line(
                                super::items::plain_markdown(
                                    chat.title.as_deref().unwrap_or(&work.title),
                                )
                                .trim_start_matches(['-', '*', '#', '>', ' ']),
                            );
                            let branch = chat
                                .branch
                                .as_deref()
                                .map(str::trim)
                                .filter(|b| !b.is_empty())
                                .map(str::to_string)
                                .or_else(|| {
                                    let cwd = chat.cwd.as_deref()?.trim();
                                    let differs = space_path.is_none_or(|p| p != cwd);
                                    differs.then(|| super::topics::worktree_chip_label(cwd))
                                });
                            Some(DelegateWorkerRow {
                                chat_id: chat_id.to_string(),
                                title,
                                status: state.display_status_for(chat, now),
                                branch,
                                listed: true,
                            })
                        }
                        None => Some(DelegateWorkerRow {
                            chat_id: chat_id.to_string(),
                            title: "A session not on this device yet".to_string(),
                            status: ChatIndicator::Idle,
                            branch: None,
                            listed: false,
                        }),
                    }
                })
                .flatten();
            let thread_listed = !work.is_delegate()
                && work
                    .thread_chat_id
                    .as_deref()
                    .is_some_and(|id| state.chats.iter().any(|c| c.id == id));
            let shared = shared_project(&work).and_then(|space| {
                project_label(state, space, theme).map(|label| (space.to_string(), label))
            });
            let workspace_limit = state
                .bots
                .iter()
                .find(|b| b.id == work.bot_id)
                .map_or(240, |b| b.plans.time_limit_minutes());
            (
                work,
                steps,
                worker_row,
                thread_listed,
                shared,
                workspace_limit,
            )
        };
        let phase = plan_phase(&work);
        self.follow_plan_body(&work, cx);
        let text = self.plan_text(&work);
        let head = PanelHead {
            glyph: if work.is_delegate() {
                icons::PLAY
            } else {
                icons::HIERARCHY
            },
            tint: None,
            title: work.title.clone(),
        };
        self.board.panel_header = Some(self.work_header(
            &work,
            &text,
            phase,
            shared.as_ref(),
            thread_listed,
            workspace_limit,
            theme,
            cx,
        ));

        let mut body = div().p(px(8.0)).pb(px(14.0)).flex().flex_col();
        let mut resulted = false;
        // What it produced comes before how it got there.
        let render_result = |this: &Self,
                             work: &BotWork,
                             text: &PlanText,
                             result: &String,
                             cx: &mut Context<Self>| {
            let key = format!("bot-work-result-{}", work.id);
            div()
                .id(SharedString::from(key.clone()))
                .on_hover(motion::hover_listener(key.clone()))
                .flex()
                .flex_col()
                .child(
                    section_head("Result", true, theme)
                        .child(div().flex_1())
                        // Copy, shown with the pointer over the result.
                        .child(
                            this.copy_button(
                                format!("{key}-copy"),
                                result.clone(),
                                motion::hover_t(&key),
                                theme,
                                cx,
                            )
                            .mr(px(-6.0)),
                        ),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .child(super::items::panel_markdown(
                            result,
                            format!("{key}-text"),
                            13.0,
                            theme.text,
                            theme,
                            window,
                        ))
                        .when(text.result_source.is_preview(), |el| {
                            el.child(loading_line(RESULT_LOADING, theme))
                        }),
                )
        };

        match work_detail_layout(&work) {
            WorkDetailLayout::Delegate => {
                if let Some(result) = text
                    .result
                    .as_ref()
                    .filter(|r| phase.ended() && !r.trim().is_empty())
                {
                    body = body.child(render_result(self, &work, &text, result, cx));
                    resulted = true;
                }
                body = body.child(self.render_delegate_body(
                    &work,
                    &text,
                    worker_row.as_ref(),
                    phase,
                    resulted,
                    theme,
                    window,
                    cx,
                ));
            }
            WorkDetailLayout::Orchestrate => {
                // What was asked, as a quote, while the plan is still to judge
                // against it; after that the title stands for it (the request is
                // its tooltip).
                let quoted = phase.awaiting() && shows_request(&work);
                let loading = plan_loading_at(&text, quoted, |ix| {
                    shows_plan(phase) && self.step_open(&work.id, ix, true)
                });
                if quoted {
                    body = body.child(
                        div()
                            .mx(px(8.0))
                            .mt(px(6.0))
                            .mb(px(10.0))
                            .pl(px(10.0))
                            .border_l_2()
                            .border_color(crate::kit::theme::hairline(0.2))
                            .child(super::items::panel_markdown(
                                &text.instruction,
                                format!("bot-work-request-{}", work.id),
                                12.5,
                                theme.text_muted,
                                theme,
                                window,
                            ))
                            .when(loading == Some(PlanLoading::Request), |el| {
                                el.child(loading_line(PLAN_LOADING, theme))
                            }),
                    );
                }
                if let Some(result) = text
                    .result
                    .as_ref()
                    .filter(|r| phase.ended() && !r.trim().is_empty())
                {
                    body = body.child(render_result(self, &work, &text, result, cx));
                    resulted = true;
                }
                if !work.steps.is_empty() {
                    body = body.child(
                        self.work_flow(
                            &work,
                            &text,
                            loading,
                            steps,
                            phase,
                            resulted,
                            shared.is_some(),
                            theme,
                            window,
                            cx,
                        )
                        .debug_selector(|| "bot-work-orchestrate-flow".into()),
                    );
                }
            }
        }

        // Bottom live Steer bar (docs/design/work-v2.md §7): visible ONLY on
        // actively running, non-stopping Work with a live steer target chat id.
        if can_steer_work(&work) {
            self.board.panel_footer = Some(self.render_work_steer_bar(&work, theme, cx));
        } else if self
            .board
            .work_steer
            .as_ref()
            .is_some_and(|steer| steer.work_id == work.id)
        {
            self.board.work_steer = None;
        }
        Some((head, body))
    }

    /// Single-task layout for `WorkKind::Delegate` Work Detail: omits
    /// redundant `"Step 1 of 1"` / multi-step rail chrome and surfaces the
    /// clickable worker session row (with branch & Git diff jump), any live
    /// step note, and the concise brief.
    #[allow(clippy::too_many_arguments)]
    fn render_delegate_body(
        &self,
        work: &BotWork,
        text: &PlanText,
        worker: Option<&DelegateWorkerRow>,
        phase: PlanPhase,
        resulted: bool,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let view = delegate_detail_view(work, text);
        let ticker = self.pulse_ticker.entity_id();
        let asking = phase.running() && work.steps.iter().any(|s| s.state == StepState::Asking);
        let mut container = div()
            .debug_selector(|| "bot-work-delegate-body".into())
            .flex()
            .flex_col();

        // ── Worker session ──
        if resulted {
            container = container.child(section_rule());
        }
        container = container.child(section_head("Session", !resulted, theme));

        match worker {
            Some(worker) if worker.listed => {
                let chat_id = worker.chat_id.clone();
                let diff_chat_id = worker.chat_id.clone();
                let row_key = format!("bot-work-delegate-session-{}", worker.chat_id);
                let diff_key = format!("bot-work-delegate-diff-{}", worker.chat_id);
                let branch_glyph = if work.worktree == Some(true) {
                    icons::GIT_WORKTREE
                } else {
                    icons::GIT_BRANCH
                };
                let branch_label = worker.branch.clone().or_else(|| {
                    (work.worktree == Some(true)).then(|| "Isolated worktree".to_string())
                });
                let diff_button =
                    div()
                        .id(SharedString::from(diff_key.clone()))
                        .debug_selector(|| "bot-work-delegate-diff".into())
                        .flex_none()
                        .h(px(22.0))
                        .px(px(6.0))
                        .rounded(px(6.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .text_color(motion::hover_blend(&diff_key, theme.text_muted, theme.text))
                        .bg(motion::hover_blend(
                            &diff_key,
                            crate::kit::theme::ink(0.03),
                            crate::kit::theme::ink(0.08),
                        ))
                        .on_hover(motion::hover_listener(diff_key.clone()))
                        .tooltip(|_, cx| {
                            cx.new(|_| {
                                super::super::session::FindTooltip(
                                    "Inspect branch changes in Git".into(),
                                )
                            })
                            .into()
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_worker_session_diff(diff_chat_id.clone(), cx);
                        }))
                        .child(icon(branch_glyph).size(px(11.0)).flex_none().text_color(
                            motion::hover_blend(&diff_key, theme.text_muted, theme.text),
                        ))
                        .child(SharedString::from("Diff"));
                let row = div()
                    .id(SharedString::from(row_key.clone()))
                    .debug_selector(|| "bot-work-delegate-session".into())
                    .mx(px(2.0))
                    .px(px(6.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .cursor_pointer()
                    .bg(motion::hover_blend(
                        &row_key,
                        crate::kit::theme::wash(0.0),
                        crate::kit::theme::wash(0.05),
                    ))
                    .on_hover(motion::hover_listener(row_key.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_chat(chat_id.clone(), cx);
                    }))
                    .when_some(session_word(worker.status, theme), |el, (word, _)| {
                        el.tooltip(move |_, cx| {
                            cx.new(|_| super::super::session::FindTooltip(word.into()))
                                .into()
                        })
                    })
                    .child(mark_cell(session_mark(worker.status, ticker, theme)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .line_height(px(17.0))
                                    .text_color(theme.text)
                                    .child(SharedString::from(worker.title.clone())),
                            )
                            .when_some(branch_label, |el, branch| {
                                el.child(
                                    div()
                                        .min_w_0()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(
                                            icon(branch_glyph)
                                                .size(px(10.5))
                                                .flex_none()
                                                .text_color(theme.text_muted.opacity(0.75)),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.0))
                                                .line_height(px(14.0))
                                                .text_color(theme.text_muted)
                                                .child(SharedString::from(branch)),
                                        ),
                                )
                            }),
                    )
                    .child(diff_button)
                    .child(arrow_in(&row_key, theme));
                container = container.child(row);
            }
            Some(worker) => {
                container = container.child(
                    div()
                        .debug_selector(|| "bot-work-delegate-session".into())
                        .mx(px(2.0))
                        .px(px(6.0))
                        .py(px(6.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(mark_cell(session_mark(ChatIndicator::Idle, ticker, theme)))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_faint)
                                .child(SharedString::from(worker.title.clone())),
                        ),
                );
            }
            None => {
                let waiting_copy = match phase {
                    PlanPhase::Starting => "Queued for an available slot…",
                    PlanPhase::Running | PlanPhase::Stopping => "Starting worker session…",
                    _ => "No worker session started.",
                };
                container = container.child(
                    div()
                        .px(px(8.0))
                        .py(px(4.0))
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(waiting_copy)),
                );
            }
        }

        if let Some(note) = view.live_note {
            container = container.child(div().px(px(8.0)).pt(px(4.0)).child(
                super::items::panel_markdown(
                    &note,
                    format!("bot-work-delegate-note-{}", work.id),
                    12.0,
                    if asking {
                        theme.warning
                    } else {
                        theme.text_muted
                    },
                    theme,
                    window,
                ),
            ));
        }

        // ── Concise brief ──
        if view.summary.is_some() || view.brief.is_some() {
            container = container
                .child(section_rule())
                .child(section_head("Brief", false, theme));
            if let Some(summary) = view.summary {
                container = container.child(
                    div()
                        .px(px(8.0))
                        .pb(px(6.0))
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .text_color(theme.text)
                        .child(SharedString::from(summary)),
                );
            }
            if let Some(brief) = view.brief {
                container = container.child(
                    div()
                        .px(px(8.0))
                        .child(super::items::panel_markdown(
                            &brief,
                            format!("bot-work-delegate-brief-{}", work.id),
                            12.5,
                            theme.text_muted,
                            theme,
                            window,
                        ))
                        .when(view.brief_loading, |el| {
                            el.child(loading_line(PLAN_LOADING, theme))
                        }),
                );
            }
        }

        container
    }

    /// Ensure the bottom live-steer input exists for `work_id`.
    fn ensure_work_steer(&mut self, work_id: &str, cx: &mut Context<Self>) {
        if self
            .board
            .work_steer
            .as_ref()
            .is_some_and(|s| s.work_id == work_id)
        {
            return;
        }
        let input = cx.new(|cx| {
            let mut field = TextInput::new("Steer this work…", cx);
            field.set_metrics(12.5, 18.0);
            field
        });
        let wid = work_id.to_string();
        let events = cx.subscribe(&input, move |this: &mut Shell, _, event, cx| match event {
            TextInputEvent::Submitted | TextInputEvent::ModSubmitted => {
                this.submit_work_steer(&wid, cx);
            }
            TextInputEvent::Edited => {
                let has_text = this
                    .board
                    .work_steer
                    .as_ref()
                    .filter(|s| s.work_id == wid)
                    .is_some_and(|s| !s.input.read(cx).text().is_empty());
                if has_text
                    && let Some(steer) = this.board.work_steer.as_mut().filter(|s| s.work_id == wid)
                {
                    steer.error = None;
                    steer.sent_note = None;
                    steer.sent_clear = None;
                }
                cx.notify();
            }
            _ => {}
        });
        self.board.work_steer = Some(WorkSteerUi {
            work_id: work_id.to_string(),
            input,
            busy: false,
            error: None,
            sent_note: None,
            sent_clear: None,
            _events: events,
        });
    }

    /// Send the typed steer prompt through `SteerBotWork` RPC with a fresh
    /// `message_id` (NEVER stored on `BotWork`).
    pub(super) fn submit_work_steer(&mut self, work_id: &str, cx: &mut Context<Self>) {
        let Some(steer) = self
            .board
            .work_steer
            .as_ref()
            .filter(|s| s.work_id == work_id)
        else {
            return;
        };
        if steer.busy {
            return;
        }
        let input = steer.input.clone();
        let prompt = input.read(cx).text().trim().to_string();
        if prompt.is_empty() {
            return;
        }
        let (steerable, target_device_id) = {
            let state = self.state.read(cx);
            let work = state.bot_records.work.iter().find(|w| w.id == work_id);
            let steerable = work.is_some_and(can_steer_work);
            let host = work
                .and_then(|w| state.bots.iter().find(|b| b.id == w.bot_id))
                .map(|b| b.host_device_id.clone());
            (steerable, host)
        };
        if !steerable {
            if let Some(steer) = self
                .board
                .work_steer
                .as_mut()
                .filter(|s| s.work_id == work_id)
            {
                steer.error = Some("This work is no longer running.".into());
            }
            cx.notify();
            return;
        }
        let message_id = uuid::Uuid::new_v4().to_string();
        let params = steer_work_params(work_id, &prompt, &message_id, target_device_id.as_deref());
        if let Some(steer) = self
            .board
            .work_steer
            .as_mut()
            .filter(|s| s.work_id == work_id)
        {
            steer.busy = true;
            steer.error = None;
            steer.sent_note = None;
            steer.sent_clear = None;
        }
        cx.notify();

        let wid = work_id.to_string();
        self.board_call(
            methods::STEER_BOT_WORK,
            params,
            cx,
            move |this, result, cx| match result {
                Ok(_) => {
                    let clear_wid = wid.clone();
                    if let Some(steer) = this.board.work_steer.as_mut().filter(|s| s.work_id == wid)
                    {
                        let clear_input = steer.input.clone();
                        clear_input.update(cx, |field, cx| field.set_text("", cx));
                        steer.busy = false;
                        steer.error = None;
                        steer.sent_note = Some("Steer sent".into());
                        steer.sent_clear = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(STEER_SENT_CLEAR).await;
                            let _ = this.update(cx, |this, cx| {
                                if let Some(steer) = this
                                    .board
                                    .work_steer
                                    .as_mut()
                                    .filter(|s| s.work_id == clear_wid)
                                {
                                    steer.sent_note = None;
                                    steer.sent_clear = None;
                                    cx.notify();
                                }
                            });
                        }));
                    }
                    cx.notify();
                }
                Err(err) => {
                    if let Some(steer) = this.board.work_steer.as_mut().filter(|s| s.work_id == wid)
                    {
                        steer.busy = false;
                        steer.sent_note = None;
                        steer.error = Some(match err {
                            super::parts::CallError::Unknown => {
                                "Live steer requires a newer engine on this host.".into()
                            }
                            other => other.to_string(),
                        });
                    }
                    cx.notify();
                }
            },
        );
    }

    /// Compact bottom live-steer input bar pinned in `panel_footer`.
    fn render_work_steer_bar(
        &mut self,
        work: &BotWork,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_work_steer(&work.id, cx);
        let Some(steer) = self
            .board
            .work_steer
            .as_ref()
            .filter(|s| s.work_id == work.id)
        else {
            return gpui::Empty.into_any_element();
        };
        let input = steer.input.clone();
        let busy = steer.busy;
        let error = steer.error.clone();
        let sent_note = steer.sent_note.clone();
        let has_text = !input.read(cx).text().trim().is_empty();
        let ready = has_text && !busy;
        let send_wid = work.id.clone();
        let focus_input = input.clone();
        let send_key = format!("bot-work-steer-send-{}", work.id);

        let send_btn = div()
            .id(SharedString::from(send_key.clone()))
            .debug_selector(|| "bot-work-steer-send".into())
            .flex_none()
            .h(px(24.0))
            .px(px(if busy { 8.0 } else { 6.0 }))
            .rounded(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(4.0))
            .when(ready, |el| {
                el.cursor_pointer()
                    .bg(motion::hover_blend(
                        &send_key,
                        crate::kit::theme::ink(0.08),
                        crate::kit::theme::ink(0.14),
                    ))
                    .on_hover(motion::hover_listener(send_key.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.submit_work_steer(&send_wid, cx);
                    }))
            })
            .when(!ready, |el| el.opacity(0.45))
            .tooltip(|_, cx| {
                cx.new(|_| super::super::session::FindTooltip("Send steer (Enter)".into()))
                    .into()
            })
            .child(if busy {
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child("Sending…")
                    .into_any_element()
            } else {
                icon(icons::ARROW_UP)
                    .size(px(12.0))
                    .text_color(theme.text)
                    .into_any_element()
            });

        div()
            .id(SharedString::from(format!("bot-work-steer-{}", work.id)))
            .debug_selector(|| "bot-work-steer-bar".into())
            .px(px(4.0))
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .px(px(9.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(crate::kit::theme::hairline(0.10))
                    .bg(crate::kit::theme::ink(0.035))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        let handle = focus_input.focus_handle(cx);
                        window.focus(&handle, cx);
                    })
                    .child(
                        icon(icons::STEER)
                            .size(px(12.0))
                            .flex_none()
                            .text_color(theme.text_muted),
                    )
                    .child(div().flex_1().min_w_0().child(input))
                    .child(send_btn),
            )
            .when_some(error, |el, err| {
                el.child(
                    div()
                        .debug_selector(|| "bot-work-steer-error".into())
                        .px(px(4.0))
                        .text_size(px(11.5))
                        .line_height(px(15.0))
                        .text_color(theme.danger)
                        .child(SharedString::from(err)),
                )
            })
            .when_some(sent_note, |el, note| {
                el.child(
                    div()
                        .debug_selector(|| "bot-work-steer-sent".into())
                        .px(px(4.0))
                        .text_size(px(11.5))
                        .line_height(px(15.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(note)),
                )
            })
            .into_any_element()
    }

    /// Whether step `ix` of `work_id` shows its details: as the owner
    /// left it, else as its state says (`opens`).
    fn step_open(&self, work_id: &str, ix: usize, opens: bool) -> bool {
        self.board
            .work_open
            .get(&(work_id.to_string(), ix))
            .copied()
            .unwrap_or(opens)
    }

    /// Follow `work`'s body while its page shows and its row names one
    /// ([`PlanBodyWatch`]); a watch already on it is kept, and resumes when
    /// the panel opens on it again.
    fn follow_plan_body(&mut self, work: &BotWork, cx: &mut Context<Self>) {
        if !names_a_body(work) {
            return;
        }
        let shown = self.board.panel.as_ref().and_then(PanelItem::work_page) == Some(&*work.id);
        let kept = self
            .board
            .plan_body
            .as_ref()
            .is_some_and(|watch| watch.work_id == work.id && watch.chat_id == work.chat_id);
        if !shown {
            // Sliding shut: it draws what it has.
            return;
        }
        if !kept {
            self.board.plan_body = Some(PlanBodyWatch {
                work_id: work.id.clone(),
                chat_id: work.chat_id.clone(),
                bodies: None,
                task: None,
            });
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let Some(watch) = self.board.plan_body.as_mut().filter(|w| w.task.is_none()) else {
            return;
        };
        let work_id = watch.work_id.clone();
        let params = serde_json::json!({ "chatId": watch.chat_id, "workId": work_id });
        watch.task = Some(cx.spawn(async move |this, cx| {
            loop {
                match engine
                    .client()
                    .subscribe(methods::WATCH_PLAN_BODY, params.clone())
                    .await
                {
                    Ok(mut rx) => {
                        while let Some(value) = rx.recv().await {
                            let bodies: WorkBodies = match serde_json::from_value(value) {
                                Ok(bodies) => bodies,
                                Err(err) => {
                                    tracing::warn!(error = %err, "dropping malformed plan body frame");
                                    continue;
                                }
                            };
                            let alive = this.update(cx, |shell, cx| {
                                shell.apply_plan_body(&work_id, bodies, cx)
                            });
                            if alive.is_err() {
                                return;
                            }
                        }
                    }
                    Err(err) => tracing::debug!(error = %err, "plan body watch unavailable; retrying"),
                }
                if this.update(cx, |_, _| {}).is_err() {
                    return;
                }
                cx.background_executor().timer(PLAN_BODY_RETRY).await;
            }
        }));
    }

    /// A `WatchPlanBody` frame for `work_id`; ignored once the page moved on.
    pub(in crate::shell) fn apply_plan_body(
        &mut self,
        work_id: &str,
        bodies: WorkBodies,
        cx: &mut Context<Self>,
    ) {
        let Some(watch) = self
            .board
            .plan_body
            .as_mut()
            .filter(|watch| watch.work_id == work_id)
        else {
            return;
        };
        if watch.bodies.as_ref() != Some(&bodies) {
            watch.bodies = Some(bodies);
            cx.notify();
        }
    }

    /// `work`'s text as its page shows it: with its body when the watch has
    /// one whose rev matches the row's, else the row's previews.
    pub(in crate::shell) fn plan_text(&self, work: &BotWork) -> PlanText {
        let bodies = self
            .board
            .plan_body
            .as_ref()
            .filter(|watch| watch.work_id == work.id && watch.chat_id == work.chat_id)
            .and_then(|watch| watch.bodies.as_ref());
        PlanText::of(work, bodies)
    }

    /// The work item and workspace chat the page's watch is on, and whether
    /// it follows the stream now.
    #[cfg(test)]
    pub(in crate::shell) fn plan_body_watch(&self) -> Option<(String, String, bool)> {
        self.board.plan_body.as_ref().map(|watch| {
            (
                watch.work_id.clone(),
                watch.chat_id.clone(),
                watch.task.is_some(),
            )
        })
    }

    /// Tests: the bottom live-steer text input when visible for the open work.
    #[cfg(test)]
    pub(in crate::shell) fn work_steer_input_for_test(&self) -> Option<Entity<TextInput>> {
        self.board.work_steer.as_ref().map(|s| s.input.clone())
    }

    /// Tests: `(work_id, busy, error, sent_note)` of the open live-steer bar.
    #[cfg(test)]
    pub(in crate::shell) fn work_steer_state_for_test(
        &self,
    ) -> Option<(String, bool, Option<String>, Option<String>)> {
        self.board.work_steer.as_ref().map(|s| {
            (
                s.work_id.clone(),
                s.busy,
                s.error.clone(),
                s.sent_note.clone(),
            )
        })
    }

    /// The work page's header. A bar of controls at the very top: the
    /// status at the left (its mark and a word, the times on hover), every
    /// button at the right. Then the title, and under it only the project
    /// when every step shares one. Counts and times are not repeated here:
    /// the steps show how far it is, the hover card when.
    #[allow(clippy::too_many_arguments)]
    fn work_header(
        &self,
        work: &BotWork,
        text: &PlanText,
        phase: PlanPhase,
        shared: Option<&(String, super::items::ProjectLabel)>,
        thread_listed: bool,
        workspace_limit: u32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tip = WorkStatusTip::of(work);
        // A running plan parked on a question says so, as its ring does.
        let asking = phase.running() && work.steps.iter().any(|s| s.state == StepState::Asking);
        let (word, tone) = if asking {
            ("Waiting on you", theme.warning)
        } else {
            phase_word(phase, theme)
        };
        let status = super::items::header_status(
            format!("bot-work-status-{}", work.id),
            work_mark(work, self.pulse_ticker.entity_id(), theme),
            word,
            tone,
        )
        .tooltip(move |_, cx| cx.new(|_| tip.clone()).into());

        let mut controls: Vec<AnyElement> = Vec::new();
        // The level its sessions run at, while it can still change: the
        // header says it once, and a pick on a running plan applies at once.
        controls.extend(self.level_picker("bot-work-level", work, theme, cx));
        if !work.is_delegate() && thread_listed {
            let thread = PanelItem::Thread(work.thread_chat_id.clone().unwrap_or_default());
            let tip = match super::choice::choice_words(&work.coordinator_choice, |id| {
                self.known_model_label(id)
            }) {
                Some(words) => {
                    format!("Open the coordinator: the session that runs this plan ({words})")
                }
                None => "Open the coordinator: the session that runs this plan".to_string(),
            };
            controls.push(
                // Not a step's session (those are rows under their step):
                // the one that runs the plan and starts them.
                super::items::icon_button("bot-work-thread", icons::HIERARCHY, tip, theme)
                    .debug_selector(|| "bot-work-thread".into())
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.open_panel(thread.clone(), cx)),
                    )
                    .into_any_element(),
            );
        }
        if phase.ended() {
            let (id, name) = (work.id.clone(), work.title.clone());
            controls.push(
                super::items::icon_button(
                    "bot-work-delete",
                    icons::TRASH_BIN_MINIMALISTIC,
                    "Delete",
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let (id, name) = (id.clone(), name.clone());
                    this.ask_confirm(parts::Confirm::DeleteWork { id, name }, cx);
                }))
                .into_any_element(),
            );
        }
        if phase.awaiting() {
            let (approve, cancel) = (work.id.clone(), work.id.clone());
            let (edit_id, edit_title) = (work.id.clone(), work.title.clone());
            // Reject it and start the reply that asks for the change.
            controls.push(
                super::items::icon_button(
                    "bot-plan-edit",
                    icons::PEN,
                    "Ask for a change: rejects it and starts your reply",
                    theme,
                )
                .on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.edit_bot_plan(&edit_id, &edit_title, cx)
                    }),
                )
                .into_any_element(),
            );
            controls.push(
                popover::btn_ghost(theme, "Reject", "bot-plan-cancel")
                    .id("bot-plan-cancel")
                    .flex_none()
                    .px(px(10.0))
                    .py(px(4.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.mutate(
                            serde_json::json!({
                                "op": "resolveBotPlan", "workId": cancel, "approve": false,
                            }),
                            cx,
                        )
                    }))
                    .into_any_element(),
            );
            controls.push(
                // Enabled from the preview too (D5): the card approves
                // without the details as well.
                popover::btn_primary(theme, "Approve")
                    .id("bot-plan-approve")
                    .debug_selector(|| "bot-plan-approve".into())
                    .flex_none()
                    .py(px(4.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // With the level picked here or on the card.
                        let held = this.state.read(cx).plan_level_picks.get(&approve).copied();
                        this.mutate(crate::plan_level::approve_params(&approve, held), cx)
                    }))
                    .into_any_element(),
            );
        } else if phase.running() {
            controls.extend(self.time_button(work, theme, cx));
            controls.push(
                self.stop_button("bot-work-stop", &work.id, theme, cx)
                    .into_any_element(),
            );
        }

        // Past its approval the page does not quote the request: it is
        // here for whoever wants the exact words.
        let request = (!phase.awaiting() && shows_request(work)).then(|| {
            SharedString::from(clip_request(&super::items::plain_markdown(
                &text.instruction,
            )))
        });
        let place = shared.map(|(space, label)| {
            let key = format!("bot-work-place-{}", work.id);
            let space = space.clone();
            let tip = SharedString::from(format!("Open the project · on {}", label.device));
            div()
                .id(SharedString::from(key.clone()))
                .flex_none()
                .max_w(px(160.0))
                .ml(px(-4.0))
                .px(px(5.0))
                .h(px(20.0))
                .rounded(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .cursor_pointer()
                .bg(motion::hover_blend(
                    &key,
                    crate::kit::theme::wash(0.0),
                    crate::kit::theme::wash(0.07),
                ))
                .on_hover(motion::hover_listener(key.clone()))
                .tooltip(move |_, cx| {
                    let tip = tip.clone();
                    cx.new(|_| super::super::session::FindTooltip(tip)).into()
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_panel(PanelItem::Project(space.clone()), cx)
                }))
                .text_color(motion::hover_blend(&key, theme.text_muted, theme.text))
                .child(
                    icon(label.glyph)
                        .size(px(11.0))
                        .flex_none()
                        .text_color(label.tint),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(SharedString::from(label.name.clone())),
                )
        });
        let title =
            super::items::header_title(format!("bot-work-title-{}", work.id), &work.title, theme)
                .when_some(request, |el, request| {
                    el.tooltip(move |_, cx| cx.new(|_| RequestTip(request.clone())).into())
                });
        let source_topic = {
            let state = self.state.read(cx);
            super::topics::topic_badge_for_chat(state, &work.bot_id, &work.chat_id)
        }
        .map(|topic_title| {
            self.source_topic_label(
                format!("bot-work-source-topic-{}", work.id),
                &work.bot_id,
                &work.chat_id,
                topic_title,
                theme,
                cx,
            )
        });
        let time_summary = work
            .is_delegate()
            .then(|| {
                delegate_time_summary(work, workspace_limit, Utc::now().timestamp_millis()).map(
                    |span| {
                        div()
                            .debug_selector(|| "bot-work-delegate-time".into())
                            .flex_none()
                            .text_color(theme.text_muted)
                            .child(SharedString::from(span))
                            .into_any_element()
                    },
                )
            })
            .flatten();
        let mut sub_parts: Vec<AnyElement> = Vec::new();
        if let Some(topic_el) = source_topic {
            sub_parts.push(topic_el);
        }
        if let Some(place_el) = place {
            sub_parts.push(place_el.into_any_element());
        }
        if let Some(time_el) = time_summary {
            sub_parts.push(time_el);
        }
        let subtitle: Option<AnyElement> = match sub_parts.len() {
            0 => None,
            1 => Some(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(sub_parts.pop().expect("single subtitle part"))
                    .into_any_element(),
            ),
            _ => {
                let mut row = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0));
                for (ix, part) in sub_parts.into_iter().enumerate() {
                    if ix > 0 {
                        row = row.child(div().flex_none().text_color(theme.text_faint).child("·"));
                    }
                    row = row.child(part);
                }
                Some(row.into_any_element())
            }
        };
        // Under the title: source topic badge, shared project, and (for Delegate) elapsed/limit.
        super::items::item_header(status, controls, title, subtitle, theme)
    }

    /// The plan's permission level picker ([`crate::plan_level`]) under
    /// element id `key`; `None` once the plan is past changing it.
    pub(super) fn level_picker(
        &self,
        key: &str,
        work: &BotWork,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !crate::plan_level::pickable(work) {
            return None;
        }
        let held = self.state.read(cx).plan_level_picks.get(&work.id).copied();
        let level = crate::plan_level::shown(work, held);
        let (pressed, opened) = (key.to_string(), key.to_string());
        let tip = SharedString::from(match crate::plan_level::quote(work) {
            Some(quote) => {
                format!("Permissions for this plan's sessions. You asked: \u{201c}{quote}\u{201d}")
            }
            None if work.is_delegate() => "Permissions for this work's session".to_string(),
            None => "Permissions for this plan's sessions".to_string(),
        });
        let selector = key.to_string();
        let mut trigger = crate::plan_level::trigger(key.to_string(), level, theme)
            .debug_selector(move || selector.clone())
            .tooltip(move |_, cx| {
                let tip = tip.clone();
                cx.new(|_| super::super::session::FindTooltip(tip)).into()
            })
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, _, _| {
                    this.board
                        .level_menu
                        .note_trigger_press_matching(|open| *open == pressed)
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.board.level_menu.take_press_was_open() {
                    this.close_level_menu(cx);
                } else {
                    this.board.level_menu.open(opened.clone());
                    cx.notify();
                }
            }));
        if self.board.level_menu.get().is_some_and(|open| open == key) {
            let closing = self.board.level_menu.closing_since();
            let work = work.clone();
            trigger = trigger.child(crate::plan_level::menu(
                key,
                level,
                closing,
                theme,
                cx,
                move |this: &mut Self, level, cx| {
                    if let Some(params) = crate::plan_level::pick(&this.state, &work, level, cx) {
                        this.mutate(params, cx);
                    }
                    this.close_level_menu(cx);
                },
                |this: &mut Self, cx| this.close_level_menu(cx),
            ));
        }
        Some(trigger.into_any_element())
    }

    fn close_level_menu(&mut self, cx: &mut Context<Self>) {
        if self.board.level_menu.begin_close() {
            popover::reap_popup(cx, |this: &mut Self| &mut this.board.level_menu);
        }
        cx.notify();
    }

    /// A running plan's time: "+1h" adds an hour to its limit; near the end
    /// it says how long is left, in the warning colour. `None` once no
    /// more time may be added.
    fn time_button(
        &self,
        work: &BotWork,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let workspace_limit = self
            .state
            .read(cx)
            .bots
            .iter()
            .find(|b| b.id == work.bot_id)
            .map_or(240, |b| b.plans.time_limit_minutes());
        let fallback = work_time_fallback(work, workspace_limit);
        let deadline = work.deadline_ms(fallback)?;
        let added = work.time_added_minutes.unwrap_or(0);
        if added + 60 > cypher_proto::PLAN_TIME_ADDED_MAX_MINUTES {
            return None;
        }
        let left = (deadline - cypher_proto::now_ms()).max(0);
        let near = left <= cypher_proto::PLAN_WARN_BEFORE_MS;
        let left_words = format_span(left);
        let tip = SharedString::from(format!(
            "Time limit {}: {left_words} left. Add an hour.",
            crate::transcript::bot_plan::limit_words(work.limit_minutes(fallback))
        ));
        let id = work.id.clone();
        Some(
            popover::btn_ghost(
                theme,
                &if near {
                    format!("{left_words} left · +1h")
                } else {
                    "+1h".to_string()
                },
                "bot-work-time",
            )
            .id("bot-work-time")
            .flex_none()
            .px(px(10.0))
            .py(px(4.0))
            .when(near, |el| el.text_color(theme.warning))
            .tooltip(move |_, cx| {
                let tip = tip.clone();
                cx.new(|_| super::super::session::FindTooltip(tip)).into()
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.mutate(
                    serde_json::json!({ "op": "addBotWorkTime", "workId": id, "minutes": 60 }),
                    cx,
                )
            }))
            .into_any_element(),
        )
    }

    /// The steps on one rail: each with its state, how long it took and
    /// what it reported. A step with one session is the way into it; one
    /// with several lists them while it is running, asking or failed, and
    /// otherwise keeps to a line that a click opens. A plan still to
    /// approve shows every step's description. `heading` says a result
    /// stands above; `shared` that the header already names the project.
    #[allow(clippy::too_many_arguments)]
    fn work_flow(
        &self,
        work: &BotWork,
        text: &PlanText,
        loading: Option<PlanLoading>,
        steps: Vec<FlowStep>,
        phase: PlanPhase,
        heading: bool,
        shared: bool,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let now_ms = Utc::now().timestamp_millis();
        let ticker = self.pulse_ticker.entity_id();
        let md = |text: &str, key: String, size: f32, tone: gpui::Hsla| {
            super::items::panel_markdown(text, key, size, tone, theme, window)
        };
        let numbered = shows_plan(phase);
        // A heading only where a result stands above the steps; alone on
        // the page they need none.
        let mut flow = div().flex().flex_col().pt(px(2.0)).when(heading, |el| {
            el.child(section_rule())
                .child(section_head("Steps", false, theme))
        });
        // The approach in a sentence, for the decision; once it runs the
        // steps say it.
        if phase.awaiting()
            && let Some(summary) = work.summary.as_ref().filter(|s| !s.trim().is_empty())
        {
            flow = flow.child(div().px(px(8.0)).pb(px(6.0)).child(md(
                summary,
                format!("bot-work-summary-{}", work.id),
                12.0,
                theme.text_muted,
            )));
        }

        // One node: its mark over the segment to the next node, beside its
        // content. Hovering a node washes it and firms up its segment.
        let node = |key: &str, mark: AnyElement, joined: Option<(gpui::Hsla, gpui::Hsla)>| {
            let rail = div()
                .flex_none()
                .w(px(18.0))
                .flex()
                .flex_col()
                .items_center()
                .child(flow_cell().child(mark))
                .when_some(joined, |el, (rest, hover)| {
                    el.child(
                        div()
                            .flex_1()
                            .w(px(1.5))
                            .mt(px(3.0))
                            // Reaches into the next node's top padding.
                            .mb(px(-3.0))
                            .rounded_full()
                            .bg(motion::hover_blend(key, rest, hover)),
                    )
                });
            div()
                .id(SharedString::from(key.to_string()))
                .mx(px(2.0))
                .px(px(6.0))
                .py(px(5.0))
                .rounded(px(10.0))
                .flex()
                .flex_row()
                .items_stretch()
                .gap(px(10.0))
                .bg(motion::hover_blend(
                    key,
                    crate::kit::theme::wash(0.0),
                    crate::kit::theme::wash(0.035),
                ))
                .on_hover(motion::hover_listener(key.to_string()))
                .child(rail)
        };
        // A segment past a finished step is filled; the rest stay a hairline.
        let segment = |state: StepState| {
            if state == StepState::Done {
                (theme.success.opacity(0.45), theme.success.opacity(0.8))
            } else {
                (
                    crate::kit::theme::hairline(0.12),
                    crate::kit::theme::hairline(0.3),
                )
            }
        };
        let last = work.steps.len().saturating_sub(1);
        for (ix, (step, (project, sessions))) in work.steps.iter().zip(steps).enumerate() {
            let key = format!("bot-work-node-{}-{ix}", work.id);
            let mark = if numbered {
                flow_number(ix + 1, theme)
            } else {
                step_mark(step.state, ticker, theme)
            };
            let span = (!numbered).then(|| step_span(step, now_ms)).flatten();
            let project = project.filter(|_| !shared);
            // While it waits the plan says what each step will do; once it
            // runs, what the step reported.
            let detail = if numbered {
                // What its sessions run on, when the plan chose it.
                let runs = super::choice::choice_words(&step.session_choice, |id| {
                    self.known_model_label(id)
                })
                .map(|words| format!("Its sessions: {words}."));
                let detail = text.detail(ix).map(str::to_string);
                match (detail.filter(|d| !d.trim().is_empty()), runs) {
                    (Some(detail), Some(runs)) => Some(format!("{detail}\n\n{runs}")),
                    (detail, runs) => detail.or(runs),
                }
            } else {
                step.note.clone()
            }
            .filter(|d| !d.trim().is_empty());
            let asking = step.state == StepState::Asking;
            // A step with one session is that session: its row would say
            // the step's title and state again, so the step is the link.
            let (link, sessions) = match sessions.as_slice() {
                [(chat_id, Some(_))] => (Some(chat_id.clone()), Vec::new()),
                _ => (None, sessions),
            };
            let sessions_n = sessions.len();
            let foldable = link.is_none() && (detail.is_some() || sessions_n > 0);
            let (timed, placed) = (span.is_some(), project.is_some());
            let toggle = (work.id.clone(), ix);
            let open = match link {
                // No fold: its note in full while it is under way.
                Some(_) => step_opens(step.state, numbered),
                None => foldable && self.step_open(&work.id, ix, step_opens(step.state, numbered)),
            };
            let waiting = !numbered && step.state == StepState::Pending;
            let title_key = format!("{key}-title");
            let title = div()
                .id(SharedString::from(title_key.clone()))
                .min_h(px(18.0))
                .flex()
                .flex_row()
                .items_start()
                .gap(px(TITLE_GAP))
                .when(foldable, |el| {
                    el.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.board.work_open.insert(toggle.clone(), !open);
                            cx.notify();
                        }))
                })
                .when_some(link.clone(), |el, chat_id| {
                    el.cursor_pointer()
                        .tooltip(|_, cx| {
                            cx.new(|_| {
                                super::super::session::FindTooltip("Open its session".into())
                            })
                            .into()
                        })
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.open_chat(chat_id.clone(), cx)),
                        )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.0))
                        .line_height(px(18.0))
                        .text_color(if waiting || step.state == StepState::Skipped {
                            theme.text_muted
                        } else {
                            theme.text
                        })
                        .child(SharedString::from(step.title.clone())),
                )
                // Where it works, quietly before its time: the name, and
                // the device only when that is another machine (it is in
                // the tooltip either way).
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(4.0))
                        .children(project.map(|project| {
                            let tip = SharedString::from(format!(
                                "{} · on {}",
                                project.name, project.device
                            ));
                            div()
                                .id(SharedString::from(format!("{key}-place")))
                                .flex_none()
                                .max_w(px(120.0))
                                .pt(px(2.0))
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(theme.text_muted.opacity(0.85))
                                .tooltip(move |_, cx| {
                                    let tip = tip.clone();
                                    cx.new(|_| super::super::session::FindTooltip(tip)).into()
                                })
                                .child(SharedString::from(project.short()))
                        }))
                        .when(timed && placed, |el| {
                            el.child(
                                div()
                                    .flex_none()
                                    .pt(px(2.0))
                                    .text_size(px(11.0))
                                    .text_color(theme.text_faint)
                                    .child("·"),
                            )
                        })
                        .children(span.map(|span| {
                            // Its exact times on hover.
                            let tip = match (step.started_at, step.ended_at) {
                                (Some(start), Some(end)) => format!(
                                    "{} → {}",
                                    parts::past_full_ms(start),
                                    parts::past_full_ms(end)
                                ),
                                (Some(start), None) => {
                                    format!("Since {}", parts::past_full_ms(start))
                                }
                                _ => String::new(),
                            };
                            div()
                                .id(SharedString::from(format!("{key}-span")))
                                .flex_none()
                                .pt(px(2.0))
                                .when(!tip.is_empty(), |el| {
                                    el.tooltip(move |_, cx| {
                                        let tip = tip.clone();
                                        cx.new(|_| super::super::session::FindTooltip(tip.into()))
                                            .into()
                                    })
                                })
                                .child(trailing(span, theme.text_faint))
                        })),
                )
                // The chevron's slot is kept on every step, so the times
                // line up in one column. A closed step shows it faintly:
                // there is more under it.
                .child(
                    div()
                        .flex_none()
                        .w(px(CHEVRON_W))
                        .pt(px(4.0))
                        // The way into its one session, shown on hover
                        // like a session row's.
                        .when(link.is_some(), |el| el.child(arrow_in(&key, theme)))
                        .when(foldable, |el| {
                            let hover = motion::hover_t(&key);
                            el.child(
                                icon(if open {
                                    icons::ALT_ARROW_DOWN
                                } else {
                                    icons::ALT_ARROW_RIGHT
                                })
                                .size(px(CHEVRON_W))
                                .text_color(
                                    theme.text_faint.opacity(if open {
                                        hover
                                    } else {
                                        0.55 + 0.45 * hover
                                    }),
                                ),
                            )
                        }),
                );
            let mut content = div().flex_1().min_w_0().flex().flex_col().child(title);
            if open && (detail.is_some() || sessions_n > 0) {
                let mut details = div().flex().flex_col().gap(px(2.0)).pt(px(2.0));
                if let Some(detail) = &detail {
                    details = details.child(md(
                        detail,
                        format!("bot-work-step-{}-{ix}", work.id),
                        12.0,
                        if asking {
                            theme.warning
                        } else {
                            theme.text_muted
                        },
                    ));
                    if loading == Some(PlanLoading::Step(ix)) {
                        details = details.child(loading_line(PLAN_LOADING, theme));
                    }
                }
                if sessions_n > 0 {
                    details = details.child(
                        div().pt(px(4.0)).flex().flex_col().gap(px(1.0)).children(
                            sessions
                                .into_iter()
                                .map(|(chat_id, chat)| self.flow_session(chat_id, chat, theme, cx)),
                        ),
                    );
                }
                // Opening fades the details in.
                content = content.child(motion::fade_quick(
                    SharedString::from(format!("{key}-details")),
                    details,
                ));
            } else if let Some(detail) = &detail {
                // Closed, it keeps what it reported to one line.
                content = content.child(
                    div()
                        .pr(px(CHEVRON_W + TITLE_GAP))
                        .truncate()
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .text_color(theme.text_muted.opacity(0.85))
                        .child(SharedString::from(transcript::single_line(
                            &super::items::plain_markdown(detail),
                        ))),
                );
            }
            let joined = (ix < last).then(|| segment(step.state));
            flow = flow.child(node(&key, mark, joined).child(content.pb(px(6.0))));
        }
        flow
    }

    /// A session a step started, under the step: its status mark, its
    /// title, and a click that opens it.
    fn flow_session(
        &self,
        chat_id: String,
        chat: Option<(String, ChatIndicator)>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let ticker = self.pulse_ticker.entity_id();
        let key = format!("bot-work-session-{chat_id}");
        let row = div()
            .id(SharedString::from(key.clone()))
            .h(px(24.0))
            .ml(px(-6.0))
            .px(px(6.0))
            .rounded(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .text_size(px(12.0));
        match chat {
            Some((title, status)) => row
                .cursor_pointer()
                .bg(motion::hover_blend(
                    &key,
                    crate::kit::theme::wash(0.0),
                    crate::kit::theme::wash(0.06),
                ))
                .on_hover(motion::hover_listener(key.clone()))
                .on_click(cx.listener(move |this, _, _, cx| this.open_chat(chat_id.clone(), cx)))
                .child(mark_cell(session_mark(status, ticker, theme)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(motion::hover_blend(&key, theme.text_muted, theme.text))
                        .child(SharedString::from(title)),
                )
                // Its mark says how it stands; the word is in the tooltip.
                .when_some(session_word(status, theme), |el, (word, _)| {
                    el.tooltip(move |_, cx| {
                        cx.new(|_| super::super::session::FindTooltip(word.into()))
                            .into()
                    })
                })
                .child(arrow_in(&key, theme)),
            None => row
                .child(mark_cell(session_mark(ChatIndicator::Idle, ticker, theme)))
                .child(
                    div()
                        .text_color(theme.text_faint)
                        .child("A session not on this device yet"),
                ),
        }
    }

    /// A hidden thread's transcript, read-only, with the way back to what
    /// owns it (its work item, routine or connection) as an arrow left of
    /// the title. The panel draws its body unscrolled: the transcript
    /// scrolls itself.
    fn render_thread(
        &mut self,
        thread: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<(PanelHead, gpui::Div)> {
        let (title, back_item, back_label, coordinator) = {
            let state = self.state.read(cx);
            let chat = state.chats.iter().find(|c| c.id == thread)?;
            let marker = chat.bot.as_ref()?;
            let records = &state.bot_records;
            match &marker.thread {
                cypher_proto::BotThread::Work { work_id } => {
                    let work = records.work.iter().find(|w| &w.id == work_id)?;
                    (
                        work.title.clone(),
                        PanelItem::WorkItem(work.id.clone()),
                        "Back to the work",
                        true,
                    )
                }
                cypher_proto::BotThread::Routine { routine_id }
                | cypher_proto::BotThread::RoutineSession { routine_id } => {
                    let routine = records.routines.iter().find(|r| &r.id == routine_id)?;
                    (
                        routine.name.clone(),
                        PanelItem::Routine(routine.id.clone()),
                        "Back to the routine",
                        false,
                    )
                }
                cypher_proto::BotThread::Peer { connection_id } => {
                    let connection = records
                        .connections
                        .iter()
                        .find(|c| &c.id == connection_id)?;
                    (
                        format!("Questions from {}", connection.peer.name),
                        PanelItem::Connection(connection.id.clone()),
                        "Back to the connection",
                        false,
                    )
                }
                cypher_proto::BotThread::Main
                | cypher_proto::BotThread::Segment
                | cypher_proto::BotThread::Unknown => return None,
            }
        };
        self.peek(thread, true, cx);
        let view = self.board.peeks.get(thread)?.transcript.clone()?;
        // The way back is the arrow left of the title, where an item has
        // its icon.
        let head = PanelHead {
            glyph: icons::CHAT_ROUND_LINE,
            tint: None,
            title,
        };
        self.set_panel_back("bot-thread-back", back_label, back_item, cx);
        // A plan's thread is its coordinator, named so beside the title: it
        // is not one of the steps' sessions.
        if coordinator {
            self.board.panel_title_note = Some(
                div()
                    .flex_none()
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child("Coordinator")
                    .into_any_element(),
            );
        }
        let body = div().size_full().child(view);
        Some((head, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cypher_proto::{StepState, WorkStep};

    fn step(title: &str, state: StepState) -> WorkStep {
        WorkStep {
            id: title.into(),
            title: title.into(),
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

    fn work(id: &str, state: WorkState, at: i64) -> BotWork {
        BotWork {
            steered: Vec::new(),
            id: id.into(),
            bot_id: "b".into(),
            kind: cypher_proto::WorkKind::Orchestrate,
            context_entry_id: None,
            worktree: None,
            title: id.into(),
            instruction: String::new(),
            summary: None,
            steps: vec![],
            state,
            chat_id: "c".into(),
            tool_call_id: None,
            thread_chat_id: None,
            created_at: at,
            started_at: Some(at),
            ended_at: Some(at),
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
    fn the_card_keeps_whats_under_way_and_the_last_few_that_ended() {
        let mut records = cypher_proto::BotRecords::default();
        let mut other = work("other", WorkState::Running, 9);
        other.bot_id = "x".into();
        let decided = |id: &str, approve: bool, at: i64| {
            let mut plan = work(id, WorkState::Proposed, at);
            plan.decision = Some(cypher_proto::PlanDecision { approve, at });
            plan
        };
        records.work = vec![
            work("old-run", WorkState::Running, 1),
            work("new-run", WorkState::Running, 5),
            // Awaiting approval: Needs you lists it, not Work.
            work("plan", WorkState::Proposed, 2),
            // Approved, not started yet (a full house, a paused workspace).
            decided("second", true, 8),
            decided("first", true, 7),
            // Rejected here, not closed by its host yet.
            decided("rejecting", false, 6),
            work("done-1", WorkState::Done, 1),
            work("failed-2", WorkState::Failed, 2),
            work("rejected-3", WorkState::Cancelled, 3),
            work("stopped-4", WorkState::Stopped, 4),
            work("done-5", WorkState::Done, 5),
            other,
        ];
        let ids = |list: &[&BotWork]| list.iter().map(|w| w.id.clone()).collect::<Vec<_>>();
        let short = work_card(&records, "b", false);
        assert_eq!(ids(&short.live), ["new-run", "old-run", "first", "second"]);
        assert_eq!(ids(&short.ended), ["done-5", "stopped-4", "failed-2"]);
        assert_eq!(short.hidden, 2, "an older one and the rejected one");
        // Expanded in place: everything that ended, rejected plans too.
        let all = work_card(&records, "b", true);
        assert_eq!(ids(&all.live), ids(&short.live));
        assert_eq!(
            ids(&all.ended),
            ["done-5", "stopped-4", "rejected-3", "failed-2", "done-1"]
        );
        assert_eq!(all.hidden, 2, "what Show less puts away again");
        // Nothing left out: no row to expand.
        records.work.truncate(2);
        assert_eq!(work_card(&records, "b", false).hidden, 0);
    }

    #[test]
    fn a_long_request_is_clipped_for_its_tooltip() {
        assert_eq!(clip_request("  Speed it up.  "), "Speed it up.");
        let long = "é".repeat(450);
        let clipped = clip_request(&long);
        assert_eq!(clipped.chars().count(), 401);
        assert!(clipped.ends_with('…'));
    }

    #[test]
    fn one_project_is_shared_when_no_step_names_another() {
        let mut w = work("w", WorkState::Running, 0);
        w.steps = vec![
            step("a", StepState::Done),
            step("b", StepState::Running),
            step("report", StepState::Pending),
        ];
        assert_eq!(shared_project(&w), None);
        w.steps[0].project = Some("billing".into());
        w.steps[1].project = Some("billing".into());
        // A step with no project (a report) does not break it.
        assert_eq!(shared_project(&w), Some("billing"));
        w.steps[2].project = Some("web".into());
        assert_eq!(shared_project(&w), None);
    }

    #[test]
    fn a_step_names_its_device_only_when_it_is_another_machine() {
        let mut label = super::super::items::ProjectLabel {
            glyph: icons::FOLDER,
            tint: gpui::black(),
            name: "web-api".into(),
            device: "Build box".into(),
            local: true,
        };
        assert_eq!(label.short(), "web-api");
        label.local = false;
        assert_eq!(label.short(), "web-api · Build box");
    }

    #[test]
    fn steps_open_when_they_are_under_way_or_still_to_read() {
        for state in [StepState::Running, StepState::Asking, StepState::Failed] {
            assert!(step_opens(state, false), "{state:?}");
        }
        for state in [StepState::Done, StepState::Pending, StepState::Skipped] {
            assert!(!step_opens(state, false), "{state:?}");
            assert!(step_opens(state, true), "{state:?}");
        }
    }

    /// A proposed plan whose row was cut: the request and step 2's detail
    /// end in the row's "…", step 1's fits; `bodyRev` names the body.
    fn cut_plan() -> (BotWork, cypher_proto::WorkBodies) {
        let mut w = work("w", WorkState::Proposed, 0);
        w.instruction = "Rewrite the exports, all of th…".into();
        w.steps = vec![step("1", StepState::Pending), step("2", StepState::Pending)];
        w.steps[0].detail = Some("In a worktree.".into());
        w.steps[1].detail = Some("Check every expo…".into());
        let body = cypher_proto::PlanBody::new(
            "Rewrite the exports, all of them, in one go.".into(),
            [
                ("1".to_string(), "In a worktree.".to_string()),
                ("2".to_string(), "Check every export by hand.".to_string()),
            ]
            .into(),
            0,
        );
        w.body_rev = Some(body.rev.clone());
        let bodies = cypher_proto::WorkBodies {
            plan: Some(body),
            result: None,
        };
        (w, bodies)
    }

    #[test]
    fn a_row_without_revs_reads_as_it_did() {
        let (mut w, bodies) = cut_plan();
        w.body_rev = None;
        assert!(!names_a_body(&w), "nothing to watch");
        // Even a body in the doc is ignored: the row is the index.
        let text = PlanText::of(&w, Some(&bodies));
        assert_eq!(text.plan, cypher_proto::TextSource::Row);
        assert_eq!(text.instruction, w.instruction);
        assert_eq!(text.detail(1), w.steps[1].detail.as_deref());
        assert_eq!(
            plan_loading_at(&text, true, |_| true),
            None,
            "no loading line"
        );
    }

    #[test]
    fn a_preview_says_once_where_it_was_first_cut() {
        let (w, _) = cut_plan();
        assert!(names_a_body(&w));
        let text = PlanText::of(&w, None);
        assert_eq!(text.plan, cypher_proto::TextSource::Preview);
        assert_eq!(
            text.instruction, w.instruction,
            "the preview, cut mark and all"
        );
        // Under the quoted request when it is cut…
        assert_eq!(
            plan_loading_at(&text, true, |_| true),
            Some(PlanLoading::Request)
        );
        // …else under the first cut detail shown open, never under one
        // that fits or is folded.
        assert_eq!(
            plan_loading_at(&text, false, |_| true),
            Some(PlanLoading::Step(1))
        );
        assert_eq!(plan_loading_at(&text, false, |ix| ix != 1), None);
        // A phase that shows none of it says nothing.
        assert_eq!(plan_loading_at(&text, false, |_| false), None);
    }

    #[test]
    fn the_body_replaces_the_preview_once_its_rev_matches() {
        let (w, bodies) = cut_plan();
        let text = PlanText::of(&w, Some(&bodies));
        assert_eq!(text.plan, cypher_proto::TextSource::Body);
        assert_eq!(
            text.instruction,
            "Rewrite the exports, all of them, in one go."
        );
        assert_eq!(text.detail(1), Some("Check every export by hand."));
        assert_eq!(plan_loading_at(&text, true, |_| true), None);

        // A body of another rev (stale, or not the row's) is not shown.
        let mut stale = bodies.clone();
        if let Some(plan) = stale.plan.as_mut() {
            plan.rev = "0000000000000000".into();
        }
        let text = PlanText::of(&w, Some(&stale));
        assert_eq!(text.plan, cypher_proto::TextSource::Preview);
        assert_eq!(text.detail(1), Some("Check every expo…"));
        assert_eq!(
            plan_loading_at(&text, true, |_| true),
            Some(PlanLoading::Request)
        );
    }

    #[test]
    fn a_cut_result_waits_for_its_own_body() {
        let mut w = work("w", WorkState::Done, 0);
        w.result = Some("Rewrote the expo…".into());
        let full = cypher_proto::PlanResult::new("Rewrote the exports.".into(), 0);
        w.result_rev = Some(full.rev.clone());
        assert!(names_a_body(&w));
        let text = PlanText::of(&w, None);
        assert!(text.result_source.is_preview());
        assert_eq!(text.plan, cypher_proto::TextSource::Row, "the plan fit");
        let bodies = cypher_proto::WorkBodies {
            plan: None,
            result: Some(full),
        };
        let text = PlanText::of(&w, Some(&bodies));
        assert_eq!(text.result.as_deref(), Some("Rewrote the exports."));
        assert!(!text.is_loading());
    }

    #[test]
    fn lines_say_the_current_step_and_the_result() {
        let mut running = work("w", WorkState::Running, 0);
        running.steps = vec![
            step("Fix rounding", StepState::Done),
            step("Run the tests\nin web", StepState::Running),
            step("Open a PR", StepState::Pending),
        ];
        assert_eq!(
            current_step_line(&running),
            "Step 2 of 3 · Run the tests in web"
        );
        running
            .steps
            .iter_mut()
            .for_each(|s| s.state = StepState::Done);
        assert_eq!(current_step_line(&running), "Finishing · 3 of 3 steps done");
        let mut done = work("w", WorkState::Done, 0);
        done.ended_at = Some(60_000);
        assert_eq!(result_line(&done), "Done · took 1m");
        done.result = Some("Opened PR #42\nwith the fix".into());
        assert_eq!(result_line(&done), "Opened PR #42 with the fix");
    }

    #[test]
    fn delegate_detail_uses_single_task_layout_without_step_rail() {
        let mut del = work("w-del", WorkState::Running, 1_000);
        del.kind = cypher_proto::WorkKind::Delegate;
        del.title = "Add webhook retry backoff".into();
        del.summary = Some("Add capped exponential backoff with jitter.".into());
        del.instruction = "Update src/webhooks/dispatch.ts and run webhook unit tests.".into();
        del.started_at = Some(1_000);
        del.ended_at = None;
        del.time_limit_minutes = Some(60);
        let mut s = step("Add webhook retry backoff", StepState::Running);
        s.sessions = vec!["sess-worker-1".into()];
        s.note = Some("Running npm test -- webhook".into());
        del.steps = vec![s];

        assert_eq!(work_detail_layout(&del), WorkDetailLayout::Delegate);
        assert_eq!(work_time_fallback(&del, 240), 60);
        assert_eq!(
            delegate_time_summary(&del, 240, 1_000 + 12 * 60_000),
            Some("12m / 1h".into())
        );
        assert_eq!(current_step_line(&del), "Running npm test -- webhook");
        assert!(!phase_line(&del, 1_000 + 12 * 60_000).contains("step 1 of 1"));

        let text = PlanText::of(&del, None);
        let view = delegate_detail_view(&del, &text);
        assert!(!view.shows_step_rail);
        assert!(!view.shows_coordinator_link);
        assert_eq!(view.worker_chat_id.as_deref(), Some("sess-worker-1"));
        assert_eq!(
            view.live_note.as_deref(),
            Some("Running npm test -- webhook")
        );
        assert_eq!(
            view.summary.as_deref(),
            Some("Add capped exponential backoff with jitter.")
        );
        assert_eq!(
            view.brief.as_deref(),
            Some("Update src/webhooks/dispatch.ts and run webhook unit tests.")
        );
        assert!(!view.brief_loading);

        // Orchestrate preserves multi-step rail and workspace fallback limit.
        let mut orch = work("w-orch", WorkState::Running, 1_000);
        orch.steps = vec![
            step("Profile", StepState::Done),
            step("Fix", StepState::Running),
        ];
        assert_eq!(work_detail_layout(&orch), WorkDetailLayout::Orchestrate);
        assert_eq!(work_time_fallback(&orch, 240), 240);
    }

    #[test]
    fn live_steer_bar_gating_and_rpc_params_match_contract() {
        // Delegate: Running + worker session + not stopping -> steerable.
        let mut del = work("w-del", WorkState::Running, 1_000);
        del.kind = cypher_proto::WorkKind::Delegate;
        del.ended_at = None;
        let mut s = step("Run tests", StepState::Running);
        s.sessions = vec!["sess-worker-1".into()];
        del.steps = vec![s];
        assert!(can_steer_work(&del));

        // Stopping hides steer bar.
        del.stop_requested_at = Some(2_000);
        assert!(!can_steer_work(&del));
        del.stop_requested_at = None;

        // Missing or blank worker session hides steer bar.
        del.steps[0].sessions = vec!["  ".into()];
        assert!(!can_steer_work(&del));
        del.steps[0].sessions.clear();
        assert!(!can_steer_work(&del));
        del.steps[0].sessions = vec!["sess-worker-1".into()];

        // Proposed and ended states hide steer bar.
        for state in [
            WorkState::Proposed,
            WorkState::Done,
            WorkState::Failed,
            WorkState::Stopped,
            WorkState::Cancelled,
        ] {
            del.state = state;
            assert!(!can_steer_work(&del), "Delegate {state:?} must hide steer");
        }

        // Orchestrate: Running + thread_chat_id + not stopping -> steerable.
        let mut orch = work("w-orch", WorkState::Running, 1_000);
        orch.ended_at = None;
        assert!(!can_steer_work(&orch), "no thread_chat_id yet");
        orch.thread_chat_id = Some("coord-1".into());
        assert!(can_steer_work(&orch));
        orch.stop_requested_at = Some(2_000);
        assert!(!can_steer_work(&orch));
        orch.stop_requested_at = None;
        for state in [
            WorkState::Proposed,
            WorkState::Done,
            WorkState::Failed,
            WorkState::Stopped,
            WorkState::Cancelled,
        ] {
            orch.state = state;
            assert!(
                !can_steer_work(&orch),
                "Orchestrate {state:?} must hide steer"
            );
        }

        // Exact SteerBotWork RPC params shape.
        let params = steer_work_params("w-del", "Skip snapshot update", "msg-123", Some("dev-1"));
        assert_eq!(
            params,
            serde_json::json!({
                "workId": "w-del",
                "prompt": "Skip snapshot update",
                "messageId": "msg-123",
                "targetDeviceId": "dev-1",
            })
        );
        let local_params = steer_work_params("w-del", "Use 3 retries", "msg-456", None);
        assert!(local_params.get("targetDeviceId").is_none());
    }
}
