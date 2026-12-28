//! Agent Runtime status & install card hosted at the bottom of Settings → Providers.
//!
//! Uses the existing device-scoped `LIST_PI_PACKAGES` / `PI_RUNTIME_STATUS` /
//! `INSTALL_PI` RPCs with GPUI's background executor timer (never foreground
//! Tokio timers). User-facing copy avoids internal "Pi Runtime" jargon.

use std::time::Duration;

use gpui::{
    AnyElement, Context, Entity, EventEmitter, IntoElement, Render, SharedString, Subscription,
    Task, Window, div, prelude::*, px,
};

use cypher_engine::pi::packages::PiPackagesSnapshot;
use cypher_engine::pi::runtime::PiRuntimeStatus;
use cypher_rpc::methods;

use crate::kit::icons;
use crate::kit::popover::{self, Loadable};
use crate::kit::theme::Theme;
use crate::settings::device_target::DeviceTarget;
use crate::settings::setup::runtime_progress_label;
use crate::settings::widgets;
use crate::state::AppState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRuntimeEvent {
    Installed,
}

pub struct AgentRuntimeCard {
    state: Entity<AppState>,
    target: Entity<DeviceTarget>,
    generation: u64,
    _target_observer: Subscription,
    packages: Loadable<PiPackagesSnapshot>,
    runtime_status: Option<PiRuntimeStatus>,
    busy: bool,
    installing_runtime: bool,
    error: Option<String>,
    load_task: Option<Task<()>>,
    progress_task: Option<Task<()>>,
}

impl EventEmitter<AgentRuntimeEvent> for AgentRuntimeCard {}

impl AgentRuntimeCard {
    pub fn new(
        state: Entity<AppState>,
        target: Entity<DeviceTarget>,
        cx: &mut Context<Self>,
    ) -> Self {
        let generation = target.read(cx).generation();
        let observer = cx.observe(&target, |card: &mut Self, target, cx| {
            let generation = target.read(cx).generation();
            if generation != card.generation {
                card.generation = generation;
                card.load_task = None;
                card.packages = Loadable::Idle;
                card.error = None;
                card.busy = false;
                card.progress_task = None;
                card.runtime_status = None;
                card.installing_runtime = false;
                card.load(cx);
            }
            cx.notify();
        });
        let mut card = Self {
            state,
            target,
            generation,
            _target_observer: observer,
            packages: Loadable::Idle,
            runtime_status: None,
            busy: false,
            installing_runtime: false,
            error: None,
            load_task: None,
            progress_task: None,
        };
        card.load(cx);
        card
    }

