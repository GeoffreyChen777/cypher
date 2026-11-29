//! The Decisions page (docs/design/workspace-segments.md §6.4): what the
//! owner settled, as the workspace's agent recorded it, newest first. Each
//! shows its date and the owner's own words, opens the message it came
//! from, and can be edited or undone (an undone one waits under a folded
//! "Undone" with Restore). One that a later decision replaced sits folded
//! under it. No add button: the owner tells the agent. Edits and undos are
//! the two owner fields of a `botDecisions` row, written through Mutate.

use super::panel::PanelHead;
use super::*;
use cypher_proto::{BotDecision, DECISION_TEXT_MAX, DecisionSource};

/// One active decision and the ones it replaced.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::shell) struct DecisionItem {
    pub decision: BotDecision,
    pub replaced: Vec<BotDecision>,
}

/// What the page lists: active decisions (newest first, each with what it
/// replaced) and the undone ones (latest undo first). `segment` narrows
/// both to one topic's.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::shell) struct DecisionsView {
    pub active: Vec<DecisionItem>,
    pub undone: Vec<BotDecision>,
}

impl DecisionsView {
    pub(in crate::shell) fn of(
        decisions: &[BotDecision],
        bot_id: &str,
        segment: Option<&str>,
    ) -> Self {
        let in_scope = |d: &&BotDecision| segment.is_none_or(|s| d.segment_id == s);
        let active = cypher_proto::active_decisions(decisions, bot_id)
            .into_iter()
            .filter(in_scope)
            .map(|d| DecisionItem {
                decision: d.clone(),
                replaced: decisions
                    .iter()
                    .filter(|r| r.bot_id == bot_id && r.superseded_by.as_deref() == Some(&d.id))
                    .cloned()
                    .collect(),
            })
            .collect();
        let mut undone: Vec<BotDecision> = decisions
            .iter()
            .filter(|d| d.bot_id == bot_id && d.undone_at().is_some())
            .filter(in_scope)
            .cloned()
            .collect();
        undone.sort_by(|a, b| b.undone_at().cmp(&a.undone_at()).then(a.id.cmp(&b.id)));
        Self { active, undone }
    }
}

/// The Mutate an edit sends, or why it can't: 1–300 characters (an empty
/// text is an undo, not an edit).
pub(in crate::shell) fn edit_params(
    decision_id: &str,
    text: &str,
) -> Result<serde_json::Value, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("A decision needs some words. Undo it instead.".into());
    }
    if text.chars().count() > DECISION_TEXT_MAX {
        return Err(format!("Keep it under {DECISION_TEXT_MAX} characters."));
    }
    Ok(serde_json::json!({
        "op": "editBotDecision", "decisionId": decision_id, "text": text,
    }))
}

/// The Mutate Undo (`true`) or Restore (`false`) sends.
pub(in crate::shell) fn undo_params(decision_id: &str, undone: bool) -> serde_json::Value {
    serde_json::json!({ "op": "undoBotDecision", "decisionId": decision_id, "undone": undone })
}

/// "28 Nov" (and the year when it isn't this one).
pub(in crate::shell) fn decision_date(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| {
            let local = at.with_timezone(&chrono::Local);
            if local.format("%Y").to_string() == chrono::Local::now().format("%Y").to_string() {
                local.format("%-d %b").to_string()
            } else {
                local.format("%-d %b %Y").to_string()
            }
        })
        .unwrap_or_default()
}

/// The page's own state: the decision being edited and the folds.
#[derive(Default)]
pub(in crate::shell) struct DecisionsUi {
    pub editing: Option<(String, Entity<TextInput>)>,
    /// Enter in the field saves (kept while it is open).
    pub edit_submit: Option<gpui::Subscription>,
    /// The field takes the focus when it is next drawn.
    pub edit_focus_pending: bool,
    pub edit_error: Option<SharedString>,
    pub undone_open: bool,
    /// Decisions whose replaced ones are unfolded.
    pub replaced_open: std::collections::HashSet<String>,
}

