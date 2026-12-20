//! A workspace chat in topics on the Botboard
//! (docs/design/workspace-segments.md §8): the glue around the transcript's
//! topic lead ([`crate::transcript::TopicLead`]).
//!
//! - **Earlier topics** are folded cards above the current topic; a card's
//!   **Open** shows one in the detail panel, read-only, loaded only then
//!   (`WatchDocMessages` through a session context, evicted with it).
//!   A legacy range shows only its own entries. The right side is where
//!   details go on the Botboard, and a topic's doc keys everything it draws
//!   (attachments, plans, tool output) by its own chat, which a second doc
//!   spliced into the live chat's list would not.
//! - **A rollover** (`Bot.chatId` moves): the slot follows the new topic and
//!   takes the draft, staged files and terminal with it; an owner reading
//!   back in the old topic keeps reading it in the panel.
//! - **New topic** sends `/topic` from the workspace chat's composer.
//! - The divider's **What I was handed** is fetched from the host
//!   (`GetTopicDigest`) the first time it opens.

use super::panel::PanelHead;
use super::*;
use cypher_proto::{BotSegment, card_title};

/// The workspace settings' "New topic after" choices (`Bot.topics`), in
/// minutes; 0 is never.
pub(super) const IDLE_CHOICES: [(u32, &str); 5] = [
    (120, "2 h"),
    (360, "6 h"),
    (720, "12 h"),
    (1440, "24 h"),
    (0, "Never"),
];

/// What New topic sends (the engine-run command, docs/design/commands.md).
pub(super) const NEW_TOPIC_COMMAND: &str = "/topic";

/// The chat that holds topic `segment_id`: itself, or the old chat a
/// legacy range (`<chatId>:<n>`) is part of.
pub(super) fn topic_doc(segment_id: &str) -> &str {
    segment_id.split(':').next().unwrap_or(segment_id)
}

/// A rollover the board slot should follow with its draft: the same
/// workspace, its chat moved from `bound` to `wanted`.
pub(super) fn rollover(
    bound: Option<(&str, Option<&str>)>,
    wanted: Option<(&str, &str)>,
) -> Option<(String, String)> {
    let (bound_chat, bound_bot) = bound?;
    let (wanted_chat, wanted_bot) = wanted?;
    (bound_bot == Some(wanted_bot) && bound_chat != wanted_chat)
        .then(|| (bound_chat.to_string(), wanted_chat.to_string()))
}

/// The topic pages' own state on the board.
#[derive(Default)]
pub(in crate::shell) struct TopicsUi {
    pub history: Option<super::history::HistoryUi>,
    pub decisions: super::decisions::DecisionsUi,
    /// A jump into an earlier topic waiting for its panel's transcript:
    /// the topic, the entry and the words to highlight.
    pub reveal: Option<(String, String, Option<String>)>,
    /// The topic panels' transcripts' events (a plan card's Details…), by
    /// chat id.
    peek_events: std::collections::HashMap<String, Subscription>,
}

impl Shell {
    /// The board slot's chat moved to a new topic of the same workspace:
    /// hand the old slot's unsent draft, staged files and terminal to the
    /// new topic (the old slot was disposed, which stashed them), and keep
    /// an owner who was reading back in the old topic reading it.
    pub(super) fn hand_over_topic(
        &mut self,
        from: &str,
        to: &str,
        reading: bool,
        keep_terminal: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.closed_tabs.drafts.remove(from) {
            self.closed_tabs.drafts.insert(to.to_string(), draft);
        }
        if let Some(terminal) = self.closed_tabs.terminals.remove(from) {
            if keep_terminal {
                self.closed_tabs.terminals.insert(to.to_string(), terminal);
            } else {
                terminal.update(cx, |terminal, cx| terminal.close_all(cx));
            }
        }
        if reading && self.board.panel.is_none() {
            let segment = {
                let state = self.state.read(cx);
                state
                    .bot_records
                    .segments
                    .iter()
                    .find(|s| s.chat_id == from && !s.is_range())
                    .map(|s| s.id.clone())
            };
            if let Some(segment) = segment {
                self.open_panel(PanelItem::Topic(segment), cx);
            }
        }
    }

    /// The header's New topic: `/topic` from the workspace chat's composer,
    /// beside the owner's draft (which stays put, as a shortcut's send
    /// leaves it). The host starts the topic at once when the chat is quiet,
    /// after the running turn otherwise.
    pub(super) fn send_new_topic(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        self.board
            .calls
            .push(("send".into(), serde_json::json!(NEW_TOPIC_COMMAND)));
        let Some(composer) = self
            .board
            .slot
            .and_then(|sid| self.tiles.slots.get(&sid))
            .map(|slot| slot.composer.clone())
        else {
            return;
        };
        if let Err(why) = composer.update(cx, |composer, cx| {
            composer.send_aside(NEW_TOPIC_COMMAND, cx)
        }) {
            self.sidebar.notice = Some(why);
            cx.notify();
        }
    }

