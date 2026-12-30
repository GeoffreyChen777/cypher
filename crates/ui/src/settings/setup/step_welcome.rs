//! Step 1: Welcome & Mode Selection (`Local` vs `Sign in & enable sync`).

use gpui::{AnyElement, Context, SharedString, div, prelude::*, px};

use cypher_proto::{AuthState, WorkspaceScope};

use crate::kit::icons;
use crate::kit::theme::{Theme, ink};
use crate::settings::widgets;

use super::runtime::{secondary_cta, tinted_icon};
use super::{SetupEvent, SetupMode, SetupPage, SetupStep};

impl SetupPage {
    pub(super) fn signed_in_email(&self, cx: &gpui::App) -> Option<String> {
        let state = self.state.read(cx);
        match state.auth.as_ref() {
            Some(AuthState::SignedIn { user, .. }) => Some(user.email.clone()),
            _ => None,
        }
    }

    pub(super) fn is_signed_in_or_synced(&self, cx: &gpui::App) -> bool {
        let state = self.state.read(cx);
        state.workspace_scope == Some(WorkspaceScope::Synced)
            || matches!(state.auth.as_ref(), Some(AuthState::SignedIn { .. }))
    }

    pub(super) fn welcome_cta_label(&self, cx: &gpui::App) -> &'static str {
        let scope = self.state.read(cx).workspace_scope;
        match self.mode {
            SetupMode::Local => "Continue",
            SetupMode::Sync => {
                if self.is_signed_in_or_synced(cx) || scope == Some(WorkspaceScope::Development) {
                    "Continue"
                } else {
                    "Sign in & continue"
                }
            }
        }
    }

    pub(super) fn advance_from_welcome(&mut self, cx: &mut Context<Self>) {
        let scope = self.state.read(cx).workspace_scope;
        if self.mode == SetupMode::Sync
            && !self.is_signed_in_or_synced(cx)
            && scope != Some(WorkspaceScope::Development)
        {
            self.sync_sign_in_requested = true;
            cx.emit(SetupEvent::StartSyncSignIn);
            cx.notify();
            return;
        }
        self.set_step(SetupStep::Models, cx);
    }

    pub(super) fn render_step_welcome(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let signed_in_email = self.signed_in_email(cx);
        let scope = self.state.read(cx).workspace_scope;
        let synced = scope == Some(WorkspaceScope::Synced);

        let sync_badge: AnyElement = if let Some(email) = signed_in_email {
            widgets::badge_active(theme, format!("Signed in · {email}")).into_any_element()
        } else if synced {
            widgets::badge_active(theme, "Synced").into_any_element()
        } else if scope == Some(WorkspaceScope::Development) {
            widgets::badge(theme, "Dev mode").into_any_element()
        } else {
            div()
                .flex_none()
                .px(px(8.0))
                .py(px(2.0))
                .rounded_full()
                .border_1()
                .border_color(theme.border)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .text_size(px(10.5))
                .text_color(theme.text_muted)
                .child(tinted_icon(icons::GITHUB_MARK, 11.0, theme.text_muted))
                .child(SharedString::from("GitHub"))
                .into_any_element()
        };

        let existing_banner = self.existing_runtime_detected.then(|| {
            div()
                .mt(px(20.0))
                .px(px(14.0))
                .py(px(11.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.card_glass_bg())
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(tinted_icon(icons::CHECK, 14.0, theme.success))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.5))
                                .line_height(px(17.5))
                                .text_color(theme.text)
                                .child(SharedString::from(
                                    "Existing setup detected — Agent Runtime is already installed.",
                                )),
                        ),
                )
                .child(
                    secondary_cta(theme, "setup-launch-now", "Launch now", true)
                        .h(px(28.0))
                        .px(px(10.0))
                        .text_size(px(12.0))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::Continue))),
                )
        });

        let cards = div()
            .mt(px(20.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(self.render_mode_card(
                theme,
                "setup-mode-local",
                SetupMode::Local,
                icons::LAPTOP,
                "Start locally",
                widgets::badge(theme, "Default").into_any_element(),
                "Sessions and projects stay on this machine. You can enable sync anytime from the account menu.",
                cx,
            ))
            .child(self.render_mode_card(
                theme,
                "setup-mode-sync",
                SetupMode::Sync,
                icons::CLOUD,
                "Sign in & enable sync",
                sync_badge,
                "Control agents from iPhone and iPad, connect Linux hosts, and keep chats end-to-end encrypted in sync.",
                cx,
            ));

        div()
            .flex()
            .flex_col()
            .child(icons::cypher_app_icon().size(px(34.0)).rounded(px(8.0)))
            .child(
                div()
                    .mt(px(18.0))
                    .text_size(px(21.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(SharedString::from("Welcome to Cypher")),
            )
            .child(
                div()
                    .mt(px(6.0))
                    .text_size(px(13.5))
                    .line_height(px(20.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(
                        "Local-first by default. Start on this machine right away, or sign in to keep Mac, Linux, and iOS in sync.",
                    )),
            )
            .children(existing_banner)
            .child(cards)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_mode_card(
        &self,
        theme: &Theme,
        id: &'static str,
        mode: SetupMode,
        glyph: &'static str,
        title: &'static str,
        badge: AnyElement,
        description: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.mode == mode;
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .px(px(16.0))
            .py(px(15.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(if selected {
                theme.text.opacity(0.42)
            } else {
                theme.border
            })
            .bg(if selected {
                ink(0.045)
            } else {
                theme.card_glass_bg()
            })
            .cursor_pointer()
            .hover(|s| s.bg(ink(if selected { 0.055 } else { 0.025 })))
            .on_click(cx.listener(move |page, _, _, cx| {
                page.mode = mode;
                cx.notify();
            }))
            .flex()
            .flex_row()
            .items_start()
            .gap(px(14.0))
            .child(
                widgets::row_tile(theme, glyph)
                    .mt(px(1.0))
                    .when(selected, |el| el.border_color(theme.border_strong)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(widgets::row_title(theme, title))
                            .child(badge),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .line_height(px(17.5))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(description)),
                    ),
            )
            .child(radio_dot(theme, selected).mt(px(4.0)))
            .into_any_element()
    }
}

fn radio_dot(theme: &Theme, selected: bool) -> gpui::Div {
    div()
        .size(px(16.0))
        .flex_none()
        .rounded_full()
        .border_1()
        .border_color(if selected {
            theme.text
        } else {
            theme.border_strong
        })
        .flex()
        .items_center()
        .justify_center()
        .when(selected, |el| {
            el.child(div().size(px(8.0)).rounded_full().bg(theme.text))
        })
}
