//! **Needs you** (§13.1): everything in a workspace that waits on its
//! owner, in one place. The sidebar card lists the items, most pressing
//! first, in the amber the sidebar gives a session awaiting input (a
//! permission request's glyph is its card header's icon, in neutral ink); its rows
//! and the pill over the chat's composer open the one page that answers
//! them.
//!
//! The page stacks a card per item, each naming where it comes from and
//! answered in place: the workspace's own question (answered in its chat),
//! an action or a plan to approve, a permission prompt or a question from
//! a session the workspace runs (a plan's worker, a routine), and an
//! answer to review before it is sent. Decisions only: a failed routine is
//! state, marked on its routine, and a held memory write asks in the chat
//! that made it.
//!
//! A decision is one owner field on a record (a `Mutate`) or an answer
//! queued on the asking session, so every count follows wherever it was
//! made, and a decided card leaves the page.

use super::board::{card_corner, card_glyph};
use super::items::ago;
use super::panel::{PanelHead, PanelItem};
use super::*;
use crate::command_outcome::{AnswerOutcome, Outcome, answer_outcome};
use crate::composer::permission_card::{self, FactKind, OptionRole};
use crate::composer::permission_draw::{self, NEEDS_SIZES};
use crate::kit::theme::MonoStyled;
use cypher_proto::{NeedsYou, UserInputQuestion};

mod goal;
mod question;
pub(in crate::shell) use goal::CardGoal;
pub(in crate::shell) use question::CardQuestion;

/// Rows the card shows before "N more". More than the other cards' short
/// lists: every one of these waits on the owner.
const CARD_ROWS: usize = 5;

/// The lines of a tool's input or a change a permission card shows before
/// it says how many more there are.
const BLOCK_LINES: usize = 14;

/// The gap between the page's cards (the gap between the chat and the
/// panel) and a card's own padding.
const CARD_GAP: f32 = 8.0;
const CARD_PAD: f32 = 14.0;
/// How far a card's shadow reaches past its sides.
const SHADOW_ROOM: f32 = 4.0;

/// The gap between a card's buttons, a text button's side padding, and an
/// icon button's side.
const BUTTON_GAP: f32 = 6.0;
const BUTTON_PAD: f32 = 12.0;
const ICON_BUTTON: f32 = 28.0;

/// The key of the workspace's own question among the items.
const CHAT_KEY: &str = "chat";

/// How long the Needs you page waits, empty after the owner answered a
/// question on it, for that session's next stage before it counts as done
/// (the iPhone's `NeedsFollowUp.grace` is the same). A stage opens as soon
/// as the answer lands; this only has to cover a sync's round trip.
pub(super) const FOLLOW_UP_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// An answered question's grace ([`Shell::close_needs_when_done`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct FollowUp {
    /// Since when the page has been empty after the answer; `None` while
    /// something is on it.
    pub empty_since: Option<std::time::Instant>,
}

/// Whether an answered question's grace still holds the page open: empty
/// since `empty_since` (`None`: not empty yet, so nothing to wait out), and
/// [`FOLLOW_UP_GRACE`] not yet over at `now`. Pure.
pub(super) fn follow_up_holds(
    empty_since: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    empty_since.is_some_and(|since| now.saturating_duration_since(since) < FOLLOW_UP_GRACE)
}

/// What a Needs you item is, with what its card draws.
enum NeedKind {
    /// An open topic's own question, waiting in its chat.
    Chat {
        chat_id: String,
        preview: String,
    },
    Plan {
        work_id: String,
        sub: String,
        summary: Option<String>,
    },
    Approval {
        id: String,
        reason: String,
    },
    /// A session the workspace runs is asking. `chat_id` is the chat that
    /// asks (the session, or a subagent's child chat under it): the card
    /// reads and answers its question there.
    Asking {
        chat_id: String,
    },
    /// A session the workspace runs has a blocked goal (its row's ask,
    /// [`cypher_proto::SessionAsk::for_goal`]): the card settles it with the
    /// goal strip's actions.
    Goal {
        chat_id: String,
        request_id: String,
        ask: cypher_proto::GoalAsk,
    },
    Review {
        id: String,
    },
    /// A receive-only device asks for the key (Allow / Not now).
    DeviceKey {
        device_id: String,
    },
}

/// One Needs you item as the card's row and the page's card draw it.
struct NeedItem {
    /// Stable across frames: the row's and the card's key.
    key: String,
    glyph: &'static str,
    /// The glyph in neutral ink: a permission request's tone icon, as its
    /// card header draws it. Every other item has the board's amber.
    neutral: bool,
    /// What is asked, in a line.
    title: String,
    /// Where it comes from: "Fix invoice rounding › Migrate tables".
    source: String,
    /// Originating topic context (subtle 8 px palette dot + topic title).
    topic: cypher_proto::NeedsYouTopicContext,
    at: Option<chrono::DateTime<Utc>>,
    /// Its host device is offline: the question waits for it.
    waiting: bool,
    kind: NeedKind,
}

impl NeedItem {
    /// The glyph's ink: neutral for a permission request, else amber.
    fn ink(&self, theme: &Theme) -> gpui::Hsla {
        if self.neutral {
            theme.text_muted
        } else {
            theme.warning
        }
    }
}

/// "Plan · 4 steps · web-api · Studio": the place when every step shares it.
pub(super) fn plan_line(state: &crate::state::AppState, work: &cypher_proto::BotWork) -> String {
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
    let common = places
        .first()
        .cloned()
        .flatten()
        .filter(|first| places.iter().all(|p| p.as_deref() == Some(first.as_str())));
    let workspace_limit = state
        .bots
        .iter()
        .find(|b| b.id == work.bot_id)
        .map_or(240, |b| b.plans.time_limit_minutes());
    work.card_subtitle(
        common.as_deref(),
        crate::transcript::bot_plan::own_limit(work, workspace_limit),
    )
}

/// Who a session the workspace runs belongs to, for its card's source: the
/// plan that started it or the routine it runs for.
fn session_owner(state: &crate::state::AppState, chat: &cypher_proto::Chat) -> Option<String> {
    let records = &state.bot_records;
    if let Some((work, _)) = records.started_by(&chat.id) {
        return Some(transcript::single_line(&work.title));
    }
    let routine_id = match chat.bot.as_ref().map(|marker| &marker.thread) {
        Some(
            cypher_proto::BotThread::Routine { routine_id }
            | cypher_proto::BotThread::RoutineSession { routine_id },
        ) => routine_id,
        _ => return None,
    };
    records
        .routines
        .iter()
        .find(|r| &r.id == routine_id)
        .map(|r| format!("{} · routine", transcript::single_line(&r.name)))
}

