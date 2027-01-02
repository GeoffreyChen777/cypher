//! The Botboard sidebar under the header: the bot picker, a notice line
//! when something is off, then the current bot's cards, top to bottom
//! (§13.1). This file holds the cards' shared shapes, the floating card,
//! and **Projects** (each granted project with the sessions the workspace
//! runs there). A
//! card with nothing to show is not drawn; with no bots the sidebar says so and
//! offers a new one. Cards hold no state: everything is read from the main
//! state on render. A card is its list: it shows its first rows and grows
//! in place on "N more" ([`Shell::more_row`]); the detail panel
//! ([`super::panel`]) never lists a card's rows. A row opens that item
//! there, and stays highlighted while it is open.

use super::*;
use cypher_proto::{Chat, Space};

/// The cards' inner inset and corner radius (the project cards' own).
const CARD_PAD: f32 = 12.0;
const CARD_RADIUS: f32 = 12.0;

/// How many settled rows a short list keeps, on every card: what is under
/// way always shows, then this many of the rest, then "N more".
pub(super) const CARD_SHORT: usize = 3;

/// A list as its card shows it before "N more" ([`CARD_SHORT`]): every row
/// under way (`live`) and the first few of the rest, in their order. Returns
/// the rows kept and how many were left out.
pub(super) fn short_rows<T>(rows: Vec<T>, live: impl Fn(&T) -> bool) -> (Vec<T>, usize) {
    let total = rows.len();
    let mut settled = 0;
    let kept: Vec<T> = rows
        .into_iter()
        .filter(|row| {
            if live(row) {
                return true;
            }
            settled += 1;
            settled <= CARD_SHORT
        })
        .collect();
    let hidden = total - kept.len();
    (kept, hidden)
}

/// A project's key among the expanded lists.
fn project_key(space_id: &str) -> String {
    format!("project-{space_id}")
}

/// What a card's header offers at its end, on hover (or always for Topics' `+`).
pub(super) enum HeaderAction {
    /// Open a new parallel topic in this workspace (icon-only `+`).
    NewTopic(String),
    /// Add a routine: the form, in the panel.
    NewRoutine,
    /// Connect a workspace: the connect page, in the panel.
    Connect,
}

/// One project on the Projects card with the workspace's sessions there.
struct ProjectSessions {
    space: Space,
    /// The ones its short list keeps ([`short_rows`]: those working or
    /// asking, and the newest few of the rest), or all once expanded.
    sessions: Vec<SessionLine>,
    /// How many the short list leaves out.
    hidden: usize,
}

/// A workspace session's row under its project.
struct SessionLine {
    id: String,
    title: String,
    status: ChatIndicator,
    time_ago: String,
}

/// The owner's sessions in a project that the bot can read, newest activity
/// first: its live top-level sessions (subagent children ride their
/// parent's row; a workspace's own sessions are listed apart).
pub(super) fn scoped_sessions<'a>(
    scope: &BotScope,
    chats: &'a [Chat],
    space_id: &str,
) -> Vec<&'a Chat> {
    let mut sessions: Vec<&Chat> = scope
        .visible_chats(chats)
        .into_iter()
        .filter(|c| in_project(c, space_id))
        .collect();
    sessions.sort_by_key(|c| std::cmp::Reverse(c.last_message_at.unwrap_or(c.created_at)));
    sessions
}

fn in_project(chat: &Chat, space_id: &str) -> bool {
    !chat.archived
        && !chat.is_child()
        && !chat.is_workspace_session()
        && !chat.is_memory_pass()
        && chat.space_id.as_deref() == Some(space_id)
}

/// Something off about the bot, said once at the top of the board: it is
/// paused, its host is unreachable, or its last turn failed. The normal
/// case says nothing, as the project sidebar marks only an offline host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BoardNotice {
    Paused,
    Offline(String),
    Failed,
}

pub(super) fn board_notice(
    paused: bool,
    host_online: bool,
    host: &str,
    chat: ChatIndicator,
) -> Option<BoardNotice> {
    if paused {
        Some(BoardNotice::Paused)
    } else if !host_online {
        Some(BoardNotice::Offline(host.to_string()))
    } else if chat == ChatIndicator::Errored {
        Some(BoardNotice::Failed)
    } else {
        None
    }
}

/// A card's shape. Like the project sidebar's groups, cards are bare: one
/// plate floats under the focused card ([`focused_card`]) and glides when
/// focus moves.
pub(super) fn card(_theme: &Theme) -> gpui::Div {
    div().rounded(px(CARD_RADIUS)).flex().flex_col()
}

