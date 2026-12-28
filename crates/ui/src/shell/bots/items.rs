//! Pieces the coordination cards and panels share (Needs you, Work,
//! Activity and the chat header's bot actions): item rows led by a mark,
//! section labels, text blocks, step and outcome marks, the progress ring,
//! the arm-then-confirm Stop, and the session a panel looks into.

use super::*;
use crate::transcript::bot_plan::{PlanPhase, plan_phase};
use cypher_proto::{BotWork, StepState};

/// How long an armed Stop waits for its confirming click.
const STOP_ARM_MS: u64 = 4000;

/// A session the detail panel looks into: a session context following its
/// transcript (an asking worker's question, an orchestration thread), and
/// for a thread the read-only transcript drawn from it.
pub(super) struct Peek {
    pub state: Entity<crate::state::AppState>,
    pub transcript: Option<Entity<Transcript>>,
    _observe: Subscription,
}

/// An item row on a card or in a panel: the caller adds its mark, text and
/// trailing note. Selected while its item is open in the panel.
pub(super) fn item_row(key: &str, selected: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(key.to_string()))
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .cursor_pointer()
        .bg(if selected {
            crate::kit::theme::wash(0.08)
        } else {
            motion::hover_blend(
                key,
                crate::kit::theme::wash(0.0),
                crate::kit::theme::wash(0.05),
            )
        })
        .on_hover(motion::hover_listener(key.to_string()))
}

/// The row's leading mark, centred in the glyph column the project rows
/// use.
pub(super) fn mark_cell(mark: impl IntoElement) -> gpui::Div {
    div()
        .flex_none()
        .w(px(14.0))
        .flex()
        .justify_center()
        .child(mark)
}

/// A glyph in its tint, at the rows' size.
pub(super) fn glyph(path: &'static str, tint: gpui::Hsla) -> gpui::Svg {
    icon(path).size(px(14.0)).flex_none().text_color(tint)
}

/// A row's right-hand note (a time, a count).
pub(super) fn trailing(text: String, color: gpui::Hsla) -> gpui::Div {
    div()
        .flex_none()
        .text_size(px(11.0))
        .text_color(color)
        .child(SharedString::from(text))
}

/// Bounded thread-local parse cache for [`panel_markdown`] so sliding
/// `panel_tween` frames and panel re-renders never re-run `pulldown-cmark` on
/// unchanged markdown text.
const PANEL_MARKDOWN_CACHE_CAPACITY: usize = 64;

#[derive(Default)]
struct PanelMarkdownCache {
    entries: std::collections::HashMap<String, std::rc::Rc<crate::markdown::parser::BlockTree>>,
    order: std::collections::VecDeque<String>,
    #[cfg(test)]
    parses: usize,
}

thread_local! {
    static PANEL_MARKDOWN_CACHE: std::cell::RefCell<PanelMarkdownCache> =
        std::cell::RefCell::new(PanelMarkdownCache::default());
}

fn cached_panel_tree(text: &str) -> std::rc::Rc<crate::markdown::parser::BlockTree> {
    PANEL_MARKDOWN_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(hit) = cache.entries.get(text) {
            return std::rc::Rc::clone(hit);
        }
        #[cfg(test)]
        {
            cache.parses += 1;
        }
        let tree = std::rc::Rc::new(crate::markdown::parser::parse_full(text));
        let key = text.to_string();
        cache.entries.insert(key.clone(), std::rc::Rc::clone(&tree));
        cache.order.push_back(key);
        while cache.order.len() > PANEL_MARKDOWN_CACHE_CAPACITY {
            if let Some(evicted) = cache.order.pop_front() {
                cache.entries.remove(&evicted);
            }
        }
        tree
    })
}

#[cfg(test)]
pub(in crate::shell) fn panel_markdown_parse_count() -> usize {
    PANEL_MARKDOWN_CACHE.with(|cache| cache.borrow().parses)
}

/// Agent-written text in a panel (a request, a note, a result) as markdown
/// at the panel's reading size: code, emphasis, lists and session links
/// drawn as the chat draws them. `size` is the body size (the line height
/// follows); `tone` colours the body text.
pub(super) fn panel_markdown(
    text: &str,
    key: impl Into<SharedString>,
    size: f32,
    tone: gpui::Hsla,
    theme: &Theme,
    window: &Window,
) -> AnyElement {
    let mut compact = theme.clone();
    compact.markdown = crate::kit::theme::MarkdownMetrics {
        body_size: size,
        body_line_height: (size * 1.44).round(),
        code_size: size - 1.0,
        code_line_height: (size * 1.3).round(),
        block_gap: 6.0,
    };
    compact.text = tone;
    let mut opts = crate::markdown::render::RenderOptions::settled(key.into());
    opts.justify = true;
    let tree = cached_panel_tree(text);
    crate::markdown::render::render_tree(&tree, &opts, &compact, window, &|_| None)
}

