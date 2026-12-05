//! Settings → Encryption (docs/design/e2e-chats.md §11): this device's
//! standing (key held, recovery passphrase), turning encryption on — which
//! sets the recovery passphrase in the same step (option B, §3.7) —, the
//! "Encrypt new chats" default with the devices that keep it from being
//! the default yet, checking or changing the passphrase, unlocking a new
//! device with it, and rotating keys. Every call goes to this device's own
//! engine; what the page says is decided in [`crate::encryption`].

use std::time::Duration;

use chrono::Utc;
use cypher_proto::EncryptionState;
use cypher_rpc::methods;
use gpui::{
    AnyElement, Context, Entity, Focusable, SharedString, Subscription, Task, Window, div,
    prelude::*, px,
};

use crate::encryption::{self as e2e, PassphraseCheck, Stage};
use crate::kit::copy_code::{self, CodeSize};
use crate::kit::icons;
use crate::kit::popover;
use crate::kit::theme::Theme;
use crate::settings::widgets;
use crate::state::AppState;
use crate::widgets::text_input::{TextInput, TextInputEvent};

/// Which passphrase flow the dialog runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Turn on encryption: a new passphrase, typed twice.
    TurnOn,
    /// Set a new passphrase (or the first one, when none is set).
    Change,
    /// Type the passphrase to confirm it still opens the keys.
    Check,
    /// A device without the key opens it with the passphrase.
    Unlock,
}

impl Flow {
    fn new_passphrase(self) -> bool {
        matches!(self, Self::TurnOn | Self::Change)
    }

    /// Title, body and confirming button. Pure.
    pub fn copy(self, recovery_set: bool) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::TurnOn => (
                "Turn on encryption",
                e2e::PASSPHRASE_ROLE,
                "Turn on encryption",
            ),
            Self::Change if recovery_set => (
                "Change recovery passphrase",
                "The old passphrase stops working once the new one is saved. Your devices keep their keys.",
                "Change",
            ),
            Self::Change => (
                "Set recovery passphrase",
                e2e::PASSPHRASE_ROLE,
                "Set passphrase",
            ),
            Self::Check => (
                "Check recovery passphrase",
                "Type your recovery passphrase to make sure it still opens your keys.",
                "Check",
            ),
            Self::Unlock => (
                "Unlock with recovery passphrase",
                "Type the recovery passphrase you set when you turned on encryption. This device then reads your encrypted chats.",
                "Unlock",
            ),
        }
    }

    fn method(self) -> &'static str {
        match self {
            Self::TurnOn => methods::SET_UP_ENCRYPTION,
            Self::Change => methods::CHANGE_RECOVERY_PASSPHRASE,
            Self::Check | Self::Unlock => methods::UNLOCK_ENCRYPTION,
        }
    }
}

/// What the page says after a flow succeeded, if anything. Pure.
pub fn done_notice(flow: Flow) -> Option<&'static str> {
    match flow {
        Flow::TurnOn => Some("Keep your recovery passphrase somewhere safe."),
        Flow::Change => Some("Recovery passphrase saved."),
        Flow::Check => Some("That's your recovery passphrase."),
        Flow::Unlock => None,
    }
}

struct PassphraseDialog {
    flow: Flow,
    first: Entity<TextInput>,
    second: Option<Entity<TextInput>>,
    /// The suggestion shown in the clear, to write down.
    suggested: Option<String>,
    error: Option<SharedString>,
    busy: bool,
    focus_pending: bool,
    _events: Vec<Subscription>,
}

pub struct EncryptionPage {
    state: Entity<AppState>,
    dialog: Option<PassphraseDialog>,
    /// A page action in flight (rotate, the new-chats switch).
    busy: bool,
    error: Option<SharedString>,
    notice: Option<SharedString>,
    /// Why the engine answers no encryption state (a local workspace,
    /// signed out), asked once when the watch has nothing.
    unavailable: Option<SharedString>,
    probed: bool,
    task: Option<Task<()>>,
    _observe: Subscription,
}

