//! Step 2: Connect Your Models — subscription-first with live local detection
//! (Claude Code CLI, ChatGPT OAuth, Antigravity, Devin, existing gateways) and
//! a collapsed-by-default inline OpenAI-compatible API gateway form.

use std::time::Duration;

use gpui::{
    AnyElement, Context, Entity, Focusable as _, SharedString, Subscription, Task, Window, div,
    prelude::*, px,
};

use cypher_engine::pi::providers::{LoginStatus, PiProviderInfo, PiProvidersSnapshot};
use cypher_rpc::methods;

use crate::kit::icons;
use crate::kit::popover::Loadable;
use crate::kit::theme::{Theme, ink};
use crate::settings::antigravity;
use crate::settings::providers::CLAUDE_CODE_INSTALL;
use crate::settings::providers::model::{
    Field as GatewayField, FieldErrors, is_claude_cli, is_subscription, provider_title,
    validate_form,
};
use crate::settings::widgets;
use crate::widgets::text_input::{TextInput, TextInputEvent};

use super::runtime::{primary_cta, secondary_cta, tinted_icon};
use super::{SetupPage, SetupStep};

pub(super) struct InlineOauth {
    pub(super) provider_id: String,
    pub(super) status: Option<LoginStatus>,
    pub(super) callback: Entity<TextInput>,
    pub(super) opened_url: bool,
    pub(super) submitting: bool,
    pub(super) error: Option<String>,
    pub(super) focus_callback: bool,
    pub(super) _task: Task<()>,
    pub(super) _events: Subscription,
}

pub(super) struct GatewayForm {
    pub(super) name: Entity<TextInput>,
    pub(super) url: Entity<TextInput>,
    pub(super) key: Entity<TextInput>,
    pub(super) errors: FieldErrors,
    pub(super) saving: bool,
    pub(super) error: Option<String>,
    pub(super) focus: Option<GatewayField>,
    pub(super) _events: Vec<Subscription>,
}

impl GatewayForm {
    pub(super) fn input(&self, field: GatewayField) -> &Entity<TextInput> {
        match field {
            GatewayField::Name => &self.name,
            GatewayField::Url => &self.url,
            GatewayField::Key => &self.key,
        }
    }
}

