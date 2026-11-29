//! A session's blocked goal in its Needs you card (docs/design/commands.md
//! §14.5): the goal waits on the owner exactly as a question does (the
//! session row's `asking` names it, [`cypher_proto::SessionAsk::for_goal`]),
//! and the card settles it with the goal strip's own actions
//! ([`crate::composer::goal::goal_strip`]: Resume, Edit, Clear), sent to the
//! session's host as `SetChatGoal`. Answering is Resume with the owner's
//! words: the host resumes the goal and sends the answer as the owner's next
//! message, which carries the goal's contract.

use super::*;
use crate::composer::goal::{GoalAction, goal_strip};

/// A goal card's state: the ask it was made for, whether the field edits
/// the objective (else it holds the answer), and what came of the last
/// action sent from here.
pub(in crate::shell) struct CardGoal {
    request_id: String,
    editing: bool,
    input: Entity<TextInput>,
    /// The host's word on the last action (a refusal or a failure).
    note: Option<String>,
    /// An action is on its way.
    busy: bool,
    _events: Subscription,
}

/// One button on a goal card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GoalButton {
    /// The strip's action.
    Strip(GoalAction),
    /// Send the typed answer and resume.
    Answer,
    /// Save the edited objective.
    Save,
    /// Leave the edit.
    Cancel,
}

impl GoalButton {
    fn key(self) -> &'static str {
        match self {
            Self::Strip(action) => action.key(),
            Self::Answer => "answer",
            Self::Save => "save",
            Self::Cancel => "cancel",
        }
    }
}