fn need_items(state: &crate::state::AppState, bot: &Bot, needs: Vec<Need>) -> Vec<NeedItem> {
    let records = &state.bot_records;
    let name = transcript::single_line(&bot.name);
    let now = Utc::now();
    let tree = state.chat_tree();
    let aggregated =
        cypher_proto::aggregated_needs_you(records, &bot.id, Some(&bot.chat_id), |chat_id| {
            super::chat_asking(state, &tree, chat_id, now)
        });
    let topic_for = |kind: &Need| -> cypher_proto::NeedsYouTopicContext {
        let target = match kind {
            Need::Chat => Some(cypher_proto::AggregatedNeedsYouKind::TopicAsking {
                chat_id: bot.chat_id.clone(),
            }),
            Need::TopicChat(chat_id) => Some(cypher_proto::AggregatedNeedsYouKind::TopicAsking {
                chat_id: chat_id.clone(),
            }),
            Need::Record(NeedsYou::Approval(id)) => {
                Some(cypher_proto::AggregatedNeedsYouKind::Approval {
                    approval_id: id.clone(),
                })
            }
            Need::Record(NeedsYou::Asking { chat_id, work_id }) => {
                Some(cypher_proto::AggregatedNeedsYouKind::Asking {
                    chat_id: chat_id.clone(),
                    work_id: work_id.clone(),
                })
            }
            Need::Record(NeedsYou::Plan(id)) => Some(cypher_proto::AggregatedNeedsYouKind::Plan {
                work_id: id.clone(),
            }),
            Need::Record(NeedsYou::Review(id)) => {
                Some(cypher_proto::AggregatedNeedsYouKind::Review {
                    exchange_id: id.clone(),
                })
            }
            Need::DeviceKey(_) => None,
        };
        target
            .and_then(|want| aggregated.iter().find(|entry| entry.item == want))
            .map(|entry| entry.topic.clone())
            .unwrap_or_default()
    };
    needs
        .into_iter()
        .filter_map(|need| {
            let topic = topic_for(&need);
            match need {
                Need::Chat | Need::TopicChat(_) => {
                    let chat_id = match need {
                        Need::TopicChat(id) => id,
                        _ => bot.chat_id.clone(),
                    };
                    let chat = state.chats.iter().find(|c| c.id == chat_id)?;
                    let key = if chat_id == bot.chat_id {
                        CHAT_KEY.to_string()
                    } else {
                        format!("topic-chat-{chat_id}")
                    };
                    let preview = chat
                        .last_message_preview
                        .as_deref()
                        .map(transcript::single_line)
                        .unwrap_or_default();
                    let title = if !preview.is_empty() {
                        preview.clone()
                    } else {
                        format!("{name} asked you something")
                    };
                    Some(NeedItem {
                        key,
                        glyph: icons::CHAT_ROUND_LINE,
                        neutral: false,
                        title,
                        source: topic.topic_title.clone().unwrap_or_else(|| name.clone()),
                        topic,
                        at: chat.last_message_at,
                        waiting: false,
                        kind: NeedKind::Chat { chat_id, preview },
                    })
                }
                Need::Record(NeedsYou::Plan(id)) => {
                    let work = records.work.iter().find(|w| w.id == id)?;
                    Some(NeedItem {
                        key: format!("plan-{id}"),
                        glyph: icons::CHECKLIST,
                        neutral: false,
                        title: transcript::single_line(&work.title),
                        source: "Plan to approve".into(),
                        topic,
                        at: Some(super::items::at(work.created_at)),
                        waiting: false,
                        kind: NeedKind::Plan {
                            sub: plan_line(state, work),
                            summary: work
                                .summary
                                .as_deref()
                                .map(transcript::single_line)
                                .filter(|s| !s.is_empty()),
                            work_id: id,
                        },
                    })
                }
                Need::Record(NeedsYou::Approval(id)) => {
                    let approval = records.approvals.iter().find(|a| a.id == id)?;
                    let from = approval
                        .work_id
                        .as_deref()
                        .and_then(|id| records.work.iter().find(|w| w.id == id))
                        .map(|w| transcript::single_line(&w.title))
                        .unwrap_or_else(|| name.clone());
                    Some(NeedItem {
                        key: format!("approval-{id}"),
                        glyph: icons::SHIELD_CHECK,
                        neutral: false,
                        title: transcript::single_line(&approval.action),
                        source: from,
                        topic,
                        at: Some(super::items::at(approval.created_at)),
                        waiting: false,
                        kind: NeedKind::Approval {
                            reason: approval.reason.clone(),
                            id,
                        },
                    })
                }
                Need::Record(NeedsYou::Asking { chat_id, .. }) => {
                    let chat = state.chats.iter().find(|c| c.id == chat_id)?;
                    // Where the question is open: the session or a child chat
                    // under it; offline when its device is.
                    let question = state.plan_question(&chat_id, now);
                    let waiting = question.as_ref().is_some_and(|q| q.offline);
                    let asker = question.map_or_else(|| chat_id.clone(), |q| q.chat_id);
                    let title =
                        transcript::single_line(chat.title.as_deref().unwrap_or("New session"));
                    let project = chat
                        .space_id
                        .as_deref()
                        .and_then(|id| state.space_row(id))
                        .map(|s| s.display_name().to_string());
                    // The owner, then the session (a routine's own thread is
                    // named like its routine: once is enough), else its project.
                    let source = match (session_owner(state, chat), project) {
                        (Some(owner), _) if chat.is_bot() => owner,
                        (Some(owner), _) => format!("{owner} › {title}"),
                        (None, Some(project)) => format!("{title} · {project}"),
                        (None, None) => title.clone(),
                    };
                    // What the asker waits on: a question, or its blocked goal.
                    let ask = state
                        .session_for(&asker)
                        .and_then(|session| session.asking.as_ref());
                    let goal =
                        ask.and_then(|ask| Some((ask.request_id.clone(), ask.goal.clone()?)));
                    // A permission prompt: its card header's icon, in neutral ink,
                    // by the shared tone rule (the session row's `tone`).
                    let permission = ask
                        .filter(|ask| ask.permission.is_some() && ask.goal.is_none())
                        .map(|ask| ask.tone.unwrap_or_default());
                    let (glyph, kind) = match goal {
                        Some((request_id, ask)) => (
                            icons::FLAG,
                            NeedKind::Goal {
                                chat_id: asker,
                                request_id,
                                ask,
                            },
                        ),
                        None => (
                            permission.map_or(icons::QUESTION_CIRCLE, permission_draw::tone_icon),
                            NeedKind::Asking { chat_id: asker },
                        ),
                    };
                    Some(NeedItem {
                        key: format!("ask-{chat_id}"),
                        glyph,
                        neutral: permission.is_some(),
                        title,
                        source,
                        topic,
                        at: chat.last_message_at,
                        waiting,
                        kind,
                    })
                }
                Need::Record(NeedsYou::Review(id)) => {
                    let exchange = records.exchanges.iter().find(|e| e.id == id)?;
                    let peer = records
                        .connections
                        .iter()
                        .find(|c| c.id == exchange.connection_id)
                        .map(|c| c.peer.name.clone())
                        .unwrap_or_else(|| "a connected workspace".into());
                    Some(NeedItem {
                        key: format!("review-{id}"),
                        glyph: super::items::REVIEW_GLYPH,
                        neutral: false,
                        title: transcript::single_line(&exchange.question),
                        source: format!("Answer to {peer}, to review"),
                        topic,
                        at: Some(super::items::at(exchange.asked_at)),
                        waiting: false,
                        kind: NeedKind::Review { id },
                    })
                }
                Need::DeviceKey(device_id) => {
                    let device = state
                        .encryption
                        .as_ref()?
                        .devices
                        .iter()
                        .find(|d| d.device_id == device_id)?;
                    Some(NeedItem {
                        key: format!("device-key-{device_id}"),
                        glyph: icons::LOCK,
                        neutral: false,
                        title: crate::encryption::device_key_title(device),
                        source: "Encryption".into(),
                        topic,
                        at: device
                            .seen_at
                            .and_then(|at| chrono::DateTime::from_timestamp_millis(at as i64)),
                        waiting: false,
                        kind: NeedKind::DeviceKey { device_id },
                    })
                }
            }
        })
        .collect()
}

/// What a question asks, as its card says it: the prompt's headline and
/// the context under it.
/// What a question card is titled by: a permission card's consequence
/// (design §6.1); a permission prompt without one, its parsed question; else
/// the question.
fn asking_headline(question: &UserInputQuestion) -> String {
    if let Some(card) = question.permission.as_ref().and_then(|p| p.card.as_ref()) {
        return permission_card::plain(&permission_card::card_view(card).title);
    }
    let prompt = question_text(question);
    match permission_card::parse(question, &prompt) {
        Some(request) => request.question,
        None => prompt,
    }
}

fn question_text(question: &UserInputQuestion) -> String {
    if question.question.trim().is_empty() {
        question.header.clone()
    } else {
        question.question.clone()
    }
}