    /// A transcript's topic event (its cards and dividers).
    pub(in crate::shell) fn on_topic_event(
        &mut self,
        source: Entity<Transcript>,
        event: &crate::transcript::TranscriptEvent,
        cx: &mut Context<Self>,
    ) {
        use crate::transcript::TranscriptEvent as E;
        match event {
            E::OpenTopic { segment_id } => {
                self.show_panel(PanelItem::Topic(segment_id.clone()), cx)
            }
            E::RetryTopicSummary { segment_id } => self.board_mutate(
                serde_json::json!({ "op": "retryBotTopicSummary", "segmentId": segment_id }),
                cx,
            ),
            E::TopicDigest { chat_id } => self.fetch_topic_digest(source, chat_id.clone(), cx),
            _ => {}
        }
    }

    /// Ask the workspace's host for the digest `chat_id`'s agent started
    /// with, for `transcript`'s divider.
    fn fetch_topic_digest(
        &mut self,
        transcript: Entity<Transcript>,
        chat_id: String,
        cx: &mut Context<Self>,
    ) {
        let host = {
            let state = self.state.read(cx);
            current_bot(&state.bots, self.settings.botboard_bot.as_deref())
                .map(|bot| bot.host_device_id.clone())
        };
        let mut params = serde_json::json!({ "chatId": chat_id });
        if let Some(host) = host {
            params["targetDeviceId"] = host.into();
        }
        self.board_call(
            methods::GET_TOPIC_DIGEST,
            params,
            cx,
            move |_, result, cx| {
                let digest = match result {
                    Ok(value) => crate::transcript::TopicDigest::Text(
                        value
                            .get("text")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                            .filter(|t| !t.trim().is_empty()),
                    ),
                    Err(err) => {
                        crate::transcript::TopicDigest::Failed(format!("Couldn't load it: {err}"))
                    }
                };
                transcript.update(cx, |t, cx| t.set_topic_digest(&chat_id, digest, cx));
            },
        );
    }

