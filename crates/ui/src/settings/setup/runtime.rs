//! Background Agent Runtime preparation, polling, and the persistent wizard
//! footer shared across all three onboarding steps.

use std::time::Duration;

use gpui::{AnyElement, Context, SharedString, div, prelude::*, px};

use cypher_engine::pi::packages::PiPackagesSnapshot;
use cypher_engine::pi::runtime::PiRuntimeStatus;
use cypher_rpc::methods;

use crate::kit::icons;
use crate::kit::motion::{self, CYPHER_PULSE};
use crate::kit::popover::Loadable;
use crate::kit::theme::{Theme, ink};
use crate::settings::widgets;

use super::{Busy, SetupEvent, SetupPage, SetupStep};

/// Progress label shared with `Settings → Agents` (`harnesses.rs`).
pub(in crate::settings) fn runtime_progress_label(status: Option<&PiRuntimeStatus>) -> String {
    let Some(status) = status else {
        return "Preparing…".into();
    };
    match status.total_bytes.filter(|total| *total > 0) {
        Some(total) if status.downloaded_bytes >= total => "Installing…".into(),
        Some(total) => format!(
            "Downloading… {}%",
            status.downloaded_bytes.saturating_mul(100) / total
        ),
        None if status.downloaded_bytes > 0 => format!(
            "Downloading… {:.1} MB",
            status.downloaded_bytes as f64 / 1_000_000.0
        ),
        None => "Preparing…".into(),
    }
}

/// Compact footer status copy and optional progress fraction `[0.0, 1.0]` for
/// the onboarding wizard's quiet background Agent Runtime preparation.
pub(super) fn footer_runtime_progress(status: Option<&PiRuntimeStatus>) -> (String, Option<f32>) {
    let Some(status) = status else {
        return ("Preparing Agent Runtime…".into(), None);
    };
    match status.total_bytes.filter(|total| *total > 0) {
        Some(total) if status.downloaded_bytes >= total => {
            ("Activating Agent Runtime…".into(), Some(1.0))
        }
        Some(total) => {
            let pct = status.downloaded_bytes.saturating_mul(100) / total;
            let frac = (status.downloaded_bytes as f32 / total as f32).clamp(0.0, 1.0);
            (format!("Preparing Agent Runtime… {pct}%"), Some(frac))
        }
        None if status.downloaded_bytes > 0 => (
            format!(
                "Preparing Agent Runtime… {:.1} MB",
                status.downloaded_bytes as f64 / 1_000_000.0
            ),
            None,
        ),
        None => ("Preparing Agent Runtime…".into(), None),
    }
}

/// Pure visual state of the footer's Agent Runtime status strip.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum FooterRuntimeState {
    Ready,
    Preparing {
        label: String,
        progress: Option<f32>,
    },
    Error(String),
}

impl SetupPage {
    pub(super) fn runtime_installed(&self) -> bool {
        self.packages
            .ready()
            .is_some_and(|snapshot| snapshot.pi_installed)
    }

    pub(super) fn footer_runtime_state(&self) -> FooterRuntimeState {
        if self.runtime_installed() {
            return FooterRuntimeState::Ready;
        }
        if let Some(error) = &self.runtime_error {
            return FooterRuntimeState::Error(error.clone());
        }
        if let Loadable::Error(error) = &self.packages {
            return FooterRuntimeState::Error(error.clone());
        }
        let (label, progress) = footer_runtime_progress(self.runtime_status.as_ref());
        FooterRuntimeState::Preparing { label, progress }
    }

