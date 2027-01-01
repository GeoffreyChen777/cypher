//! A bot's conversation on the Botboard: the start screen a new bot opens
//! on. Its other differences live where they apply (the card's header wears
//! the bot's avatar, the composer asks "Ask <bot>…", the transcript names
//! bot tool calls). The workspace's own chat has a session's rail, dock and
//! terminal: Files and Git over its folder and each project it is granted
//! ([`crate::files::roots`]), the terminal in its folder. Its rail's side
//! panel button also stands for the board's detail panel: the right side
//! shows one of them at a time ([`super::column`]). A hidden thread (a
//! plan's, a routine's, a peer's) has neither.

use super::super::session::SlotId;
use super::*;

/// Which empty canvas a workspace chat shows before its first message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::shell) enum BotEmptyKind {
    /// Brand-new workspace with no other topics yet.
    WorkspaceStart,
    /// Empty new topic in a workspace that already has earlier/other topics.
    NewTopic,
}

/// Pure classifier for whether `state`'s selected chat should render a
/// workspace empty canvas instead of the transcript.
pub(in crate::shell) fn bot_empty_kind_for(
    state: &crate::state::AppState,
    is_sending: bool,
) -> Option<BotEmptyKind> {
    if is_sending {
        return None;
    }
    let chat = state.selected_chat_row()?;
    if crate::encryption::locked_here(chat, state.encryption.as_ref()) {
        return None;
    }
    if !crate::files::roots::is_open_workspace_chat(chat, &state.bots, &state.bot_records.segments)
    {
        return None;
    }
    let marker = chat.bot.as_ref()?;
    if chat.last_message_at.is_some()
        || !state.pending_echoes().is_empty()
        || !state
            .transcript
            .iter()
            .all(crate::transcript::is_topic_opening_only_entry)
    {
        return None;
    }
    let has_other_topic = state
        .bot_records
        .segments
        .iter()
        .any(|s| s.bot_id == marker.bot_id && s.chat_id != chat.id && s.id != chat.id);
    if has_other_topic {
        Some(BotEmptyKind::NewTopic)
    } else {
        Some(BotEmptyKind::WorkspaceStart)
    }
}

/// Questions a new bot offers, fitted to what it can see, each with its
/// glyph.
fn suggestions(bot: &Bot, state: &crate::state::AppState) -> Vec<(&'static str, String)> {
    let mut out = vec![
        (icons::PULSE, "What did I work on today?".to_string()),
        (
            icons::QUESTION_CIRCLE,
            "Which sessions are waiting on me?".to_string(),
        ),
    ];
    let first_project = state
        .spaces_sorted()
        .into_iter()
        .find(|s| bot.scope.sees_space(&s.id))
        .map(|s| s.display_name().to_string());
    if let Some(project) = first_project {
        out.push((
            icons::FOLDER,
            format!("Where do things stand in {project}?"),
        ));
    }
    out.push((
        icons::CHECKLIST,
        "What's still unfinished across my projects?".to_string(),
    ));
    out
}

/// Quiet metadata extracted for an empty New Topic canvas.
struct NewTopicCanvasData {
    chat_id: String,
    bot: Bot,
    /// Non-owner split reason (`after X h quiet`, `the last one grew long`,
    /// `moved to a new host`), omitted for manual new topics.
    split_reason: Option<String>,
    /// Previous archived topic `(segment_id, title)` linked from an auto-split
    /// rollover so the owner can peek it in the right detail panel.
    prev_archived: Option<(String, String)>,
    archived_count: usize,
    active_decision_count: usize,
}