/// Markdown an agent wrote, read as plain text for a panel or a row: a
/// link keeps its text (a cited `cypher://session/…` reads as the session's
/// title), emphasis, code ticks and heading marks drop, a table row reads
/// as its cells joined by " · " (its rule line goes); lines and paragraphs
/// stay.
pub(super) fn plain_markdown(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with('|') {
                if trimmed.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) {
                    return None;
                }
                let cells: Vec<&str> = trimmed
                    .trim_matches('|')
                    .split('|')
                    .map(str::trim)
                    .filter(|cell| !cell.is_empty())
                    .collect();
                return Some(cells.join(" · "));
            }
            Some(trimmed.trim_start_matches('#').trim_start().to_string())
        })
        .collect();
    let text = lines.join("\n");
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find("](").and_then(|close| {
            let url = &after[close + 2..];
            url.find(')').map(|end| (close, close + 2 + end + 1))
        }) {
            Some((close, skip)) if !after[..close].contains('\n') => {
                out.push_str(&after[..close]);
                rest = &after[skip..];
            }
            _ => {
                out.push('[');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out.replace("**", "").replace("__", "").replace('`', "")
}

/// Epoch milliseconds as a time.
pub(super) fn at(ms: i64) -> chrono::DateTime<Utc> {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

/// "5m", "2h": how long ago `ms` was.
pub(super) fn ago(ms: i64, now: chrono::DateTime<Utc>) -> String {
    format_time_ago(at(ms), now)
}

/// A step's state mark at the rows' size.
pub(super) fn step_mark(state: StepState, ticker: gpui::EntityId, theme: &Theme) -> AnyElement {
    let glyph_mark = |path, color| {
        icon(path)
            .size(px(12.0))
            .text_color(color)
            .into_any_element()
    };
    match state {
        StepState::Pending => div()
            .size(px(9.0))
            .rounded_full()
            .border_1()
            .border_color(theme.text_faint.opacity(0.8))
            .into_any_element(),
        StepState::Running => {
            super::super::render::status_mark(ChatIndicator::Working, ticker, theme)
                .unwrap_or_else(|| gpui::Empty.into_any_element())
        }
        StepState::Asking => glyph_mark(icons::QUESTION_CIRCLE, theme.warning),
        StepState::Done => glyph_mark(icons::CHECK, theme.success),
        StepState::Failed => glyph_mark(icons::CLOSE_CIRCLE, theme.danger),
        StepState::Skipped => div()
            .w(px(8.0))
            .h(px(1.5))
            .rounded_full()
            .bg(theme.text_faint)
            .into_any_element(),
    }
}

/// The mark of an answer drafted for a connected workspace that waits for
/// the owner to send it, in amber wherever it shows (the connection's row
/// and page, the question, its review, Needs you). Its own glyph: the
/// question mark is a session asking, the checklist a plan to approve.
pub(super) const REVIEW_GLYPH: &str = icons::PLANE;

/// The ring's side in a row's mark slot.
pub(super) const RING: f32 = 14.0;

/// How a run stands, as its ring shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RingState {
    /// Not started yet: an empty ring, still.
    Waiting,
    /// Under way: the comet goes round.
    Running,
    /// Parked on its owner: amber, still.
    Asking,
    /// Being stopped: paler, the comet still going.
    Stopping,
}

/// The mark of something under way (a plan, a routine's run): its progress
/// ring, `done` of `total` steps as an arc (none for a run without steps,
/// which leaves the comet circling alone). Drawn in the text's ink, no
/// accent: colour is kept for what needs the owner.
pub(super) fn ring_mark(
    state: RingState,
    (done, total): (usize, usize),
    ticker: gpui::EntityId,
    theme: &Theme,
) -> AnyElement {
    use crate::kit::loaders::{progress_ring, still_ring};
    use crate::kit::progress_ring::ProgressRing;
    let ink = theme.text.opacity(0.82);
    match state {
        RingState::Waiting => {
            still_ring(ProgressRing::new(0, total, ink, theme), RING).into_any_element()
        }
        RingState::Running => {
            progress_ring(ProgressRing::new(done, total, ink, theme), RING, ticker)
                .into_any_element()
        }
        // Amber all the way round, so it shows with no step done yet.
        RingState::Asking => still_ring(
            ProgressRing {
                track: theme.warning.opacity(0.3),
                ..ProgressRing::new(done, total, theme.warning, theme)
            },
            RING,
        )
        .into_any_element(),
        RingState::Stopping => progress_ring(
            ProgressRing::new(done, total, theme.text_muted.opacity(0.7), theme),
            RING,
            ticker,
        )
        .into_any_element(),
    }
}

/// A work item's mark: its progress ring while it runs ([`ring_mark`]),
/// then how it ended. Single-task `Delegate` items omit a 0/1 step arc and
/// spin cleanly as an indeterminate ring.
pub(super) fn work_mark(work: &BotWork, ticker: gpui::EntityId, theme: &Theme) -> AnyElement {
    let progress = if work.is_delegate() {
        (0, 0)
    } else {
        work.progress()
    };
    let glyph_mark = |path, color| {
        icon(path)
            .size(px(12.0))
            .text_color(color)
            .into_any_element()
    };
    match plan_phase(work) {
        PlanPhase::Starting => ring_mark(RingState::Waiting, progress, ticker, theme),
        // Any step asking (steps can run side by side): amber.
        PlanPhase::Running if work.steps.iter().any(|s| s.state == StepState::Asking) => {
            ring_mark(RingState::Asking, progress, ticker, theme)
        }
        PlanPhase::Running => ring_mark(RingState::Running, progress, ticker, theme),
        PlanPhase::Stopping => ring_mark(RingState::Stopping, progress, ticker, theme),
        PlanPhase::Awaiting => glyph_mark(icons::CHECKLIST, theme.warning),
        PlanPhase::Done => glyph_mark(icons::CHECK, theme.success),
        PlanPhase::Failed => glyph_mark(icons::CLOSE_CIRCLE, theme.danger),
        PlanPhase::Stopped | PlanPhase::Cancelled | PlanPhase::Cancelling => div()
            .size(px(8.0))
            .rounded(px(2.0))
            .bg(theme.text_faint)
            .into_any_element(),
    }
}

/// How an item stands, at the left of its page's bar: its mark and a word
/// in its tone. The caller adds what a hover shows.
pub(super) fn header_status(
    key: impl Into<SharedString>,
    mark: AnyElement,
    word: impl Into<SharedString>,
    tone: gpui::Hsla,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(key.into())
        .min_w_0()
        .h(px(28.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .child(
            div()
                .flex_none()
                .size(px(16.0))
                .flex()
                .items_center()
                .justify_center()
                .child(mark),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(tone)
                .child(word.into()),
        )
}

/// A page's title under its bar. The caller adds what a hover shows.
pub(super) fn header_title(
    key: impl Into<SharedString>,
    title: &str,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(key.into())
        .mt(px(8.0))
        .text_size(px(16.0))
        .line_height(px(22.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.text)
        .line_clamp(3)
        .child(SharedString::from(title.to_string()))
}

/// The header of a page that is run and controlled (a work item, a
/// routine): a bar at the very top with how it stands at the left and every
/// control at the right, its title, and at most one quiet line under it for
/// what nothing else on the page says.
pub(super) fn item_header(
    status: impl IntoElement,
    controls: Vec<AnyElement>,
    title: impl IntoElement,
    line: Option<AnyElement>,
    theme: &Theme,
) -> AnyElement {
    div()
        .pt(px(10.0))
        .pb(px(12.0))
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(div().flex_1().min_w_0().flex().child(status))
                .children(controls),
        )
        .child(title)
        .children(line.map(|line| {
            div()
                .mt(px(3.0))
                .min_w_0()
                .flex()
                .flex_row()
                .text_size(px(11.5))
                .text_color(theme.text_muted)
                .child(line)
        }))
        .into_any_element()
}

/// A session's status mark, with a quiet dot where the sidebar shows none.
pub(super) fn session_mark(
    status: ChatIndicator,
    ticker: gpui::EntityId,
    theme: &Theme,
) -> AnyElement {
    super::super::render::status_mark(status, ticker, theme).unwrap_or_else(|| {
        div()
            .flex_none()
            .size(px(5.0))
            .rounded_full()
            .bg(if status == ChatIndicator::Errored {
                theme.danger
            } else {
                theme.text_faint.opacity(0.6)
            })
            .into_any_element()
    })
}

/// A square icon button (the chat header's bot actions): a hover wash and a
/// tooltip.
pub(super) fn icon_button(
    key: impl Into<SharedString>,
    path: &'static str,
    tip: impl Into<SharedString>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let tip: SharedString = tip.into();
    let key: SharedString = key.into();
    let key = &key;
    div()
        .id(key.clone())
        .flex_none()
        .size(px(28.0))
        .rounded(px(8.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(motion::hover_blend(
            key,
            crate::kit::theme::wash(0.0),
            crate::kit::theme::wash(0.14),
        ))
        .on_hover(motion::hover_listener(key))
        .tooltip(move |_, cx| {
            cx.new(|_| super::super::session::FindTooltip(tip.clone()))
                .into()
        })
        .child(icon(path).size(px(14.0)).text_color(motion::hover_blend(
            key,
            theme.text_muted.opacity(0.8),
            theme.text,
        )))
}

/// A project as a step names it: glyph, tint, name and device; `local`
/// while it is on this device (or no one knows which this is).
pub(super) struct ProjectLabel {
    pub glyph: &'static str,
    pub tint: gpui::Hsla,
    pub name: String,
    pub device: String,
    pub local: bool,
}

impl ProjectLabel {
    /// The project in a few words beside a step: its name, and its device
    /// only when that is another machine.
    pub(super) fn short(&self) -> String {
        if self.local {
            self.name.clone()
        } else {
            format!("{} · {}", self.name, self.device)
        }
    }
}

pub(super) fn project_label(
    state: &crate::state::AppState,
    space_id: &str,
    theme: &Theme,
) -> Option<ProjectLabel> {
    let space = state.space_row(space_id)?;
    Some(ProjectLabel {
        glyph: crate::appearance::space_style::space_icon(space.icon.as_deref()),
        tint: crate::appearance::space_style::space_color(space.color.as_deref(), theme)
            .unwrap_or(theme.text_muted),
        name: space.display_name().to_string(),
        device: state
            .device_name(&space.device_id)
            .unwrap_or("Unknown device")
            .to_string(),
        local: state
            .local_device_id
            .as_deref()
            .is_none_or(|local| local == space.device_id),
    })
}

/// A status as a fact's value: its mark, then its words in its colour.
pub(super) fn status_value(
    mark: AnyElement,
    text: impl Into<SharedString>,
    color: gpui::Hsla,
) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(div().flex_none().child(mark))
        .child(div().min_w_0().text_color(color).child(text.into()))
}

/// A mark for a status line: a glyph at the facts' size.
pub(super) fn status_glyph(path: &'static str, color: gpui::Hsla) -> AnyElement {
    icon(path)
        .size(px(12.0))
        .text_color(color)
        .into_any_element()
}

/// How a decision ended, as a status value: a check when it went through.
pub(super) fn outcome_value(text: &str, ok: bool, theme: &Theme) -> gpui::Div {
    let (path, color) = if ok {
        (icons::CHECK, theme.success)
    } else {
        (icons::CLOSE_CIRCLE, theme.text_muted)
    };
    status_value(status_glyph(path, color), text.to_string(), theme.text)
}

/// A long fact (a request, a prompt, a result): the text an agent or the
/// owner wrote, read as plain text, justified like the panel's prose.
pub(super) fn text_value(text: &str) -> crate::markdown::justified::JustifiedText {
    crate::markdown::justified::JustifiedText::new(plain_markdown(text), None)
}

impl Shell {
    /// The open panel item's own buttons, drawn in the panel header before
    /// its close button (icon buttons: edit, delete, open its session…).
    pub(super) fn set_panel_actions(&mut self, buttons: Vec<AnyElement>) {
        if buttons.is_empty() {
            return;
        }
        self.board.panel_actions = Some(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .children(buttons)
                .into_any_element(),
        );
    }

    /// The session context following `chat_id` for the panel, made on first
    /// use (with the read-only transcript when `transcript`).
    pub(super) fn peek(
        &mut self,
        chat_id: &str,
        transcript: bool,
        cx: &mut Context<Self>,
    ) -> Entity<crate::state::AppState> {
        if !self.board.peeks.contains_key(chat_id) {
            let state = crate::state::AppState::new_session_context(
                &self.state,
                Some(chat_id.to_string()),
                cx,
            );
            let observe = cx.observe(&state, |_, _, cx| cx.notify());
            self.board.peeks.insert(
                chat_id.to_string(),
                Peek {
                    state,
                    transcript: None,
                    _observe: observe,
                },
            );
        }
        let peek = self
            .board
            .peeks
            .get_mut(chat_id)
            .expect("peek was just made");
        let state = peek.state.clone();
        if transcript && peek.transcript.is_none() {
            let view = cx.new(|cx| Transcript::for_side_chat(state.clone(), cx));
            peek.transcript = Some(view);
        }
        state
    }

    /// The Stop button of a running work item: the first click arms it, a
    /// second within [`STOP_ARM_MS`] stops the work and its sessions.
    pub(super) fn stop_button(
        &self,
        key: &str,
        work_id: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let armed = self.board.stop_armed.as_deref() == Some(work_id);
        let work_id = work_id.to_string();
        div()
            .id(SharedString::from(key.to_string()))
            .flex_none()
            .tooltip(|_, cx| {
                cx.new(|_| {
                    super::super::session::FindTooltip(
                        "Stop the work and every session it started".into(),
                    )
                })
                .into()
            })
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(7.0))
            .cursor_pointer()
            .text_size(px(13.0))
            .when(armed, |el| {
                el.bg(theme.danger.opacity(0.12)).text_color(theme.danger)
            })
            .when(!armed, |el| {
                el.text_color(motion::hover_blend(key, theme.text_muted, theme.text))
                    .bg(motion::hover_blend(
                        key,
                        crate::kit::theme::wash(0.0),
                        crate::kit::theme::ink(0.06),
                    ))
            })
            .on_hover(motion::hover_listener(key.to_string()))
            .on_click(cx.listener(move |this, _, _, cx| this.arm_or_stop(work_id.clone(), cx)))
            .child(div().size(px(8.0)).rounded(px(2.0)).bg(if armed {
                theme.danger
            } else {
                theme.text_muted
            }))
            .child(SharedString::from(if armed { "Stop it?" } else { "Stop" }))
    }

    fn arm_or_stop(&mut self, work_id: String, cx: &mut Context<Self>) {
        if self.board.stop_armed.as_deref() == Some(work_id.as_str()) {
            self.board.stop_armed = None;
            self.board.stop_disarm = None;
            self.mutate(
                serde_json::json!({ "op": "stopBotWork", "workId": work_id }),
                cx,
            );
            cx.notify();
            return;
        }
        self.board.stop_armed = Some(work_id.clone());
        self.board.stop_disarm = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(STOP_ARM_MS))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.board.stop_armed.as_deref() == Some(work_id.as_str()) {
                    this.board.stop_armed = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
}

/// A section heading on a panel page (Request, Plan, Sessions…): small
/// caps, its content below; a row, so a section can add a note on the
/// right. `first` takes less air above it.
pub(super) fn section_head(label: &str, first: bool, theme: &Theme) -> gpui::Div {
    div()
        .px(px(8.0))
        .pt(px(if first { 4.0 } else { 14.0 }))
        .pb(px(8.0))
        .min_h(px(20.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .flex_none()
                .text_size(px(11.0))
                .line_height(px(14.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.text_muted)
                .child(SharedString::from(label.to_uppercase())),
        )
}

/// A section heading's note on its right (a count, a place).
pub(super) fn head_note(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(px(11.0))
        .text_color(theme.text_muted.opacity(0.85))
        .child(text.into())
}

/// The hairline that closes one section of a panel page before the next.
pub(super) fn section_rule() -> gpui::Div {
    div()
        .mx(px(8.0))
        .mt(px(16.0))
        .h(px(1.0))
        .bg(crate::kit::theme::hairline(0.08))
}

/// A row of a panel list that washes on hover: rounded, its content in a
/// line. Rows sit 2px in from the section's edge, so text inside meets
/// the headings' 8px.
pub(super) fn hover_row(key: &str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(key.to_string()))
        .mx(px(2.0))
        .px(px(6.0))
        .py(px(7.0))
        .rounded(px(10.0))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(12.0))
        .bg(motion::hover_blend(
            key,
            crate::kit::theme::wash(0.0),
            crate::kit::theme::wash(0.04),
        ))
        .on_hover(motion::hover_listener(key.to_string()))
}

/// The arrow at the end of a row that opens something: it fades in and
/// slides in from the left while `key` is hovered.
pub(super) fn arrow_in(key: &str, theme: &Theme) -> gpui::Div {
    let t = motion::hover_t(key);
    div().flex_none().ml(px(-4.0 * (1.0 - t))).child(
        icon(icons::ALT_ARROW_RIGHT)
            .size(px(10.0))
            .text_color(theme.text_faint.opacity(t)),
    )
}

/// A session's state in a word, beside its row; none while it sits idle.
pub(super) fn session_word(
    status: ChatIndicator,
    theme: &Theme,
) -> Option<(&'static str, gpui::Hsla)> {
    match status {
        ChatIndicator::Working => Some(("Working", theme.text_muted)),
        ChatIndicator::AwaitingInput => Some(("Needs input", theme.warning)),
        ChatIndicator::Errored => Some(("Failed", theme.danger)),
        ChatIndicator::Completed => Some(("Done", theme.text_faint)),
        ChatIndicator::Idle => None,
    }
}

impl Shell {
    /// A Copy button that copies `text`, then says Copied for a moment.
    /// `reveal` (0..1) is how shown it is at rest: a row's hover, so it
    /// appears with its row; it stays shown while it says Copied.
    pub(super) fn copy_button(
        &self,
        key: String,
        text: String,
        reveal: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let copied = self.board.copied.as_deref() == Some(key.as_str());
        let ink = if copied {
            theme.success
        } else {
            motion::hover_blend(&key, theme.text_muted, theme.text)
        };
        let id = key.clone();
        div()
            .id(SharedString::from(key.clone()))
            .flex_none()
            .h(px(20.0))
            .px(px(6.0))
            .rounded(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .cursor_pointer()
            .opacity(if copied { 1.0 } else { reveal })
            .bg(motion::hover_blend(
                &key,
                crate::kit::theme::wash(0.0),
                crate::kit::theme::wash(0.08),
            ))
            .on_hover(motion::hover_listener(key.clone()))
            .on_click(
                cx.listener(move |this, _, _, cx| this.copy_text(id.clone(), text.clone(), cx)),
            )
            .text_size(px(11.0))
            .text_color(ink)
            .child(
                icon(if copied { icons::CHECK } else { icons::COPY })
                    .size(px(11.0))
                    .text_color(ink),
            )
            .child(if copied { "Copied" } else { "Copy" })
    }

    /// A page reached from another panel (a connection from Network):
    /// a back arrow in its icon's place, returning to `to`.
    pub(super) fn set_panel_back(
        &mut self,
        key: &'static str,
        tip: &'static str,
        to: PanelItem,
        cx: &mut Context<Self>,
    ) {
        let theme = Theme::of(cx).clone();
        self.board.panel_mark = Some(
            div()
                .id(key)
                .flex_none()
                .size(px(30.0))
                .rounded(px(8.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .bg(motion::hover_blend(
                    key,
                    crate::kit::theme::ink(0.06),
                    crate::kit::theme::ink(0.11),
                ))
                .on_hover(motion::hover_listener(key))
                .tooltip(move |_, cx| {
                    cx.new(|_| super::super::session::FindTooltip(tip.into()))
                        .into()
                })
                .on_click(cx.listener(move |this, _, _, cx| this.open_panel(to.clone(), cx)))
                .child(
                    icon(icons::ARROW_LEFT)
                        .size(px(15.0))
                        .text_color(motion::hover_blend(key, theme.text_muted, theme.text)),
                )
                .into_any_element(),
        );
    }

    /// Put `text` on the clipboard; the button `key` says Copied for a
    /// moment.
    pub(super) fn copy_text(&mut self, key: String, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.board.copied = Some(key.clone());
        self.board.copied_reset = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.board.copied.as_deref() == Some(key.as_str()) {
                    this.board.copied = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_reads_plainly() {
        assert_eq!(
            plain_markdown(
                "Fixed in [Fix rounding](cypher://session/c1); ran `make test` **twice**.\n\nSee [x]"
            ),
            "Fixed in Fix rounding; ran make test twice.\n\nSee [x]"
        );
        assert_eq!(
            plain_markdown("## Result\n| Tests | Result |\n|---|:--:|\n| 2 | OK |"),
            "Result\nTests · Result\n2 · OK"
        );
    }
}
