//! A session's question answered in its Needs you card, whatever it takes:
//! one pick, several, a typed answer, pi-ask-user's optional comment after a
//! pick, and a batch of questions stepped through one page at a time.
//!
//! The card runs the composer's own question model ([`Wizard`]: the same
//! pages, picks, typed-answer and comment rules, the same answers) and sends
//! the same `RespondInput` ([`crate::composer::respond_input_params`]), so a
//! question answered here reaches the session exactly as one answered in its
//! own chat. What differs is the drawing: the card stays compact, its
//! answers are buttons at the card's one height, and a pick on the last page
//! answers at once (the composer waits a beat before it pages on).
//!
//! A card's state lives per asking chat and per request: another stage of
//! the same question (the comment after a pick, the answer after "Write a
//! different answer…") is a new request and starts afresh; a question
//! answered elsewhere leaves with its request.

use super::*;
use crate::composer::{
    ASK_USER_CUSTOM_OPTION, Wizard, WizardStep, optional_comment_copy, split_question_context,
};

/// The custom-response row as the card labels it (the composer's words).
pub(super) const CUSTOM_LABEL: &str = "Write a different answer…";

/// A question card's state: its request, the composer's model of its pages,
/// and the field a typed answer or a comment goes in.
pub(in crate::shell) struct CardQuestion {
    request_id: String,
    wizard: Wizard,
    input: Entity<TextInput>,
    _events: Subscription,
}

/// One answer button on a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CardOption {
    pub label: String,
    pub picked: bool,
    /// pi-ask-user's custom-response sentinel: picking it asks for a typed
    /// answer next.
    pub custom: bool,
}

/// What a question card draws for the page it is on: pure, so every kind of
/// question is pinned by a test without a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CardShape {
    pub headline: String,
    pub context: Option<String>,
    /// "2 of 3" on a batch.
    pub step: Option<(usize, usize)>,
    /// What the optional comment is about: the pick(s) already sent.
    pub picks: Option<String>,
    pub options: Vec<CardOption>,
    /// The options are checkboxes (several may be picked).
    pub multi: bool,
    /// The field's placeholder, when the page takes typed text.
    pub field: Option<&'static str>,
    pub back: bool,
    /// Send the pick without a comment.
    pub skip: bool,
    /// Next or Send, and whether it may go on; `None` when a pick answers.
    pub primary: Option<(&'static str, bool)>,
}

/// The card for `wizard`'s page with `typed` in its field (the composer's
/// question card, compact): a single-select page answers on the click, so
/// it has no Send unless it is one page of several.
pub(super) fn card_shape(wizard: &Wizard, typed: &str) -> Option<CardShape> {
    let question = wizard.current()?;
    let view = wizard.view();
    let pages = wizard.questions.len();
    let last = wizard.page + 1 >= pages;
    let comment = optional_comment_copy(&question.header, &question.question);
    let prompt = if question.question.trim().is_empty() {
        question.header.clone()
    } else {
        question.question.clone()
    };
    let (headline, context, picks) = match &comment {
        Some(copy) => (
            copy.question.clone(),
            copy.context.clone(),
            Some(copy.selected.lines().collect::<Vec<_>>().join(", ")),
        ),
        None => {
            let (headline, context) = split_question_context(&prompt);
            (headline, context, None)
        }
    };
    let typed_empty = typed.is_empty();
    let options = question
        .options
        .iter()
        .enumerate()
        .map(|(ix, label)| CardOption {
            label: label.clone(),
            // Typed text replaces the ticked options (`Wizard::answers`).
            picked: wizard.is_picked(ix) && typed_empty,
            custom: view.custom_ix == Some(ix) || label == ASK_USER_CUSTOM_OPTION,
        })
        .collect();
    let takes_typed = wizard.takes_typed();
    let field = takes_typed.then_some(if comment.is_some() {
        "Add a comment (optional)"
    } else if question.options.is_empty() {
        "Your answer"
    } else {
        "Or write your own"
    });
    let primary = (takes_typed || pages > 1).then(|| {
        let label = if !last {
            "Next"
        } else if comment.is_some() {
            "Send"
        } else {
            "Submit"
        };
        (label, wizard.ready(typed))
    });
    Some(CardShape {
        headline,
        context,
        step: (pages > 1).then_some((wizard.page + 1, pages)),
        picks,
        options,
        multi: question.multi_select,
        field,
        back: wizard.page > 0,
        skip: comment.is_some(),
        primary,
    })
}