/// The card a panel item belongs to (its row or header opened it). Hidden
/// threads go to what owns them; `thread_kind` reads a thread chat's kind,
/// `scoped_routine` reports whether a routine id is currently nested on an
/// open topic's child spine rather than in Lower Zone standing Routines.
pub(super) fn card_of(
    item: &PanelItem,
    thread_kind: impl Fn(&str) -> Option<cypher_proto::BotThread>,
    scoped_routine: impl Fn(&str) -> bool,
) -> &'static str {
    match item {
        PanelItem::Project(_) | PanelItem::Session(_) => "projects",
        PanelItem::NeedsYou | PanelItem::Need(_) | PanelItem::Plan(_) | PanelItem::Review(_) => {
            "needs"
        }
        PanelItem::WorkItem(_) => "topics",
        // A result notice names a routine's run or an ended plan.
        PanelItem::Post(id) if id.starts_with("routine-") => "schedule",
        PanelItem::Post(_) => "topics",
        PanelItem::Routine(id) => {
            if scoped_routine(id) {
                "topics"
            } else {
                "schedule"
            }
        }
        PanelItem::NewRoutine => "schedule",
        // Global Workspace views open from the sidebar header toolbar into the
        // centered sheet, so no sidebar card floats under them.
        PanelItem::Activity | PanelItem::Topic(_) | PanelItem::History => "chat",
        PanelItem::Connection(_) | PanelItem::Invite => "network",
        PanelItem::Thread(chat_id) => match thread_kind(chat_id) {
            Some(
                cypher_proto::BotThread::Routine { routine_id }
                | cypher_proto::BotThread::RoutineSession { routine_id },
            ) => {
                if scoped_routine(&routine_id) {
                    "topics"
                } else {
                    "schedule"
                }
            }
            Some(cypher_proto::BotThread::Peer { .. }) => "network",
            _ => "topics",
        },
    }
}

/// The card that floats: the open panel item's, while it is drawn. With
/// the panel shut nothing floats, as no project does without a selected
/// session; only the no-bots card stands on its own.
pub(super) fn focused_card(
    wanted: Option<&'static str>,
    drawn: &[&'static str],
) -> Option<&'static str> {
    wanted
        .filter(|key| drawn.contains(key))
        .or_else(|| drawn.contains(&"empty").then_some("empty"))
}