    /// An earlier topic in the panel: its card's facts and summary over its
    /// conversation, read-only (a legacy range's entries only).
    pub(super) fn render_topic_panel(
        &mut self,
        bot: &Bot,
        segment_id: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<(PanelHead, gpui::Div)> {
        let (segment, decisions): (BotSegment, usize) = {
            let state = self.state.read(cx);
            let records = &state.bot_records;
            let segment = records
                .segments
                .iter()
                .find(|s| s.id == segment_id && s.bot_id == bot.id)?
                .clone();
            // The topic's ACTIVE decisions, as its card counts them: an
            // undone or superseded one is not a decision any more.
            let decisions =
                cypher_proto::topic_card_decisions(&records.decisions, &bot.id, &segment.id).len();
            (segment, decisions)
        };
        let card = crate::transcript::topic_card(
            &segment,
            &[],
            chrono::Utc::now().timestamp_millis(),
            &chrono::Local,
        );
        let chat_id = segment.chat_id.clone();
        self.peek(&chat_id, true, cx);
        let view = self.board.peeks.get(&chat_id)?.transcript.clone()?;
        let range = segment
            .range
            .as_ref()
            .map(|r| (r.from.clone(), r.to.clone()));
        view.update(cx, |t, cx| t.set_entry_range(range, cx));
        if !self.board.topics.peek_events.contains_key(&chat_id) {
            let sub = cx.subscribe(
                &view,
                |this: &mut Shell, _, event: &crate::transcript::TranscriptEvent, cx| {
                    use crate::transcript::TranscriptEvent as E;
                    match event {
                        E::OpenBotWork { work_id } => this.open_bot_work(work_id, cx),
                        E::OpenBotPost { entry_id } => this.open_bot_post(entry_id, cx),
                        E::OpenBotRoutine { routine_id } => {
                            this.show_panel(PanelItem::Routine(routine_id.clone()), cx)
                        }
                        _ => {}
                    }
                },
            );
            self.board.topics.peek_events.insert(chat_id.clone(), sub);
        }
        if self
            .board
            .topics
            .reveal
            .as_ref()
            .is_some_and(|(segment, _, _)| segment == segment_id)
            && let Some((_, entry, words)) = self.board.topics.reveal.take()
        {
            view.update(cx, |t, cx| t.reveal_entry(&entry, words.as_deref(), cx));
        }
        // The panel's own note keeps the whole span and size: the card's
        // quiet date is for the folded card in the transcript, and the
        // panel's title already names the topic.
        let mut facts = vec![cypher_proto::topic_span(
            segment.first_at.unwrap_or(segment.opened_at),
            segment.last_at.or(segment.closed_at),
            &chrono::Local,
        )];
        facts.extend(cypher_proto::topic_messages_label(segment.entries));
        self.board.panel_title_note = Some(
            div()
                .flex_none()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(
                    facts
                        .into_iter()
                        .filter(|f| !f.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · "),
                ))
                .into_any_element(),
        );
        let mut actions = Vec::new();
        if decisions > 0 {
            let id = segment.id.clone();
            actions.push(
                super::items::icon_button(
                    "topic-panel-decisions",
                    icons::FLAG,
                    cypher_proto::topic_decisions_label(decisions),
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.show_panel(PanelItem::Decisions(Some(id.clone())), cx)
                }))
                .into_any_element(),
            );
        }
        if card.fallback {
            let id = segment.id.clone();
            actions.push(
                super::items::icon_button(
                    "topic-panel-again",
                    icons::REFRESH,
                    "Summarize again",
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.board_mutate(
                        serde_json::json!({ "op": "retryBotTopicSummary", "segmentId": id }),
                        cx,
                    )
                }))
                .into_any_element(),
            );
        }
        self.set_panel_actions(actions);
        let summary = match &card.summary {
            Some(text) => Some(text.clone()),
            None => card.summary_note.map(str::to_owned),
        };
        let body = div()
            .size_full()
            .flex()
            .flex_col()
            .children(summary.map(|text| {
                div()
                    .id("topic-panel-summary")
                    .flex_none()
                    .max_h(px(180.0))
                    .overflow_y_scroll()
                    .mx(px(16.0))
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(crate::kit::theme::hairline(0.06))
                    .text_size(px(12.5))
                    .line_height(px(18.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(text))
            }))
            .child(div().flex_1().min_h_0().child(view));
        Some((
            PanelHead {
                glyph: icons::CHAT_ROUND_LINE,
                tint: None,
                title: card_title(&segment),
            },
            body,
        ))
    }

    /// The topic panels' event subscriptions follow the peeks they watch.
    pub(super) fn prune_topic_peeks(&mut self) {
        let peeks = &self.board.peeks;
        self.board
            .topics
            .peek_events
            .retain(|chat, _| peeks.contains_key(chat));
    }

    /// The header's buttons of a workspace in topics: History, Decisions and
    /// New topic.
    pub(super) fn render_topic_actions(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let history = super::items::icon_button(
            "bot-header-history",
            icons::MAGNIFER,
            "Search this chat's history (⇧⌘F)",
            theme,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, _, cx| this.open_history(cx)));
        let decisions = super::items::icon_button(
            "bot-header-decisions",
            icons::FLAG,
            "Decisions: what you settled",
            theme,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, _, cx| this.open_panel(PanelItem::Decisions(None), cx)));
        let new_topic = super::items::icon_button(
            "bot-header-new-topic",
            icons::RESTART,
            "New topic: start fresh, keeping what matters",
            theme,
        )
        .debug_selector(|| "bot-header-new-topic".into())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, _, cx| this.send_new_topic(cx)));
        vec![
            new_topic.into_any_element(),
            history.into_any_element(),
            decisions.into_any_element(),
        ]
    }

    /// Tests: the session context and read-only transcript an earlier
    /// topic's panel shows, by the chat that holds it.
    #[cfg(test)]
    pub(in crate::shell) fn topic_peek_for_test(
        &self,
        chat_id: &str,
    ) -> Option<(Entity<crate::state::AppState>, Entity<Transcript>)> {
        let peek = self.board.peeks.get(chat_id)?;
        Some((peek.state.clone(), peek.transcript.clone()?))
    }

    /// Tests: the decision being edited and its field.
    #[cfg(test)]
    pub(in crate::shell) fn decision_edit_for_test(&self) -> Option<(String, Entity<TextInput>)> {
        self.board.topics.decisions.editing.clone()
    }

    /// Tests: the panel at rest (its slide done), so clicks reach it.
    #[cfg(test)]
    pub(in crate::shell) fn settle_panel_for_test(&mut self) {
        self.board.panel_tween = None;
    }

    /// Tests: the engine calls the board made, in order.
    #[cfg(test)]
    pub(in crate::shell) fn board_calls_for_test(&mut self) -> Vec<(String, serde_json::Value)> {
        std::mem::take(&mut self.board.calls)
    }

    /// ⇧⌘F on the Botboard: the History panel.
    pub(in crate::shell) fn board_history_key(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.botboard() || self.board.slot.is_none() {
            return false;
        }
        self.open_history(cx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_lives_in_its_old_chat() {
        assert_eq!(topic_doc("x0:3"), "x0");
        assert_eq!(topic_doc("c1"), "c1");
    }

    /// Only a move within one workspace hands the draft over: switching
    /// workspaces keeps each draft with its own chat.
    #[test]
    fn a_rollover_is_the_same_workspace_on_a_new_chat() {
        assert_eq!(
            rollover(Some(("c1", Some("b"))), Some(("c2", "b"))),
            Some(("c1".into(), "c2".into()))
        );
        assert_eq!(rollover(Some(("c1", Some("b"))), Some(("c1", "b"))), None);
        assert_eq!(rollover(Some(("c1", Some("a"))), Some(("c2", "b"))), None);
        assert_eq!(rollover(Some(("c1", None)), Some(("c2", "b"))), None);
        assert_eq!(rollover(None, Some(("c2", "b"))), None);
    }

    #[test]
    fn idle_choices_include_the_default_and_never() {
        assert!(
            IDLE_CHOICES
                .iter()
                .any(|(m, _)| *m == cypher_proto::DEFAULT_IDLE_MINUTES)
        );
        assert!(IDLE_CHOICES.iter().any(|(m, _)| *m == 0));
    }
}