/// The click that answers a session's question with one of its options.
fn answer_click(
    chat_id: String,
    request_id: String,
    question_id: String,
    label: String,
    cx: &mut Context<Shell>,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static + use<> {
    let shell = cx.weak_entity();
    move |_, _, cx| {
        let answers = vec![cypher_proto::UserInputAnswer {
            question_id: question_id.clone(),
            labels: vec![label.clone()],
        }];
        shell
            .update(cx, |this, cx| {
                this.answer_session(chat_id.clone(), request_id.clone(), answers, cx)
            })
            .ok();
    }
}

/// A card's quiet button (Reject, Deny, Details): text that washes on hover.
fn quiet_button(key: &str, label: &str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    popover::btn_ghost(theme, label, key.to_string())
        .id(SharedString::from(key.to_string()))
        .flex_none()
        .py(px(5.0))
}

/// A card's outlined button (a broader approval, an answer to pick).
fn outline_button(key: &str, label: &str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    outline_frame(key, theme).child(SharedString::from(label.to_string()))
}

/// An outlined button with nothing in it yet.
fn outline_frame(key: &str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(key.to_string()))
        .flex_none()
        .max_w_full()
        .px(px(12.0))
        .py(px(5.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.border)
        .text_size(px(13.0))
        .text_color(theme.text)
        .cursor_pointer()
        .bg(motion::hover_blend(
            key,
            crate::kit::theme::ink(0.02),
            crate::kit::theme::ink(0.07),
        ))
        .on_hover(motion::hover_listener(key.to_string()))
}

/// A card's filled button: the decision it most likely wants.
fn primary_button(key: &str, label: &str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    popover::btn_primary(theme, label)
        .id(SharedString::from(key.to_string()))
        .flex_none()
        .py(px(5.0))
}

/// The row a card's buttons sit in, at its foot under a hairline: at the
/// right, wrapping.
fn card_actions() -> gpui::Div {
    div()
        .mt(px(12.0))
        .pt(px(10.0))
        .border_t_1()
        .border_color(crate::kit::theme::hairline(0.07))
        .flex()
        .flex_row()
        .flex_wrap()
        .justify_end()
        .items_center()
        .gap(px(BUTTON_GAP))
}

/// A label's width in a card's button.
fn label_width(label: &str, weight: gpui::FontWeight, theme: &Theme, window: &Window) -> f32 {
    let run = gpui::TextRun {
        len: label.len(),
        font: gpui::Font {
            weight,
            ..gpui::font(theme.font_sans.clone())
        },
        color: theme.text,
        background_color: None,
        underline: None,
        strikethrough: None,
        font_size: None,
    };
    let line = window.text_system().shape_line(
        SharedString::from(label.to_string()),
        px(13.0),
        &[run],
        None,
    );
    f32::from(line.width).ceil()
}

/// Which of a permission prompt's options draw as icons so that all of them
/// share one line `room` wide: none while their labels fit, then the
/// refusals, then the broader approvals from the broadest in. The narrowest
/// approval always keeps its label. `widths` are the buttons with labels.
fn folded_options(roles: &[OptionRole], widths: &[f32], room: f32) -> Vec<bool> {
    let mut folded = vec![false; roles.len()];
    let fits = |folded: &[bool]| {
        let buttons: f32 = folded
            .iter()
            .zip(widths)
            .map(|(folded, width)| if *folded { ICON_BUTTON } else { *width })
            .sum();
        // The buttons and the space that parts refusals from approvals.
        buttons + BUTTON_GAP * roles.len() as f32 <= room
    };
    if fits(&folded) {
        return folded;
    }
    for (ix, role) in roles.iter().enumerate() {
        folded[ix] = matches!(role, OptionRole::Deny | OptionRole::Stop);
    }
    // The extension lists approvals from the narrowest out.
    for ix in (0..roles.len()).rev() {
        if fits(&folded) {
            break;
        }
        folded[ix] |= roles[ix] == OptionRole::Secondary;
    }
    folded
}

/// The glyph a folded approval draws: what it lasts for.
fn approval_glyph(label: &str) -> &'static str {
    if label.starts_with("Always") {
        icons::SHIELD_CHECK
    } else if label.ends_with("this chat") {
        icons::CHAT_ROUND_LINE
    } else {
        icons::CHECK
    }
}