impl SetupPage {
    /// Detect local `claude` CLI on a background thread immediately on wizard
    /// open — independent of whether Agent Runtime has finished downloading.
    pub(super) fn detect_claude_cli(&mut self, cx: &mut Context<Self>) {
        self.claude_detect_task = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async { cypher_harness::resolve_cli("claude") })
                .await
                .map(|p| p.display().to_string());
            this.update(cx, |page, cx| {
                page.claude_cli_path = found;
                cx.notify();
            })
            .ok();
        }));
    }

    pub(super) fn load_providers(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.providers = Loadable::Loading;
        self.providers_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::LIST_PI_PROVIDERS, serde_json::json!({}))
                .await;
            this.update(cx, |page, cx| {
                page.providers = match result {
                    Ok(value) => match serde_json::from_value::<PiProvidersSnapshot>(value) {
                        Ok(snapshot) => {
                            if let Some(claude) =
                                snapshot.providers.iter().find(|p| is_claude_cli(p))
                                && claude.credential_saved
                                && !claude.base_url.is_empty()
                            {
                                page.claude_cli_path = Some(claude.base_url.clone());
                            }
                            Loadable::Ready(snapshot)
                        }
                        Err(err) => Loadable::Error(err.to_string()),
                    },
                    Err(err) => Loadable::Error(err.to_string()),
                };
                cx.notify();
            })
            .ok();
        }));
    }

    pub(super) fn claude_ready(&self) -> bool {
        if self.claude_cli_path.is_some() {
            return true;
        }
        self.providers.ready().is_some_and(|snapshot| {
            snapshot
                .providers
                .iter()
                .any(|p| is_claude_cli(p) && (p.credential_saved || p.state == "connected"))
        })
    }

    pub(super) fn antigravity_ready(&self, cx: &gpui::App) -> bool {
        self.antigravity
            .read(cx)
            .status()
            .is_some_and(|s| s.installed && s.enabled && s.plugin == "connected")
    }

    /// Number of connected / ready model sources shown on Step 2.
    pub(super) fn ready_provider_count(&self, cx: &gpui::App) -> usize {
        let mut count = usize::from(self.claude_ready());
        if self.antigravity_ready(cx) {
            count += 1;
        }
        if let Some(snapshot) = self.providers.ready() {
            count += snapshot
                .providers
                .iter()
                .filter(|p| !is_claude_cli(p) && (p.credential_saved || p.state == "connected"))
                .count();
        }
        count
    }

    pub(super) fn advance_from_models(&mut self, cx: &mut Context<Self>) {
        self.cancel_inline_oauth(cx);
        self.close_gateway_form(cx);
        self.set_step(SetupStep::Project, cx);
    }

    // ---- inline OAuth (ChatGPT / Devin) ----

    pub(super) fn start_inline_oauth(&mut self, provider_id: String, cx: &mut Context<Self>) {
        if !self.runtime_installed() || self.oauth.is_some() {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.models_notice = None;
        let callback = cx.new(|cx| {
            TextInput::settings_field("Paste callback URL or authorization code", false, cx)
        });
        let events = cx.subscribe(&callback, |page: &mut Self, _, event, cx| {
            if matches!(event, TextInputEvent::Submitted) {
                page.submit_inline_oauth(cx);
            } else if matches!(event, TextInputEvent::Edited | TextInputEvent::CursorMoved) {
                cx.notify();
            }
        });
        let pid = provider_id.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::BEGIN_PI_PROVIDER_LOGIN,
                    serde_json::json!({ "id": pid }),
                )
                .await;
            let mut status = match result.and_then(|value| {
                serde_json::from_value::<LoginStatus>(value)
                    .map_err(|_| cypher_rpc::RpcError::Failed("Invalid sign-in response.".into()))
            }) {
                Ok(status) => status,
                Err(err) => {
                    this.update(cx, |page, cx| {
                        if let Some(oauth) = page.oauth.as_mut() {
                            oauth.error = Some(format!("Could not start sign-in: {err}"));
                        }
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let attempt = status.attempt_id.clone();
            loop {
                let terminal =
                    matches!(status.phase.as_str(), "succeeded" | "failed" | "cancelled");
                let live = this
                    .update(cx, |page, cx| {
                        let Some(oauth) = page.oauth.as_mut() else {
                            return false;
                        };
                        if !oauth.opened_url
                            && let Some(url) = status.authorization_url.as_deref()
                        {
                            oauth.opened_url = true;
                            cx.open_url(url);
                        }
                        let waiting = status.phase == "awaiting_callback";
                        if waiting
                            && oauth
                                .status
                                .as_ref()
                                .is_none_or(|s| s.phase != "awaiting_callback")
                        {
                            oauth.focus_callback = true;
                        }
                        oauth.status = Some(status.clone());
                        if terminal {
                            if status.phase == "succeeded" {
                                page.oauth = None;
                                page.models_notice = Some("Signed in successfully.".into());
                                page.focus_pending = true;
                                crate::pickers::bump_harness_catalog(cx);
                                page.load_providers(cx);
                            } else if let Some(error) = &status.error {
                                oauth.error = Some(error.clone());
                            }
                        }
                        cx.notify();
                        page.oauth.is_some() && !terminal
                    })
                    .unwrap_or(false);
                if !live {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(750))
                    .await;
                match engine
                    .client()
                    .call(
                        methods::PI_PROVIDER_LOGIN_STATUS,
                        serde_json::json!({ "attemptId": attempt }),
                    )
                    .await
                    .and_then(|value| {
                        serde_json::from_value::<LoginStatus>(value).map_err(|_| {
                            cypher_rpc::RpcError::Failed("Invalid sign-in status.".into())
                        })
                    }) {
                    Ok(next) => status = next,
                    Err(_) => {
                        this.update(cx, |page, cx| {
                            if let Some(oauth) = page.oauth.as_mut() {
                                oauth.error = Some(
                                    "Lost connection during sign-in. Try again or cancel.".into(),
                                );
                            }
                            cx.notify();
                        })
                        .ok();
                        break;
                    }
                }
            }
            let _ = engine
                .client()
                .call(
                    methods::CANCEL_PI_PROVIDER_LOGIN,
                    serde_json::json!({ "attemptId": attempt }),
                )
                .await;
        });
        self.oauth = Some(InlineOauth {
            provider_id,
            status: None,
            callback,
            opened_url: false,
            submitting: false,
            error: None,
            focus_callback: false,
            _task: task,
            _events: events,
        });
        cx.notify();
    }

    pub(super) fn submit_inline_oauth(&mut self, cx: &mut Context<Self>) {
        let Some(oauth) = self.oauth.as_mut() else {
            return;
        };
        if oauth.submitting {
            return;
        }
        let Some(status) = &oauth.status else {
            return;
        };
        if status.phase != "awaiting_callback" {
            return;
        }
        let callback = oauth.callback.read(cx).text().trim().to_owned();
        if callback.is_empty() {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let attempt_id = status.attempt_id.clone();
        oauth
            .callback
            .update(cx, |input, cx| input.set_text("", cx));
        oauth.submitting = true;
        oauth.error = None;
        cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::COMPLETE_PI_PROVIDER_LOGIN,
                    serde_json::json!({ "attemptId": attempt_id, "callbackUrl": callback }),
                )
                .await;
            this.update(cx, |page, cx| {
                if let Some(oauth) = page.oauth.as_mut() {
                    if oauth
                        .status
                        .as_ref()
                        .is_none_or(|s| s.attempt_id != attempt_id)
                    {
                        return;
                    }
                    oauth.submitting = false;
                    match result {
                        Ok(value) => {
                            if let Ok(status) = serde_json::from_value(value) {
                                oauth.status = Some(status);
                            }
                        }
                        Err(_) => {
                            oauth.error = Some(
                                "Callback rejected. Paste the full callback URL or code.".into(),
                            );
                        }
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(super) fn cancel_inline_oauth(&mut self, cx: &mut Context<Self>) {
        let Some(oauth) = self.oauth.take() else {
            return;
        };
        let attempt_id = oauth.status.as_ref().map(|s| s.attempt_id.clone());
        if let (Some(attempt_id), Some(engine)) =
            (attempt_id, self.state.read(cx).engine().cloned())
        {
            cx.spawn(async move |_, _| {
                let _ = engine
                    .client()
                    .call(
                        methods::CANCEL_PI_PROVIDER_LOGIN,
                        serde_json::json!({ "attemptId": attempt_id }),
                    )
                    .await;
            })
            .detach();
        }
        self.focus_pending = true;
        cx.notify();
    }

    // ---- collapsed inline OpenAI-compatible gateway form ----

    pub(super) fn toggle_gateway_form(&mut self, cx: &mut Context<Self>) {
        if self.gateway_form.is_some() {
            self.close_gateway_form(cx);
            return;
        }
        let name = cx.new(|cx| TextInput::settings_field("e.g. my-gateway", false, cx));
        let url = cx.new(|cx| TextInput::settings_field("https://api.example.com", false, cx));
        let key = cx.new(|cx| TextInput::settings_field("Paste your API key", true, cx));
        let mut events = Vec::new();
        for (field, input) in [
            (GatewayField::Name, &name),
            (GatewayField::Url, &url),
            (GatewayField::Key, &key),
        ] {
            events.push(cx.subscribe(input, move |page: &mut Self, _, event, cx| {
                if matches!(event, TextInputEvent::Submitted) {
                    page.save_gateway(cx);
                } else if matches!(event, TextInputEvent::Edited | TextInputEvent::CursorMoved) {
                    if matches!(event, TextInputEvent::Edited)
                        && let Some(form) = page.gateway_form.as_mut()
                    {
                        match field {
                            GatewayField::Name => form.errors.name = None,
                            GatewayField::Url => form.errors.url = None,
                            GatewayField::Key => form.errors.key = None,
                        }
                    }
                    cx.notify();
                }
            }));
        }
        self.gateway_form = Some(GatewayForm {
            name,
            url,
            key,
            errors: FieldErrors::default(),
            saving: false,
            error: None,
            focus: Some(GatewayField::Name),
            _events: events,
        });
        cx.notify();
    }

    pub(super) fn close_gateway_form(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = self.gateway_form.take() {
            form.key.update(cx, |input, cx| input.set_text("", cx));
            self.focus_pending = true;
            cx.notify();
        }
    }

    pub(super) fn save_gateway(&mut self, cx: &mut Context<Self>) {
        if !self.runtime_installed() {
            return;
        }
        let Some(form) = self.gateway_form.as_mut() else {
            return;
        };
        if form.saving {
            return;
        }
        let id = form.name.read(cx).text().trim().to_string();
        let url = form.url.read(cx).text().trim().to_string();
        let key = form.key.read(cx).text().trim().to_string();
        form.errors = validate_form(&id, &url, &key, None);
        if let Some(field) = form.errors.first() {
            form.focus = Some(field);
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            form.error = Some("Engine not connected.".into());
            cx.notify();
            return;
        };
        form.key.update(cx, |input, cx| input.set_text("", cx));
        form.saving = true;
        form.error = None;
        let saved_id = id.clone();
        cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::SAVE_PI_PROVIDER,
                    serde_json::json!({
                        "id": id,
                        "baseUrl": url,
                        "apiKey": key,
                        "edit": false,
                    }),
                )
                .await;
            this.update(cx, |page, cx| {
                match result {
                    Ok(value) => match serde_json::from_value::<PiProvidersSnapshot>(value) {
                        Ok(snapshot) => {
                            page.providers = Loadable::Ready(snapshot);
                            page.gateway_form = None;
                            page.models_notice = Some(format!("{saved_id} connected."));
                            page.focus_pending = true;
                            crate::pickers::bump_harness_catalog(cx);
                        }
                        Err(err) => {
                            if let Some(form) = page.gateway_form.as_mut() {
                                form.saving = false;
                                form.error = Some(err.to_string());
                            }
                        }
                    },
                    Err(err) => {
                        if let Some(form) = page.gateway_form.as_mut() {
                            form.saving = false;
                            form.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ---- rendering ----

    pub(super) fn render_step_models(
        &mut self,
        window: &mut Window,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(oauth) = self.oauth.as_mut()
            && std::mem::take(&mut oauth.focus_callback)
        {
            oauth.callback.focus_handle(cx).focus(window, cx);
        }
        if let Some(form) = self.gateway_form.as_mut()
            && let Some(field) = form.focus.take()
        {
            form.input(field).focus_handle(cx).focus(window, cx);
        }

        let providers_snapshot = self.providers.ready().cloned();
        let chatgpt = providers_snapshot
            .as_ref()
            .and_then(|s| s.providers.iter().find(|p| p.id == "openai-codex"))
            .cloned();
        let devin = providers_snapshot
            .as_ref()
            .and_then(|s| s.providers.iter().find(|p| p.id == "devin"))
            .cloned();
        let gateways: Vec<PiProviderInfo> = providers_snapshot
            .as_ref()
            .map(|s| {
                s.providers
                    .iter()
                    .filter(|p| !is_subscription(p))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let mut card = widgets::section_card(theme).mt(px(20.0));
        card = card.child(self.render_claude_row(theme, cx));
        card = card.child(self.render_oauth_row(
            "openai-codex",
            "ChatGPT",
            "Sign in with your ChatGPT subscription",
            icons::OPENAI_MARK,
            chatgpt.as_ref(),
            theme,
            cx,
        ));
        if let Some(agy_row) = self.render_antigravity_row(theme, cx) {
            card = card.child(agy_row);
        }
        if let Some(devin_info) = devin.as_ref() {
            card = card.child(self.render_oauth_row(
                "devin",
                "Devin",
                "Devin account (unofficial)",
                icons::BOT_CHIP,
                Some(devin_info),
                theme,
                cx,
            ));
        }
        for (ix, gw) in gateways.iter().enumerate() {
            card = card.child(render_custom_gateway_row(gw, ix, theme));
        }

        let gateway_disclosure = self.render_gateway_disclosure(window, theme, cx);

        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .text_size(px(21.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(SharedString::from("Connect your models")),
            )
            .child(
                div()
                    .mt(px(6.0))
                    .text_size(px(13.5))
                    .line_height(px(20.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(
                        "Use existing subscriptions detected on this device, sign in with OAuth, or add a custom API gateway.",
                    )),
            )
            .when_some(self.models_notice.clone(), |el, notice| {
                el.child(
                    div()
                        .mt(px(14.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(tinted_icon(icons::CHECK, 13.0, theme.success))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.success_muted)
                                .child(SharedString::from(notice)),
                        ),
                )
            })
            .child(card)
            .child(gateway_disclosure)
            .into_any_element()
    }

    fn render_claude_row(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ready = self.claude_ready();
        let hover_theme = theme.clone();
        let subtitle = if let Some(path) = &self.claude_cli_path {
            format!("Claude Code CLI · {path}")
        } else {
            "Claude Code CLI — uses your Claude subscription on this device".into()
        };

        let trailing: AnyElement = if ready {
            status_ready_pill(theme, "Ready").into_any_element()
        } else {
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    widgets::ghost_action(theme)
                        .id("setup-claude-redetect")
                        .px(px(8.0))
                        .py(px(6.0))
                        .hover(move |s| widgets::ghost_hover(&hover_theme, s))
                        .on_click(cx.listener(|page, _, _, cx| page.detect_claude_cli(cx)))
                        .child(tinted_icon(icons::REFRESH, 13.0, theme.text_muted)),
                )
                .child(
                    secondary_cta(theme, "setup-claude-install", "Install", true)
                        .h(px(28.0))
                        .px(px(10.0))
                        .text_size(px(12.0))
                        .on_click(cx.listener(|_, _, _, cx| cx.open_url(CLAUDE_CODE_INSTALL))),
                )
                .into_any_element()
        };

        widgets::card_row(theme, true)
            .id("setup-provider-claude")
            .child(
                div()
                    .flex_none()
                    .size(px(36.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(theme.border)
                    .bg(icons::claude_brand().opacity(0.08))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(tinted_icon(icons::CLAUDE_MARK, 16.0, icons::claude_brand())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(widgets::row_title(theme, "Claude"))
                            .when(ready, |el| el.child(widgets::badge(theme, "Detected"))),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(16.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(subtitle)),
                    ),
            )
            .child(trailing)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_oauth_row(
        &self,
        provider_id: &'static str,
        title: &'static str,
        subtitle: &'static str,
        glyph: &'static str,
        info: Option<&PiProviderInfo>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let runtime_ready = self.runtime_installed();
        let connected = info.is_some_and(|p| p.credential_saved || p.state == "connected");
        let active_oauth = self.oauth.as_ref().filter(|o| o.provider_id == provider_id);
        let another_oauth_busy = self.oauth.is_some() && active_oauth.is_none();

        let detail = if connected {
            let models = info.map(|p| p.model_count).unwrap_or(0);
            if models > 0 {
                format!(
                    "{subtitle} · {models} {}",
                    if models == 1 { "model" } else { "models" }
                )
            } else {
                subtitle.to_string()
            }
        } else {
            subtitle.to_string()
        };

        let trailing: AnyElement = if connected {
            status_ready_pill(theme, "Connected").into_any_element()
        } else if !runtime_ready {
            div()
                .flex_none()
                .text_size(px(11.5))
                .text_color(theme.text_faint)
                .child(SharedString::from("Waiting for runtime…"))
                .into_any_element()
        } else if active_oauth.is_some() {
            div()
                .flex_none()
                .text_size(px(11.5))
                .text_color(theme.text_muted)
                .child(SharedString::from("Signing in…"))
                .into_any_element()
        } else {
            let pid = provider_id.to_string();
            let enabled = !another_oauth_busy;
            secondary_cta(
                theme,
                format!("setup-oauth-{provider_id}"),
                "Sign in",
                enabled,
            )
            .h(px(28.0))
            .px(px(10.0))
            .text_size(px(12.0))
            .when(enabled, |el| {
                el.on_click(cx.listener(move |page, _, _, cx| {
                    page.start_inline_oauth(pid.clone(), cx);
                }))
            })
            .into_any_element()
        };

        let row = widgets::card_row(theme, false)
            .id(SharedString::from(format!("setup-provider-{provider_id}")))
            .child(widgets::row_tile(theme, glyph))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(widgets::row_title(theme, title))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(16.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(detail)),
                    ),
            )
            .child(trailing);

        let Some(oauth) = active_oauth else {
            return row.into_any_element();
        };

        // Inline OAuth expansion directly below the row (never a modal).
        let status = oauth.status.as_ref();
        let waiting_callback = status.is_some_and(|s| s.phase == "awaiting_callback");
        let auth_url = status.and_then(|s| s.authorization_url.clone());
        let user_code = status.and_then(|s| s.user_code.clone());
        let instructions = status
            .and_then(|s| s.instructions.clone())
            .unwrap_or_else(|| {
                "Complete sign-in in your browser. If the redirect cannot reach this device, paste the callback URL or code below.".into()
            });
        let hover_theme = theme.clone();

        let mut panel = div().px(px(20.0)).pb(px(14.0)).pt(px(2.0)).child(
            div()
                .p(px(12.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(theme.border)
                .bg(ink(0.025))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(instructions)),
                )
                .when_some(user_code, |el, code| {
                    el.child(crate::kit::copy_code::code_block(
                        theme,
                        "setup-oauth-code",
                        code,
                        crate::kit::copy_code::CodeSize::Display,
                    ))
                })
                .when(waiting_callback, |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(10.0))
                                    .py(px(7.0))
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(theme.border_strong)
                                    .bg(theme.input_glass_bg())
                                    .child(oauth.callback.clone()),
                            )
                            .child(
                                primary_cta(
                                    theme,
                                    "setup-oauth-submit",
                                    if oauth.submitting {
                                        "Submitting…"
                                    } else {
                                        "Complete"
                                    },
                                    !oauth.submitting,
                                )
                                .h(px(30.0))
                                .when(!oauth.submitting, |b| {
                                    b.on_click(
                                        cx.listener(|page, _, _, cx| page.submit_inline_oauth(cx)),
                                    )
                                }),
                            ),
                    )
                })
                .when_some(oauth.error.clone(), |el, err| {
                    el.child(widgets::error_strip(theme, err).mt_0())
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .when_some(auth_url, |el, url| {
                                    el.child(
                                        secondary_cta(
                                            theme,
                                            "setup-oauth-open-browser",
                                            "Open browser",
                                            true,
                                        )
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .text_size(px(12.0))
                                        .on_click(
                                            cx.listener(move |_, _, _, cx| {
                                                cx.open_url(&url);
                                            }),
                                        ),
                                    )
                                }),
                        )
                        .child(
                            widgets::ghost_action(theme)
                                .id("setup-oauth-cancel")
                                .px(px(10.0))
                                .py(px(5.0))
                                .text_size(px(12.0))
                                .hover(move |s| widgets::ghost_hover(&hover_theme, s))
                                .on_click(
                                    cx.listener(|page, _, _, cx| page.cancel_inline_oauth(cx)),
                                )
                                .child(SharedString::from("Cancel")),
                        ),
                ),
        );
        panel = div().flex().flex_col().child(row).child(panel);
        panel.into_any_element()
    }

    fn render_antigravity_row(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let agy = self.antigravity.read(cx);
        let status = agy.status()?.clone();
        let busy = agy.is_busy();
        let waiting_sign_in = agy.is_waiting_sign_in();
        let error = agy.error().map(str::to_string).or(status.error.clone());
        let detected = status.installed && status.supported;
        let connected = detected && status.enabled && status.plugin == "connected";
        let detail = antigravity::row_detail(&status);

        let trailing: AnyElement = if !status.installed {
            div()
                .flex_none()
                .text_size(px(11.5))
                .text_color(theme.text_faint)
                .child(SharedString::from("Not found"))
                .into_any_element()
        } else if status.version.is_some() && !status.supported {
            div()
                .flex_none()
                .text_size(px(11.5))
                .text_color(theme.warning_muted)
                .child(SharedString::from("Update needed"))
                .into_any_element()
        } else if !status.runtime_ready {
            div()
                .flex_none()
                .text_size(px(11.5))
                .text_color(theme.text_faint)
                .child(SharedString::from("Waiting for runtime…"))
                .into_any_element()
        } else if connected {
            match status.signed_in {
                Some(true) => status_ready_pill(theme, "Signed in").into_any_element(),
                Some(false) => {
                    let label = if busy {
                        "Working…"
                    } else if waiting_sign_in {
                        "Check again"
                    } else {
                        "Sign in"
                    };
                    div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(status_ready_pill(theme, "Connected"))
                        .child(
                            secondary_cta(theme, "setup-agy-signin", label, !busy)
                                .h(px(28.0))
                                .px(px(10.0))
                                .text_size(px(12.0))
                                .when(!busy, |el| {
                                    el.on_click(cx.listener(move |page, _, _, cx| {
                                        page.antigravity.update(cx, |agy, cx| {
                                            if waiting_sign_in {
                                                agy.check(cx);
                                            } else {
                                                agy.sign_in(cx);
                                            }
                                        });
                                    }))
                                }),
                        )
                        .into_any_element()
                }
                None => status_ready_pill(theme, "Connected").into_any_element(),
            }
        } else {
            secondary_cta(
                theme,
                "setup-agy-connect",
                if busy { "Connecting…" } else { "Connect" },
                !busy,
            )
            .h(px(28.0))
            .px(px(10.0))
            .text_size(px(12.0))
            .when(!busy, |el| {
                el.on_click(cx.listener(|page, _, _, cx| {
                    page.antigravity.update(cx, |agy, cx| agy.connect(cx));
                }))
            })
            .into_any_element()
        };

        let row = widgets::card_row(theme, false)
            .id("setup-provider-antigravity")
            .child(widgets::row_tile(theme, icons::ANTIGRAVITY_MARK))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(widgets::row_title(theme, "Antigravity"))
                            .child(widgets::badge(theme, "Beta"))
                            .when(detected && !connected, |el| {
                                el.child(widgets::badge(theme, "Detected"))
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(16.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(detail)),
                    ),
            )
            .child(trailing);

        Some(
            div()
                .flex()
                .flex_col()
                .child(row)
                .when_some(error, |el, msg| {
                    el.child(
                        div()
                            .px(px(20.0))
                            .pb(px(12.0))
                            .child(widgets::error_strip(theme, msg).mt_0()),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_gateway_disclosure(
        &self,
        window: &Window,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(form) = &self.gateway_form else {
            return div()
                .mt(px(12.0))
                .child(
                    div()
                        .id("setup-add-gateway-toggle")
                        .debug_selector(|| "setup-add-gateway-toggle".into())
                        .w_full()
                        .px(px(14.0))
                        .py(px(11.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.card_glass_bg())
                        .cursor_pointer()
                        .hover(|s| s.bg(ink(0.03)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(12.5))
                        .text_color(theme.text_muted)
                        .on_click(cx.listener(|page, _, _, cx| page.toggle_gateway_form(cx)))
                        .child(tinted_icon(icons::PLUS, 14.0, theme.text_muted))
                        .child(SharedString::from(
                            "Add OpenAI-compatible gateway (API key)",
                        )),
                )
                .into_any_element();
        };

        let runtime_ready = self.runtime_installed();
        let can_submit = runtime_ready && !form.saving;
        let hover_theme = theme.clone();

        let render_field = |field: GatewayField, label: &'static str, hint: &'static str| {
            let input = form.input(field);
            let error = match field {
                GatewayField::Name => form.errors.name,
                GatewayField::Url => form.errors.url,
                GatewayField::Key => form.errors.key,
            };
            let focused = input.focus_handle(cx).is_focused(window);
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(widgets::field_label(theme, label).text_size(px(12.0)))
                .child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(if error.is_some() {
                            theme.danger
                        } else if focused {
                            theme.accent
                        } else {
                            theme.border_strong
                        })
                        .bg(theme.input_glass_bg())
                        .child(input.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .text_color(if error.is_some() {
                            theme.danger_muted
                        } else {
                            theme.text_faint
                        })
                        .child(SharedString::from(error.unwrap_or(hint))),
                )
        };

        div()
            .id("setup-gateway-form")
            .mt(px(12.0))
            .p(px(16.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(theme.border_strong)
            .bg(theme.card_glass_bg())
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(widgets::row_title(theme, "Add OpenAI-compatible gateway"))
                    .child(widgets::badge(theme, "API key")),
            )
            .child(render_field(
                GatewayField::Name,
                "Provider name",
                "1–64 letters, numbers, dots, hyphens, or underscores.",
            ))
            .child(render_field(
                GatewayField::Url,
                "Base URL",
                "Service root or /v1 endpoint (HTTPS; HTTP allowed on localhost).",
            ))
            .child(render_field(
                GatewayField::Key,
                "API key",
                "Stored locally on this device, separate from your chats.",
            ))
            .when_some(form.error.clone(), |el, err| {
                el.child(widgets::error_strip(theme, err).mt_0())
            })
            .child(
                div()
                    .mt(px(2.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.text_faint)
                            .when(!runtime_ready, |el| {
                                el.child(SharedString::from("Waiting for Agent Runtime…"))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                widgets::ghost_action(theme)
                                    .id("setup-gateway-cancel")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .text_size(px(12.0))
                                    .hover(move |s| widgets::ghost_hover(&hover_theme, s))
                                    .on_click(cx.listener(|page, _, _, cx| {
                                        page.close_gateway_form(cx);
                                    }))
                                    .child(SharedString::from("Cancel")),
                            )
                            .child(
                                primary_cta(
                                    theme,
                                    "setup-gateway-save",
                                    if form.saving {
                                        "Verifying…"
                                    } else {
                                        "Verify and save"
                                    },
                                    can_submit,
                                )
                                .h(px(30.0))
                                .when(can_submit, |el| {
                                    el.on_click(cx.listener(|page, _, _, cx| page.save_gateway(cx)))
                                }),
                            ),
                    ),
            )
            .into_any_element()
    }
}

fn render_custom_gateway_row(provider: &PiProviderInfo, index: usize, theme: &Theme) -> AnyElement {
    let connected = provider.credential_saved || provider.state == "connected";
    let trailing: AnyElement = if connected {
        status_ready_pill(theme, "Connected").into_any_element()
    } else {
        widgets::badge(theme, "Needs key").into_any_element()
    };
    widgets::card_row(theme, false)
        .id(("setup-provider-gateway", index))
        .child(widgets::row_tile(theme, icons::GLOBAL))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(widgets::row_title(theme, provider_title(provider)))
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(16.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(provider.base_url.clone())),
                ),
        )
        .child(trailing)
        .into_any_element()
}

fn status_ready_pill(theme: &Theme, label: &'static str) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .rounded_full()
        .px(px(8.0))
        .py(px(3.0))
        .bg(theme.success.opacity(0.10))
        .text_size(px(11.0))
        .text_color(theme.success_muted)
        .child(div().size(px(5.0)).rounded_full().bg(theme.success))
        .child(SharedString::from(label))
}