    /// Query `LIST_PI_PACKAGES` on the local engine. If Agent Runtime is not
    /// installed yet, immediately start installing it quietly in the
    /// background so the user never waits on a blocking download screen.
    pub(super) fn load_runtime(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.packages = Loadable::Loading;
        self.runtime_error = None;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::LIST_PI_PACKAGES, serde_json::json!({}))
                .await;
            this.update(cx, |page, cx| {
                match result {
                    Ok(value) => match serde_json::from_value::<PiPackagesSnapshot>(value) {
                        Ok(snapshot) => {
                            let installed = snapshot.pi_installed;
                            if installed && !page.initial_runtime_checked {
                                page.existing_runtime_detected = true;
                            }
                            page.initial_runtime_checked = true;
                            page.packages = Loadable::Ready(snapshot);
                            if installed {
                                page.load_providers(cx);
                                page.antigravity.update(cx, |agy, cx| agy.load(cx));
                            } else {
                                page.install_runtime(cx);
                            }
                        }
                        Err(err) => {
                            page.initial_runtime_checked = true;
                            page.packages = Loadable::Error(err.to_string());
                        }
                    },
                    Err(err) => {
                        page.initial_runtime_checked = true;
                        page.packages = Loadable::Error(err.to_string());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn apply_runtime_snapshot(&mut self, result: Result<serde_json::Value, String>) {
        self.progress_task = None;
        self.busy = None;
        self.runtime_status = None;
        match result {
            Ok(value) => match serde_json::from_value::<PiPackagesSnapshot>(value) {
                Ok(snapshot) => {
                    self.runtime_error = None;
                    self.packages = Loadable::Ready(snapshot);
                }
                Err(err) => self.runtime_error = Some(err.to_string()),
            },
            Err(err) => self.runtime_error = Some(err),
        }
    }

    /// Start background Agent Runtime download + 350ms status polling on
    /// GPUI's background executor (never Tokio timers on the GPUI foreground
    /// executor).
    pub(super) fn install_runtime(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.runtime_error = None;
        self.busy = Some(Busy::Pi);
        let progress_engine = engine.clone();
        self.progress_task = Some(cx.spawn(async move |this, cx| {
            loop {
                // cx.spawn polls on GPUI's foreground executor, not Tokio.
                // Tokio timers panic here even when the engine has a runtime.
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                let result = progress_engine
                    .client()
                    .call(methods::PI_RUNTIME_STATUS, serde_json::json!({}))
                    .await;
                let keep_polling = this
                    .update(cx, |page, cx| {
                        if !matches!(page.busy, Some(Busy::Pi)) {
                            return false;
                        }
                        if let Ok(value) = result
                            && let Ok(status) = serde_json::from_value::<PiRuntimeStatus>(value)
                        {
                            page.runtime_status = Some(status);
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_polling {
                    break;
                }
            }
        }));
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::INSTALL_PI, serde_json::json!({}))
                .await
                .map_err(|err| err.to_string());
            this.update(cx, |page, cx| {
                page.apply_runtime_snapshot(result);
                if page.runtime_installed() {
                    crate::pickers::bump_harness_catalog(cx);
                    page.load_providers(cx);
                    page.antigravity.update(cx, |agy, cx| agy.load(cx));
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn retry_runtime(&mut self, cx: &mut Context<Self>) {
        if matches!(self.packages, Loadable::Error(_) | Loadable::Idle) {
            self.load_runtime(cx);
        } else {
            self.install_runtime(cx);
        }
    }

    /// Persistent bottom footer: compact Agent Runtime status on the left,
    /// step indicator dots + Back/Skip + primary CTA on the right.
    pub(super) fn render_footer(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let left = self.render_runtime_footer_status(theme, cx);
        let right = self.render_footer_actions(theme, cx);
        div()
            .flex_none()
            .w_full()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.bg)
            .child(
                div()
                    .w_full()
                    .max_w(px(620.0))
                    .mx_auto()
                    .px(px(28.0))
                    .py(px(14.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .child(left)
                    .child(right),
            )
            .into_any_element()
    }

    fn render_runtime_footer_status(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        match self.footer_runtime_state() {
            FooterRuntimeState::Ready => div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .size(px(6.0))
                        .flex_none()
                        .rounded_full()
                        .bg(theme.success),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from("Agent Runtime ready")),
                )
                .into_any_element(),
            FooterRuntimeState::Preparing { label, progress } => {
                let phase = motion::pulse_delta(&CYPHER_PULSE, cx.entity_id(), cx);
                let dot_alpha = 0.4 + 0.6 * motion::pulse_wave(phase);
                let fill = progress.unwrap_or(0.18).clamp(0.08, 1.0);
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .size(px(6.0))
                            .flex_none()
                            .rounded_full()
                            .bg(theme.text_muted.opacity(dot_alpha)),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .whitespace_nowrap()
                            .child(SharedString::from(label)),
                    )
                    .child(
                        div()
                            .w(px(72.0))
                            .h(px(3.0))
                            .flex_none()
                            .rounded_full()
                            .overflow_hidden()
                            .bg(theme.border_strong)
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(theme.text.opacity(0.75))
                                    .w(gpui::relative(fill)),
                            ),
                    )
                    .into_any_element()
            }
            FooterRuntimeState::Error(message) => {
                let hover_theme = theme.clone();
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .size(px(6.0))
                            .flex_none()
                            .rounded_full()
                            .bg(theme.danger),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(theme.danger_muted)
                            .child(SharedString::from(message)),
                    )
                    .child(
                        widgets::ghost_action(theme)
                            .id("setup-runtime-retry")
                            .debug_selector(|| "setup-runtime-retry".into())
                            .flex_none()
                            .px(px(8.0))
                            .py(px(4.0))
                            .text_size(px(11.5))
                            .text_color(theme.text)
                            .hover(move |s| widgets::ghost_hover(&hover_theme, s))
                            .on_click(cx.listener(|page, _, _, cx| page.retry_runtime(cx)))
                            .child(SharedString::from("Retry")),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_footer_actions(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let hover_theme = theme.clone();
        let dots = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .mr(px(6.0))
            .children(SetupStep::ALL.into_iter().map(|step| {
                let current = step == self.step;
                let passed = step.number() < self.step.number();
                div()
                    .h(px(5.0))
                    .w(px(if current { 14.0 } else { 5.0 }))
                    .rounded_full()
                    .bg(if current {
                        theme.text
                    } else if passed {
                        theme.text_muted.opacity(0.6)
                    } else {
                        theme.text_muted.opacity(0.24)
                    })
            }));

        let secondary: AnyElement = match self.step {
            SetupStep::Welcome => widgets::ghost_action(theme)
                .id("setup-skip")
                .px(px(10.0))
                .py(px(7.0))
                .text_size(px(12.5))
                .hover(move |s| widgets::ghost_hover(&hover_theme, s))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::Continue)))
                .child(SharedString::from("Skip setup"))
                .into_any_element(),
            SetupStep::Models | SetupStep::Project => widgets::ghost_action(theme)
                .id("setup-back")
                .px(px(10.0))
                .py(px(7.0))
                .text_size(px(12.5))
                .hover(move |s| widgets::ghost_hover(&hover_theme, s))
                .when(!self.finish_busy, |el| {
                    el.on_click(cx.listener(|page, _, _, cx| page.go_back(cx)))
                })
                .when(self.finish_busy, |el| el.opacity(0.45))
                .child(SharedString::from("Back"))
                .into_any_element(),
        };

        let primary = match self.step {
            SetupStep::Welcome => {
                let label = self.welcome_cta_label(cx);
                primary_cta(theme, "setup-welcome-continue", label, true)
                    .on_click(cx.listener(|page, _, _, cx| page.advance_from_welcome(cx)))
                    .into_any_element()
            }
            SetupStep::Models => {
                let ready = self.ready_provider_count(cx);
                let mut group = div().flex().flex_row().items_center().gap(px(8.0));
                if ready > 0 {
                    group = group
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme.success_muted)
                                .child(SharedString::from(format!("{ready} ready"))),
                        )
                        .child(
                            primary_cta(theme, "setup-models-continue", "Continue", true).on_click(
                                cx.listener(|page, _, _, cx| page.advance_from_models(cx)),
                            ),
                        );
                } else {
                    group = group.child(
                        secondary_cta(theme, "setup-models-skip", "Skip for now", true)
                            .on_click(cx.listener(|page, _, _, cx| page.advance_from_models(cx))),
                    );
                }
                group.into_any_element()
            }
            SetupStep::Project => {
                let label = self.project_cta_label();
                let enabled = !self.finish_busy;
                primary_cta(theme, "setup-finish", label, enabled)
                    .when(enabled, |el| {
                        el.on_click(cx.listener(|page, _, _, cx| page.finish_setup(cx)))
                    })
                    .into_any_element()
            }
        };

        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(dots)
            .child(secondary)
            .child(primary)
            .into_any_element()
    }
}

/// Monochrome solid primary CTA matching Cypher's restrained palette.
pub(super) fn primary_cta(
    theme: &Theme,
    id: &'static str,
    label: &str,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .h(px(32.0))
        .px(px(14.0))
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .rounded(px(8.0))
        .bg(theme.solid)
        .text_color(theme.on_solid)
        .text_size(px(12.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .when(enabled, |el| el.cursor_pointer().hover(|s| s.opacity(0.88)))
        .when(!enabled, |el| el.opacity(0.45))
        .child(SharedString::from(label.to_string()))
}

/// Restrained neutral bordered button for secondary CTAs (e.g. "Skip for now"
/// when 0 providers are connected, or "Launch now").
pub(super) fn secondary_cta(
    theme: &Theme,
    id: impl Into<gpui::ElementId>,
    label: &str,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(32.0))
        .px(px(12.0))
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.border_strong)
        .bg(theme.surface_card)
        .text_color(theme.text)
        .text_size(px(12.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .when(enabled, |el| el.cursor_pointer().hover(|s| s.bg(ink(0.06))))
        .when(!enabled, |el| el.opacity(0.45))
        .child(SharedString::from(label.to_string()))
}

/// Small 14px tinted SVG helper (gpui requires explicit `.text_color` on SVGs).
pub(super) fn tinted_icon(path: &'static str, size: f32, color: gpui::Hsla) -> gpui::Svg {
    icons::icon(path).size(px(size)).text_color(color)
}