fn new_topic_canvas_data(state: &crate::state::AppState) -> Option<NewTopicCanvasData> {
    let chat_id = state.selected_chat.as_deref()?;
    let bot = state.bot_for_chat(chat_id)?.clone();
    let records = &state.bot_records;
    let mine = cypher_proto::segments_of(&records.segments, &bot.id);
    let current_ix = mine
        .iter()
        .position(|s| s.id == chat_id || s.chat_id == chat_id);
    let current = current_ix.map(|ix| mine[ix]);
    let opening = crate::transcript::opening_post_detail(&state.transcript, chat_id);

    let reason_kind = current
        .map(|s| s.reason)
        .or_else(|| opening.as_ref().map(|(_, r, _)| *r))
        .unwrap_or(cypher_proto::SegmentReason::Owner);

    let prev_id_opt = current
        .and_then(|s| s.prev.as_deref())
        .or_else(|| opening.as_ref().and_then(|(_, _, prev)| prev.as_deref()));
    let prev_segment = match prev_id_opt {
        Some(prev_id) => mine.iter().find(|s| s.id == prev_id).copied(),
        None => current_ix.and_then(|ix| ix.checked_sub(1).map(|i| mine[i])),
    };

    let is_auto_split = matches!(
        reason_kind,
        cypher_proto::SegmentReason::Idle
            | cypher_proto::SegmentReason::Size
            | cypher_proto::SegmentReason::HostTransfer
            | cypher_proto::SegmentReason::Migration
    );
    let split_reason = if is_auto_split {
        if let Some(seg) = current {
            cypher_proto::topic_divider_reason(seg, prev_segment)
        } else if let Some((at, reason, _)) = &opening {
            let stand_in = cypher_proto::BotSegment {
                id: chat_id.to_owned(),
                bot_id: bot.id.clone(),
                chat_id: chat_id.to_owned(),
                seq: 0,
                state: Default::default(),
                reason: *reason,
                opened_at: *at,
                closed_at: None,
                range: None,
                first_at: None,
                last_at: None,
                entries: 0,
                owner_messages: 0,
                bytes: 0,
                title: None,
                summary: None,
                summary_state: Default::default(),
                pass: None,
                seal: None,
                prev: None,
                next: None,
                worktree_path: None,
            };
            cypher_proto::topic_divider_reason(&stand_in, prev_segment)
        } else {
            None
        }
    } else {
        None
    };

    let prev_archived = if split_reason.is_some() {
        prev_segment
            .filter(|p| p.state != cypher_proto::SegmentState::Open)
            .map(|p| (p.id.clone(), cypher_proto::card_title(p)))
    } else {
        None
    };

    let archived_count = mine
        .iter()
        .filter(|s| s.state != cypher_proto::SegmentState::Open)
        .count();
    let active_decision_count = cypher_proto::active_decisions(&records.decisions, &bot.id).len();

    Some(NewTopicCanvasData {
        chat_id: chat_id.to_owned(),
        bot,
        split_reason,
        prev_archived,
        archived_count,
        active_decision_count,
    })
}

impl Shell {
    /// The bot whose conversation the slot shows.
    pub(in crate::shell) fn slot_bot(&self, sid: SlotId, cx: &App) -> Option<Bot> {
        let slot = self.tiles.slots.get(&sid)?;
        let chat_id = slot.tab.chat_id()?;
        slot.state.read(cx).bot_for_chat(chat_id).cloned()
    }