/// A click on option `ix`: a single-select pick goes on at once (the last
/// page answers), a checkbox toggles.
pub(super) fn pick(wizard: &mut Wizard, ix: usize) -> WizardStep {
    match wizard.select(ix) {
        WizardStep::AutoAdvance => wizard.submit(""),
        step => step,
    }
}

impl Shell {
    /// The card state for `chat_id`'s open question `request_id`, made on
    /// first sight and made again for a new request.
    fn card_question(
        &mut self,
        chat_id: &str,
        request_id: &str,
        questions: &[cypher_proto::UserInputQuestion],
        cx: &mut Context<Self>,
    ) -> &CardQuestion {
        let fresh = self
            .board
            .questions
            .get(chat_id)
            .is_none_or(|card| card.request_id != request_id);
        if fresh {
            let input = cx.new(|cx| TextInput::new("", cx));
            let chat = chat_id.to_string();
            let events = cx.subscribe(&input, move |this: &mut Shell, _, event, cx| match event {
                TextInputEvent::Submitted => this.card_submit(&chat, cx),
                TextInputEvent::Edited => cx.notify(),
                _ => {}
            });
            self.board.questions.insert(
                chat_id.to_string(),
                CardQuestion {
                    request_id: request_id.to_string(),
                    wizard: Wizard::new(request_id.to_string(), questions.to_vec()),
                    input,
                    _events: events,
                },
            );
        }
        self.board
            .questions
            .get(chat_id)
            .expect("the card was just made")
    }