/// What a goal card draws: pure, pinned by tests without a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GoalCardShape {
    pub headline: String,
    /// The blocker, as the strip's detail reads it.
    pub detail: Option<String>,
    pub field: &'static str,
    /// Refusals at the left, then the decisions; the last is the primary.
    pub quiet: Vec<(GoalButton, &'static str)>,
    pub outline: Vec<(GoalButton, &'static str)>,
    pub primary: Option<(GoalButton, &'static str, bool)>,
}

/// The card for a blocked goal `ask` with `typed` in its field. The actions
/// are the goal strip's for the goal's status (the vector's rule): Clear is
/// the quiet one, Edit outlined, Resume the primary, which sends the typed
/// answer when there is one.
pub(super) fn goal_card_shape(
    ask: &cypher_proto::GoalAsk,
    editing: bool,
    typed: &str,
) -> GoalCardShape {
    let frame = serde_json::json!({
        "goal": {
            "objective": ask.objective,
            "status": cypher_proto::goal_status::BLOCKED,
            "stoppedReason": ask.reason,
        },
    });
    let strip = goal_strip(&frame);
    let headline = strip
        .as_ref()
        .map(|s| s.objective.clone())
        .unwrap_or_else(|| ask.objective.clone());
    let detail = strip.as_ref().and_then(|s| s.detail.clone());
    let typed = typed.trim();
    if editing {
        let changed = !typed.is_empty() && typed != ask.objective.trim();
        return GoalCardShape {
            headline,
            detail,
            field: "The goal",
            quiet: vec![(GoalButton::Cancel, "Cancel")],
            outline: Vec::new(),
            primary: Some((GoalButton::Save, "Save goal", changed)),
        };
    }
    let actions = strip.map(|s| s.actions).unwrap_or_default();
    let mut shape = GoalCardShape {
        headline,
        detail,
        field: "Answer, then resume (optional)",
        quiet: Vec::new(),
        outline: Vec::new(),
        primary: None,
    };
    for action in actions {
        match action {
            GoalAction::Clear => shape.quiet.push((GoalButton::Strip(action), "Clear goal")),
            GoalAction::Edit => shape.outline.push((GoalButton::Strip(action), "Edit goal")),
            GoalAction::Resume if typed.is_empty() => {
                shape.primary = Some((GoalButton::Strip(action), "Resume", true))
            }
            GoalAction::Resume => {
                shape.primary = Some((GoalButton::Answer, "Send and resume", true))
            }
            GoalAction::Pause => {}
        }
    }
    shape
}

/// `SetChatGoal`'s params for `button` on `chat_id`'s goal (hosted on
/// `device`); `None` for a button that sends nothing.
pub(super) fn goal_params(
    chat_id: &str,
    device: &str,
    button: GoalButton,
    typed: &str,
) -> Option<serde_json::Value> {
    let typed = typed.trim();
    let mut params = match button {
        GoalButton::Strip(GoalAction::Edit) | GoalButton::Cancel => return None,
        GoalButton::Strip(action) => serde_json::json!({ "action": action.key() }),
        GoalButton::Answer => serde_json::json!({ "action": "answer", "answer": typed }),
        GoalButton::Save => serde_json::json!({ "action": "edit", "objective": typed }),
    };
    params["chatId"] = chat_id.into();
    params["targetDeviceId"] = device.into();
    Some(params)
}

impl Shell {
    /// The card state for `chat_id`'s goal ask `request_id`, made on first
    /// sight and made again for a new ask.
    fn card_goal(&mut self, chat_id: &str, request_id: &str, cx: &mut Context<Self>) -> &CardGoal {
        let fresh = self
            .board
            .goals
            .get(chat_id)
            .is_none_or(|card| card.request_id != request_id);
        if fresh {
            let input = cx.new(|cx| TextInput::new("", cx));
            let chat = chat_id.to_string();
            let events = cx.subscribe(&input, move |this: &mut Shell, _, event, cx| match event {
                TextInputEvent::Submitted => this.goal_submit(&chat, cx),
                TextInputEvent::Edited => cx.notify(),
                _ => {}
            });
            self.board.goals.insert(
                chat_id.to_string(),
                CardGoal {
                    request_id: request_id.to_string(),
                    editing: false,
                    input,
                    note: None,
                    busy: false,
                    _events: events,
                },
            );
        }
        self.board
            .goals
            .get(chat_id)
            .expect("the card was just made")
    }

    /// The blocked goal of `chat_id` as its card: the objective, the
    /// blocker, the field and the strip's actions.
    pub(super) fn goal_content(
        &mut self,
        key: &str,
        chat_id: &str,
        request_id: &str,
        ask: &cypher_proto::GoalAsk,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> NeedContent {
        let card = self.card_goal(chat_id, request_id, cx);
        let (input, editing, note, busy) = (
            card.input.clone(),
            card.editing,
            card.note.clone(),
            card.busy,
        );
        let typed = input.read(cx).text().to_string();
        let shape = goal_card_shape(ask, editing, &typed);
        input.update(cx, |input, cx| input.set_placeholder(shape.field, cx));
        let button = |el: gpui::Stateful<gpui::Div>, which: GoalButton, cx: &mut Context<Self>| {
            let chat = chat_id.to_string();
            let id = format!("{key}-goal-{}", which.key());
            selector(el, &id)
                .when(busy, |el| el.opacity(0.4).cursor_default())
                .on_click(cx.listener(move |this, _, _, cx| this.goal_press(&chat, which, cx)))
                .into_any_element()
        };
        let mut actions: Vec<AnyElement> = Vec::new();
        for (which, label) in &shape.quiet {
            let el = quiet_button(&format!("{key}-goal-{}", which.key()), label, theme);
            actions.push(button(el, *which, cx));
        }
        actions.push(div().flex_1().into_any_element());
        for (which, label) in &shape.outline {
            let el = outline_button(&format!("{key}-goal-{}", which.key()), label, theme);
            actions.push(button(el, *which, cx));
        }
        if let Some((which, label, ready)) = shape.primary {
            let el = primary_button(&format!("{key}-goal-{}", which.key()), label, theme)
                .when(!ready, |el| el.opacity(0.4).cursor_default());
            actions.push(button(el, which, cx));
        }
        let field_id = format!("{key}-goal-field");
        let body = div()
            .flex()
            .flex_col()
            .children(
                shape
                    .detail
                    .clone()
                    .map(|detail| card_copy(format!("Blocked: {detail}"), theme)),
            )
            .child(
                selector(div().id(SharedString::from(field_id.clone())), &field_id)
                    .mt(px(10.0))
                    .child(
                        popover::dialog_field(input.clone().into_any_element()).text_size(px(13.0)),
                    ),
            )
            .children(note.map(|note| card_note(note, theme)))
            .child(card_actions().children(actions));
        NeedContent {
            title: shape.headline,
            body,
        }
    }

    /// Enter in the field: the card's primary button.
    fn goal_submit(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        let Some(card) = self.board.goals.get(chat_id) else {
            return;
        };
        let Some(ask) = self.goal_ask_of(chat_id, cx) else {
            return;
        };
        let typed = card.input.read(cx).text().to_string();
        if let Some((which, _, true)) = goal_card_shape(&ask, card.editing, &typed).primary {
            self.goal_press(chat_id, which, cx);
        }
    }

    /// The blocked goal `chat_id`'s session row names.
    fn goal_ask_of(&self, chat_id: &str, cx: &App) -> Option<cypher_proto::GoalAsk> {
        self.state
            .read(cx)
            .session_for(chat_id)
            .and_then(|session| session.asking.as_ref())
            .and_then(|ask| ask.goal.clone())
    }

    /// A press of `which` on `chat_id`'s goal card.
    fn goal_press(&mut self, chat_id: &str, which: GoalButton, cx: &mut Context<Self>) {
        let Some(card) = self.board.goals.get_mut(chat_id) else {
            return;
        };
        if card.busy {
            return;
        }
        let input = card.input.clone();
        match which {
            GoalButton::Strip(GoalAction::Edit) => {
                let objective = self
                    .goal_ask_of(chat_id, cx)
                    .map(|ask| ask.objective)
                    .unwrap_or_default();
                if let Some(card) = self.board.goals.get_mut(chat_id) {
                    card.editing = true;
                    card.note = None;
                }
                input.update(cx, |input, cx| input.set_text(objective, cx));
                cx.notify();
                return;
            }
            GoalButton::Cancel => {
                card.editing = false;
                input.update(cx, |input, cx| input.set_text("", cx));
                cx.notify();
                return;
            }
            _ => {}
        }
        let typed = input.read(cx).text().to_string();
        let Some(device) = self
            .state
            .read(cx)
            .chats
            .iter()
            .find(|c| c.id == chat_id)
            .map(|c| c.device_id.clone())
        else {
            return;
        };
        let Some(params) = goal_params(chat_id, &device, which, &typed) else {
            return;
        };
        #[cfg(test)]
        self.board
            .sent_goal_actions
            .push((chat_id.to_string(), params.clone()));
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            if let Some(card) = self.board.goals.get_mut(chat_id) {
                card.note = Some("Engine not connected".into());
            }
            cx.notify();
            return;
        };
        if let Some(card) = self.board.goals.get_mut(chat_id) {
            card.busy = true;
            card.note = None;
        }
        self.board.needs_decided = true;
        cx.notify();
        let chat = chat_id.to_string();
        cx.spawn(async move |this, cx| {
            let reply = engine.client().call(methods::SET_CHAT_GOAL, params).await;
            this.update(cx, |this, cx| {
                if let Some(card) = this.board.goals.get_mut(&chat) {
                    card.busy = false;
                    match reply {
                        // A refusal ("Goal is …") says why, on the card.
                        Ok(reply) if reply["warning"] == true => {
                            card.note = reply["reply"].as_str().map(str::to_owned);
                        }
                        Ok(_) => {
                            card.editing = false;
                            let input = card.input.clone();
                            input.update(cx, |input, cx| input.set_text("", cx));
                        }
                        Err(err) => {
                            card.note = Some(format!("The goal couldn't be changed: {err}"))
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
impl Shell {
    /// What the goal cards sent, oldest first: (chat, `SetChatGoal` params).
    pub(in crate::shell) fn sent_goal_actions(&self) -> &[(String, serde_json::Value)] {
        &self.board.sent_goal_actions
    }

    /// Put `text` in `chat_id`'s goal card field, as typing would.
    pub(in crate::shell) fn type_in_goal_card(
        &mut self,
        chat_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(card) = self.board.goals.get(chat_id) {
            let input = card.input.clone();
            input.update(cx, |input, cx| input.set_text(text.to_string(), cx));
        }
        cx.notify();
    }
}

/// A card element tests find by its key (`debug_bounds`).
fn selector<E: InteractiveElement>(el: E, key: &str) -> E {
    let key = key.to_string();
    el.debug_selector(move || key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(reason: Option<&str>) -> cypher_proto::GoalAsk {
        cypher_proto::GoalAsk {
            goal_id: "g1".into(),
            objective: "Call the\n  API".into(),
            reason: reason.map(str::to_owned),
        }
    }

    #[test]
    fn a_blocked_goal_offers_the_strips_actions() {
        let shape = goal_card_shape(&ask(Some("Needs an API key")), false, "");
        assert_eq!(shape.headline, "Call the API");
        assert_eq!(shape.detail.as_deref(), Some("Needs an API key"));
        assert_eq!(
            shape.quiet,
            vec![(GoalButton::Strip(GoalAction::Clear), "Clear goal")]
        );
        assert_eq!(
            shape.outline,
            vec![(GoalButton::Strip(GoalAction::Edit), "Edit goal")]
        );
        assert_eq!(
            shape.primary,
            Some((GoalButton::Strip(GoalAction::Resume), "Resume", true))
        );
        // A typed answer: the primary sends it and resumes.
        let shape = goal_card_shape(&ask(None), false, "  the key is in .env  ");
        assert_eq!(shape.detail, None);
        assert_eq!(
            shape.primary,
            Some((GoalButton::Answer, "Send and resume", true))
        );
    }

    #[test]
    fn editing_saves_only_a_changed_objective() {
        let a = ask(None);
        let shape = goal_card_shape(&a, true, "Call the API v2");
        assert_eq!(shape.quiet, vec![(GoalButton::Cancel, "Cancel")]);
        assert!(shape.outline.is_empty());
        assert_eq!(shape.primary, Some((GoalButton::Save, "Save goal", true)));
        assert_eq!(
            goal_card_shape(&a, true, " Call the\n  API ").primary,
            Some((GoalButton::Save, "Save goal", false)),
            "the objective as it was: nothing to save"
        );
        assert_eq!(
            goal_card_shape(&a, true, "  ").primary,
            Some((GoalButton::Save, "Save goal", false))
        );
    }

    #[test]
    fn each_button_sends_its_set_chat_goal() {
        let send = |which, typed: &str| goal_params("c1", "mac", which, typed);
        assert_eq!(
            send(GoalButton::Strip(GoalAction::Resume), "").unwrap(),
            serde_json::json!({ "action": "resume", "chatId": "c1", "targetDeviceId": "mac" })
        );
        assert_eq!(
            send(GoalButton::Strip(GoalAction::Clear), "").unwrap()["action"],
            "clear"
        );
        assert_eq!(
            send(GoalButton::Answer, " key in .env ").unwrap(),
            serde_json::json!({
                "action": "answer", "answer": "key in .env",
                "chatId": "c1", "targetDeviceId": "mac",
            })
        );
        assert_eq!(
            send(GoalButton::Save, "Call the API v2").unwrap()["objective"],
            "Call the API v2"
        );
        assert_eq!(send(GoalButton::Strip(GoalAction::Edit), ""), None);
        assert_eq!(send(GoalButton::Cancel, ""), None);
    }
}