    /// Whether the slot shows a bot thread with no folder to show and no
    /// commands to run: any bot conversation but a workspace's own chat
    /// (true even once the bot row is gone: the chat stays a bot chat). A
    /// project routine's session is not one: it is an ordinary coding
    /// session the workspace owns.
    pub(in crate::shell) fn slot_is_hidden_bot_thread(&self, sid: SlotId, cx: &App) -> bool {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return false;
        };
        let Some(chat_id) = slot.tab.chat_id() else {
            return false;
        };
        let state = slot.state.read(cx);
        state.chats.iter().any(|c| {
            c.id == chat_id
                && c.bot.as_ref().is_some_and(|marker| marker.is_bot_thread())
                && !crate::files::roots::is_open_workspace_chat(
                    c,
                    &state.bots,
                    &state.bot_records.segments,
                )
        })
    }

    /// Which empty workspace canvas (if any) `sid` should render instead of
    /// its transcript.
    pub(in crate::shell) fn bot_empty_kind(&self, sid: SlotId, cx: &App) -> Option<BotEmptyKind> {
        let slot = self.tiles.slots.get(&sid)?;
        let is_sending = slot.composer.read(cx).is_sending();
        bot_empty_kind_for(slot.state.read(cx), is_sending)
    }

    /// Toggle "What I was handed" on an empty New Topic canvas, fetching the
    /// frozen digest via `GetTopicDigest` lazily and storing both disclosure
    /// and payload keyed strictly by `chat_id`.
    pub(in crate::shell) fn toggle_new_topic_digest(
        &mut self,
        host_device_id: String,
        chat_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.board.new_topic_digest_open.remove(&chat_id) {
            cx.notify();
            return;
        }
        self.board.new_topic_digest_open.insert(chat_id.clone());
        let needs_fetch = !matches!(
            self.board.new_topic_digests.get(&chat_id),
            Some(crate::transcript::TopicDigest::Text(_) | crate::transcript::TopicDigest::Loading)
        );
        if needs_fetch {
            self.board
                .new_topic_digests
                .insert(chat_id.clone(), crate::transcript::TopicDigest::Loading);
            let mut params = serde_json::json!({ "chatId": chat_id });
            if !host_device_id.is_empty() {
                params["targetDeviceId"] = host_device_id.into();
            }
            let key = chat_id.clone();
            self.board_call(
                methods::GET_TOPIC_DIGEST,
                params,
                cx,
                move |this, result, cx| {
                    let digest = match result {
                        Ok(value) => crate::transcript::TopicDigest::Text(
                            value
                                .get("text")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                                .filter(|t| !t.trim().is_empty()),
                        ),
                        Err(err) => crate::transcript::TopicDigest::Failed(format!(
                            "Couldn't load it: {err}"
                        )),
                    };
                    this.board.new_topic_digests.insert(key, digest);
                    cx.notify();
                },
            );
        }
        cx.notify();
    }

    /// Minimal, quiet empty canvas for a new topic in an existing workspace:
    /// small workspace badge, "New topic", subtle subtitle (with optional
    /// auto-split origin link), and two neutral pills ("What I was handed"
    /// disclosure + "History").
    pub(in crate::shell) fn render_new_topic_canvas(
        &mut self,
        sid: SlotId,
        stack_h: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let data = {
            let slot = self.tiles.slots.get(&sid)?;
            new_topic_canvas_data(slot.state.read(cx))?
        };
        let theme = crate::appearance::chat_style::theme(cx);
        let avatar = crate::appearance::bot_style::bot_avatar(
            &data.bot.name,
            data.bot.icon.as_deref(),
            data.bot.color.as_deref(),
            40.0,
            &theme,
        );

        let subtitle = match &data.split_reason {
            Some(reason) => format!("{} · {reason}", data.bot.name),
            None => data.bot.name.clone(),
        };

        let digest_open = self.board.new_topic_digest_open.contains(&data.chat_id);
        let digest_label = if data.active_decision_count > 0 {
            format!(
                "What I was handed · {}",
                cypher_proto::topic_decisions_label(data.active_decision_count)
            )
        } else {
            "What I was handed".to_string()
        };
        let history_label = if data.archived_count > 0 {
            format!("History · {}", data.archived_count)
        } else {
            "History".to_string()
        };

        let digest_key = format!("new-topic-digest-{sid}-{}", data.chat_id);
        let digest_host = data.bot.host_device_id.clone();
        let digest_chat = data.chat_id.clone();
        let digest_pill = div()
            .id(SharedString::from(digest_key.clone()))
            .debug_selector(|| "new-topic-digest-toggle".into())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .px(px(12.0))
            .py(px(6.0))
            .rounded_full()
            .border_1()
            .border_color(theme.border)
            .bg(motion::hover_blend(
                &digest_key,
                crate::kit::theme::ink(if digest_open { 0.05 } else { 0.025 }),
                crate::kit::theme::ink(0.065),
            ))
            .cursor_pointer()
            .text_size(px(12.5))
            .text_color(theme.text_muted)
            .on_hover(motion::hover_listener(digest_key))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_new_topic_digest(digest_host.clone(), digest_chat.clone(), cx);
            }))
            .child(SharedString::from(digest_label))
            .child(
                icon(if digest_open {
                    icons::ALT_ARROW_DOWN
                } else {
                    icons::ALT_ARROW_RIGHT
                })
                .size(px(10.0))
                .text_color(theme.text_faint),
            );

        let history_key = format!("new-topic-history-{sid}-{}", data.chat_id);
        let history_pill = div()
            .id(SharedString::from(history_key.clone()))
            .debug_selector(|| "new-topic-history".into())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .px(px(12.0))
            .py(px(6.0))
            .rounded_full()
            .border_1()
            .border_color(theme.border)
            .bg(motion::hover_blend(
                &history_key,
                crate::kit::theme::ink(0.025),
                crate::kit::theme::ink(0.065),
            ))
            .cursor_pointer()
            .text_size(px(12.5))
            .text_color(theme.text_muted)
            .on_hover(motion::hover_listener(history_key))
            .on_click(cx.listener(|this, _, _, cx| {
                this.open_history(cx);
            }))
            .child(
                icon(icons::CLOCK)
                    .size(px(12.0))
                    .text_color(theme.text_faint),
            )
            .child(SharedString::from(history_label));

        let mut column = div()
            .w(px(520.0))
            .max_w_full()
            .px(px(20.0))
            .py(px(24.0))
            .flex()
            .flex_col()
            .items_center()
            .child(avatar)
            .child(
                div()
                    .mt(px(12.0))
                    .text_size(px(18.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(SharedString::from("New topic")),
            )
            .child(
                div()
                    .mt(px(4.0))
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(subtitle)),
            );

        if let Some((prev_id, prev_title)) = data.prev_archived {
            let prev_key = format!("new-topic-prev-{sid}-{}", data.chat_id);
            column = column.child(
                div()
                    .id(SharedString::from(prev_key.clone()))
                    .debug_selector(|| "new-topic-prev".into())
                    .mt(px(4.0))
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .bg(motion::hover_blend(
                        &prev_key,
                        gpui::transparent_black(),
                        crate::kit::theme::ink(0.045),
                    ))
                    .text_size(px(12.0))
                    .text_color(theme.text_faint)
                    .on_hover(motion::hover_listener(prev_key))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_panel(PanelItem::Topic(prev_id.clone()), cx);
                    }))
                    .child(SharedString::from(format!("From {prev_title}")))
                    .child(
                        icon(icons::ALT_ARROW_RIGHT)
                            .size(px(10.0))
                            .text_color(theme.text_faint),
                    ),
            );
        }

        column = column.child(
            div()
                .mt(px(18.0))
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_center()
                .gap(px(8.0))
                .child(digest_pill)
                .child(history_pill),
        );

        if digest_open {
            let text = match self.board.new_topic_digests.get(&data.chat_id) {
                Some(crate::transcript::TopicDigest::Text(Some(text))) => text.clone(),
                Some(crate::transcript::TopicDigest::Text(None)) => {
                    "Nothing: this topic started without a digest.".to_string()
                }
                Some(crate::transcript::TopicDigest::Failed(why)) => why.clone(),
                Some(crate::transcript::TopicDigest::Loading) | None => "Loading…".to_string(),
            };
            column = column.child(
                div()
                    .debug_selector(|| "new-topic-digest-body".into())
                    .mt(px(12.0))
                    .w_full()
                    .max_w(px(520.0))
                    .rounded(px(10.0))
                    .bg(crate::kit::theme::ink(0.03))
                    .border_1()
                    .border_color(theme.border)
                    .px(px(14.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .line_height(px(17.5))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(text)),
            );
        }

        Some(
            div()
                .id(("new-topic-canvas", sid))
                .debug_selector(|| "new-topic-canvas".into())
                .size_full()
                .pb(px(stack_h))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(motion::fade_in(
                    SharedString::from(format!("new-topic-canvas-in-{sid}-{}", data.chat_id)),
                    column,
                ))
                .into_any_element(),
        )
    }

    /// A new bot's start screen: who it is, what it can see, and questions
    /// to start with (a click asks one).
    pub(in crate::shell) fn render_bot_start(
        &mut self,
        sid: SlotId,
        stack_h: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bot = self.slot_bot(sid, cx)?;
        let theme = crate::appearance::chat_style::theme(cx);
        let (host, questions, has_access) = {
            let state = self.tiles.slots.get(&sid)?.state.read(cx);
            let has_access = !matches!(bot.scope.projects, ProjectGrant::None)
                || !bot.scope.include_sessions.is_empty();
            (
                state
                    .device_name(&bot.host_device_id)
                    .unwrap_or("an unknown device")
                    .to_string(),
                suggestions(&bot, state),
                has_access,
            )
        };
        let avatar = crate::appearance::bot_style::bot_avatar(
            &bot.name,
            bot.icon.as_deref(),
            bot.color.as_deref(),
            64.0,
            &theme,
        );
        let mut column = div()
            .w(px(520.0))
            .max_w_full()
            .px(px(12.0))
            .flex()
            .flex_col()
            .items_center()
            .child(avatar)
            .child(
                div()
                    .mt(px(14.0))
                    .text_size(px(20.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(SharedString::from(bot.name.clone())),
            )
            .child(
                div()
                    .mt(px(4.0))
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(format!(
                        "{} · runs on {host}",
                        bot_role(&bot.capabilities)
                    ))),
            );
        if has_access {
            // Suggested prompts: a 2×2 grid of soft cards (the familiar
            // empty-chat pattern); a click asks one.
            let cards: Vec<_> = questions
                .into_iter()
                .enumerate()
                .map(|(ix, (glyph, question))| {
                    let key = format!("bot-start-q-{sid}-{ix}");
                    let ask = question.clone();
                    div()
                        .id(SharedString::from(key.clone()))
                        .flex_1()
                        .min_w_0()
                        .h(px(76.0))
                        .p(px(12.0))
                        .rounded(px(12.0))
                        .flex()
                        .flex_col()
                        .justify_between()
                        .cursor_pointer()
                        .bg(motion::hover_blend(
                            &key,
                            crate::kit::theme::ink(0.035),
                            crate::kit::theme::ink(0.07),
                        ))
                        .on_hover(motion::hover_listener(key.clone()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(composer) =
                                this.tiles.slots.get(&sid).map(|s| s.composer.clone())
                            {
                                composer.update(cx, |c, cx| c.send_text(&ask, window, cx));
                            }
                        }))
                        .child(icon(glyph).size(px(15.0)).text_color(theme.text_muted))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .line_height(px(17.0))
                                .text_color(theme.text)
                                .child(SharedString::from(question)),
                        )
                })
                .collect();
            let mut grid = div().mt(px(28.0)).w_full().flex().flex_col().gap(px(8.0));
            let mut cards = cards.into_iter();
            while let Some(first) = cards.next() {
                let mut row = div().w_full().flex().flex_row().gap(px(8.0)).child(first);
                row = match cards.next() {
                    Some(second) => row.child(second),
                    None => row.child(div().flex_1()),
                };
                grid = grid.child(row);
            }
            column = column.child(grid);
        } else {
            let bot_id = bot.id.clone();
            column = column
                .child(
                    div()
                        .mt(px(20.0))
                        .text_size(px(13.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from("It can't see any of your sessions yet.")),
                )
                .child(
                    popover::btn_primary(&theme, "Choose what it can see")
                        .id(("bot-start-permissions", sid))
                        .mt(px(12.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_bot_dialog(Some(bot_id.clone()), cx)
                        })),
                );
        }
        Some(
            div()
                .id(("bot-start", sid))
                .size_full()
                .pb(px(stack_h))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(motion::fade_in(("bot-start-in", sid), column))
                .into_any_element(),
        )
    }
}