/// A permission option folded to its icon, its label in the tooltip: a
/// cross for Deny, the stop square for Deny and stop, an outlined glyph for
/// a broader approval.
fn icon_option(
    key: &str,
    label: &str,
    role: OptionRole,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let tip = SharedString::from(label.to_string());
    let base = div()
        .id(SharedString::from(key.to_string()))
        .flex_none()
        .size(px(ICON_BUTTON))
        .rounded(px(8.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .on_hover(motion::hover_listener(key.to_string()))
        .tooltip(move |_, cx| {
            cx.new(|_| super::super::session::FindTooltip(tip.clone()))
                .into()
        });
    // A refusal's label is bare text; alone, its icon needs a plate to read
    // as a button.
    match role {
        OptionRole::Stop => base
            .bg(motion::hover_blend(
                key,
                theme.danger.opacity(0.08),
                theme.danger.opacity(0.16),
            ))
            .child(div().size(px(9.0)).rounded(px(2.0)).bg(theme.danger)),
        OptionRole::Deny => base
            .bg(motion::hover_blend(
                key,
                crate::kit::theme::ink(0.045),
                crate::kit::theme::ink(0.09),
            ))
            .child(
                icon(icons::CLOSE)
                    .size(px(12.0))
                    .text_color(motion::hover_blend(
                        key,
                        theme.text.opacity(0.7),
                        theme.text,
                    )),
            ),
        OptionRole::Secondary | OptionRole::Primary => base
            .border_1()
            .border_color(theme.border)
            .bg(motion::hover_blend(
                key,
                crate::kit::theme::ink(0.02),
                crate::kit::theme::ink(0.07),
            ))
            .child(
                icon(approval_glyph(label))
                    .size(px(14.0))
                    .text_color(theme.text.opacity(0.85)),
            ),
    }
}

/// A line of card copy under its title.
fn card_copy(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .mt(px(4.0))
        .text_size(px(12.5))
        .line_height(px(18.0))
        .text_color(theme.text.opacity(0.85))
        .child(text.into())
}

/// A quiet note in place of a card's buttons (an answer on its way).
/// A question whose session's device is offline: it stays open and is
/// answered once the device is back (docs/design/plan-asks.md).
const WAITING_FOR_DEVICE: &str = "Waiting for its device";

fn card_note(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .mt(px(8.0))
        .text_size(px(12.0))
        .text_color(theme.text_muted)
        .child(text.into())
}

/// The prompt of the question `request_id` names in a transcript, resolved
/// or not.
fn input_prompt(
    transcript: &[cypher_doc::SessionMessageEntry],
    request_id: &str,
) -> Option<String> {
    transcript.iter().rev().find_map(|entry| {
        entry.parts.iter().find_map(|part| match part {
            cypher_doc::MessagePart::Input {
                request_id: rid,
                questions,
                ..
            } if rid == request_id => questions.first().map(question_text),
            _ => None,
        })
    })
}

/// A question answered from a Needs you card: in which chat, and as which
/// `RespondInput` command (`None` until the queue call answers).
#[derive(Debug, Clone)]
pub(super) struct SentAnswer {
    chat_id: String,
    command_id: Option<String>,
}

impl Shell {
    fn current_need_items(&self, bot: &Bot, cx: &App) -> Vec<NeedItem> {
        let state = self.state.read(cx);
        need_items(state, bot, bot_needs(state, bot, Utc::now()))
    }

    /// Every workspace's Needs you items as (key, glyph, neutral ink), for
    /// tests.
    #[cfg(test)]
    pub(in crate::shell) fn needs_item_marks(&self, cx: &App) -> Vec<(String, &'static str, bool)> {
        self.state
            .read(cx)
            .bots
            .iter()
            .flat_map(|bot| self.current_need_items(bot, cx))
            .map(|item| (item.key, item.glyph, item.neutral))
            .collect()
    }

    /// How many items wait on the owner beside the focused topic chat of the
    /// workspace on the board: everything except the focused topic's own
    /// direct question, which already stands over its composer.
    pub(in crate::shell) fn board_needs_count(&self, cx: &App) -> usize {
        let focused = self.board_chat().map(str::to_string);
        let state = self.state.read(cx);
        current_bot(&state.bots, self.settings.botboard_bot.as_deref()).map_or(0, |bot| {
            let focused_chat = focused.as_deref().unwrap_or(bot.chat_id.as_str());
            bot_needs(state, bot, Utc::now())
                .iter()
                .filter(|need| match need {
                    Need::Chat => focused_chat != bot.chat_id,
                    Need::TopicChat(cid) => focused_chat != cid.as_str(),
                    _ => true,
                })
                .count()
        })
    }

    /// Allow a receive-only device the account key (its Needs you card):
    /// the engine writes its envelope, and the next encryption frame takes
    /// the card away.
    pub(in crate::shell) fn allow_device_key(&mut self, device_id: String, cx: &mut Context<Self>) {
        self.board.needs_decided = true;
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let state = self.state.downgrade();
        cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    cypher_rpc::methods::ALLOW_DEVICE_KEY,
                    serde_json::json!({ "deviceId": device_id }),
                )
                .await;
            match result.map(serde_json::from_value::<cypher_proto::EncryptionState>) {
                Ok(Ok(fresh)) => {
                    state
                        .update(cx, |state, cx| {
                            state.apply_encryption(fresh);
                            cx.notify();
                        })
                        .ok();
                }
                Ok(Err(_)) => {}
                Err(err) => {
                    this.update(cx, |this, cx| {
                        this.sidebar.notice = Some(format!("Allow failed: {err}").into());
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();
    }

    /// Decide a record's card on the page (a plan, an action): the
    /// decision is the record's, and its card leaves once it lands.
    pub(in crate::shell) fn decide_need(
        &mut self,
        params: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        self.board.needs_decided = true;
        self.board_mutate(params, cx);
    }

    /// Slide the panel shut once the owner has decided the Needs you page's
    /// last item: the page has nothing left to do. Runs on every main-state
    /// change, so it closes when the decision lands, not when it is sent
    /// (an item that fails or is replaced keeps the page open). The page
    /// emptied elsewhere, without a decision here, stays open.
    ///
    /// An answered question is not the page's last decision until its
    /// session has had [`FOLLOW_UP_GRACE`] to ask again: a question's next
    /// stage (a batch's next page, a comment, a typed answer) is a new
    /// request the session opens only once the answer lands, so for a
    /// moment the page is empty although more is on its way
    /// ([`follow_up_holds`]; the iPhone's Needs you page keeps the same
    /// grace, `NeedsFollowUp`).
    pub(in crate::shell) fn close_needs_when_done(&mut self, cx: &mut Context<Self>) {
        let watching = match self.board.panel.as_ref() {
            Some(PanelItem::NeedsYou) => Some(None),
            Some(PanelItem::Need(key)) => Some(Some(key.clone())),
            _ => None,
        };
        let Some(single_key) = watching.filter(|_| self.board.needs_decided) else {
            return;
        };
        let done = match single_key.as_deref() {
            Some(key) => {
                let state = self.state.read(cx);
                current_bot(&state.bots, self.settings.botboard_bot.as_deref()).is_none_or(|bot| {
                    !need_items(state, bot, bot_needs(state, bot, Utc::now()))
                        .iter()
                        .any(|item| item.key == key)
                })
            }
            None => self.needs_page_empty(cx),
        };
        // The executor's clock (a test's is fake).
        let now = cx.background_executor().now();
        if let Some(follow_up) = self.board.needs_follow_up.as_mut() {
            if !done {
                // The next stage (or anything else) is on the page.
                follow_up.empty_since = None;
                return;
            }
            let since = match follow_up.empty_since {
                Some(since) => since,
                None => {
                    // Emptied just now: look again once the grace is over.
                    follow_up.empty_since = Some(now);
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(FOLLOW_UP_GRACE).await;
                        this.update(cx, |this, cx| {
                            this.close_needs_when_done(cx);
                            cx.notify();
                        })
                        .ok();
                    })
                    .detach();
                    now
                }
            };
            if follow_up_holds(Some(since), now) {
                return;
            }
        }
        if done {
            self.close_panel(cx);
        }
    }

    /// A question on the page was answered: a decision, after which its
    /// session may ask its next stage once the answer lands.
    pub(in crate::shell) fn note_question_answered(&mut self) {
        self.board.needs_decided = true;
        self.board.needs_follow_up = Some(FollowUp::default());
    }

    /// Whether the Needs you page of the current workspace lists nothing.
    fn needs_page_empty(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        current_bot(&state.bots, self.settings.botboard_bot.as_deref())
            .is_none_or(|bot| need_items(state, bot, bot_needs(state, bot, Utc::now())).is_empty())
    }

    /// While the page waits out an answered question's grace: drawn blank
    /// rather than "You're all caught up", which the next stage would undo.
    fn awaiting_follow_up(&self, cx: &App) -> bool {
        let now = cx.background_executor().now();
        self.board
            .needs_follow_up
            .as_ref()
            .is_some_and(|f| follow_up_holds(f.empty_since, now))
    }

    /// Open the Needs you page (when `key` is `None`, e.g. from the floating
    /// pill) or open one single Needs you item in the Right Detail Panel /
    /// focus its originating open Topic (when `key` is `Some`).
    pub(in crate::shell) fn open_need(&mut self, key: Option<String>, cx: &mut Context<Self>) {
        let Some(key) = key else {
            self.show_panel(PanelItem::NeedsYou, cx);
            self.board.needs_focus = None;
            cx.notify();
            return;
        };
        let target = {
            let state = self.state.read(cx);
            current_bot(&state.bots, self.settings.botboard_bot.as_deref()).and_then(|bot| {
                let bot_id = bot.id.clone();
                need_items(state, bot, bot_needs(state, bot, Utc::now()))
                    .into_iter()
                    .find(|item| item.key == key)
                    .map(|item| (bot_id, item.kind))
            })
        };
        match target {
            Some((bot_id, NeedKind::Chat { chat_id, .. })) => {
                self.close_panel(cx);
                self.focus_workspace_topic_ui(&bot_id, &chat_id, cx);
                return;
            }
            Some((_, NeedKind::Plan { work_id, .. })) => {
                self.open_panel(PanelItem::Plan(work_id), cx);
                return;
            }
            Some((_, NeedKind::Review { id })) => {
                self.open_panel(PanelItem::Review(id), cx);
                return;
            }
            Some(_) => {
                self.open_panel(PanelItem::Need(key), cx);
                return;
            }
            None if key == CHAT_KEY => {
                self.close_panel(cx);
                self.tiles.focus_pending = true;
                cx.notify();
                return;
            }
            None => {}
        }
        self.show_panel(PanelItem::NeedsYou, cx);
        self.board.needs_focus = Some(key);
        cx.notify();
    }

    /// The Upper Zone **Needs you** card (aggregated across all open topics);
    /// `None` when empty. Each row shows its originating Topic's subtle 8 px
    /// palette color dot + Topic title context + quiet question/approval
    /// summary, with ZERO inline approve/decline buttons in the sidebar.
    pub(super) fn render_needs_card(
        &self,
        bot: &Bot,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let items = self.current_need_items(bot, cx);
        if items.is_empty() {
            return None;
        }
        let now = Utc::now();
        let total = items.len();
        let open = self.board.panel.clone();
        let header = self.card_header(
            "needs",
            "bot-needs-header",
            "Needs you",
            total,
            None,
            Some(theme.warning),
            theme,
            cx,
        );
        let shown = if self.list_expanded("needs") {
            total
        } else {
            CARD_ROWS
        };
        let mut rows: Vec<AnyElement> = items
            .into_iter()
            .take(shown)
            .map(|item| {
                let key = item.key.clone();
                let selected = match &item.kind {
                    NeedKind::Plan { work_id, .. } => {
                        open.as_ref().and_then(PanelItem::work_page) == Some(work_id.as_str())
                    }
                    NeedKind::Review { id } => {
                        open.as_ref() == Some(&PanelItem::Review(id.clone()))
                    }
                    _ => open.as_ref() == Some(&PanelItem::Need(item.key.clone())),
                };
                // Restore main's semantic glyph (checklist / shield / question
                // / flag); the quiet subtitle underneath carries the source topic.
                let mark = card_glyph(item.glyph, item.ink(theme));
                let context_line = item
                    .topic
                    .topic_title
                    .clone()
                    .filter(|t| !t.is_empty() && *t != item.title)
                    .or_else(|| {
                        (!item.source.is_empty() && item.source != item.title)
                            .then(|| item.source.clone())
                    })
                    .map(|ctx| {
                        div()
                            .pt(px(1.0))
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.0))
                            .line_height(px(14.0))
                            .text_color(theme.text_muted.opacity(0.72))
                            .child(SharedString::from(ctx))
                            .into_any_element()
                    });
                let row_id = format!("bot-need-{}", item.key);
                let selector = row_id.clone();
                super::board::card_item_detail(
                    &row_id,
                    Some(mark),
                    item.title,
                    if item.waiting {
                        Some(card_corner(WAITING_FOR_DEVICE, None, theme))
                    } else {
                        item.at
                            .map(|at| card_corner(format_time_ago(at, now), None, theme))
                    },
                    context_line,
                    selected,
                    theme,
                )
                .debug_selector(move || selector.clone())
                .on_click(cx.listener(move |this, _, _, cx| this.open_need(Some(key.clone()), cx)))
                .into_any_element()
            })
            .collect();
        // The rest come in in place, like any card's.
        rows.extend(self.more_row("needs".into(), total.saturating_sub(CARD_ROWS), theme, cx));
        Some(self.fold_card("needs", header, rows, theme))
    }

    /// Single selected Needs you item in the Right Detail Panel (Details ONLY —
    /// never a list of sibling needs).
    pub(super) fn render_single_need_panel(
        &mut self,
        bot: &Bot,
        need_key: &str,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let items = self.current_need_items(bot, cx);
        let item = items.into_iter().find(|it| it.key == need_key)?;
        let card_bg = crate::appearance::chat_style::panel_background(
            crate::appearance::chat_style::settings(cx),
            theme,
            true,
        );
        match &item.kind {
            NeedKind::Asking { chat_id } => {
                self.board.peeks.retain(|cid, _| cid == chat_id);
                self.board.questions.retain(|cid, _| cid == chat_id);
                self.board.goals.clear();
            }
            NeedKind::Goal { chat_id, .. } => {
                self.board.peeks.clear();
                self.board.questions.clear();
                self.board.goals.retain(|cid, _| cid == chat_id);
            }
            _ => {
                self.board.peeks.clear();
                self.board.questions.clear();
                self.board.goals.clear();
            }
        }
        let room = self.panel_width_in(window) - 2.0 * CARD_PAD;
        let now = Utc::now();
        let content = self.need_content(&item, room, theme, window, cx);
        let head = self.need_head(&bot.id, &item, now, theme, cx);
        let single_card = div()
            .flex_none()
            .rounded(px(PANEL_CORNER_RADIUS))
            .bg(card_bg)
            .shadow_sm()
            .flex()
            .flex_col()
            .p(px(CARD_PAD))
            .pt(px(12.0))
            .child(head)
            .child(
                div()
                    .mt(px(6.0))
                    .text_size(px(13.5))
                    .line_height(px(19.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(SharedString::from(match &item.kind {
                        NeedKind::Asking { .. } | NeedKind::Goal { .. } => content.title.clone(),
                        _ => item.title.clone(),
                    })),
            )
            .child(content.body);
        Some(
            div().size_full().relative().child(
                div()
                    .id(SharedString::from(format!("bot-need-detail-{need_key}")))
                    .debug_selector(|| "bot-need-detail".into())
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-SHADOW_ROOM))
                    .right(px(-SHADOW_ROOM))
                    .overflow_y_scroll()
                    .px(px(SHADOW_ROOM))
                    .pb(px(SHADOW_ROOM))
                    .flex()
                    .flex_col()
                    .child(single_card),
            ),
        )
    }

    /// The page: a card per item, answered in place. The cards stand in
    /// the panel's column on their own, shaped like the chat's card, with no
    /// frame or title around them; the page scrolls itself, so a row can
    /// bring its card into view.
    pub(super) fn render_needs_page(
        &mut self,
        bot: &Bot,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let items = self.current_need_items(bot, cx);
        let card_bg = crate::appearance::chat_style::panel_background(
            crate::appearance::chat_style::settings(cx),
            theme,
            true,
        );
        let card = || {
            div()
                .flex_none()
                .rounded(px(PANEL_CORNER_RADIUS))
                .bg(card_bg)
                .shadow_sm()
                .flex()
                .flex_col()
        };
        // The sessions this page looks into are the ones still asking.
        let asking: Vec<&str> = items
            .iter()
            .filter_map(|item| match &item.kind {
                NeedKind::Asking { chat_id } => Some(chat_id.as_str()),
                _ => None,
            })
            .collect();
        let goals: Vec<&str> = items
            .iter()
            .filter_map(|item| match &item.kind {
                NeedKind::Goal { chat_id, .. } => Some(chat_id.as_str()),
                _ => None,
            })
            .collect();
        self.board
            .peeks
            .retain(|chat_id, _| asking.contains(&chat_id.as_str()));
        self.board
            .questions
            .retain(|chat_id, _| asking.contains(&chat_id.as_str()));
        self.board
            .goals
            .retain(|chat_id, _| goals.contains(&chat_id.as_str()));
        if items.is_empty() && self.awaiting_follow_up(cx) {
            return div().size_full();
        }
        if items.is_empty() {
            self.board.needs_focus = None;
            return div().size_full().child(
                card()
                    .items_center()
                    .px(px(CARD_PAD))
                    .py(px(36.0))
                    .child(parts::panel_empty(
                        theme,
                        icons::CHECK,
                        "You're all caught up",
                        "Approvals, permission prompts, questions and answers to review land here.",
                    )),
            );
        }
        // A row asked for one card: bring it into view.
        let focus = self.board.needs_focus.take();
        if let Some(ix) = focus
            .as_ref()
            .and_then(|key| items.iter().position(|item| &item.key == key))
        {
            self.board.needs_scroll.scroll_to_item(ix);
        }
        // What a card's buttons have to share.
        let room = self.panel_width_in(window) - 2.0 * CARD_PAD;
        let now = Utc::now();
        let cards: Vec<AnyElement> = items
            .into_iter()
            .map(|item| {
                let content = self.need_content(&item, room, theme, window, cx);
                let head = self.need_head(&bot.id, &item, now, theme, cx);
                card()
                    .p(px(CARD_PAD))
                    .pt(px(12.0))
                    .child(head)
                    .child(
                        div()
                            .mt(px(6.0))
                            .text_size(px(13.5))
                            .line_height(px(19.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(SharedString::from(match &item.kind {
                                // A session's card is titled by its question,
                                // or by its blocked goal.
                                NeedKind::Asking { .. } | NeedKind::Goal { .. } => {
                                    content.title.clone()
                                }
                                _ => item.title.clone(),
                            })),
                    )
                    .child(content.body)
                    .into_any_element()
            })
            .collect();
        // The list clips what scrolls out of it, so it reaches past the
        // cards' sides and foot by the room their shadows take.
        div().size_full().relative().child(
            div()
                .id("bot-needs-page")
                .debug_selector(|| "bot-needs-page".into())
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(-SHADOW_ROOM))
                .right(px(-SHADOW_ROOM))
                .overflow_y_scroll()
                .track_scroll(&self.board.needs_scroll)
                .px(px(SHADOW_ROOM))
                .pb(px(SHADOW_ROOM))
                .flex()
                .flex_col()
                .gap(px(CARD_GAP))
                .children(cards),
        )
    }

    /// A card's first line: where the item comes from, when, and for a
    /// session the way into it.
    fn need_head(
        &self,
        bot_id: &str,
        item: &NeedItem,
        now: chrono::DateTime<Utc>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let open = match &item.kind {
            NeedKind::Asking { chat_id } | NeedKind::Goal { chat_id, .. } => {
                let chat_id = chat_id.clone();
                Some(
                    super::items::icon_button(
                        format!("bot-need-open-{}", item.key),
                        icons::CHAT_ROUND_LINE,
                        "Open the session",
                        theme,
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.open_chat(chat_id.clone(), cx)),
                    ),
                )
            }
            _ => None,
        };
        let source_el: AnyElement = match (
            item.topic.topic_chat_id.as_deref(),
            item.topic.topic_title.as_deref().filter(|t| !t.is_empty()),
        ) {
            (Some(topic_chat_id), Some(topic_title)) => {
                let topic_el = self.source_topic_label(
                    format!("bot-need-source-topic-{}", item.key),
                    bot_id,
                    topic_chat_id,
                    topic_title.to_string(),
                    theme,
                    cx,
                );
                if !item.source.is_empty() && item.source != topic_title {
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(11.5))
                        .text_color(theme.text_muted)
                        .child(topic_el)
                        .child(div().flex_none().text_color(theme.text_faint).child("·"))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(SharedString::from(item.source.clone())),
                        )
                        .into_any_element()
                } else {
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5))
                        .text_color(theme.text_muted)
                        .child(topic_el)
                        .into_any_element()
                }
            }
            (None, Some(topic_title)) => {
                let label = if !item.source.is_empty() && item.source != topic_title {
                    format!("{topic_title} · {}", item.source)
                } else {
                    topic_title.to_string()
                };
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(label))
                    .into_any_element()
            }
            _ => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(11.5))
                .text_color(theme.text_muted)
                .child(SharedString::from(item.source.clone()))
                .into_any_element(),
        };
        div()
            .h(px(22.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(7.0))
            .child(
                icon(item.glyph)
                    .size(px(13.0))
                    .flex_none()
                    .text_color(item.ink(theme)),
            )
            .child(source_el)
            .children(
                if item.waiting {
                    Some(WAITING_FOR_DEVICE.to_string())
                } else {
                    item.at.map(|at| format_time_ago(at, now))
                }
                .map(|corner| {
                    div()
                        .flex_none()
                        .text_size(px(11.0))
                        .text_color(theme.text_faint)
                        .child(SharedString::from(corner))
                }),
            )
            .children(open)
    }

    /// What a card says under its title and the buttons that decide it.
    fn need_content(
        &mut self,
        item: &NeedItem,
        room: f32,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> NeedContent {
        let key = &item.key;
        match &item.kind {
            NeedKind::Chat { chat_id, preview } => {
                let target_chat = chat_id.clone();
                let bot_id = self.settings.botboard_bot.clone().unwrap_or_default();
                NeedContent::of(
                    div()
                        .flex()
                        .flex_col()
                        .when(!preview.is_empty(), |el| {
                            el.child(card_copy(preview.clone(), theme).line_clamp(3))
                        })
                        .child(
                            card_actions().child(
                                primary_button(
                                    &format!("{key}-answer"),
                                    "Answer in the topic",
                                    theme,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.close_panel(cx);
                                        if !bot_id.is_empty() {
                                            this.focus_workspace_topic_ui(
                                                &bot_id,
                                                &target_chat,
                                                cx,
                                            );
                                        } else {
                                            this.tiles.focus_pending = true;
                                            cx.notify();
                                        }
                                    },
                                )),
                            ),
                        ),
                )
            }
            NeedKind::Plan {
                work_id,
                sub,
                summary,
            } => {
                let (approve, reject, details) =
                    (work_id.clone(), work_id.clone(), work_id.clone());
                // Its level, picked here as on its card and page.
                let work = self
                    .state
                    .read(cx)
                    .bot_records
                    .work
                    .iter()
                    .find(|w| w.id == *work_id)
                    .cloned();
                let picker = work
                    .and_then(|work| self.level_picker(&format!("{key}-level"), &work, theme, cx));
                NeedContent::of(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .mt(px(1.0))
                                .text_size(px(11.5))
                                .text_color(theme.text_muted)
                                .child(SharedString::from(sub.clone())),
                        )
                        .children(
                            summary
                                .clone()
                                .map(|summary| card_copy(summary, theme).line_clamp(3)),
                        )
                        .child(
                            card_actions()
                                .child(
                                    quiet_button(&format!("{key}-details"), "Details", theme)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.show_panel(PanelItem::Plan(details.clone()), cx)
                                        })),
                                )
                                .child(div().flex_1())
                                .children(picker)
                                .child(
                                    quiet_button(&format!("{key}-reject"), "Reject", theme)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.decide_need(
                                                serde_json::json!({
                                                    "op": "resolveBotPlan",
                                                    "workId": reject,
                                                    "approve": false,
                                                }),
                                                cx,
                                            )
                                        })),
                                )
                                .child(
                                    primary_button(&format!("{key}-approve"), "Approve", theme)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let held = this
                                                .state
                                                .read(cx)
                                                .plan_level_picks
                                                .get(&approve)
                                                .copied();
                                            this.decide_need(
                                                crate::plan_level::approve_params(&approve, held),
                                                cx,
                                            )
                                        })),
                                ),
                        ),
                )
            }
            NeedKind::Approval { id, reason } => {
                let (yes, no) = (id.clone(), id.clone());
                NeedContent::of(
                    div()
                        .flex()
                        .flex_col()
                        .child(card_copy(reason.clone(), theme))
                        .child(
                            card_actions()
                                .child(
                                    quiet_button(&format!("{key}-decline"), "Decline", theme)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.decide_need(
                                                serde_json::json!({
                                                    "op": "resolveBotApproval",
                                                    "approvalId": no,
                                                    "approve": false,
                                                }),
                                                cx,
                                            )
                                        })),
                                )
                                .child(
                                    primary_button(&format!("{key}-approve"), "Approve", theme)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.decide_need(
                                                serde_json::json!({
                                                    "op": "resolveBotApproval",
                                                    "approvalId": yes,
                                                    "approve": true,
                                                }),
                                                cx,
                                            )
                                        })),
                                ),
                        ),
                )
            }
            NeedKind::Review { id } => {
                let review = id.clone();
                NeedContent::of(div().flex().flex_col().child(card_actions().child(
                    primary_button(&format!("{key}-review"), "Review the answer", theme).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.show_panel(PanelItem::Review(review.clone()), cx)
                        }),
                    ),
                )))
            }
            NeedKind::DeviceKey { device_id } => {
                let (allow, later) = (device_id.clone(), device_id.clone());
                NeedContent::of(
                    div()
                        .flex()
                        .flex_col()
                        .child(card_copy(crate::encryption::DEVICE_KEY_BODY, theme))
                        .child(
                            card_actions()
                                .child(
                                    quiet_button(&format!("{key}-later"), "Not now", theme)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.board.needs_decided = true;
                                            this.state.update(cx, |state, cx| {
                                                state.device_keys_put_off.insert(later.clone());
                                                cx.notify();
                                            });
                                        })),
                                )
                                .child(
                                    primary_button(&format!("{key}-allow"), "Allow", theme)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.allow_device_key(allow.clone(), cx)
                                        })),
                                ),
                        ),
                )
            }
            NeedKind::Asking { chat_id } => {
                self.asking_content(key, chat_id, room, theme, window, cx)
            }
            NeedKind::Goal {
                chat_id,
                request_id,
                ask,
            } => self.goal_content(key, chat_id, request_id, ask, theme, cx),
        }
    }

    /// What `chat_id`'s card reads: its open question, whether its
    /// transcript has loaded, and what came of an answer sent from here
    /// (the question's prompt and the outcome).
    #[allow(clippy::type_complexity)]
    fn asking_state(
        &mut self,
        chat_id: &str,
        cx: &mut Context<Self>,
    ) -> (
        Option<(String, Vec<UserInputQuestion>)>,
        bool,
        Option<(Option<String>, AnswerOutcome)>,
    ) {
        let peek = self.peek(chat_id, false, cx);
        {
            let state = peek.read(cx);
            let pending = crate::composer::pending_input_request(&state.transcript);
            // What the answer sent from here came to (one rule,
            // `command_outcome::answer_outcome`): for the open question, or,
            // once none is open, for one answered here and since resolved
            // (turned down when another device answered first).
            let sent = match &pending {
                Some((request_id, questions)) => self.board.answered.get(request_id).map(|sent| {
                    let outcome = Outcome::of(state.commands(), sent.command_id.as_deref());
                    (
                        questions.first().map(asking_headline),
                        answer_outcome(Some(outcome), false),
                    )
                }),
                None => self
                    .board
                    .answered
                    .iter()
                    .filter(|(_, sent)| sent.chat_id == chat_id)
                    .find_map(|(request_id, sent)| {
                        let outcome = Outcome::of(state.commands(), sent.command_id.as_deref());
                        let shown = answer_outcome(Some(outcome), true);
                        matches!(shown, AnswerOutcome::NoLongerWaiting(_))
                            .then(|| (input_prompt(&state.transcript, request_id), shown))
                    }),
            };
            (pending, !state.transcript.is_empty(), sent)
        }
    }

    /// The line a card shows in place of its answers (an answer on its
    /// way, or turned down), for tests.
    #[cfg(test)]
    pub(in crate::shell) fn needs_card_note(
        &mut self,
        chat_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.asking_state(chat_id, cx)
            .2
            .and_then(|(_, shown)| shown.text())
    }

    /// What the card of `chat_id`'s open question is titled by, for tests.
    #[cfg(test)]
    pub(in crate::shell) fn needs_card_headline(
        &mut self,
        chat_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let (_, questions) = self.asking_state(chat_id, cx).0?;
        let question = questions.first()?;
        Some(asking_headline(question))
    }

    /// A session's question as its card: a permission prompt with what it
    /// asks about and the extension's own options, or any other question
    /// answered here whatever it takes ([`question`]: picks, a typed
    /// answer, a comment, a batch).
    fn asking_content(
        &mut self,
        key: &str,
        chat_id: &str,
        room: f32,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> NeedContent {
        let (pending, loaded, sent) = self.asking_state(chat_id, cx);
        if let Some((prompt, shown)) = sent
            && let Some(text) = shown.text()
        {
            let headline = prompt
                .map(|prompt| crate::composer::split_question_context(&prompt).0)
                .unwrap_or_else(|| "Waiting on you".into());
            return NeedContent {
                title: headline,
                body: card_note(text, theme),
            };
        }
        let Some((request_id, questions)) = pending else {
            // Answered (here or elsewhere) or gone: its card starts afresh
            // when it asks again.
            self.board.questions.remove(chat_id);
            return NeedContent {
                title: if loaded {
                    "Nothing to answer right now".into()
                } else {
                    "Loading the question…".into()
                },
                body: div(),
            };
        };
        let Some(question) = questions.first().cloned() else {
            return NeedContent {
                title: "Waiting on you".into(),
                body: div(),
            };
        };
        let prompt = question_text(&question);
        let answer = |label: &str, cx: &mut Context<Self>| {
            answer_click(
                chat_id.to_string(),
                request_id.clone(),
                question.id.clone(),
                label.to_string(),
                cx,
            )
        };
        let single = questions.len() == 1;
        // A permission prompt: what it asks about, then the extension's
        // options in its order, weighed as the question card weighs them.
        if single && let Some(request) = permission_card::parse(&question, &prompt) {
            let rows: Vec<gpui::Div> = request
                .rows()
                .map(|fact| {
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_none()
                                .w(px(60.0))
                                .text_size(px(11.5))
                                .line_height(px(17.0))
                                .text_color(theme.text_faint)
                                .child(SharedString::from(fact.kind.label().unwrap_or_default())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(if fact.kind.monospace() { 11.5 } else { 12.5 }))
                                .line_height(px(17.0))
                                .text_color(theme.text)
                                .when(fact.kind.monospace(), |el| el.mono(theme))
                                .child(SharedString::from(fact.value.clone())),
                        )
                })
                .collect();
            let sentences: Vec<gpui::Div> = request
                .sentences()
                .map(|fact| {
                    let glyph = match fact.kind {
                        FactKind::Review => icons::LIGHTBULB,
                        FactKind::Network => icons::GLOBAL,
                        _ => icons::INFO_CIRCLE,
                    };
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(7.0))
                        .child(
                            icon(glyph)
                                .size(px(12.0))
                                .mt(px(3.0))
                                .flex_none()
                                .text_color(theme.text_muted),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.0))
                                .line_height(px(17.0))
                                .text_color(theme.text_muted)
                                .child(SharedString::from(fact.value.clone())),
                        )
                })
                .collect();
            let block = request.block.as_ref().map(|(label, text)| {
                let lines: Vec<&str> = text.lines().collect();
                let shown = lines
                    .iter()
                    .take(BLOCK_LINES)
                    .copied()
                    .collect::<Vec<_>>()
                    .join("\n");
                let more = lines.len().saturating_sub(BLOCK_LINES);
                div()
                    .mt(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.text_faint)
                            .child(SharedString::from(label.clone())),
                    )
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(9.0))
                            .bg(crate::kit::theme::ink(0.035))
                            .overflow_hidden()
                            .text_size(px(11.5))
                            .line_height(px(16.0))
                            .text_color(theme.text.opacity(0.9))
                            .mono(theme)
                            .child(SharedString::from(shown)),
                    )
                    .when(more > 0, |el| {
                        el.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.text_faint)
                                .child(SharedString::from(format!(
                                    "{more} more line{} in the session",
                                    if more == 1 { "" } else { "s" }
                                ))),
                        )
                    })
            });
            // Weighed and placed as the session's own card does it, on one
            // line: the refusals at the left, the approvals at the right
            // with the narrowest one last. Where the card is too narrow for
            // every label, options fold to icons.
            let roles = permission_card::option_roles(&question.options);
            let widths: Vec<f32> = question
                .options
                .iter()
                .zip(&roles)
                .map(|(label, role)| {
                    let (weight, border) = match role {
                        OptionRole::Primary => (gpui::FontWeight::MEDIUM, 0.0),
                        OptionRole::Secondary => (gpui::FontWeight::NORMAL, 2.0),
                        _ => (gpui::FontWeight::NORMAL, 0.0),
                    };
                    label_width(label, weight, theme, window) + 2.0 * BUTTON_PAD + border
                })
                .collect();
            // Never reduce two different input scopes or desktop checkpoint
            // controls to indistinguishable check marks. Let the buttons wrap
            // even in the narrow sidebar.
            let system_card = permission_card::is_desktop_checkpoint(&question.options)
                || question.id.starts_with("computer-use-app-")
                || question.options.iter().any(|o| {
                    matches!(
                        o.as_str(),
                        cypher_proto::CU_SYSTEM_OPTION
                            | cypher_proto::CU_ALLOW_SESSION_OPTION
                            | cypher_proto::CU_ALLOW_ALL_OPTION
                    )
                });
            let folded = folded_options(&roles, &widths, room);
            let (mut refusals, mut broader, mut primary) = (Vec::new(), Vec::new(), None);
            for (ix, (label, role)) in question.options.iter().zip(roles).enumerate() {
                let button_key = format!("{key}-option-{ix}");
                let button = if folded[ix] && !system_card {
                    icon_option(&button_key, label, role, theme)
                } else {
                    match role {
                        OptionRole::Primary => primary_button(&button_key, label, theme),
                        OptionRole::Secondary => outline_button(&button_key, label, theme),
                        OptionRole::Deny => quiet_button(&button_key, label, theme),
                        OptionRole::Stop => quiet_button(&button_key, label, theme)
                            .text_color(theme.danger.opacity(0.85)),
                    }
                };
                let button = if permission_card::is_desktop_show_option(&question.options, label) {
                    let target_chat = chat_id.to_string();
                    let target_request = request_id.clone();
                    button
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.present_desktop_pause_window(
                                target_chat.clone(),
                                target_request.clone(),
                                cx,
                            );
                        }))
                        .into_any_element()
                } else {
                    button.on_click(answer(label, cx)).into_any_element()
                };
                match role {
                    OptionRole::Deny | OptionRole::Stop => refusals.push(button),
                    OptionRole::Secondary => broader.push(button),
                    OptionRole::Primary => primary = Some(button),
                }
            }
            broader.reverse();
            let buttons = card_actions()
                .justify_start()
                .when(system_card, |el| el.flex_wrap())
                .children(refusals)
                .child(div().flex_1())
                .children(broader)
                .children(primary);
            // The policy's card, when the Runtime sends one (design §6.1):
            // its sections over the same buttons, titled by its consequence.
            if let Some(card) = question
                .permission
                .as_ref()
                .and_then(|prompt| prompt.card.as_ref())
                .map(permission_card::card_view)
            {
                let open = self.board.permission_folds.contains(&request_id);
                let toggle = request_id.clone();
                let fold = permission_draw::fold_row(
                    SharedString::from(format!("{key}-fold")),
                    &card,
                    open,
                    NEEDS_SIZES,
                    theme,
                )
                .debug_selector({
                    let key = format!("{key}-fold");
                    move || key
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.board.permission_folds.remove(&toggle) {
                        this.board.permission_folds.insert(toggle.clone());
                    }
                    cx.notify();
                }));
                let body = div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .mt(px(8.0))
                            .debug_selector({
                                let key = format!("{key}-card");
                                move || key
                            })
                            // The header line under the card's title (its
                            // head's), then the fields.
                            .child(permission_draw::card_head(
                                &card,
                                true,
                                false,
                                NEEDS_SIZES,
                                None,
                                theme,
                            )),
                    )
                    .child(fold)
                    .when(open, |el| {
                        el.child(
                            permission_draw::fold_body(
                                &card,
                                NEEDS_SIZES,
                                Some(BLOCK_LINES),
                                None,
                                theme,
                            )
                            .debug_selector({
                                let key = format!("{key}-details");
                                move || key
                            }),
                        )
                    })
                    .child(buttons.mt(px(NEEDS_SIZES.actions_above)));
                return NeedContent {
                    title: asking_headline(&question),
                    body,
                };
            }
            let body = div()
                .flex()
                .flex_col()
                .when(!rows.is_empty(), |el| {
                    el.child(
                        div()
                            .mt(px(8.0))
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(9.0))
                            .bg(crate::kit::theme::ink(0.035))
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .children(rows),
                    )
                })
                .when(!sentences.is_empty(), |el| {
                    el.child(
                        div()
                            .mt(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .children(sentences),
                    )
                })
                .children(block)
                .child(buttons);
            return NeedContent {
                title: asking_headline(&question),
                body,
            };
        }
        // Anything else (one pick, several, a typed answer, a comment, a
        // batch) is the composer's question model, drawn as this card.
        self.question_content(key, chat_id, &request_id, &questions, theme, cx)
    }

    /// Bring the occluded target app and its attached permission prompt to the
    /// front without resolving or dismissing the Needs you pause card.
    fn present_desktop_pause_window(
        &mut self,
        chat_id: String,
        request_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.sidebar.notice = Some("Engine not connected".into());
            cx.notify();
            return;
        };
        cx.spawn(async move |this, cx| {
            if let Err(err) = engine
                .client()
                .present_desktop_pause_window(&chat_id, &request_id)
                .await
            {
                this.update(cx, |this, cx| {
                    this.sidebar.notice = Some(format!("Could not show app: {err}").into());
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Answer a worker's question the way its question card would
    /// (`RespondInput` queued on its session, `respond_input_params`).
    fn answer_session(
        &mut self,
        chat_id: String,
        request_id: String,
        answers: Vec<cypher_proto::UserInputAnswer>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(test)]
        self.board
            .sent_answers
            .push((chat_id.clone(), request_id.clone(), answers.clone()));
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.sidebar.notice = Some("Engine not connected".into());
            cx.notify();
            return;
        };
        let Some(params) = crate::composer::respond_input_params(&chat_id, &request_id, answers)
        else {
            return;
        };
        self.board.answered.insert(
            request_id.clone(),
            SentAnswer {
                chat_id: chat_id.clone(),
                command_id: None,
            },
        );
        self.note_question_answered();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let reply = engine.client().call(methods::QUEUE_COMMAND, params).await;
            this.update(cx, |this, cx| {
                match reply {
                    // The card follows this command's outcome from here on.
                    Ok(reply) => {
                        if let Some(sent) = this.board.answered.get_mut(&request_id) {
                            sent.command_id = reply["commandId"].as_str().map(str::to_string);
                        }
                    }
                    Err(err) => {
                        this.board.answered.remove(&request_id);
                        this.sidebar.notice = Some(format!("Answer failed: {err}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// An answer the workspace drafted for a connected workspace's
    /// question, waiting for the owner: Decline and Send at the very top,
    /// who asks, the question as a quote, and the draft to edit. Once it is
    /// decided (here or on another device) the question lives on its
    /// connection's page, which this then shows.
    pub(super) fn render_review_panel(
        &mut self,
        bot: &Bot,
        exchange_id: &str,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<(PanelHead, gpui::Div)> {
        let now = Utc::now();
        let (exchange, peer) = {
            let state = self.state.read(cx);
            let exchange = state
                .bot_records
                .exchanges
                .iter()
                .find(|e| e.id == exchange_id)?
                .clone();
            let peer = state
                .bot_records
                .connections
                .iter()
                .find(|c| c.id == exchange.connection_id)
                .map(|c| c.peer.clone());
            (exchange, peer)
        };
        if !exchange.awaiting_review() {
            self.board.review = None;
            self.board.network.opened.insert(exchange.id.clone());
            return self.render_connection(bot, &exchange.connection_id, theme, window, cx);
        }
        if self
            .board
            .review
            .as_ref()
            .is_none_or(|(id, _)| id != exchange_id)
        {
            let draft = exchange.answer.clone().unwrap_or_default();
            let input = cx.new(|cx| {
                let mut input = TextInput::settings_prompt_field("The answer to send", cx);
                input.set_text(draft, cx);
                input
            });
            self.board.review = Some((exchange_id.to_string(), input));
        }
        let input = self.board.review.as_ref().map(|(_, input)| input.clone())?;
        let (who, theirs) = peer.as_ref().map_or_else(
            || ("A connected workspace".to_string(), None),
            super::network::peer_names,
        );
        let head = PanelHead {
            glyph: super::items::REVIEW_GLYPH,
            tint: Some(theme.warning),
            title: who.clone(),
        };

        // ── the bar: it waits on the owner; the two ways to decide ──
        let status = super::items::header_status(
            format!("bot-review-status-{exchange_id}"),
            icon(super::items::REVIEW_GLYPH)
                .size(px(13.0))
                .text_color(theme.warning)
                .into_any_element(),
            "Answer to review",
            theme.warning,
        );
        let (send_input, id_send, id_decline) =
            (input.clone(), exchange.id.clone(), exchange.id.clone());
        let original = exchange.answer.clone().unwrap_or_default();
        let (after_send, after_decline) = (
            PanelItem::Connection(exchange.connection_id.clone()),
            PanelItem::Connection(exchange.connection_id.clone()),
        );
        let controls = vec![
            popover::btn_ghost(theme, "Decline", "bot-review-decline")
                .id("bot-review-decline")
                .flex_none()
                .px(px(10.0))
                .py(px(4.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mutate(
                        serde_json::json!({
                            "op": "reviewBotExchange",
                            "exchangeId": id_decline,
                            "send": false,
                        }),
                        cx,
                    );
                    this.board.network.opened.insert(id_decline.clone());
                    this.show_panel(after_decline.clone(), cx);
                }))
                .into_any_element(),
            popover::btn_primary(theme, "Send")
                .id("bot-review-send")
                .flex_none()
                .py(px(4.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let text = send_input.read(cx).text().trim().to_string();
                    // Over its cap the engine refuses it; say so and stay here
                    // with the draft rather than leave for a failed send.
                    if let Err(refusal) = cypher_proto::check_review_text(&text) {
                        this.sidebar.notice = Some(refusal.into());
                        return cx.notify();
                    }
                    let edited = (text != original.trim()).then_some(text);
                    this.mutate(
                        serde_json::json!({
                            "op": "reviewBotExchange",
                            "exchangeId": id_send,
                            "send": true,
                            "text": edited,
                        }),
                        cx,
                    );
                    this.board.network.opened.insert(id_send.clone());
                    this.show_panel(after_send.clone(), cx);
                }))
                .into_any_element(),
        ];
        let asked = match ago(exchange.asked_at, now).as_str() {
            "now" => "asked just now".to_string(),
            span => format!("asked {span} ago"),
        };
        let line = match theirs {
            Some(theirs) => format!("{theirs} · {asked}"),
            None => asked,
        };
        self.board.panel_header = Some(super::items::item_header(
            status,
            controls,
            div()
                .mt(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .children(
                    peer.as_ref()
                        .map(|peer| super::network::peer_avatar(peer, 20.0, theme)),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(16.0))
                        .line_height(px(22.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child(SharedString::from(who)),
                ),
            Some(
                div()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(line))
                    .into_any_element(),
            ),
            theme,
        ));

        // ── what they asked, as a quote; then the draft, to edit ──
        let body = div()
            .p(px(8.0))
            .pb(px(14.0))
            .flex()
            .flex_col()
            .child(
                div()
                    .mx(px(8.0))
                    .mt(px(6.0))
                    .mb(px(12.0))
                    .pl(px(10.0))
                    .border_l_2()
                    .border_color(crate::kit::theme::hairline(0.2))
                    .child(super::items::panel_markdown(
                        &exchange.question,
                        format!("bot-review-question-{exchange_id}"),
                        12.5,
                        theme.text_muted,
                        theme,
                        window,
                    )),
            )
            .child(
                div()
                    .mx(px(8.0))
                    .child(popover::dialog_field(input.into_any_element()).text_size(px(13.0))),
            );
        Some((head, body))
    }
}

/// What a card draws under its head: its title (a session's question; the
/// other kinds are titled by their item) and its body with the buttons.
struct NeedContent {
    title: String,
    body: gpui::Div,
}

impl NeedContent {
    fn of(body: gpui::Div) -> Self {
        Self {
            title: String::new(),
            body,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_fold_to_icons_only_as_far_as_the_line_needs() {
        use OptionRole::{Deny, Primary, Secondary, Stop};
        // As the extension lists them: the narrowest approval first.
        let roles = [Primary, Secondary, Secondary, Deny, Stop];
        let widths = [82.0, 143.0, 106.0, 55.0, 112.0];
        let fold = |room: f32| folded_options(&roles, &widths, room);
        // 498 of buttons and five gaps.
        assert_eq!(fold(528.0), [false; 5]);
        // The refusals go first, together.
        assert_eq!(fold(527.0), [false, false, false, true, true]);
        assert_eq!(fold(417.0), [false, false, false, true, true]);
        // Then the broadest approval, then the next one.
        assert_eq!(fold(416.0), [false, false, true, true, true]);
        assert_eq!(fold(339.0), [false, false, true, true, true]);
        assert_eq!(fold(338.0), [false, true, true, true, true]);
        // The narrowest approval keeps its label however little room.
        assert_eq!(fold(0.0), [false, true, true, true, true]);
        // An ordinary pair fits anywhere.
        assert_eq!(
            folded_options(&[Primary, Deny], &[90.0, 55.0], 288.0),
            [false; 2]
        );
    }
    use crate::test_fixtures;

    fn bot() -> Bot {
        Bot {
            id: "b".into(),
            name: "Atlas".into(),
            chat_id: "bot-chat".into(),
            ..test_fixtures::bot()
        }
    }

    #[test]
    fn a_question_reads_from_its_text_else_its_header() {
        let mut question = UserInputQuestion {
            id: "q".into(),
            header: "Table".into(),
            question: "Migrate invoices or credits?".into(),
            options: vec![],
            multi_select: false,
            permission: None,
            asked_by: None,
        };
        assert_eq!(question_text(&question), "Migrate invoices or credits?");
        question.question = "  ".into();
        assert_eq!(question_text(&question), "Table");
    }

    #[test]
    fn items_name_where_they_come_from() {
        let mut state = crate::state::AppState::new();
        let bot = bot();
        state.spaces = vec![cypher_proto::Space {
            id: "sp".into(),
            name: Some("web-api".into()),
            ..test_fixtures::space()
        }];
        let mut worker = cypher_proto::Chat {
            id: "s1".into(),
            title: Some("Migrate tables".into()),
            space_id: Some("sp".into()),
            ..test_fixtures::chat()
        };
        worker.started_by = Some(cypher_proto::ChatStartedBy {
            bot_id: "b".into(),
            work_id: Some("w".into()),
        });
        let mut routine_thread = cypher_proto::Chat {
            id: "t1".into(),
            title: Some("Morning brief".into()),
            ..test_fixtures::chat()
        };
        routine_thread.bot = Some(cypher_proto::BotChat::thread(
            "b",
            cypher_proto::BotOrigin::Routine,
            cypher_proto::BotThread::Routine {
                routine_id: "r".into(),
            },
        ));
        state.chats = vec![worker, routine_thread];
        let mut work = test_fixtures::bot_work("w", "b");
        work.title = "Fix invoice rounding".into();
        work.steps[0].sessions = vec!["s1".into()];
        let mut routine = test_fixtures::bot_routine("r", "b");
        routine.name = "Morning brief".into();
        state.bot_records.work = vec![work];
        state.bot_records.routines = vec![routine];
        let needs = vec![
            Need::Record(NeedsYou::Asking {
                chat_id: "s1".into(),
                work_id: Some("w".into()),
            }),
            Need::Record(NeedsYou::Asking {
                chat_id: "t1".into(),
                work_id: None,
            }),
            Need::Record(NeedsYou::Plan("w".into())),
        ];
        let items = need_items(&state, &bot, needs);
        let sources: Vec<&str> = items.iter().map(|i| i.source.as_str()).collect();
        assert_eq!(
            sources,
            [
                "Fix invoice rounding › Migrate tables",
                "Morning brief · routine",
                "Plan to approve",
            ]
        );
        let keys: Vec<&str> = items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, ["ask-s1", "ask-t1", "plan-w"]);
    }
}