    /// The question card of `chat_id`: its title and body.
    pub(super) fn question_content(
        &mut self,
        key: &str,
        chat_id: &str,
        request_id: &str,
        questions: &[cypher_proto::UserInputQuestion],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> NeedContent {
        let card = self.card_question(chat_id, request_id, questions, cx);
        let input = card.input.clone();
        let typed = input.read(cx).text().to_string();
        let Some(shape) = card_shape(&card.wizard, &typed) else {
            return NeedContent {
                title: "Waiting on you".into(),
                body: div(),
            };
        };
        input.update(cx, |input, cx| {
            if let Some(placeholder) = shape.field {
                input.set_placeholder(placeholder, cx);
            }
        });
        let options: Vec<AnyElement> = shape
            .options
            .iter()
            .enumerate()
            .map(|(ix, option)| {
                let chat = chat_id.to_string();
                let id = format!("{key}-option-{ix}");
                selector(option_button(&id, option, shape.multi, theme), &id)
                    .on_click(cx.listener(move |this, _, _, cx| this.card_pick(&chat, ix, cx)))
                    .into_any_element()
            })
            .collect();
        let field = shape.field.map(|_| {
            let id = format!("{key}-field");
            selector(div().id(SharedString::from(id.clone())), &id)
                .mt(px(10.0))
                .child(popover::dialog_field(input.clone().into_any_element()).text_size(px(13.0)))
        });
        let mut actions: Vec<AnyElement> = Vec::new();
        if let Some((page, pages)) = shape.step {
            actions.push(
                selector(
                    div().id(SharedString::from(format!("{key}-step"))),
                    &format!("{key}-step"),
                )
                .flex_none()
                .text_size(px(11.5))
                .text_color(theme.text_faint)
                .child(SharedString::from(format!("{page} of {pages}")))
                .into_any_element(),
            );
        }
        if shape.back {
            let chat = chat_id.to_string();
            actions.push(
                selector(
                    quiet_button(&format!("{key}-back"), "Back", theme),
                    &format!("{key}-back"),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.card_back(&chat, cx)))
                .into_any_element(),
            );
        }
        actions.push(div().flex_1().into_any_element());
        if shape.skip {
            let chat = chat_id.to_string();
            actions.push(
                selector(
                    quiet_button(&format!("{key}-skip"), "Skip", theme),
                    &format!("{key}-skip"),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.card_skip(&chat, cx)))
                .into_any_element(),
            );
        }
        if let Some((label, ready)) = shape.primary {
            let chat = chat_id.to_string();
            actions.push(
                selector(
                    primary_button(&format!("{key}-submit"), label, theme),
                    &format!("{key}-submit"),
                )
                .when(!ready, |el| el.opacity(0.4).cursor_default())
                .on_click(cx.listener(move |this, _, _, cx| this.card_submit(&chat, cx)))
                .into_any_element(),
            );
        }
        let lone_picks = shape.primary.is_none() && !shape.back && shape.step.is_none();
        let body = div()
            .flex()
            .flex_col()
            .children(
                shape
                    .context
                    .clone()
                    .map(|context| card_copy(context, theme)),
            )
            .children(
                shape
                    .picks
                    .clone()
                    .map(|picks| card_note(format!("Your pick: {picks}"), theme)),
            )
            .map(|el| {
                if lone_picks {
                    // One question answered by a pick: the answers are the
                    // card's buttons.
                    el.child(card_actions().justify_start().children(options))
                } else {
                    el.when(!options.is_empty(), |el| {
                        el.child(
                            div()
                                .mt(px(10.0))
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(BUTTON_GAP))
                                .children(options),
                        )
                    })
                    .children(field)
                    .child(card_actions().children(actions))
                }
            });
        NeedContent {
            title: shape.headline,
            body,
        }
    }

    fn card_pick(&mut self, chat_id: &str, ix: usize, cx: &mut Context<Self>) {
        let Some(card) = self.board.questions.get_mut(chat_id) else {
            return;
        };
        let step = pick(&mut card.wizard, ix);
        self.card_step(chat_id, step, cx);
    }

    fn card_submit(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        let Some(card) = self.board.questions.get_mut(chat_id) else {
            return;
        };
        let typed = card.input.read(cx).text().to_string();
        if !card.wizard.ready(&typed) {
            return;
        }
        let step = card.wizard.submit(&typed);
        self.card_step(chat_id, step, cx);
    }

    fn card_skip(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        let Some(card) = self.board.questions.get_mut(chat_id) else {
            return;
        };
        let step = card.wizard.submit("");
        self.card_step(chat_id, step, cx);
    }

    fn card_back(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        if let Some(card) = self.board.questions.get_mut(chat_id) {
            card.wizard.back();
            let input = card.input.clone();
            input.update(cx, |input, cx| input.set_text("", cx));
        }
        cx.notify();
    }

    /// After a pick or a submit: the answers go to the session once every
    /// page is answered; else the next page starts with an empty field.
    fn card_step(&mut self, chat_id: &str, step: WizardStep, cx: &mut Context<Self>) {
        let Some(card) = self.board.questions.get(chat_id) else {
            return;
        };
        let (request_id, input) = (card.request_id.clone(), card.input.clone());
        match step {
            WizardStep::Done(answers) => {
                self.board.questions.remove(chat_id);
                self.answer_session(chat_id.to_string(), request_id, answers, cx);
            }
            WizardStep::Stay | WizardStep::AutoAdvance => {
                input.update(cx, |input, cx| input.set_text("", cx));
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
impl Shell {
    /// The card's state: its request and its page.
    pub(in crate::shell) fn card_question_page(&self, chat_id: &str) -> Option<(String, usize)> {
        self.board
            .questions
            .get(chat_id)
            .map(|card| (card.request_id.clone(), card.wizard.page))
    }

    /// Put `text` in the card's field, as typing would.
    pub(in crate::shell) fn type_in_card(
        &mut self,
        chat_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(card) = self.board.questions.get(chat_id) {
            let input = card.input.clone();
            input.update(cx, |input, cx| input.set_text(text.to_string(), cx));
        }
        cx.notify();
    }

    /// What the Needs you page reads for `chat_id`: its transcript and its
    /// command ledger (an engine's watch streams these).
    pub(in crate::shell) fn seed_needs_peek(
        &mut self,
        chat_id: &str,
        transcript: Vec<cypher_doc::SessionMessageEntry>,
        commands: Vec<cypher_doc::SessionCommandEntry>,
        cx: &mut Context<Self>,
    ) {
        let peek = self.peek(chat_id, false, cx);
        peek.update(cx, |state, cx| {
            state.apply_transcript(transcript);
            state.apply_commands(commands);
            cx.notify();
        });
        cx.notify();
    }

    /// An answer this device sent for `request_id`, as `RespondInput`
    /// command `command_id`.
    pub(in crate::shell) fn seed_sent_answer(
        &mut self,
        chat_id: &str,
        request_id: &str,
        command_id: &str,
    ) {
        self.board.answered.insert(
            request_id.to_string(),
            SentAnswer {
                chat_id: chat_id.to_string(),
                command_id: Some(command_id.to_string()),
            },
        );
    }

    /// The answers the cards sent, oldest first: (chat, request, answers).
    pub(in crate::shell) fn sent_card_answers(
        &self,
    ) -> &[(String, String, Vec<cypher_proto::UserInputAnswer>)] {
        &self.board.sent_answers
    }
}

/// A card element tests find by its key (`debug_bounds`).
fn selector<E: InteractiveElement>(el: E, key: &str) -> E {
    let key = key.to_string();
    el.debug_selector(move || key)
}

/// An answer as a card's outlined button: a checkbox before it when several
/// may be picked, a check once picked, a pen on the write-your-own row; one
/// height with every other button on the card.
fn option_button(
    key: &str,
    option: &CardOption,
    multi: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let label = if option.custom {
        CUSTOM_LABEL
    } else {
        option.label.as_str()
    };
    let mark = if option.picked {
        Some(
            icon(icons::CHECK)
                .size(px(11.0))
                .flex_none()
                .text_color(theme.text),
        )
    } else if option.custom {
        Some(
            icon(icons::PEN)
                .size(px(11.0))
                .flex_none()
                .text_color(theme.text_muted),
        )
    } else {
        None
    };
    let checkbox = (multi && !option.picked && !option.custom).then(|| {
        div()
            .flex_none()
            .size(px(11.0))
            .rounded(px(3.0))
            .border_1()
            .border_color(theme.border_strong)
    });
    outline_frame(key, theme)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .when(option.picked, |el| {
            el.bg(crate::kit::theme::ink(0.08))
                .border_color(theme.border_strong)
        })
        .when(option.custom && !option.picked, |el| {
            el.border_dashed().text_color(theme.text_muted)
        })
        .children(mark)
        .children(checkbox)
        .child(SharedString::from(label.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cypher_proto::{UserInputAnswer, UserInputQuestion};

    fn question(
        id: &str,
        header: &str,
        text: &str,
        options: &[&str],
        multi: bool,
    ) -> UserInputQuestion {
        UserInputQuestion {
            id: id.into(),
            header: header.into(),
            question: text.into(),
            options: options.iter().map(|o| o.to_string()).collect(),
            multi_select: multi,
            permission: None,
            asked_by: None,
        }
    }

    fn answers(step: WizardStep) -> Vec<UserInputAnswer> {
        match step {
            WizardStep::Done(answers) => answers,
            other => panic!("not done: {other:?}"),
        }
    }

    fn labels(answers: &[UserInputAnswer]) -> Vec<Vec<&str>> {
        answers
            .iter()
            .map(|a| a.labels.iter().map(String::as_str).collect())
            .collect()
    }

    #[test]
    fn a_single_choice_answers_on_the_click() {
        let q = question(
            "q",
            "Colour",
            "Which colour?\n\nContext:\nFor the logo",
            &["Blue", "Red", ASK_USER_CUSTOM_OPTION],
            false,
        );
        let mut w = Wizard::new("r".into(), vec![q]);
        let shape = card_shape(&w, "").unwrap();
        assert_eq!(shape.headline, "Which colour?");
        assert_eq!(shape.context.as_deref(), Some("For the logo"));
        assert_eq!(shape.field, None, "a pick-only page has no field");
        assert_eq!(shape.primary, None, "the pick answers");
        assert_eq!(shape.step, None);
        // The sentinel is the write-your-own row, not an answer to read out.
        assert_eq!(
            shape.options.iter().map(|o| o.custom).collect::<Vec<_>>(),
            [false, false, true]
        );
        assert_eq!(labels(&answers(pick(&mut w, 0))), [["Blue"]]);
        // Picking the sentinel answers with it: the next stage asks for text.
        let mut w = Wizard::new(
            "r".into(),
            vec![question(
                "q",
                "Colour",
                "Which colour?",
                &["Blue", ASK_USER_CUSTOM_OPTION],
                false,
            )],
        );
        assert_eq!(
            labels(&answers(pick(&mut w, 1))),
            [[ASK_USER_CUSTOM_OPTION]]
        );
    }

    #[test]
    fn a_multi_select_toggles_then_submits_its_picks_or_the_typed_text() {
        let q = question(
            "q",
            "Fruit",
            "Which fruit?",
            &["Apple", "Banana", "Cherry"],
            true,
        );
        let mut w = Wizard::new("r".into(), vec![q]);
        let shape = card_shape(&w, "").unwrap();
        assert!(shape.multi);
        assert_eq!(shape.field, Some("Or write your own"));
        assert_eq!(shape.primary, Some(("Submit", false)), "nothing picked yet");
        assert_eq!(pick(&mut w, 0), WizardStep::Stay);
        assert_eq!(pick(&mut w, 2), WizardStep::Stay);
        assert_eq!(pick(&mut w, 1), WizardStep::Stay);
        assert_eq!(pick(&mut w, 1), WizardStep::Stay, "a second click unticks");
        let shape = card_shape(&w, "").unwrap();
        assert_eq!(
            shape.options.iter().map(|o| o.picked).collect::<Vec<_>>(),
            [true, false, true]
        );
        assert_eq!(shape.primary, Some(("Submit", true)));
        // Typed text shows the ticks as replaced, and answers instead.
        assert!(
            card_shape(&w, "Durian")
                .unwrap()
                .options
                .iter()
                .all(|o| !o.picked)
        );
        let mut typed = w.clone();
        assert_eq!(labels(&answers(typed.submit("  Durian "))), [["Durian"]]);
        assert_eq!(labels(&answers(w.submit(""))), [["Apple", "Cherry"]]);
    }

    #[test]
    fn a_listed_multi_select_goes_back_as_the_one_joined_line() {
        // pi-ask-user's RPC multi-select: a text prompt listing the options.
        let q = question(
            "q",
            "Your answer",
            "Which fruit?\n\nOptions (select one or more):\n1. Apple\n2. Cherry — red",
            &[],
            false,
        );
        let mut w = Wizard::new("r".into(), vec![q]);
        let shape = card_shape(&w, "").unwrap();
        assert!(shape.multi);
        assert_eq!(shape.headline, "Which fruit?");
        assert_eq!(shape.options.len(), 2);
        pick(&mut w, 0);
        pick(&mut w, 1);
        assert_eq!(labels(&answers(w.submit(""))), [["Apple, Cherry"]]);
    }

    #[test]
    fn free_text_needs_text_and_answers_with_it() {
        let q = question("q", "Your answer", "Which city?", &[], false);
        let mut w = Wizard::new("r".into(), vec![q]);
        let shape = card_shape(&w, "").unwrap();
        assert_eq!(shape.field, Some("Your answer"));
        assert!(shape.options.is_empty());
        assert_eq!(shape.primary, Some(("Submit", false)));
        assert_eq!(
            card_shape(&w, "Lisbon").unwrap().primary,
            Some(("Submit", true))
        );
        assert_eq!(labels(&answers(w.submit(" Lisbon\n"))), [["Lisbon"]]);
    }

    #[test]
    fn the_comment_step_shows_the_pick_and_may_be_skipped() {
        let q = question(
            "q",
            "Optional comment",
            "Which colour?\n\nContext:\nFor the logo\n\nSelected option:\n- Blue",
            &[],
            false,
        );
        let w = Wizard::new("r".into(), vec![q]);
        let shape = card_shape(&w, "").unwrap();
        assert_eq!(shape.headline, "Which colour?");
        assert_eq!(shape.context.as_deref(), Some("For the logo"));
        assert_eq!(shape.picks.as_deref(), Some("Blue"));
        assert_eq!(shape.field, Some("Add a comment (optional)"));
        assert!(shape.skip);
        assert_eq!(shape.primary, Some(("Send", true)), "blank is an answer");
        // Skip: a blank answer, never a cancel (which drops the pick).
        assert_eq!(labels(&answers(w.clone().submit(""))), [[""]]);
        assert_eq!(
            labels(&answers(w.clone().submit("like the sky"))),
            [["like the sky"]]
        );
    }

    #[test]
    fn a_batch_steps_through_its_pages_and_answers_them_together() {
        let mut w = Wizard::new(
            "r".into(),
            vec![
                question("a", "Colour", "Which colour?", &["Blue", "Red"], false),
                question("b", "Fruit", "Which fruit?", &["Apple", "Cherry"], true),
                question("c", "City", "Which city?", &[], false),
            ],
        );
        let first = card_shape(&w, "").unwrap();
        assert_eq!(first.step, Some((1, 3)));
        assert!(!first.back);
        assert_eq!(
            first.primary,
            Some(("Next", false)),
            "a batch page has Next"
        );
        // A pick pages on.
        assert_eq!(pick(&mut w, 1), WizardStep::Stay);
        assert_eq!(w.page, 1);
        let second = card_shape(&w, "").unwrap();
        assert_eq!((second.step, second.back), (Some((2, 3)), true));
        pick(&mut w, 0);
        pick(&mut w, 1);
        assert_eq!(w.submit(""), WizardStep::Stay);
        // Back keeps what was picked.
        assert!(w.back());
        assert!(card_shape(&w, "").unwrap().options.iter().all(|o| o.picked));
        assert_eq!(w.submit(""), WizardStep::Stay);
        let last = card_shape(&w, "").unwrap();
        assert_eq!(last.step, Some((3, 3)));
        assert_eq!(last.primary, Some(("Submit", false)));
        assert_eq!(
            labels(&answers(w.submit("Lisbon"))),
            vec![vec!["Red"], vec!["Apple", "Cherry"], vec!["Lisbon"]]
        );
    }
}