impl Shell {
    /// Everything under the sidebar header on the Botboard:
    /// - **Upper Zone (Dynamic Topic Tree)**: aggregated `Needs you` (when
    ///   non-empty) and `Topics` (open parallel topics + strictly shallow
    ///   2-level child spines for live/unread `Work` and topic-scoped
    ///   `Routine` items). Live `Work` is NEVER duplicated as a separate
    ///   top-level card.
    /// - Subtle `zone-div` hairline.
    /// - **Lower Zone (Shared Workspace Base)**: directly visible standing
    ///   `Routines`, `Projects`, and `Connections` (`History` and `Memory`
    ///   live in the sidebar header Workspace toolbar).
    pub(in crate::shell) fn render_board_sidebar(
        &mut self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (synced, bot) = {
            let state = self.state.read(cx);
            (
                state.bots_synced,
                current_bot(&state.bots, self.settings.botboard_bot.as_deref()).cloned(),
            )
        };
        let mut column = div()
            .flex()
            .flex_col()
            .gap(px(GROUP_CARD_GAP))
            .pb(px(Theme::SPACE_SM));
        if let Some(notice) = bot
            .as_ref()
            .and_then(|bot| self.render_board_notice(bot, theme, cx))
        {
            column = column.child(notice);
        }
        self.board.plate.begin_render();

        enum SidebarEntry {
            Card(&'static str, AnyElement),
            ZoneDiv,
        }

        let entries: Vec<SidebarEntry> = match bot {
            Some(ref bot) => {
                let focused_chat = self.focused_topic_chat(&bot.id, cx).unwrap_or_default();
                let beside_chat = self.board.beside_topic.clone();
                let archived_ids: std::collections::HashSet<&str> = self
                    .board
                    .topics
                    .archiving
                    .keys()
                    .map(String::as_str)
                    .collect();
                let projection = {
                    let state = self.state.read(cx);
                    super::topics::project_two_zone_sidebar_with_archived(
                        state,
                        bot,
                        &focused_chat,
                        beside_chat.as_deref(),
                        &archived_ids,
                        Utc::now(),
                    )
                };
                let mut out: Vec<SidebarEntry> = Vec::new();
                // Upper Zone: aggregated Needs you (when non-empty) + Topics with 2-level spines.
                if let Some(needs) = self.render_needs_card(bot, theme, cx) {
                    out.push(SidebarEntry::Card("needs", needs));
                }
                out.push(SidebarEntry::Card(
                    "topics",
                    self.render_topics_card(bot, &projection, theme, cx),
                ));
                // Lower Zone: directly visible Shared Workspace Base.
                let mut lower: Vec<SidebarEntry> = Vec::new();
                if let Some(schedule) =
                    self.render_schedule_card(bot, &projection.standing_routines, theme, cx)
                {
                    lower.push(SidebarEntry::Card("schedule", schedule));
                }
                if let Some(projects) = self.render_projects_card(bot, theme, cx) {
                    lower.push(SidebarEntry::Card("projects", projects));
                }
                if let Some(network) = self.render_network_card(bot, theme, cx) {
                    lower.push(SidebarEntry::Card("network", network));
                }
                if !lower.is_empty() {
                    // Subtle zone-div hairline separating Upper Zone from Shared Workspace Base.
                    out.push(SidebarEntry::ZoneDiv);
                    out.extend(lower);
                }
                out
            }
            None if synced => vec![SidebarEntry::Card("empty", render_board_empty(theme, cx))],
            None => Vec::new(),
        };

        let wanted = self.board.panel.as_ref().map(|item| {
            let state = self.state.read(cx);
            let open_ids: Vec<String> = bot
                .as_ref()
                .map(|b| {
                    cypher_proto::all_open_topics(&state.bot_records.segments, &b.id)
                        .into_iter()
                        .filter(|s| !self.is_topic_archiving(&s.chat_id))
                        .map(|s| s.chat_id.clone())
                        .collect()
                })
                .unwrap_or_default();
            card_of(
                item,
                |chat_id| {
                    state
                        .chats
                        .iter()
                        .find(|c| c.id == chat_id)
                        .and_then(|c| c.bot.as_ref())
                        .map(|marker| marker.thread.clone())
                },
                |routine_id| {
                    state
                        .bot_records
                        .routines
                        .iter()
                        .find(|r| r.id == routine_id)
                        .and_then(|r| r.topic_chat_id.as_deref())
                        .is_some_and(|tid| open_ids.iter().any(|open| open == tid))
                },
            )
        });
        let drawn: Vec<&'static str> = entries
            .iter()
            .filter_map(|e| match e {
                SidebarEntry::Card(key, _) => Some(*key),
                SidebarEntry::ZoneDiv => None,
            })
            .collect();
        let focused = focused_card(wanted, &drawn);
        if focused != self.board.focused_card {
            let previous = std::mem::replace(&mut self.board.focused_card, focused);
            // Never on first paint: the plate appears where it belongs.
            if previous.is_some() {
                self.board.focus_tween = Some(WidthTween::new(0.0, 1.0));
                self.board.plate.begin_glide();
            }
        }
        let plate = self.board.plate.element(
            self.board.focused_card.map(str::to_string),
            self.eval_tween_with(self.board.focus_tween, 1.0, super::super::RESORT),
            theme.clone(),
        );
        let list = div()
            .relative()
            .flex()
            .flex_col()
            .gap(px(GROUP_CARD_GAP))
            // First, so it paints under every card after they all
            // prepainted.
            .child(plate)
            .children(entries.into_iter().map(|entry| {
                match entry {
                    SidebarEntry::Card(key, card) => div()
                        .relative()
                        .child(self.board.plate.probe(key.to_string()))
                        .child(card)
                        .into_any_element(),
                    SidebarEntry::ZoneDiv => div()
                        .id("bot-zone-div")
                        .debug_selector(|| "bot-zone-div".into())
                        .mx(px(10.0))
                        .my(px(2.0))
                        .h(px(1.0))
                        .bg(crate::kit::theme::hairline(0.09))
                        .into_any_element(),
                }
            }));
        column.child(list).into_any_element()
    }

    /// The notice line under the picker ([`board_notice`]), `None` while
    /// all is well. A pause offers Resume in place.
    fn render_board_notice(
        &self,
        bot: &Bot,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active_chat = self
            .focused_topic_chat(&bot.id, cx)
            .unwrap_or_else(|| bot.chat_id.clone());
        let notice = {
            let state = self.state.read(cx);
            let now = Utc::now();
            let chat = state
                .chats
                .iter()
                .find(|c| c.id == active_chat)
                .map(|chat| state.display_status_for(chat, now))
                .unwrap_or(ChatIndicator::Idle);
            board_notice(
                bot.paused,
                state.device_online(&bot.host_device_id, now),
                state
                    .device_name(&bot.host_device_id)
                    .unwrap_or("Its device"),
                chat,
            )
        }?;
        let (glyph, text, tint) = match &notice {
            BoardNotice::Paused => (
                icons::PAUSE,
                format!("{} is paused", bot.name),
                theme.warning,
            ),
            BoardNotice::Offline(host) => (
                icons::CLOUD_OFF,
                format!("{host} is offline"),
                theme.text_muted,
            ),
            BoardNotice::Failed => (
                icons::DANGER_TRIANGLE,
                "The last run failed".to_string(),
                theme.danger,
            ),
        };
        let resume = (notice == BoardNotice::Paused).then(|| {
            let bot_id = bot.id.clone();
            let key = "bot-notice-resume";
            div()
                .id(key)
                .flex_none()
                .cursor_pointer()
                .text_color(motion::hover_blend(key, theme.text_muted, theme.text))
                .on_hover(motion::hover_listener(key))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mutate(
                        serde_json::json!({
                            "op": "setBotPaused", "botId": bot_id, "paused": false,
                        }),
                        cx,
                    )
                }))
                .child(SharedString::from("Resume"))
        });
        Some(
            div()
                .h(px(28.0))
                .px(px(10.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .text_size(px(12.0))
                .child(
                    div()
                        .flex_none()
                        .size(px(20.0))
                        .ml(px(-3.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(glyph).size(px(13.0)).text_color(tint)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(tint)
                        .child(SharedString::from(text)),
                )
                .children(resume)
                .into_any_element(),
        )
    }

    /// The projects the workspace covers, each with the sessions the
    /// workspace runs there (the ones its plans started, its project
    /// routines'), the way the Sessions view lists a project's sessions:
    /// they are listed nowhere else. A project shows the ones working or
    /// asking and its newest few, and the rest in place on "N more". A project's row opens its page, a
    /// session's the session, live, in the panel. `None` with nothing
    /// granted.
    fn render_projects_card(
        &self,
        bot: &Bot,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let now = Utc::now();
        let ticker = self.pulse_ticker.entity_id();
        let projects: Vec<ProjectSessions> = {
            let state = self.state.read(cx);
            state
                .spaces_sorted()
                .into_iter()
                .filter(|space| bot.scope.sees_space(&space.id))
                .map(|space| {
                    let sessions: Vec<SessionLine> = state
                        .workspace_sessions(&bot.id, &space.id)
                        .into_iter()
                        .map(|chat| SessionLine {
                            id: chat.id.clone(),
                            title: transcript::single_line(&super::items::plain_markdown(
                                chat.title.as_deref().unwrap_or("New session"),
                            )),
                            status: state.display_status_for(chat, now),
                            time_ago: format_time_ago(
                                chat.last_message_at.unwrap_or(chat.created_at),
                                now,
                            ),
                        })
                        .collect();
                    let live = |line: &SessionLine| {
                        matches!(
                            line.status,
                            ChatIndicator::Working | ChatIndicator::AwaitingInput
                        )
                    };
                    let (sessions, hidden) =
                        if self.board.expanded.contains(&project_key(&space.id)) {
                            let hidden = short_rows(
                                sessions.iter().map(live).collect::<Vec<bool>>(),
                                |live| *live,
                            )
                            .1;
                            (sessions, hidden)
                        } else {
                            short_rows(sessions, live)
                        };
                    ProjectSessions {
                        space: space.clone(),
                        sessions,
                        hidden,
                    }
                })
                .collect()
        };
        if projects.is_empty() {
            return None;
        }
        let open = self.board.panel.clone();
        let header = self.card_header(
            "projects",
            "bot-projects-header",
            "Projects",
            projects.len(),
            None,
            None,
            theme,
            cx,
        );
        let mut rows: Vec<AnyElement> = Vec::new();
        for project in projects {
            let space = project.space;
            let item = PanelItem::Project(space.id.clone());
            let selected = open.as_ref() == Some(&item);
            let tint = crate::appearance::space_style::space_color(space.color.as_deref(), theme)
                .unwrap_or(theme.text_muted);
            let glyph = crate::appearance::space_style::space_icon(space.icon.as_deref());
            let project_item = item.clone();
            let project_summary = {
                let state = self.state.read(cx);
                let live_ws = project
                    .sessions
                    .iter()
                    .filter(|s| {
                        matches!(
                            s.status,
                            ChatIndicator::Working | ChatIndicator::AwaitingInput
                        )
                    })
                    .count();
                let active_scoped = scoped_sessions(&bot.scope, &state.chats, &space.id)
                    .into_iter()
                    .filter(|c| {
                        matches!(
                            state.display_status_for(c, now),
                            ChatIndicator::Working | ChatIndicator::AwaitingInput
                        )
                    })
                    .count();
                let active_total = live_ws + active_scoped;
                let worktrees: std::collections::HashSet<&str> = state
                    .chats
                    .iter()
                    .filter(|c| !c.archived && c.space_id.as_deref() == Some(space.id.as_str()))
                    .filter_map(|c| c.cwd.as_deref())
                    .filter(|cwd| *cwd != space.path.as_str())
                    .collect();
                let mut parts: Vec<String> = Vec::new();
                if active_total > 0 {
                    parts.push(format!("{active_total} active"));
                }
                if !worktrees.is_empty() {
                    parts.push(format!("{} wt", worktrees.len()));
                }
                (!parts.is_empty()).then(|| card_corner(parts.join(" · "), None, theme))
            };
            rows.push(
                card_item(
                    &format!("bot-project-{}", space.id),
                    Some(card_glyph(glyph, tint.opacity(0.82))),
                    space.display_name().to_string(),
                    project_summary,
                    selected,
                    theme,
                )
                .font_weight(gpui::FontWeight::MEDIUM)
                .on_click(
                    cx.listener(move |this, _, _, cx| this.open_panel(project_item.clone(), cx)),
                )
                .into_any_element(),
            );
            let more = project.hidden;
            for session in project.sessions {
                let item = PanelItem::Session(session.id.clone());
                let menu_id = session.id.clone();
                let selected = open.as_ref() == Some(&item);
                // Its state is its mark, at the left like every row's on
                // this panel (under its project's glyph); the right keeps
                // to when it last moved. A session at rest has no mark.
                let mark = match session.status {
                    ChatIndicator::Working => Some(super::items::ring_mark(
                        super::items::RingState::Running,
                        (0, 0),
                        ticker,
                        theme,
                    )),
                    ChatIndicator::AwaitingInput => {
                        Some(card_glyph(icons::QUESTION_CIRCLE, theme.warning))
                    }
                    ChatIndicator::Errored => Some(card_glyph(icons::CLOSE_CIRCLE, theme.danger)),
                    // Defense-in-depth: workspace sessions settle to Idle in
                    // `chat_indicator`; never paint a green check on Projects
                    // card rows.
                    ChatIndicator::Completed | ChatIndicator::Idle => None,
                };
                rows.push(
                    card_item(
                        &format!("bot-session-{}", session.id),
                        mark,
                        session.title,
                        Some(card_corner(session.time_ago, None, theme)),
                        selected,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.open_panel(item.clone(), cx)))
                    // A session's own menu (rename, archive, delete), as on
                    // its row in the Sessions view.
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.menus.chat.open((menu_id.clone(), event.position));
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
                );
            }
            rows.extend(self.more_row(project_key(&space.id), more, theme, cx));
        }
        Some(self.fold_card("projects", header, rows, theme))
    }

    /// A full card's header, the project card header's twin: 36px tall, its
    /// title in text (semibold only on the focused card, medium elsewhere,
    /// as the project sidebar weighs its projects), and a count only when
    /// `count_tint` gives it one (Needs you). A click folds the card to this
    /// row and back, as a project header does. `action` is the one small
    /// button at its end, shown on hover. A header never opens the card's
    /// list in the panel: the list is the card, which grows in place
    /// ([`Self::more_row`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn card_header(
        &self,
        card: &'static str,
        key: &'static str,
        title: &'static str,
        count: usize,
        action: Option<HeaderAction>,
        count_tint: Option<gpui::Hsla>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let button = action.map(|action| {
            let (glyph, tip, open, selector) = match &action {
                HeaderAction::NewTopic(_) => {
                    (icons::PLUS, "New topic", true, Some("bot-topics-new"))
                }
                HeaderAction::NewRoutine => (icons::PLUS, "New routine", false, None),
                HeaderAction::Connect => (icons::PLUS, "Connect a workspace", false, None),
            };
            let shown = if open { 1.0 } else { motion::hover_t(key) };
            let button_key = SharedString::from(format!("{key}-action"));
            div()
                .id(button_key.clone())
                .when_some(selector, |el, sel| el.debug_selector(move || sel.into()))
                .flex_none()
                .size(px(22.0))
                .mr(px(-5.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .bg(motion::hover_blend(
                    &button_key,
                    crate::kit::theme::wash(0.0),
                    crate::kit::theme::wash(0.12),
                ))
                .on_hover(motion::hover_listener(button_key.clone()))
                .tooltip(move |_, cx| {
                    cx.new(|_| super::super::session::FindTooltip(tip.into()))
                        .into()
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    match &action {
                        HeaderAction::NewTopic(bot_id) => {
                            this.confirm_open_workspace_topic(bot_id.clone(), None, None, cx)
                        }
                        HeaderAction::NewRoutine => this.open_job_form(
                            super::schedule::FormTarget::NewRoutine,
                            Some(window),
                            cx,
                        ),
                        HeaderAction::Connect => this.open_connect(cx),
                    }
                }))
                .child(icon(glyph).size(px(11.0)).text_color(motion::hover_blend(
                    &button_key,
                    theme.text_muted.opacity(0.8 * shown),
                    theme.text,
                )))
        });
        header_frame(key, title, self.card_focused(card, cx), theme)
            .pr(px(7.0))
            .cursor_pointer()
            .on_hover(motion::hover_listener(key))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_card(card, cx)))
            // Only a count that asks for attention (Needs you's amber); the
            // rows already show how many there are.
            .children(count_tint.map(|tint| {
                div()
                    .flex_none()
                    .text_size(px(11.5))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(tint)
                    .child(SharedString::from(count.to_string()))
            }))
            .child(div().flex_1())
            .children(button)
    }

    /// The last row of a list that holds more than it shows: "N more"
    /// brings the rest in, in place, and "Show less" puts them away again.
    /// `None` when the list is whole and was never expanded. `key` names
    /// the list among the expanded ones; `hidden` is what the short list
    /// leaves out.
    pub(super) fn more_row(
        &self,
        key: String,
        hidden: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let expanded = self.board.expanded.contains(&key);
        if hidden == 0 {
            return None;
        }
        let label = if expanded {
            "Show less".to_string()
        } else {
            format!("{hidden} more")
        };
        // Each of its two faces is a row of its own (id and hover fade).
        let row_key = format!("bot-{}-{key}", if expanded { "less" } else { "more" });
        let fade_key = row_key.clone();
        Some(
            more_label(&row_key, label, theme)
                .on_click(cx.listener(move |this, _, _, cx| {
                    // The click moves the row out from under the pointer
                    // (the list grows or shrinks), and nothing tells a row
                    // that the pointer left it that way: without this its
                    // hover tint stays on, here and when it comes back.
                    motion::set_hover(&fade_key, false, true);
                    if !this.board.expanded.remove(&key) {
                        this.board.expanded.insert(key.clone());
                    }
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// Whether the list `key` shows every row ([`Self::more_row`]).
    pub(super) fn list_expanded(&self, key: &str) -> bool {
        self.board.expanded.contains(key)
    }

    /// A full card: its header over its rows, or the header alone while it
    /// is folded.
    pub(super) fn fold_card(
        &self,
        card: &'static str,
        header: impl IntoElement,
        rows: impl IntoIterator<Item = impl IntoElement>,
        theme: &Theme,
    ) -> AnyElement {
        if self.board.collapsed.contains(card) {
            return super::board::card(theme).child(header).into_any_element();
        }
        card_with_rows(header, rows, theme)
    }

    fn toggle_card(&mut self, card: &'static str, cx: &mut Context<Self>) {
        if !self.board.collapsed.remove(card) {
            self.board.collapsed.insert(card);
        }
        cx.notify();
    }

    /// Whether `card` is the one floating: the open panel item's card
    /// ([`focused_card`]).
    pub(super) fn card_focused(&self, card: &str, cx: &App) -> bool {
        let wanted = self.board.panel.as_ref().map(|item| {
            let state = self.state.read(cx);
            let open_ids: Vec<String> =
                current_bot(&state.bots, self.settings.botboard_bot.as_deref())
                    .map(|b| {
                        cypher_proto::all_open_topics(&state.bot_records.segments, &b.id)
                            .into_iter()
                            .filter(|s| !self.is_topic_archiving(&s.chat_id))
                            .map(|s| s.chat_id.clone())
                            .collect()
                    })
                    .unwrap_or_default();
            card_of(
                item,
                |chat_id| {
                    state
                        .chats
                        .iter()
                        .find(|c| c.id == chat_id)
                        .and_then(|c| c.bot.as_ref())
                        .map(|marker| marker.thread.clone())
                },
                |routine_id| {
                    state
                        .bot_records
                        .routines
                        .iter()
                        .find(|r| r.id == routine_id)
                        .and_then(|r| r.topic_chat_id.as_deref())
                        .is_some_and(|tid| open_ids.iter().any(|open| open == tid))
                },
            )
        });
        wanted == Some(card)
    }
}

/// The header row both full and empty cards start from: glyph and title on
/// the project header's grid.
/// A card row's margin inside the card, and where its mark starts inside
/// the row: together the card title's inset, 11px.
pub(super) const ROW_MARGIN: f32 = 4.0;
pub(super) const ROW_MARK_INSET: f32 = CARD_TITLE_INSET - ROW_MARGIN;
/// The gap between a row's mark and its title: the title then starts where
/// the switcher's workspace name does.
const ROW_MARK_GAP: f32 = 9.0;

/// Where a card's title starts: under the workspace switcher's icon (19px
/// from the window edge; the card itself starts at 8), its rows indented
/// below it.
const CARD_TITLE_INSET: f32 = 11.0;

pub(super) fn header_frame(
    key: &'static str,
    title: &'static str,
    focused: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(key)
        .h(px(GROUP_CARD_HEADER_HEIGHT))
        .flex_none()
        // Text only (the icons stay on the rows): a heading flush with the
        // switcher's icon, its rows indented below it.
        .pl(px(CARD_TITLE_INSET))
        .pr(px(10.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .child(
            div()
                .flex_none()
                .text_size(px(12.5))
                .line_height(px(18.0))
                .font_weight(if focused {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::MEDIUM
                })
                .text_color(theme.text)
                .child(SharedString::from(title)),
        )
}

/// One item on a card, drawn like a session row under its project: a
/// single line, its small mark under the card's title and the switcher's
/// icon (or, without one, its title on the titles' column), the title at
/// the session rows' 12.5 and 80% ink until hovered or open, and a quiet
/// corner for its time or state. Detail lives in the panel, not here.
pub(super) fn card_item(
    key: &str,
    mark: Option<AnyElement>,
    title: impl Into<SharedString>,
    corner: Option<AnyElement>,
    selected: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    card_item_detail(key, mark, title, corner, None, selected, theme)
}

/// [`card_item`] with `detail` under its title, on the titles' column: a
/// running item's current step over its small progress bar. The mark and
/// the corner stay on the title's line.
pub(super) fn card_item_detail(
    key: &str,
    mark: Option<AnyElement>,
    title: impl Into<SharedString>,
    corner: Option<AnyElement>,
    detail: Option<AnyElement>,
    selected: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let title = div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(px(12.5))
        .line_height(px(16.0))
        .child(title.into())
        .into_any_element();
    card_row(key, mark, title, corner, detail, selected, theme)
}

/// [`card_item`] whose title is followed by a quieter `aside` on the same
/// line ("Dana Kim · Scout": who, then which of theirs).
pub(super) fn card_item_aside(
    key: &str,
    mark: Option<AnyElement>,
    title: impl Into<SharedString>,
    aside: Option<String>,
    corner: Option<AnyElement>,
    selected: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let title = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_row()
        .gap(px(4.0))
        .text_size(px(12.5))
        .line_height(px(16.0))
        .child(div().min_w_0().truncate().child(title.into()))
        .children(aside.map(|aside| {
            div()
                .min_w_0()
                .truncate()
                .text_color(theme.text_muted.opacity(0.7))
                .child(SharedString::from(format!("· {aside}")))
        }))
        .into_any_element();
    card_row(key, mark, title, corner, None, selected, theme)
}

/// A card's row around its `title` element (see [`card_item`]).
fn card_row(
    key: &str,
    mark: Option<AnyElement>,
    title: AnyElement,
    corner: Option<AnyElement>,
    detail: Option<AnyElement>,
    selected: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let hover = crate::appearance::surface_style::sidebar_hover(theme);
    let selected_wash = crate::appearance::surface_style::sidebar_selected(theme);
    let rest_bg = if selected {
        selected_wash
    } else {
        crate::kit::theme::wash(0.0)
    };
    let hover_bg = if selected { selected_wash } else { hover };
    let rest_text = if selected {
        theme.text
    } else {
        theme.text.opacity(0.8)
    };
    let has_mark = mark.is_some();
    let line = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(ROW_MARK_GAP))
                .when_some(mark, |el, mark| {
                    el.child(
                        div()
                            .flex_none()
                            .size(px(14.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(mark),
                    )
                })
                .child(title),
        )
        .children(corner);
    div()
        .id(SharedString::from(key.to_string()))
        .flex()
        .flex_col()
        .rounded(px(8.0))
        .mx(px(ROW_MARGIN))
        .mb(px(2.0))
        // The mark under the switcher's icon (and the card's title), the
        // title under the workspace's name; a row without a mark keeps its
        // title on that column.
        .pl(px(if has_mark {
            ROW_MARK_INSET
        } else {
            ROW_MARK_INSET + 14.0 + ROW_MARK_GAP
        }))
        .pr(px(8.0))
        .py(px(6.0))
        .cursor_pointer()
        .text_color(motion::hover_blend(key, rest_text, theme.text))
        .bg(motion::hover_blend(key, rest_bg, hover_bg))
        .on_hover(motion::hover_listener(key.to_string()))
        .child(line)
        .children(detail.map(|detail| {
            div()
                .pl(px(if has_mark { 14.0 + ROW_MARK_GAP } else { 0.0 }))
                .child(detail)
        }))
}

/// The quiet last line of a list that holds more than it shows ("2 more",
/// "Show less"): a small label under the rows' titles, in the corners'
/// faint ink, with no wash of its own. Hovering it only firms the ink up.
pub(super) fn more_label(
    key: &str,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(key.to_string()))
        .flex()
        .flex_row()
        .mx(px(ROW_MARGIN))
        .mb(px(2.0))
        // On the titles' column, like a row without a mark.
        .pl(px(ROW_MARK_INSET + 14.0 + ROW_MARK_GAP))
        .pr(px(8.0))
        .py(px(4.0))
        .cursor_pointer()
        .text_size(px(10.5))
        .line_height(px(14.0))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(motion::hover_blend(
            key,
            theme.text_muted.opacity(0.5),
            theme.text_muted,
        ))
        .on_hover(motion::hover_listener(key.to_string()))
        .child(label.into())
}

/// A card row's corner: the session rows' 10px time-and-state note, in the
/// sub-line ink unless `color` says otherwise (amber when something asks).
pub(super) fn card_corner(
    text: impl Into<SharedString>,
    color: Option<gpui::Hsla>,
    theme: &Theme,
) -> AnyElement {
    div()
        .flex_none()
        .text_size(px(10.0))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(color.unwrap_or(theme.text_muted.opacity(0.5)))
        .child(text.into())
        .into_any_element()
}

/// A card's mark glyph at the session rows' agent-mark size.
pub(super) fn card_glyph(path: &'static str, tint: gpui::Hsla) -> AnyElement {
    icon(path)
        .size(px(13.0))
        .flex_none()
        .text_color(tint)
        .into_any_element()
}

/// A card: its header over its rows, with the project card's body padding.
pub(super) fn card_with_rows(
    header: impl IntoElement,
    rows: impl IntoIterator<Item = impl IntoElement>,
    theme: &Theme,
) -> AnyElement {
    card(theme)
        .child(header)
        .child(
            div()
                .flex()
                .flex_col()
                .pb(px(GROUP_CARD_BODY_PADDING))
                .children(rows),
        )
        .into_any_element()
}

/// No bots yet: one line and the way to make one.
fn render_board_empty(theme: &Theme, cx: &mut Context<Shell>) -> AnyElement {
    card(theme)
        .p(px(CARD_PAD))
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(13.5))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(SharedString::from("No workspaces yet")),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(
                    "A workspace looks after the projects you give it: it answers, plans and runs work.",
                )),
        )
        .child(
            div().mt(px(8.0)).flex().child(
                popover::btn_primary(theme, "New workspace")
                    .id("board-empty-new-bot")
                    .on_click(cx.listener(|this, _, _, cx| this.open_bot_dialog(None, cx))),
            ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures;

    fn chat(id: &str, space: &str, minutes: i64) -> Chat {
        Chat {
            id: id.into(),
            space_id: Some(space.into()),
            created_at: chrono::DateTime::<Utc>::UNIX_EPOCH + chrono::TimeDelta::minutes(minutes),
            ..test_fixtures::chat()
        }
    }

    fn selected(ids: &[&str]) -> BotScope {
        BotScope {
            projects: ProjectGrant::Selected {
                space_ids: ids.iter().map(|id| (*id).into()).collect(),
            },
            ..Default::default()
        }
    }

    #[test]
    fn one_card_floats_the_open_items_else_status() {
        let none = |_: &str| None;
        let not_scoped = |_: &str| false;
        let scoped = |id: &str| id == "r-scoped";
        assert_eq!(
            card_of(&PanelItem::Project("a".into()), none, not_scoped),
            "projects"
        );
        assert_eq!(
            card_of(&PanelItem::Plan("w".into()), none, not_scoped),
            "needs"
        );
        assert_eq!(
            card_of(&PanelItem::Need("approval-1".into()), none, not_scoped),
            "needs"
        );
        assert_eq!(
            card_of(&PanelItem::WorkItem("w".into()), none, not_scoped),
            "topics"
        );
        assert_eq!(
            card_of(&PanelItem::Routine("r".into()), none, scoped),
            "schedule"
        );
        assert_eq!(
            card_of(&PanelItem::Routine("r-scoped".into()), none, scoped),
            "topics"
        );
        let routine = |_: &str| {
            Some(cypher_proto::BotThread::Routine {
                routine_id: "r".into(),
            })
        };
        assert_eq!(
            card_of(&PanelItem::Thread("t".into()), routine, not_scoped),
            "schedule"
        );
        let session = |_: &str| {
            Some(cypher_proto::BotThread::RoutineSession {
                routine_id: "r".into(),
            })
        };
        assert_eq!(
            card_of(&PanelItem::Thread("t".into()), session, not_scoped),
            "schedule"
        );
        assert_eq!(
            card_of(&PanelItem::Thread("t".into()), none, not_scoped),
            "topics"
        );
        let drawn = ["needs", "topics", "projects"];
        assert_eq!(focused_card(None, &drawn), None, "nothing floats");
        assert_eq!(focused_card(Some("topics"), &drawn), Some("topics"));
        assert_eq!(focused_card(Some("schedule"), &drawn), None);
        assert_eq!(focused_card(None, &["empty"]), Some("empty"));
    }

    #[test]
    fn a_short_list_keeps_whats_under_way_and_the_first_few_of_the_rest() {
        // (id, under way), in the list's order.
        let rows = vec![
            ("a", false),
            ("b", true),
            ("c", false),
            ("d", false),
            ("e", false),
            ("f", true),
            ("g", false),
        ];
        let (kept, hidden) = short_rows(rows.clone(), |row| row.1);
        let ids: Vec<&str> = kept.iter().map(|row| row.0).collect();
        assert_eq!(ids, ["a", "b", "c", "d", "f"], "in order, live ones kept");
        assert_eq!(hidden, 2);
        // Nothing to leave out: no "N more".
        let (kept, hidden) = short_rows(rows[..4].to_vec(), |row| row.1);
        assert_eq!((kept.len(), hidden), (4, 0));
        let (kept, hidden) = short_rows(Vec::<(&str, bool)>::new(), |row| row.1);
        assert_eq!((kept.len(), hidden), (0, 0));
    }

    #[test]
    fn scoped_sessions_are_newest_first() {
        let mut newer = chat("old", "a", 1);
        newer.last_message_at =
            Some(chrono::DateTime::<Utc>::UNIX_EPOCH + chrono::TimeDelta::hours(1));
        let chats = vec![newer, chat("mid", "a", 30), chat("b", "b", 40)];
        let ids: Vec<&str> = scoped_sessions(&selected(&["a", "b"]), &chats, "a")
            .into_iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, ["old", "mid"]);
    }

    #[test]
    fn only_something_off_earns_a_notice() {
        let ok = ChatIndicator::Idle;
        assert_eq!(board_notice(false, true, "Mac", ok), None);
        assert_eq!(
            board_notice(false, false, "Mac", ok),
            Some(BoardNotice::Offline("Mac".into()))
        );
        assert_eq!(
            board_notice(true, false, "Mac", ChatIndicator::Errored),
            Some(BoardNotice::Paused),
            "a pause says the most"
        );
        assert_eq!(
            board_notice(false, true, "Mac", ChatIndicator::Errored),
            Some(BoardNotice::Failed)
        );
    }

    #[test]
    fn project_workspace_sessions_omit_done_word_while_scoped_user_sessions_keep_it() {
        use cypher_proto::{BotChat, BotOrigin, BotThread, ChatStartedBy, Session, SessionStatus};

        let now = Utc::now();
        let theme = Theme::dark();
        let unseen_in_a = |id: &str, minutes: i64| Chat {
            last_message_at: Some(
                chrono::DateTime::<Utc>::UNIX_EPOCH + chrono::TimeDelta::minutes(minutes + 1),
            ),
            last_seen_at: None,
            ..chat(id, "a", minutes)
        };
        let mut worker_done = unseen_in_a("worker-done", 10);
        worker_done.started_by = Some(ChatStartedBy {
            bot_id: "b".into(),
            work_id: Some("w1".into()),
        });
        let mut routine_done = unseen_in_a("routine-done", 11);
        routine_done.bot = Some(BotChat::thread(
            "b",
            BotOrigin::Routine,
            BotThread::RoutineSession {
                routine_id: "r1".into(),
            },
        ));
        let mut worker_errored = unseen_in_a("worker-errored", 12);
        worker_errored.started_by = Some(ChatStartedBy {
            bot_id: "b".into(),
            work_id: Some("w2".into()),
        });
        let user_done = unseen_in_a("user-done", 13);

        let mut state = crate::state::AppState::new();
        state.apply_chats(vec![worker_done, routine_done, worker_errored, user_done]);
        state.apply_sessions(vec![Session {
            chat_id: "worker-errored".into(),
            status: SessionStatus::Errored,
            updated_at: now,
            ..test_fixtures::session()
        }]);

        // Workspace "Sessions" section: finished sessions are Idle with no "Done" word;
        // unseen errored still shows "Failed".
        let ws = state.workspace_sessions("b", "a");
        let ws_statuses: Vec<(&str, ChatIndicator, Option<&str>)> = ws
            .iter()
            .map(|c| {
                let st = state.display_status_for(c, now);
                let word = super::super::items::session_word(st, &theme).map(|(w, _)| w);
                (c.id.as_str(), st, word)
            })
            .collect();
        assert_eq!(
            ws_statuses,
            [
                ("worker-errored", ChatIndicator::Errored, Some("Failed")),
                ("routine-done", ChatIndicator::Idle, None),
                ("worker-done", ChatIndicator::Idle, None),
            ]
        );

        // "Your sessions it reads" (`scoped_sessions`): ordinary unseen user sessions
        // keep Completed and the "Done" label.
        let scoped = scoped_sessions(&selected(&["a"]), &state.chats, "a");
        let scoped_statuses: Vec<(&str, ChatIndicator, Option<&str>)> = scoped
            .iter()
            .map(|c| {
                let st = state.display_status_for(c, now);
                let word = super::super::items::session_word(st, &theme).map(|(w, _)| w);
                (c.id.as_str(), st, word)
            })
            .collect();
        assert_eq!(
            scoped_statuses,
            [("user-done", ChatIndicator::Completed, Some("Done"))]
        );
    }
}