    pub fn load(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let ticket = match self.target.read(cx).ticket(cx) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.packages = Loadable::Error(error);
                cx.notify();
                return;
            }
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let params = ticket.params(serde_json::json!({}));
        let status_params = ticket.params(serde_json::json!({}));
        self.packages = Loadable::Loading;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::LIST_PI_PACKAGES, params)
                .await;
            let status = engine
                .client()
                .call(methods::PI_RUNTIME_STATUS, status_params)
                .await;
            this.update(cx, |card, cx| {
                if !card.target.read(cx).matches(&ticket) {
                    return;
                }
                card.packages = match result {
                    Ok(value) => match serde_json::from_value::<PiPackagesSnapshot>(value) {
                        Ok(snapshot) => Loadable::Ready(snapshot),
                        Err(err) => Loadable::Error(err.to_string()),
                    },
                    Err(err) => Loadable::Error(format!("{}: {err}", ticket.label)),
                };
                if !card.installing_runtime {
                    card.runtime_status = status
                        .ok()
                        .and_then(|value| serde_json::from_value::<PiRuntimeStatus>(value).ok());
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        if self.busy
            || !self.target.read(cx).can_write(cx)
            || self.generation != self.target.read(cx).generation()
        {
            return;
        }
        let Ok(ticket) = self.target.read(cx).ticket(cx) else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.load_task = None;
        self.busy = true;
        self.error = None;
        let target = self.target.clone();
        let lease = target.update(cx, |target, cx| target.lock(cx));
        self.installing_runtime = true;
        self.runtime_status = None;
        let progress_engine = engine.clone();
        let progress_ticket = ticket.clone();
        self.progress_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
                if !this
                    .update(cx, |card, _| card.installing_runtime)
                    .unwrap_or(false)
                {
                    break;
                }
                let result = progress_engine
                    .client()
                    .call(
                        methods::PI_RUNTIME_STATUS,
                        progress_ticket.params(serde_json::json!({})),
                    )
                    .await;
                let keep_polling = this
                    .update(cx, |card, cx| {
                        if !card.installing_runtime
                            || !card.target.read(cx).matches(&progress_ticket)
                        {
                            return false;
                        }
                        if let Ok(value) = result
                            && let Ok(status) = serde_json::from_value::<PiRuntimeStatus>(value)
                        {
                            card.runtime_status = Some(status);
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
        cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::INSTALL_PI, ticket.params(serde_json::json!({})))
                .await;
            let status = if result.is_ok() {
                engine
                    .client()
                    .call(
                        methods::PI_RUNTIME_STATUS,
                        ticket.params(serde_json::json!({})),
                    )
                    .await
                    .ok()
                    .and_then(|value| serde_json::from_value::<PiRuntimeStatus>(value).ok())
            } else {
                None
            };
            drop(lease);
            target.update(cx, |_, cx| {
                cx.notify();
                crate::pickers::bump_harness_catalog(cx);
            });
            this.update(cx, |card, cx| {
                if !card.target.read(cx).matches(&ticket) {
                    return;
                }
                card.busy = false;
                card.installing_runtime = false;
                card.progress_task = None;
                match result {
                    Ok(value) => {
                        if let Ok(snapshot) = serde_json::from_value::<PiPackagesSnapshot>(value) {
                            let installed = snapshot.pi_installed;
                            card.packages = Loadable::Ready(snapshot);
                            if let Some(status) = status {
                                card.runtime_status = Some(status);
                            }
                            if installed {
                                cx.emit(AgentRuntimeEvent::Installed);
                            }
                        }
                    }
                    Err(err) => card.error = Some(format!("{}: {err}", ticket.label)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn is_ready(&self) -> bool {
        matches!(self.packages, Loadable::Ready(_))
    }

    #[cfg(test)]
    pub(super) fn is_installed(&self) -> bool {
        matches!(&self.packages, Loadable::Ready(snapshot) if snapshot.pi_installed)
    }

    #[cfg(test)]
    pub(super) fn is_busy(&self) -> bool {
        self.busy
    }

    #[cfg(test)]
    pub(super) fn has_progress_task(&self) -> bool {
        self.progress_task.is_some()
    }

    #[cfg(test)]
    pub(super) fn runtime_status(&self) -> Option<&PiRuntimeStatus> {
        self.runtime_status.as_ref()
    }

    #[cfg(test)]
    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn action_button(theme: &Theme, label: impl Into<SharedString>) -> gpui::Div {
        widgets::ghost_action(theme)
            .border_1()
            .border_color(theme.border)
            .text_color(theme.text)
            .hover(|s| widgets::ghost_hover(theme, s))
            .child(label.into())
    }
}

impl Render for AgentRuntimeCard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let body: AnyElement = match self.packages.clone() {
            Loadable::Idle | Loadable::Loading => widgets::section_card(&theme)
                .mt(px(12.0))
                .p(px(16.0))
                .child(popover::skeleton_rows(
                    "providers-runtime-skeleton",
                    &theme,
                    1,
                    cx.entity_id(),
                    cx,
                ))
                .into_any_element(),
            Loadable::Error(message) => widgets::section_card(&theme)
                .mt(px(12.0))
                .p(px(16.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(widgets::row_title(&theme, "Agent Runtime"))
                                .child(
                                    div()
                                        .mt(px(3.0))
                                        .text_size(px(12.0))
                                        .text_color(theme.text_muted)
                                        .child(SharedString::from(message)),
                                ),
                        )
                        .child(
                            Self::action_button(&theme, "Retry")
                                .id("providers-runtime-retry")
                                .on_click(cx.listener(|card, _, _, cx| card.load(cx))),
                        ),
                )
                .into_any_element(),
            Loadable::Ready(snapshot) => {
                if snapshot.pi_installed {
                    let version = self
                        .runtime_status
                        .as_ref()
                        .and_then(|status| status.version.clone())
                        .unwrap_or_else(|| "Installed".into());
                    widgets::section_card(&theme)
                        .mt(px(12.0))
                        .child(
                            div()
                                .px(px(20.0))
                                .py(px(16.0))
                                .flex()
                                .items_center()
                                .gap(px(12.0))
                                .child(widgets::row_tile(&theme, icons::TUNING))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(widgets::row_title(&theme, "Agent Runtime"))
                                        .child(
                                            div()
                                                .mt(px(3.0))
                                                .text_size(px(12.0))
                                                .text_color(theme.text_muted)
                                                .child(SharedString::from(
                                                    "Isolated coding agent runtime on this host",
                                                )),
                                        ),
                                )
                                .child(widgets::badge_active(&theme, version)),
                        )
                        .into_any_element()
                } else {
                    let button_label = if self.installing_runtime {
                        runtime_progress_label(self.runtime_status.as_ref())
                    } else {
                        "Download runtime".into()
                    };
                    let can_click = self.target.read(cx).can_write(cx) && !self.installing_runtime;
                    widgets::section_card(&theme)
                        .mt(px(12.0))
                        .child(
                            div()
                                .px(px(20.0))
                                .py(px(16.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .child(widgets::row_tile(&theme, icons::TUNING))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(widgets::row_title(&theme, "Agent Runtime"))
                                        .child(
                                            div()
                                                .mt(px(3.0))
                                                .text_size(px(12.0))
                                                .text_color(theme.text_muted)
                                                .child(SharedString::from(
                                                    "Download Cypher's isolated agent runtime to enable coding chats on this host.",
                                                )),
                                        ),
                                )
                                .child(
                                    Self::action_button(&theme, button_label)
                                        .id("providers-install-runtime")
                                        .debug_selector(|| "providers-install-runtime".into())
                                        .when(!can_click, |el| el.opacity(0.45))
                                        .when(can_click, |el| {
                                            el.on_click(
                                                cx.listener(|card, _, _, cx| card.install(cx)),
                                            )
                                        }),
                                ),
                        )
                        .into_any_element()
                }
            }
        };

        div()
            .mt(px(28.0))
            .flex()
            .flex_col()
            .child(widgets::field_label(&theme, "Agent Runtime"))
            .children(
                self.error
                    .clone()
                    .map(|message| widgets::error_strip(&theme, message).mt(px(10.0))),
            )
            .child(body)
    }
}