/// What the bot does, in a few words, from what it may do.
fn bot_role(capabilities: &cypher_proto::BotCapabilities) -> &'static str {
    if capabilities.coordinate {
        "Plans and does work across your projects"
    } else if capabilities.work_directly {
        "Answers questions and works in your projects"
    } else {
        "Answers questions about your work"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cypher_proto::BotScope;

    fn bot(scope: BotScope) -> Bot {
        Bot {
            id: "b".into(),
            name: "Bot".into(),
            icon: None,
            color: None,
            host_device_id: "dev".into(),
            chat_id: "c".into(),
            instructions: None,
            scope,
            capabilities: Default::default(),
            paused: false,
            created_at: Utc::now(),
            plans: Default::default(),
            session_choice: Default::default(),
            topics: Default::default(),
            bot_room_id: None,
            migrated_at: None,
        }
    }

    fn state() -> crate::state::AppState {
        let mut state = crate::state::AppState::new();
        state.apply_spaces(
            ["Billing", "Auth", "Web"]
                .iter()
                .map(|name| cypher_proto::Space {
                    id: name.to_lowercase(),
                    name: Some((*name).into()),
                    ..crate::test_fixtures::space()
                })
                .collect(),
        );
        state
    }

    fn selected(ids: &[&str]) -> ProjectGrant {
        ProjectGrant::Selected {
            space_ids: ids.iter().map(|id| (*id).into()).collect(),
        }
    }

    #[test]
    fn suggestions_name_a_visible_project() {
        let state = state();
        let asks = suggestions(
            &bot(BotScope {
                projects: selected(&["web"]),
                ..Default::default()
            }),
            &state,
        );
        assert!(
            asks.iter()
                .any(|(_, q)| q == "Where do things stand in Web?")
        );
        let asks = suggestions(&bot(BotScope::default()), &state);
        assert!(asks.iter().all(|(_, q)| !q.contains("stand in")));
    }

    fn topic_segment(
        id: &str,
        seq: u32,
        state: &str,
        reason: &str,
        opened_at: i64,
    ) -> cypher_proto::BotSegment {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "botId": "b",
            "chatId": id,
            "seq": seq,
            "state": state,
            "reason": reason,
            "openedAt": opened_at,
        }))
        .unwrap()
    }

    fn owner_chat(id: &str) -> cypher_proto::Chat {
        let mut c = crate::test_fixtures::chat();
        c.id = id.into();
        c.bot = Some(cypher_proto::BotChat::owner("b"));
        c.last_message_at = None;
        c
    }

    #[test]
    fn empty_canvas_distinguishes_first_workspace_from_new_topic_and_exits_on_activity() {
        let mut s = state();
        s.bots = vec![bot(BotScope::default())];
        s.chats = vec![owner_chat("c"), owner_chat("c2")];
        s.selected_chat = Some("c".into());

        // Brand-new workspace (no other segments) => WorkspaceStart.
        assert_eq!(
            bot_empty_kind_for(&s, false),
            Some(BotEmptyKind::WorkspaceStart)
        );

        // Add an earlier closed topic and switch to the new empty topic => NewTopic.
        let mut c1 = topic_segment("c1", 1, "closed", "first", 1_000);
        c1.title = Some("Earlier work".into());
        c1.last_at = Some(2_000);
        let mut c2 = topic_segment("c2", 2, "open", "idle", 2_000 + 2 * 3_600_000);
        c2.prev = Some("c1".into());
        s.bot_records.segments = vec![c1, c2];
        s.selected_chat = Some("c2".into());
        assert_eq!(bot_empty_kind_for(&s, false), Some(BotEmptyKind::NewTopic));

        // Hidden topic-opening post alone still keeps the empty New Topic canvas.
        let opening_entry = cypher_doc::SessionMessageEntry {
            id: "topic-c2".into(),
            role: cypher_doc::MessageRole::Assistant,
            created_at: 2_000 + 2 * 3_600_000,
            parts: vec![cypher_doc::MessagePart::Post {
                id: "p".into(),
                text: "New topic.".into(),
                from: cypher_proto::BotPost::Topic {
                    segment_id: "c2".into(),
                    prev_segment_id: Some("c1".into()),
                    reason: cypher_proto::SegmentReason::Idle,
                },
            }],
            ..crate::test_fixtures::entry()
        };
        s.set_transcript(vec![opening_entry.clone()]);
        assert_eq!(bot_empty_kind_for(&s, false), Some(BotEmptyKind::NewTopic));

        // Auto-split canvas data carries the split reason and previous archived topic.
        let data = new_topic_canvas_data(&s).expect("canvas data");
        assert_eq!(data.split_reason.as_deref(), Some("after 2 h quiet"));
        assert_eq!(
            data.prev_archived,
            Some(("c1".into(), "Earlier work".into()))
        );
        assert_eq!(data.archived_count, 1);

        // Sending in progress immediately exits the empty canvas.
        assert_eq!(bot_empty_kind_for(&s, true), None);

        // Hydrating chat with last_message_at set exits the empty canvas.
        s.chats[1].last_message_at = Some(Utc::now());
        assert_eq!(bot_empty_kind_for(&s, false), None);
        s.chats[1].last_message_at = None;

        // First real message or Routine seed exits the empty canvas.
        let user_entry = cypher_doc::SessionMessageEntry {
            id: "m1".into(),
            role: cypher_doc::MessageRole::User,
            parts: vec![cypher_doc::MessagePart::Text {
                id: "t1".into(),
                text: "hello".into(),
                agent_text: None,
            }],
            ..crate::test_fixtures::entry()
        };
        s.set_transcript(vec![opening_entry, user_entry]);
        assert_eq!(bot_empty_kind_for(&s, false), None);

        // Manual owner new topic omits split_reason and prev_archived.
        s.set_transcript(Vec::new());
        s.bot_records.segments[1].reason = cypher_proto::SegmentReason::Owner;
        let manual = new_topic_canvas_data(&s).expect("manual canvas data");
        assert_eq!(manual.split_reason, None);
        assert_eq!(manual.prev_archived, None);
    }
}