impl EncryptionPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            state,
            dialog: None,
            busy: false,
            error: None,
            notice: None,
            unavailable: None,
            probed: false,
            task: None,
            _observe: observe,
        }
    }

    /// Open a passphrase flow.
    pub fn open(&mut self, flow: Flow, cx: &mut Context<Self>) {
        let first = cx.new(|cx| TextInput::settings_field("Recovery passphrase", true, cx));
        let second = flow
            .new_passphrase()
            .then(|| cx.new(|cx| TextInput::settings_field("Repeat it", true, cx)));
        let mut events = Vec::new();
        for input in std::iter::once(&first).chain(second.as_ref()) {
            events.push(
                cx.subscribe(input, |page: &mut Self, _, event, cx| match event {
                    TextInputEvent::Submitted => page.submit(cx),
                    TextInputEvent::Edited => {
                        if let Some(dialog) = &mut page.dialog {
                            dialog.error = None;
                        }
                        cx.notify();
                    }
                    _ => {}
                }),
            );
        }
        self.notice = None;
        self.error = None;
        self.dialog = Some(PassphraseDialog {
            flow,
            first,
            second,
            suggested: None,
            error: None,
            busy: false,
            focus_pending: true,
            _events: events,
        });
        cx.notify();
    }

    fn suggest(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let phrase = cypher_e2e::recovery::suggest();
        dialog
            .first
            .update(cx, |input, cx| input.set_text(phrase.clone(), cx));
        if let Some(second) = &dialog.second {
            second.update(cx, |input, cx| input.set_text(phrase.clone(), cx));
        }
        dialog.suggested = Some(phrase);
        dialog.error = None;
        cx.notify();
    }

    fn check(&self, cx: &Context<Self>) -> PassphraseCheck {
        let Some(dialog) = &self.dialog else {
            return PassphraseCheck::Empty;
        };
        let first = dialog.first.read(cx).text().to_string();
        match &dialog.second {
            Some(second) => e2e::check_new_passphrase(&first, second.read(cx).text()),
            None if first.trim().is_empty() => PassphraseCheck::Empty,
            None => PassphraseCheck::Ok,
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.check(cx) != PassphraseCheck::Ok {
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        if dialog.busy {
            return;
        }
        dialog.busy = true;
        dialog.error = None;
        let flow = dialog.flow;
        let passphrase = dialog.first.read(cx).text().to_string();
        let state = self.state.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    flow.method(),
                    serde_json::json!({ "passphrase": passphrase }),
                )
                .await;
            this.update(cx, |page, cx| {
                match result {
                    Ok(value) => {
                        if let Ok(fresh) = serde_json::from_value::<EncryptionState>(value) {
                            state.update(cx, |state, cx| {
                                state.apply_encryption(fresh);
                                cx.notify();
                            });
                        }
                        page.dialog = None;
                        page.notice = done_notice(flow).map(SharedString::from);
                    }
                    Err(err) => {
                        if let Some(dialog) = &mut page.dialog {
                            dialog.busy = false;
                            dialog.error = Some(err.to_string().into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// One page action (rotate keys, the new-chats switch).
    fn act(
        &mut self,
        method: &'static str,
        params: serde_json::Value,
        notice: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        self.notice = None;
        let state = self.state.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(method, params).await;
            this.update(cx, |page, cx| {
                page.busy = false;
                match result {
                    Ok(value) => {
                        if let Ok(fresh) = serde_json::from_value::<EncryptionState>(value) {
                            state.update(cx, |state, cx| {
                                state.apply_encryption(fresh);
                                cx.notify();
                            });
                        }
                        page.notice = notice.map(SharedString::from);
                    }
                    Err(err) => page.error = Some(err.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// With no state from the watch, ask once why (the engine's refusal
    /// names it: a local workspace, a signed-out device).
    fn probe(&mut self, cx: &mut Context<Self>) {
        if self.probed {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.probed = true;
        self.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let result = engine
                .client()
                .call(methods::GET_ENCRYPTION_STATE, serde_json::json!({}))
                .await;
            this.update(cx, |page, cx| {
                if let Err(err) = result {
                    page.unavailable = Some(err.to_string().into());
                }
                cx.notify();
            })
            .ok();
        }));
    }
}

impl Render for EncryptionPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let encryption = {
            let state = self.state.read(cx);
            state
                .encryption
                .as_ref()
                .map(|e| e2e::with_registry_names(e, &state.devices))
        };
        if encryption.is_none() {
            self.probe(cx);
        }
        let viewport = window.viewport_size();
        let dialog = self.render_dialog(viewport, encryption.as_ref(), window, cx);
        let body: AnyElement = match &encryption {
            Some(state) => self.render_state(state, &theme, cx),
            None => widgets::section_card(&theme)
                .child(
                    widgets::card_row(&theme, true)
                        .child(widgets::row_tile(&theme, icons::LOCK))
                        .child(widgets::row_title(
                            &theme,
                            self.unavailable
                                .clone()
                                .unwrap_or_else(|| SharedString::from("Checking\u{2026}")),
                        )),
                )
                .into_any_element(),
        };
        div()
            .id("encryption-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                widgets::page_column()
                    .child(widgets::page_header(&theme, "Encryption", None))
                    .child(
                        widgets::page_subtitle(&theme, e2e::SUBTITLE)
                            .max_w(px(560.0))
                            .line_height(px(20.0)),
                    )
                    .when_some(self.error.clone(), |el, message| {
                        el.child(
                            widgets::error_strip(&theme, message)
                                .id("encryption-error")
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.error = None;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(body),
            )
            .when_some(dialog, |el, dialog| el.child(dialog))
    }
}

/// A row's text column: title over a meta line.
fn row_text(theme: &Theme, title: impl Into<SharedString>, meta: Vec<String>) -> gpui::Div {
    let fragments = meta
        .into_iter()
        // min_w_0: a long line wraps instead of running under the row's
        // button (a flex item never shrinks below its text otherwise).
        .map(|line| {
            div()
                .min_w_0()
                .child(SharedString::from(line))
                .into_any_element()
        })
        .collect();
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .child(widgets::row_title(theme, title))
        .child(widgets::meta_line(theme, fragments))
}

/// A row's visible action button, in neutral ink.
fn action(theme: &Theme, id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
    widgets::ghost_action(theme)
        .id(id)
        .flex_none()
        .border_1()
        .border_color(theme.border)
        .hover(|s| widgets::ghost_hover(theme, s))
        .child(SharedString::from(label))
}

impl EncryptionPage {
    fn render_state(
        &mut self,
        state: &EncryptionState,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let stage = e2e::stage(state);
        let busy = self.busy;
        // Status: what this device can do, and the one step that moves it on.
        let standing = e2e::standing(state);
        let (title, detail) = e2e::status_line(stage, standing);
        let mut meta: Vec<String> = detail.map(str::to_string).into_iter().collect();
        if stage == Stage::On
            && let Some(version) = state.key_version
        {
            meta.push(format!("Key version {version}"));
        }
        if let Some(error) = &state.error {
            meta.push(format!("Couldn't reach the server: {error}"));
        }
        let status = widgets::card_row(theme, true)
            .child(widgets::row_tile(theme, icons::LOCK))
            .child(row_text(theme, title, meta))
            .when(stage == Stage::Off, |row| {
                row.child(
                    popover::btn_primary(theme, "Turn on encryption")
                        .id("encryption-turn-on")
                        .flex_none()
                        .on_click(cx.listener(|this, _, _, cx| this.open(Flow::TurnOn, cx))),
                )
            })
            // Outside the group the engine can't check the recovery
            // record yet: pairing comes first (its detail line says so).
            // Receive-only members are in the group and may unlock.
            .when(
                stage == Stage::Locked && standing != e2e::Standing::Outside,
                |row| {
                    row.child(
                        popover::btn_primary(theme, e2e::UNLOCK_ACTION)
                            .id("encryption-unlock")
                            .flex_none()
                            .on_click(cx.listener(|this, _, _, cx| this.open(Flow::Unlock, cx))),
                    )
                },
            );
        let mut card = widgets::section_card(theme).child(status);
        if stage == Stage::On {
            card = card
                .child(self.recovery_row(state, theme, cx))
                .child(self.new_chats_row(state, busy, theme, cx))
                .when(state.member, |card| {
                    card.child(
                        widgets::card_row(theme, false)
                            .child(widgets::row_tile(theme, icons::KEY_MINIMALISTIC))
                            .child(row_text(
                                theme,
                                "Rotate keys",
                                vec!["A new key for new messages, after a device you no longer trust had the key. Sign that device out too.".into()],
                            ))
                            .child(
                                action(theme, "encryption-rotate", if busy { "Working\u{2026}" } else { "Rotate" })
                                    .when(!busy, |el| {
                                        el.on_click(cx.listener(|this, _, _, cx| {
                                            this.act(
                                                methods::ROTATE_KEYS,
                                                serde_json::json!({}),
                                                Some("Keys rotated. New messages use the new key."),
                                                cx,
                                            )
                                        }))
                                    }),
                            ),
                    )
                });
        }
        div()
            .flex()
            .flex_col()
            .child(card)
            .when_some(self.notice.clone(), |el, notice| {
                el.child(
                    div()
                        .id("encryption-notice")
                        .mt(px(12.0))
                        .text_size(px(12.5))
                        .text_color(theme.text_muted)
                        .child(notice),
                )
            })
            .into_any_element()
    }

    fn recovery_row(
        &self,
        state: &EncryptionState,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let meta = if state.recovery_set {
            "Opens your encrypted chats on a new device when no other device is at hand."
        } else {
            "None is set: losing every device would lose your encrypted chats."
        };
        widgets::card_row(theme, false)
            .child(widgets::row_tile(theme, icons::SHIELD_KEYHOLE))
            .child(row_text(theme, "Recovery passphrase", vec![meta.into()]))
            .when(state.recovery_set, |row| {
                row.child(
                    action(theme, "encryption-check", "Check")
                        .on_click(cx.listener(|this, _, _, cx| this.open(Flow::Check, cx))),
                )
            })
            .when(state.member, |row| {
                row.child(
                    action(
                        theme,
                        "encryption-change",
                        if state.recovery_set { "Change" } else { "Set" },
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.open(Flow::Change, cx))),
                )
            })
            .into_any_element()
    }

    fn new_chats_row(
        &self,
        state: &EncryptionState,
        busy: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = e2e::policy_encrypted(state);
        let editable = e2e::write_path_on(state) && state.member && !busy;
        let now = Utc::now();
        let blockers: Vec<String> = e2e::blockers(state)
            .into_iter()
            .map(|d| e2e::blocker_line(d, now))
            .collect();
        let column = row_text(
            theme,
            "Encrypt new chats",
            vec![e2e::new_chats_caption(state)],
        )
        .when(!blockers.is_empty(), |el| {
            el.child(
                div()
                    .id("encryption-blockers")
                    .mt(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .children(
                        blockers
                            .into_iter()
                            .map(|line| div().child(SharedString::from(line))),
                    ),
            )
        });
        widgets::card_row(theme, false)
            .child(widgets::row_tile(theme, icons::CHAT_ROUND_LINE))
            .child(column)
            .when(e2e::write_path_on(state), |row| {
                row.child(
                    widgets::toggle_switch(theme, on)
                        .id("encryption-new-chats")
                        .when(!editable, |el| el.opacity(0.55))
                        .when(editable, |el| {
                            el.cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.act(
                                        methods::SET_NEW_CHATS_ENCRYPTED,
                                        serde_json::json!({ "encrypted": !on }),
                                        None,
                                        cx,
                                    )
                                }))
                        }),
                )
            })
            .into_any_element()
    }

    fn render_dialog(
        &mut self,
        viewport: gpui::Size<gpui::Pixels>,
        state: Option<&EncryptionState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let theme = Theme::of(cx).clone();
        let check = self.check(cx);
        let dialog = self.dialog.as_mut()?;
        if std::mem::take(&mut dialog.focus_pending) {
            window.focus(&dialog.first.focus_handle(cx), cx);
        }
        let (title, body, confirm) = dialog.flow.copy(state.is_some_and(|s| s.recovery_set));
        let second_text = dialog
            .second
            .as_ref()
            .map(|s| s.read(cx).text().to_string())
            .unwrap_or_default();
        let hint = dialog
            .error
            .clone()
            .or_else(|| e2e::passphrase_hint(check, &second_text).map(SharedString::from));
        let ready = check == PassphraseCheck::Ok && !dialog.busy;
        let busy = dialog.busy;
        let new_passphrase = dialog.flow.new_passphrase();
        let fields = div()
            .mt(px(14.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(popover::dialog_field(
                dialog.first.clone().into_any_element(),
            ))
            .children(
                dialog
                    .second
                    .clone()
                    .map(|second| popover::dialog_field(second.into_any_element())),
            );
        let card = popover::dialog_card(&theme)
            .w(px(460.0))
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" && !this.dialog.as_ref().is_some_and(|d| d.busy) {
                    this.dialog = None;
                    cx.notify();
                }
            }))
            .child(popover::dialog_title(&theme, title))
            .child(div().mt(px(6.0)).child(popover::dialog_body(&theme, body)))
            .child(fields)
            .when_some(dialog.suggested.clone(), |el, phrase| {
                el.child(
                    div()
                        .mt(px(10.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_muted)
                                .child(SharedString::from(
                                    "Write it down or keep it in a password manager:",
                                )),
                        )
                        .child(copy_code::code_block(
                            &theme,
                            "encryption-suggested",
                            phrase,
                            CodeSize::Command,
                        )),
                )
            })
            .when_some(hint, |el, hint| {
                el.child(
                    div()
                        .id("encryption-dialog-hint")
                        .mt(px(8.0))
                        .text_size(px(12.5))
                        .text_color(theme.danger_muted)
                        .child(hint),
                )
            })
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .when(new_passphrase, |el| {
                        el.child(
                            popover::btn_ghost(&theme, "Suggest one", "encryption-suggest")
                                .id("encryption-suggest")
                                .on_click(cx.listener(|this, _, _, cx| this.suggest(cx))),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        popover::btn_ghost(&theme, "Cancel", "encryption-cancel")
                            .id("encryption-cancel")
                            .when(!busy, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                }))
                            }),
                    )
                    .child(
                        popover::btn_primary(
                            &theme,
                            if busy { "Working\u{2026}" } else { confirm },
                        )
                        .id("encryption-confirm")
                        .when(!ready, |el| el.opacity(0.5))
                        .when(ready, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| this.submit(cx)))
                        }),
                    ),
            )
            .into_any_element();
        Some(popover::modal("encryption-dialog", viewport, card))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_flow_says_what_it_does_and_new_passphrases_explain_their_role() {
        let (title, body, button) = Flow::TurnOn.copy(false);
        assert_eq!(
            (title, button),
            ("Turn on encryption", "Turn on encryption")
        );
        assert_eq!(body, e2e::PASSPHRASE_ROLE);
        assert_eq!(Flow::Change.copy(true).0, "Change recovery passphrase");
        assert_eq!(Flow::Change.copy(false).0, "Set recovery passphrase");
        assert_eq!(Flow::Unlock.copy(true).2, "Unlock");
        // Turning encryption on sets the passphrase in the same call.
        assert_eq!(Flow::TurnOn.method(), methods::SET_UP_ENCRYPTION);
        assert_eq!(Flow::Check.method(), methods::UNLOCK_ENCRYPTION);
        assert!(Flow::TurnOn.new_passphrase() && Flow::Change.new_passphrase());
        assert!(!Flow::Check.new_passphrase() && !Flow::Unlock.new_passphrase());
        assert_eq!(
            done_notice(Flow::Check),
            Some("That's your recovery passphrase.")
        );
        assert_eq!(done_notice(Flow::Unlock), None);
    }
}