impl Shell {
    /// Edit opens the field with the decision's words, focused: typing
    /// goes there (not into the chat's composer) and Enter saves.
    fn start_decision_edit(&mut self, decision: &BotDecision, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextInput::new("What was decided", cx));
        let text = decision.shown_text().to_string();
        input.update(cx, |input, cx| input.set_text(text, cx));
        let submit = cx.subscribe(&input, |this: &mut Self, _, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::Submitted) {
                this.save_decision_edit(cx);
            }
        });
        self.board.topics.decisions.edit_focus_pending = true;
        self.board.topics.decisions.editing = Some((decision.id.clone(), input));
        self.board.topics.decisions.edit_submit = Some(submit);
        self.board.topics.decisions.edit_error = None;
        cx.notify();
    }

    fn save_decision_edit(&mut self, cx: &mut Context<Self>) {
        let Some((id, input)) = self.board.topics.decisions.editing.clone() else {
            return;
        };
        let text = input.read(cx).text().to_string();
        match edit_params(&id, &text) {
            Ok(params) => {
                self.board_mutate(params, cx);
                self.board.topics.decisions.editing = None;
                self.board.topics.decisions.edit_submit = None;
                self.board.topics.decisions.edit_error = None;
            }
            Err(why) => self.board.topics.decisions.edit_error = Some(why.into()),
        }
        cx.notify();
    }

    pub(super) fn render_decisions_panel(
        &mut self,
        bot: &Bot,
        segment: Option<&str>,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(PanelHead, gpui::Div)> {
        if std::mem::take(&mut self.board.topics.decisions.edit_focus_pending)
            && let Some((_, input)) = &self.board.topics.decisions.editing
        {
            window.focus(&input.focus_handle(cx), cx);
        }
        let (view, topic_title) = {
            let state = self.state.read(cx);
            let records = &state.bot_records;
            (
                DecisionsView::of(&records.decisions, &bot.id, segment),
                segment.map(|id| {
                    records
                        .segments
                        .iter()
                        .find(|s| s.id == id)
                        .map(cypher_proto::card_title)
                        .unwrap_or_else(|| "this topic".into())
                }),
            )
        };
        if let Some(title) = topic_title {
            self.board.panel_title_note = Some(
                div()
                    .flex_none()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(format!(
                        "in {}",
                        transcript::single_line(&title)
                    )))
                    .into_any_element(),
            );
            let all = popover::btn_ghost(theme, "Show all", "decisions-show-all")
                .id("decisions-show-all")
                .on_click(
                    cx.listener(|this, _, _, cx| this.show_panel(PanelItem::Decisions(None), cx)),
                )
                .into_any_element();
            self.set_panel_actions(vec![all]);
        }
        let head = PanelHead {
            glyph: icons::FLAG,
            tint: None,
            title: "Decisions".into(),
        };
        if view.active.is_empty() && view.undone.is_empty() {
            self.board.panel_empty = Some(
                div()
                    .text_center()
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(
                        "Nothing decided yet. When you settle something in the chat, the \
                         agent records it here in your words.",
                    ))
                    .into_any_element(),
            );
            return Some((head, div()));
        }
        let mut body = div().px(px(8.0)).py(px(8.0)).flex().flex_col().gap(px(2.0));
        for item in &view.active {
            body = body.child(self.render_decision(&item.decision, false, theme, cx));
            if !item.replaced.is_empty() {
                let id = item.decision.id.clone();
                let open = self.board.topics.decisions.replaced_open.contains(&id);
                let label = match item.replaced.len() {
                    1 => "Replaced 1 earlier decision".to_string(),
                    n => format!("Replaced {n} earlier decisions"),
                };
                body = body.child(fold_row(
                    format!("decision-replaced-{id}"),
                    label,
                    open,
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let set = &mut this.board.topics.decisions.replaced_open;
                        if !set.remove(&id) {
                            set.insert(id.clone());
                        }
                        cx.notify();
                    }),
                ));
                if open {
                    for old in &item.replaced {
                        body = body.child(
                            div()
                                .pl(px(18.0))
                                .opacity(0.7)
                                .child(self.render_decision(old, true, theme, cx)),
                        );
                    }
                }
            }
        }
        if !view.undone.is_empty() {
            let open = self.board.topics.decisions.undone_open;
            body = body.child(div().h(px(8.0))).child(fold_row(
                "decisions-undone".to_string(),
                format!("Undone ({})", view.undone.len()),
                open,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.board.topics.decisions.undone_open =
                        !this.board.topics.decisions.undone_open;
                    cx.notify();
                }),
            ));
            if open {
                for old in &view.undone {
                    body = body.child(self.render_decision(old, true, theme, cx));
                }
            }
        }
        Some((head, body))
    }

    /// One decision: its text, the owner's words, when, and its actions
    /// (Open message, Edit, Undo; Restore for an undone one; none for a
    /// replaced one).
    fn render_decision(
        &mut self,
        decision: &BotDecision,
        inactive: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = decision.id.clone();
        let editing = self
            .board
            .topics
            .decisions
            .editing
            .as_ref()
            .filter(|(edit, _)| *edit == id)
            .map(|(_, input)| input.clone());
        let mut meta = vec![decision_date(decision.at)];
        if decision.source == DecisionSource::Summary {
            meta.push("from the topic's summary".into());
        }
        if decision.edit.is_some() {
            meta.push("edited".into());
        }
        let mut column = div().px(px(8.0)).py(px(8.0)).flex().flex_col().gap(px(3.0));
        column = match &editing {
            Some(input) => column
                .child(popover::dialog_field(input.clone().into_any_element()))
                .children(self.board.topics.decisions.edit_error.clone().map(|why| {
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child(why)
                })),
            None => column.child(
                div()
                    .text_size(px(13.0))
                    .line_height(px(18.0))
                    .text_color(if inactive {
                        theme.text_muted
                    } else {
                        theme.text
                    })
                    .child(SharedString::from(decision.shown_text().to_string())),
            ),
        };
        column = column
            .child(
                div()
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(format!(
                        "\u{201C}{}\u{201D}",
                        decision.words.trim()
                    ))),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme.text_faint)
                    .child(SharedString::from(meta.join(" · "))),
            );
        let mut actions: Vec<AnyElement> = Vec::new();
        if editing.is_some() {
            actions.push(
                popover::btn_ghost(theme, "Save", format!("decision-save-{id}"))
                    .id(SharedString::from(format!("decision-save-{id}")))
                    .debug_selector({
                        let key = format!("decision-save-{id}");
                        move || key.clone()
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.save_decision_edit(cx)))
                    .into_any_element(),
            );
            actions.push(
                popover::btn_ghost(theme, "Cancel", format!("decision-cancel-{id}"))
                    .id(SharedString::from(format!("decision-cancel-{id}")))
                    .debug_selector({
                        let key = format!("decision-cancel-{id}");
                        move || key.clone()
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.board.topics.decisions.editing = None;
                        this.board.topics.decisions.edit_submit = None;
                        this.board.topics.decisions.edit_error = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        } else {
            if let Some(entry) = decision.entry_id.clone() {
                let (segment, chat, words) = (
                    decision.segment_id.clone(),
                    decision.chat_id.clone(),
                    decision.words.clone(),
                );
                actions.push(
                    popover::btn_ghost(theme, "Open message", format!("decision-open-{id}"))
                        .id(SharedString::from(format!("decision-open-{id}")))
                        .debug_selector({
                            let key = format!("decision-open-{id}");
                            move || key.clone()
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let target = {
                                let state = this.state.read(cx);
                                let current =
                                    current_bot(&state.bots, this.settings.botboard_bot.as_deref())
                                        .map(|b| b.chat_id.clone())
                                        .unwrap_or_default();
                                super::history::jump_to(
                                    &segment,
                                    &chat,
                                    &entry,
                                    &state.bot_records.segments,
                                    &current,
                                )
                            };
                            this.jump_to_entry(target, Some(words.clone()), cx);
                        }))
                        .into_any_element(),
                );
            }
            if decision.undone_at().is_some() {
                let restore = id.clone();
                actions.push(
                    popover::btn_ghost(theme, "Restore", format!("decision-restore-{id}"))
                        .id(SharedString::from(format!("decision-restore-{id}")))
                        .debug_selector({
                            let key = format!("decision-restore-{id}");
                            move || key.clone()
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.board_mutate(undo_params(&restore, false), cx)
                        }))
                        .into_any_element(),
                );
            } else if decision.is_active() {
                let edit = decision.clone();
                actions.push(
                    popover::btn_ghost(theme, "Edit", format!("decision-edit-{id}"))
                        .id(SharedString::from(format!("decision-edit-{id}")))
                        .debug_selector({
                            let key = format!("decision-edit-{id}");
                            move || key.clone()
                        })
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.start_decision_edit(&edit, cx)),
                        )
                        .into_any_element(),
                );
                let undo = id.clone();
                actions.push(
                    popover::btn_ghost(theme, "Undo", format!("decision-undo-{id}"))
                        .id(SharedString::from(format!("decision-undo-{id}")))
                        .debug_selector({
                            let key = format!("decision-undo-{id}");
                            move || key.clone()
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.board_mutate(undo_params(&undo, true), cx)
                        }))
                        .into_any_element(),
                );
            }
        }
        if !actions.is_empty() {
            column = column.child(
                div()
                    .ml(px(-8.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(2.0))
                    .children(actions),
            );
        }
        column.into_any_element()
    }
}

/// A folded group's toggle: a chevron and a quiet label.
fn fold_row(
    key: String,
    label: String,
    open: bool,
    theme: &Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let key = SharedString::from(key);
    div()
        .id(key.clone())
        .debug_selector({
            let key = key.to_string();
            move || key.clone()
        })
        .px(px(8.0))
        .py(px(4.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .cursor_pointer()
        .text_size(px(12.0))
        .text_color(motion::hover_blend(&key, theme.text_muted, theme.text))
        .on_hover(motion::hover_listener(key.clone()))
        .on_click(on_click)
        .child(
            icon(if open {
                icons::ALT_ARROW_DOWN
            } else {
                icons::ALT_ARROW_RIGHT
            })
            .size(px(10.0))
            .text_color(theme.text_faint),
        )
        .child(SharedString::from(label))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision(id: &str, at: i64, extra: serde_json::Value) -> BotDecision {
        let mut fields = serde_json::json!({
            "id": id, "botId": "b", "at": at, "recordedAt": at, "text": format!("decision {id}"),
            "words": format!("words {id}"), "segmentId": "c2", "chatId": "c2",
        });
        for (k, v) in extra.as_object().unwrap() {
            fields[k] = v.clone();
        }
        serde_json::from_value(fields).unwrap()
    }

    /// Active newest first, each with what it replaced; undone ones apart,
    /// latest undo first; a topic filter narrows both.
    #[test]
    fn the_page_lists_active_replaced_and_undone() {
        let decisions = vec![
            decision("d1", 10, serde_json::json!({"supersededBy": "d5"})),
            decision(
                "d2",
                12,
                serde_json::json!({"undo": {"undone": true, "at": 30}}),
            ),
            decision(
                "d3",
                14,
                serde_json::json!({"undo": {"undone": false, "at": 31}}),
            ),
            decision(
                "d4",
                16,
                serde_json::json!({"undo": {"undone": true, "at": 40}}),
            ),
            decision(
                "d5",
                18,
                serde_json::json!({"supersedes": ["d1"], "segmentId": "c3", "chatId": "c3"}),
            ),
            decision("z1", 50, serde_json::json!({"botId": "z"})),
        ];
        let view = DecisionsView::of(&decisions, "b", None);
        let active: Vec<&str> = view.active.iter().map(|i| i.decision.id.as_str()).collect();
        assert_eq!(active, ["d5", "d3"]);
        assert_eq!(view.active[0].replaced.len(), 1);
        assert_eq!(view.active[0].replaced[0].id, "d1");
        let undone: Vec<&str> = view.undone.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(undone, ["d4", "d2"]);
        let topic = DecisionsView::of(&decisions, "b", Some("c3"));
        assert_eq!(topic.active.len(), 1);
        assert!(topic.undone.is_empty());
    }

    /// Edit and Undo send the owner's two fields through Mutate; an empty
    /// edit is refused (that's an undo), a long one too.
    #[test]
    fn edit_and_undo_send_their_mutations() {
        assert_eq!(
            edit_params("d1", "  Merge when green, then release ").unwrap(),
            serde_json::json!({
                "op": "editBotDecision", "decisionId": "d1",
                "text": "Merge when green, then release",
            })
        );
        assert!(edit_params("d1", "   ").is_err());
        assert!(edit_params("d1", &"x".repeat(DECISION_TEXT_MAX + 1)).is_err());
        assert!(edit_params("d1", &"决".repeat(DECISION_TEXT_MAX)).is_ok());
        assert_eq!(
            undo_params("d1", true),
            serde_json::json!({"op": "undoBotDecision", "decisionId": "d1", "undone": true})
        );
        assert_eq!(undo_params("d1", false)["undone"], false);
    }
}
