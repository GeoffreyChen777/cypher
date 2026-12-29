//! Settings → Computer Use: local macOS desktop control toggle, live TCC
//! permission status, editable sensitive-app blocklist, and active lock stop
//! control (`docs/design/computer-use.md`).
//!
//! Strictly local-only: Computer Use RPCs are never relayed to remote devices.
//! Selecting a remote host in the device switcher renders an explicit
//! unavailable state without issuing remote RPCs.

use cypher_proto::{
    ComputerUseLockHolder, ComputerUsePermissionState, ComputerUseSettings, ComputerUseStatus,
    ComputerUseSystemSettingsPane, DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS,
    default_computer_use_blocked_bundle_ids,
};
use gpui::{
    AnyElement, Context, Entity, Render, SharedString, Subscription, Task, Window, div, prelude::*,
    px,
};

use super::device_target::DeviceTarget;
use super::widgets;
use crate::{
    kit::icons,
    kit::popover::Loadable,
    kit::theme::{MonoStyled, Theme, ink},
    state::AppState,
    widgets::text_input::{TextInput, TextInputEvent},
};

/// Concise local-only scope & physical `Esc` safety note (shown once).
pub(crate) const SCOPE_AND_ESC_NOTE: &str = "Local macOS desktop only — never active in headless mode, over remote relay, or on iOS. Screenshots stay in local scratch storage and never sync. Press physical Esc at any time to abort desktop control immediately.";

/// What an unavailable Computer Use host explains to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnavailableView {
    pub(crate) title: String,
    pub(crate) detail: String,
    pub(crate) remote_target: bool,
}

/// Human-readable label for a macOS TCC permission state (neutral status ink).
pub(crate) fn permission_state_label(state: ComputerUsePermissionState) -> &'static str {
    match state {
        ComputerUsePermissionState::Granted => "Granted",
        ComputerUsePermissionState::Denied => "Not granted",
        ComputerUsePermissionState::Unsupported => "Unavailable",
    }
}

/// Display label for the session currently holding desktop control.
pub(crate) fn lock_holder_label(holder: &ComputerUseLockHolder) -> String {
    holder
        .session_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or(holder.chat_id.as_str())
        .to_owned()
}

/// Whether `bundle_id` is one of the built-in protected defaults that cannot be
/// removed from the blocklist.
pub(crate) fn is_default_blocked_bundle_id(bundle_id: &str) -> bool {
    DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS
        .iter()
        .any(|default_id| default_id.eq_ignore_ascii_case(bundle_id.trim()))
}

/// Whether `settings` includes any user-added blocked bundle IDs beyond the
/// protected built-in defaults.
pub(crate) fn has_custom_blocked_bundle_ids(settings: &ComputerUseSettings) -> bool {
    settings
        .blocked_bundle_ids
        .iter()
        .any(|id| !is_default_blocked_bundle_id(id))
}

/// Determine whether Computer Use is unavailable for the selected target/host
/// and return the concise explanation to show.
pub(crate) fn unavailable_view(
    is_local_target: bool,
    target_label: &str,
    status: Option<&ComputerUseStatus>,
) -> Option<UnavailableView> {
    if !is_local_target {
        return Some(UnavailableView {
            title: format!("Unavailable on {target_label}"),
            detail: "Computer Use is local-only and cannot be configured or used on remote devices. Switch to this device to manage it.".into(),
            remote_target: true,
        });
    }
    let status = status?;
    if !status.platform_supported {
        return Some(UnavailableView {
            title: "Unavailable on this platform".into(),
            detail: status
                .reason
                .clone()
                .unwrap_or_else(|| "Computer Use requires macOS 14.0 (Sonoma) or newer.".into()),
            remote_target: false,
        });
    }
    if !status.desktop_host_active {
        return Some(UnavailableView {
            title: "Unavailable on this host".into(),
            detail: status.reason.clone().unwrap_or_else(|| {
                "Computer Use requires the local macOS desktop app with an embedded engine. It is unavailable when connected to a headless daemon or remote host.".into()
            }),
            remote_target: false,
        });
    }
    None
}

/// Validate and append one user-supplied bundle ID to `current`.
pub(crate) fn add_blocked_bundle_id(
    current: &ComputerUseSettings,
    raw: &str,
) -> Result<ComputerUseSettings, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a macOS bundle ID (for example, com.apple.Notes).".into());
    }
    if current
        .blocked_bundle_ids
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(trimmed))
    {
        return Err(format!("'{trimmed}' is already in the blocked list."));
    }
    let mut next = current.normalized();
    next.blocked_bundle_ids.push(trimmed.to_string());
    next.validate()?;
    Ok(next.normalized())
}

/// Remove a user-added bundle ID from `current` (built-in defaults are always
/// preserved by `ComputerUseSettings::normalized`).
pub(crate) fn remove_blocked_bundle_id(
    current: &ComputerUseSettings,
    bundle_id: &str,
) -> ComputerUseSettings {
    let mut next = current.normalized();
    next.blocked_bundle_ids
        .retain(|existing| !existing.eq_ignore_ascii_case(bundle_id));
    next.normalized()
}

/// Reset the blocklist back to the built-in protected defaults while preserving
/// the master enable state.
pub(crate) fn reset_blocked_bundle_ids(current: &ComputerUseSettings) -> ComputerUseSettings {
    ComputerUseSettings {
        enabled: current.enabled,
        blocked_bundle_ids: default_computer_use_blocked_bundle_ids(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LoadedSnapshot {
    settings: ComputerUseSettings,
    status: ComputerUseStatus,
}

pub struct ComputerUsePage {
    state: Entity<AppState>,
    target: Entity<DeviceTarget>,
    generation: u64,
    snapshot: Loadable<LoadedSnapshot>,
    add_input: Entity<TextInput>,
    busy: bool,
    stopping: bool,
    refreshing: bool,
    error: Option<String>,
    input_error: Option<String>,
    was_window_active: Option<bool>,
    load_task: Option<Task<()>>,
    mutate_task: Option<Task<()>>,
    _target_observer: Subscription,
    _state_observer: Subscription,
    _input_observer: Subscription,
}

impl ComputerUsePage {
    pub fn new(
        state: Entity<AppState>,
        target: Entity<DeviceTarget>,
        cx: &mut Context<Self>,
    ) -> Self {
        let add_input = cx
            .new(|cx| TextInput::settings_field("Add bundle ID (e.g. com.apple.Notes)", false, cx));
        let input_observer =
            cx.subscribe(&add_input, |page: &mut Self, _, event, cx| match event {
                TextInputEvent::Edited => {
                    if page.input_error.is_some() {
                        page.input_error = None;
                        cx.notify();
                    }
                }
                TextInputEvent::Submitted => {
                    page.submit_blocked_app(cx);
                }
                _ => {}
            });
        let generation = target.read(cx).generation();
        let target_observer = cx.observe(&target, |page: &mut Self, target, cx| {
            let next = target.read(cx).generation();
            if next != page.generation {
                page.generation = next;
                page.busy = false;
                page.stopping = false;
                page.refreshing = false;
                page.error = None;
                page.input_error = None;
                page.load(cx);
            }
            cx.notify();
        });
        // Mirror live ComputerUseStatus updates published on AppState (for
        // example, lock acquisition/release polled by the shell heartbeat).
        let state_observer = cx.observe(&state, |page: &mut Self, state, cx| {
            if !page.target.read(cx).is_local() {
                return;
            }
            let Some(latest) = state.read(cx).computer_use.clone() else {
                return;
            };
            if let Loadable::Ready(loaded) = &mut page.snapshot
                && loaded.status != latest
            {
                loaded.status = latest;
                cx.notify();
            }
        });
        let mut page = Self {
            state,
            target,
            generation,
            snapshot: Loadable::Idle,
            add_input,
            busy: false,
            stopping: false,
            refreshing: false,
            error: None,
            input_error: None,
            was_window_active: None,
            load_task: None,
            mutate_task: None,
            _target_observer: target_observer,
            _state_observer: state_observer,
            _input_observer: input_observer,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if !self.target.read(cx).is_local() {
            self.load_task = None;
            self.refreshing = false;
            self.snapshot = Loadable::Idle;
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.snapshot = Loadable::Error(
                "Engine not connected. Waiting for local device information.".into(),
            );
            cx.notify();
            return;
        };
        let keep_visible = matches!(self.snapshot, Loadable::Ready(_));
        if keep_visible {
            self.refreshing = true;
        } else {
            self.snapshot = Loadable::Loading;
        }
        let expected_gen = self.generation;
        let state = self.state.clone();
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            let status_res = client.get_computer_use_status().await;
            let settings_res = client.get_computer_use_settings().await;
            let _ = this.update(cx, |page, cx| {
                page.refreshing = false;
                if page.generation != expected_gen || !page.target.read(cx).is_local() {
                    return;
                }
                match (settings_res, status_res) {
                    (Ok(settings), Ok(status)) => {
                        state.update(cx, |s, cx| {
                            if s.apply_computer_use(status.clone()) {
                                cx.notify();
                            }
                        });
                        page.error = None;
                        page.snapshot = Loadable::Ready(LoadedSnapshot { settings, status });
                    }
                    (Err(err), _) | (_, Err(err)) => {
                        let message = format!("Couldn't load Computer Use status: {err}");
                        if keep_visible {
                            page.error = Some(message);
                        } else {
                            page.snapshot = Loadable::Error(message);
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_settings(
        &mut self,
        next: ComputerUseSettings,
        clear_input: bool,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.target.read(cx).is_local() {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.busy = true;
        self.error = None;
        self.input_error = None;
        let expected_gen = self.generation;
        let target = self.target.clone();
        let state = self.state.clone();
        let lease = target.update(cx, |target, cx| target.lock(cx));
        self.mutate_task = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            let saved = client.set_computer_use_settings(&next).await;
            let status = if saved.is_ok() {
                Some(client.get_computer_use_status().await)
            } else {
                None
            };
            drop(lease);
            target.update(cx, |_, cx| cx.notify());
            let _ = this.update(cx, |page, cx| {
                page.busy = false;
                if page.generation != expected_gen || !page.target.read(cx).is_local() {
                    return;
                }
                match saved {
                    Ok(saved) => {
                        if clear_input {
                            page.add_input
                                .update(cx, |input, cx| input.set_text("", cx));
                        }
                        if let Some(Ok(status)) = status {
                            state.update(cx, |s, cx| {
                                if s.apply_computer_use(status.clone()) {
                                    cx.notify();
                                }
                            });
                            crate::pickers::bump_computer_use_status(cx);
                            page.snapshot = Loadable::Ready(LoadedSnapshot {
                                settings: saved,
                                status,
                            });
                        } else if let Loadable::Ready(loaded) = &mut page.snapshot {
                            loaded.settings = saved;
                        }
                    }
                    Err(err) => {
                        page.error = Some(format!("Couldn't save Computer Use settings: {err}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn toggle_enabled(&mut self, cx: &mut Context<Self>) {
        let Loadable::Ready(loaded) = &self.snapshot else {
            return;
        };
        if !loaded.status.platform_supported || !loaded.status.desktop_host_active {
            return;
        }
        let mut next = loaded.settings.normalized();
        next.enabled = !next.enabled;
        self.save_settings(next, false, cx);
    }

    fn submit_blocked_app(&mut self, cx: &mut Context<Self>) {
        let Loadable::Ready(loaded) = &self.snapshot else {
            return;
        };
        if !loaded.status.platform_supported || !loaded.status.desktop_host_active {
            return;
        }
        let raw = self.add_input.read(cx).text().to_owned();
        match add_blocked_bundle_id(&loaded.settings, &raw) {
            Ok(next) => self.save_settings(next, true, cx),
            Err(message) => {
                self.input_error = Some(message);
                cx.notify();
            }
        }
    }

    fn remove_blocked_app(&mut self, bundle_id: &str, cx: &mut Context<Self>) {
        let Loadable::Ready(loaded) = &self.snapshot else {
            return;
        };
        if is_default_blocked_bundle_id(bundle_id) {
            return;
        }
        let next = remove_blocked_bundle_id(&loaded.settings, bundle_id);
        self.save_settings(next, false, cx);
    }

    fn reset_blocked_apps(&mut self, cx: &mut Context<Self>) {
        let Loadable::Ready(loaded) = &self.snapshot else {
            return;
        };
        if !has_custom_blocked_bundle_ids(&loaded.settings) {
            return;
        }
        let next = reset_blocked_bundle_ids(&loaded.settings);
        self.save_settings(next, false, cx);
    }

    fn open_system_settings(
        &mut self,
        pane: ComputerUseSystemSettingsPane,
        cx: &mut Context<Self>,
    ) {
        if !self.target.read(cx).is_local() {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.error = None;
        let expected_gen = self.generation;
        cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .open_computer_use_system_settings(pane)
                .await;
            if let Err(err) = result {
                let _ = this.update(cx, |page, cx| {
                    if page.generation == expected_gen {
                        page.error = Some(format!("Couldn't open System Settings: {err}"));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn stop_desktop_control(&mut self, cx: &mut Context<Self>) {
        if self.stopping || !self.target.read(cx).is_local() {
            return;
        }
        self.stopping = true;
        self.error = None;
        let expected_gen = self.generation;
        let task = self
            .state
            .update(cx, |state, cx| state.stop_desktop_control(None, cx));
        self.mutate_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |page, cx| {
                page.stopping = false;
                if page.generation != expected_gen {
                    return;
                }
                match result {
                    Ok(_) => page.load(cx),
                    Err(err) => {
                        page.error = Some(format!("Couldn't stop desktop control: {err}"));
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    fn ghost_button(
        theme: &Theme,
        id: impl Into<gpui::ElementId>,
        label: impl Into<SharedString>,
        enabled: bool,
    ) -> gpui::Stateful<gpui::Div> {
        let hover_theme = theme.clone();
        widgets::ghost_action(theme)
            .id(id)
            .flex_none()
            .opacity(if enabled { 1.0 } else { 0.45 })
            .when(enabled, |el| {
                el.hover(move |s| widgets::ghost_hover(&hover_theme, s))
            })
            .when(!enabled, |el| el.cursor_default())
            .child(label.into())
    }

    fn neutral_status_pill(
        theme: &Theme,
        id: &'static str,
        label: &'static str,
        strong: bool,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .flex_none()
            .px(px(8.0))
            .py(px(2.0))
            .rounded_full()
            .bg(if strong { ink(0.08) } else { ink(0.04) })
            .text_size(px(11.0))
            .font_weight(if strong {
                gpui::FontWeight::MEDIUM
            } else {
                gpui::FontWeight::NORMAL
            })
            .text_color(if strong { theme.text } else { theme.text_muted })
            .child(SharedString::from(label))
    }

    fn section_header(theme: &Theme, title: &'static str, action: Option<AnyElement>) -> gpui::Div {
        div()
            .mt(px(24.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(widgets::field_label(theme, title))
            .children(action)
    }

    fn render_unavailable(
        &self,
        view: &UnavailableView,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let action: Option<AnyElement> = if view.remote_target {
            Some(
                Self::ghost_button(
                    theme,
                    "computer-use-switch-local",
                    "Switch to this device",
                    true,
                )
                .debug_selector(|| "computer-use-switch-local".into())
                .text_color(theme.text)
                .on_click(cx.listener(|page, _, _, cx| {
                    let _ = page.target.update(cx, |target, cx| target.select(None, cx));
                }))
                .into_any_element(),
            )
        } else {
            Some(
                Self::ghost_button(
                    theme,
                    "computer-use-refresh",
                    if self.refreshing {
                        "Refreshing…"
                    } else {
                        "Refresh"
                    },
                    !self.refreshing,
                )
                .debug_selector(|| "computer-use-refresh".into())
                .on_click(cx.listener(|page, _, _, cx| page.load(cx)))
                .into_any_element(),
            )
        };
        widgets::section_card(theme)
            .id("computer-use-unavailable")
            .debug_selector(|| "computer-use-unavailable".into())
            .child(
                widgets::card_row(theme, true)
                    .child(widgets::row_tile(theme, icons::MONITOR))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(widgets::row_title(theme, view.title.clone()))
                            .child(
                                div()
                                    .mt(px(4.0))
                                    .text_size(px(12.0))
                                    .line_height(px(17.0))
                                    .text_color(theme.text_muted)
                                    .child(SharedString::from(view.detail.clone())),
                            ),
                    )
                    .child(Self::neutral_status_pill(
                        theme,
                        "computer-use-status-badge",
                        "Unavailable",
                        false,
                    ))
                    .children(action),
            )
            .child(
                div()
                    .px(px(20.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(theme.border)
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(SCOPE_AND_ESC_NOTE)),
            )
            .into_any_element()
    }

    fn render_active_lock_card(
        &self,
        holder: &ComputerUseLockHolder,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = lock_holder_label(holder);
        let enabled = !self.stopping;
        widgets::section_card(theme)
            .id("computer-use-active-lock")
            .debug_selector(|| "computer-use-active-lock".into())
            .child(
                widgets::card_row(theme, true)
                    .child(widgets::row_tile(theme, icons::MONITOR))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(widgets::row_title(theme, "Desktop control active"))
                            .child(widgets::meta_line(
                                theme,
                                vec![
                                    div()
                                        .child(SharedString::from(format!("Held by {label}")))
                                        .into_any_element(),
                                    div()
                                        .child(SharedString::from("Press Esc anytime to abort"))
                                        .into_any_element(),
                                ],
                            )),
                    )
                    .child(
                        div()
                            .id("computer-use-stop-lock")
                            .debug_selector(|| "computer-use-stop-lock".into())
                            .flex_none()
                            .rounded(px(8.0))
                            .px(px(12.0))
                            .py(px(6.0))
                            .bg(theme.solid)
                            .text_color(theme.on_solid)
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .opacity(if enabled { 1.0 } else { 0.5 })
                            .when(enabled, |el| {
                                el.cursor_pointer().hover(|s| s.opacity(0.88)).on_click(
                                    cx.listener(|page, _, _, cx| {
                                        page.stop_desktop_control(cx);
                                    }),
                                )
                            })
                            .child(SharedString::from(if self.stopping {
                                "Stopping…"
                            } else {
                                "Stop"
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_control_card(
        &self,
        settings: &ComputerUseSettings,
        status: &ComputerUseStatus,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let enabled = settings.enabled;
        let can_toggle = !self.busy;
        let status_label = if !enabled {
            "Off"
        } else if status.ready {
            "Ready"
        } else {
            "Needs permissions"
        };
        widgets::section_card(theme)
            .child(
                widgets::card_row(theme, true)
                    .child(widgets::row_tile(theme, icons::MONITOR))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(widgets::row_title(theme, "Enable Computer Use"))
                            .child(widgets::meta_line(
                                theme,
                                vec![
                                    div()
                                        .child(SharedString::from(
                                            "Allow local interactive sessions on this Mac to observe and control apps.",
                                        ))
                                        .into_any_element(),
                                ],
                            )),
                    )
                    .child(Self::neutral_status_pill(
                        theme,
                        "computer-use-status-badge",
                        status_label,
                        enabled && status.ready,
                    ))
                    .child(
                        widgets::toggle_switch(theme, enabled)
                            .id("computer-use-enable-toggle")
                            .debug_selector(|| "computer-use-enable-toggle".into())
                            .opacity(if can_toggle { 1.0 } else { 0.5 })
                            .when(can_toggle, |el| {
                                el.cursor_pointer()
                                    .on_click(cx.listener(|page, _, _, cx| {
                                        page.toggle_enabled(cx);
                                    }))
                            }),
                    ),
            )
            .child(
                div()
                    .px(px(20.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(theme.border)
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(SCOPE_AND_ESC_NOTE)),
            )
            .into_any_element()
    }

    fn render_permissions_section(
        &self,
        status: &ComputerUseStatus,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let refresh = Self::ghost_button(
            theme,
            "computer-use-refresh",
            if self.refreshing {
                "Refreshing…"
            } else {
                "Refresh"
            },
            !self.refreshing,
        )
        .debug_selector(|| "computer-use-refresh".into())
        .child(
            icons::icon(icons::REFRESH)
                .size(px(12.0))
                .text_color(theme.text_muted),
        )
        .on_click(cx.listener(|page, _, _, cx| page.load(cx)))
        .into_any_element();

        let permission_row = |first: bool,
                              icon_path: &'static str,
                              title: &'static str,
                              detail: &'static str,
                              state: ComputerUsePermissionState,
                              status_id: &'static str,
                              button_id: &'static str,
                              pane: ComputerUseSystemSettingsPane,
                              cx: &mut Context<Self>| {
            let can_open = state != ComputerUsePermissionState::Unsupported;
            widgets::card_row(theme, first)
                .child(widgets::row_tile(theme, icon_path))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(widgets::row_title(theme, title))
                        .child(widgets::meta_line(
                            theme,
                            vec![div().child(SharedString::from(detail)).into_any_element()],
                        )),
                )
                .child(Self::neutral_status_pill(
                    theme,
                    status_id,
                    permission_state_label(state),
                    state == ComputerUsePermissionState::Granted,
                ))
                .when(can_open, |row| {
                    row.child(
                        Self::ghost_button(theme, button_id, "Open Settings", true)
                            .debug_selector(move || button_id.to_owned())
                            .text_color(theme.text)
                            .on_click(cx.listener(move |page, _, _, cx| {
                                page.open_system_settings(pane, cx);
                            })),
                    )
                })
        };

        div()
            .flex()
            .flex_col()
            .child(Self::section_header(theme, "macOS permissions", Some(refresh)))
            .child(
                widgets::section_card(theme)
                    .mt(px(10.0))
                    .child(permission_row(
                        true,
                        icons::CAMERA,
                        "Screen Recording",
                        "Needed for window titles and local redacted screenshots.",
                        status.screen_recording,
                        "computer-use-tcc-screen-recording",
                        "computer-use-open-screen-recording",
                        ComputerUseSystemSettingsPane::ScreenRecording,
                        cx,
                    ))
                    .child(permission_row(
                        false,
                        icons::SHIELD_CHECK,
                        "Accessibility",
                        "Needed for UI tree inspection, input actions, and the physical Esc kill switch.",
                        status.accessibility,
                        "computer-use-tcc-accessibility",
                        "computer-use-open-accessibility",
                        ComputerUseSystemSettingsPane::Accessibility,
                        cx,
                    )),
            )
            .into_any_element()
    }

    fn render_blocklist_section(
        &self,
        settings: &ComputerUseSettings,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let can_reset = !self.busy && has_custom_blocked_bundle_ids(settings);
        let reset_button = Self::ghost_button(
            theme,
            "computer-use-reset-blocked",
            "Reset to defaults",
            can_reset,
        )
        .debug_selector(|| "computer-use-reset-blocked".into())
        .when(can_reset, |el| {
            el.on_click(cx.listener(|page, _, _, cx| page.reset_blocked_apps(cx)))
        })
        .into_any_element();

        let can_add = !self.busy;
        let mut card = widgets::section_card(theme).mt(px(10.0)).child(
            div()
                .px(px(20.0))
                .py(px(14.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("computer-use-blocklist-input")
                                .debug_selector(|| "computer-use-blocklist-input".into())
                                .flex_1()
                                .min_w_0()
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(theme.border)
                                .bg(ink(0.02))
                                .px(px(10.0))
                                .py(px(6.0))
                                .child(self.add_input.clone()),
                        )
                        .child(
                            Self::ghost_button(theme, "computer-use-add-blocked", "Add", can_add)
                                .debug_selector(|| "computer-use-add-blocked".into())
                                .text_color(theme.text)
                                .bg(ink(0.05))
                                .when(can_add, |el| {
                                    el.on_click(cx.listener(|page, _, _, cx| {
                                        page.submit_blocked_app(cx);
                                    }))
                                }),
                        ),
                )
                .when_some(self.input_error.clone(), |el, message| {
                    el.child(
                        div()
                            .id("computer-use-blocklist-error")
                            .debug_selector(|| "computer-use-blocklist-error".into())
                            .text_size(px(11.5))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(message)),
                    )
                }),
        );

        let normalized = settings.normalized();
        for (ix, bundle_id) in normalized.blocked_bundle_ids.iter().enumerate() {
            let is_default = is_default_blocked_bundle_id(bundle_id);
            let remove_id = bundle_id.clone();
            let selector_id = bundle_id.clone();
            let can_remove = !self.busy;
            card = card.child(
                widgets::card_row(theme, false)
                    .py(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .mono(theme)
                            .text_size(px(12.5))
                            .text_color(if is_default {
                                theme.text_muted
                            } else {
                                theme.text
                            })
                            .child(SharedString::from(bundle_id.clone())),
                    )
                    .child(if is_default {
                        widgets::badge(theme, "Default").into_any_element()
                    } else {
                        Self::ghost_button(
                            theme,
                            SharedString::from(format!("computer-use-remove-blocked-{ix}")),
                            "Remove",
                            can_remove,
                        )
                        .debug_selector(move || {
                            format!("computer-use-remove-blocked-{selector_id}")
                        })
                        .when(can_remove, |el| {
                            el.on_click(cx.listener(move |page, _, _, cx| {
                                page.remove_blocked_app(&remove_id, cx);
                            }))
                        })
                        .into_any_element()
                    }),
            );
        }

        div()
            .flex()
            .flex_col()
            .child(Self::section_header(
                theme,
                "Blocked apps",
                Some(reset_button),
            ))
            .child(
                div()
                    .mt(px(4.0))
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(
                        "Excluded from window lists, UI inspection, screenshots, and input. Built-in security defaults cannot be removed.",
                    )),
            )
            .child(card)
            .into_any_element()
    }
}

impl Render for ComputerUsePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Returning from macOS System Settings refreshes TCC indicators without
        // requiring an extra click. Only fire on an inactive -> active edge so
        // the first frame after `new()` does not duplicate the initial load.
        let active = window.is_window_active();
        if active && self.was_window_active == Some(false) && self.target.read(cx).is_local() {
            self.load(cx);
        }
        self.was_window_active = Some(active);

        let theme = Theme::of(cx).clone();
        let is_local = self.target.read(cx).is_local();
        let target_label = self.target.read(cx).label(cx);

        let body: AnyElement = if let Some(unavail) =
            unavailable_view(is_local, &target_label, None)
        {
            self.render_unavailable(&unavail, &theme, cx)
        } else {
            match &self.snapshot {
                Loadable::Idle | Loadable::Loading => div()
                    .mt(px(24.0))
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child("Checking Computer Use status…")
                    .into_any_element(),
                Loadable::Error(message) => {
                    let message = message.clone();
                    widgets::section_card(&theme)
                        .child(
                            widgets::card_row(&theme, true)
                                .child(widgets::row_tile(&theme, icons::MONITOR))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(12.5))
                                        .text_color(theme.text_muted)
                                        .child(SharedString::from(message)),
                                )
                                .child(
                                    Self::ghost_button(&theme, "computer-use-retry", "Retry", true)
                                        .debug_selector(|| "computer-use-retry".into())
                                        .text_color(theme.text)
                                        .on_click(cx.listener(|page, _, _, cx| page.load(cx))),
                                ),
                        )
                        .into_any_element()
                }
                Loadable::Ready(loaded) => {
                    let loaded = loaded.clone();
                    if let Some(unavail) =
                        unavailable_view(true, &target_label, Some(&loaded.status))
                    {
                        self.render_unavailable(&unavail, &theme, cx)
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .when_some(loaded.status.active_lock.as_ref(), |el, holder| {
                                el.child(self.render_active_lock_card(holder, &theme, cx))
                            })
                            .child(self.render_control_card(
                                &loaded.settings,
                                &loaded.status,
                                &theme,
                                cx,
                            ))
                            .child(self.render_permissions_section(&loaded.status, &theme, cx))
                            .child(self.render_blocklist_section(&loaded.settings, &theme, cx))
                            .into_any_element()
                    }
                }
            }
        };

        div()
            .id("computer-use-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                widgets::page_column()
                    .child(widgets::page_header(&theme, "Computer Use", None))
                    .child(
                        widgets::page_subtitle(
                            &theme,
                            "Let local interactive sessions inspect windows, take local-only screenshots, and control macOS apps.",
                        )
                        .max_w(px(560.0))
                        .line_height(px(20.0)),
                    )
                    .when_some(self.error.clone(), |el, message| {
                        el.child(
                            div()
                                .id("computer-use-error")
                                .debug_selector(|| "computer-use-error".into())
                                .mt(px(16.0))
                                .px(px(16.0))
                                .py(px(10.0))
                                .rounded(px(10.0))
                                .border_1()
                                .border_color(theme.border)
                                .bg(ink(0.03))
                                .text_size(px(12.0))
                                .text_color(theme.text_muted)
                                .child(SharedString::from(message)),
                        )
                    })
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use cypher_proto::{
        ComputerUseLockHolder, ComputerUsePermissionState, ComputerUseSettings, ComputerUseStatus,
        ComputerUseSystemSettingsPane, StopDesktopControlReply,
    };
    use cypher_rpc::{RpcError, RpcReply, RpcService, methods};
    use gpui::AppContext;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    struct ComputerUseStubState {
        settings: ComputerUseSettings,
        platform_supported: bool,
        desktop_host_active: bool,
        screen_recording: ComputerUsePermissionState,
        accessibility: ComputerUsePermissionState,
        active_lock: Option<ComputerUseLockHolder>,
        reason: Option<String>,
        opened_panes: Vec<ComputerUseSystemSettingsPane>,
        stop_calls: usize,
        rpc_calls: Vec<String>,
    }

    impl ComputerUseStubState {
        fn local_ready_but_off() -> Self {
            Self {
                settings: ComputerUseSettings::default(),
                platform_supported: true,
                desktop_host_active: true,
                screen_recording: ComputerUsePermissionState::Denied,
                accessibility: ComputerUsePermissionState::Denied,
                active_lock: None,
                reason: None,
                opened_panes: Vec::new(),
                stop_calls: 0,
                rpc_calls: Vec::new(),
            }
        }

        fn status(&self) -> ComputerUseStatus {
            let eligible =
                self.platform_supported && self.desktop_host_active && self.settings.enabled;
            let ready = eligible
                && self.screen_recording == ComputerUsePermissionState::Granted
                && self.accessibility == ComputerUsePermissionState::Granted;
            ComputerUseStatus {
                platform_supported: self.platform_supported,
                desktop_host_active: self.desktop_host_active,
                enabled: self.settings.enabled,
                eligible,
                screen_recording: self.screen_recording,
                accessibility: self.accessibility,
                ready,
                reason: self.reason.clone(),
                active_lock: self.active_lock.clone(),
            }
        }
    }

    struct ComputerUseStub {
        inner: Mutex<ComputerUseStubState>,
    }

    impl ComputerUseStub {
        fn new(state: ComputerUseStubState) -> Arc<Self> {
            Arc::new(Self {
                inner: Mutex::new(state),
            })
        }
    }

    #[async_trait]
    impl RpcService for ComputerUseStub {
        async fn handle(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            let mut inner = self.inner.lock().unwrap();
            inner.rpc_calls.push(method.to_string());
            match method {
                methods::GET_COMPUTER_USE_STATUS => RpcReply::value(&inner.status()),
                methods::GET_COMPUTER_USE_SETTINGS => RpcReply::value(&inner.settings),
                methods::SET_COMPUTER_USE_SETTINGS => {
                    let parsed: ComputerUseSettings = serde_json::from_value(params)
                        .map_err(|err| RpcError::Failed(err.to_string()))?;
                    parsed.validate().map_err(RpcError::Failed)?;
                    let normalized = parsed.normalized();
                    if !normalized.enabled {
                        inner.active_lock = None;
                    }
                    inner.settings = normalized.clone();
                    RpcReply::value(&normalized)
                }
                methods::OPEN_COMPUTER_USE_SYSTEM_SETTINGS => {
                    let pane: ComputerUseSystemSettingsPane = serde_json::from_value(
                        params
                            .get("pane")
                            .cloned()
                            .unwrap_or(serde_json::Value::Null),
                    )
                    .map_err(|err| RpcError::Failed(err.to_string()))?;
                    inner.opened_panes.push(pane);
                    RpcReply::value(&serde_json::json!({ "ok": true }))
                }
                methods::STOP_DESKTOP_CONTROL => {
                    inner.stop_calls += 1;
                    let released = inner.active_lock.take().map(|h| h.chat_id);
                    RpcReply::value(&StopDesktopControlReply {
                        stopped: released.is_some(),
                        released_chat_id: released,
                    })
                }
                other => Err(RpcError::UnknownMethod(other.into())),
            }
        }
    }

    fn wait_until(
        visual: &mut gpui::VisualTestContext,
        predicate: impl Fn(&mut gpui::VisualTestContext) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear();
            });
            visual.run_until_parked();
            if predicate(visual) {
                return;
            }
            assert!(Instant::now() < deadline, "ComputerUsePage test timed out");
            std::thread::yield_now();
        }
    }

    #[test]
    fn permission_state_labels_and_lock_holder_fallback() {
        assert_eq!(
            permission_state_label(ComputerUsePermissionState::Granted),
            "Granted"
        );
        assert_eq!(
            permission_state_label(ComputerUsePermissionState::Denied),
            "Not granted"
        );
        assert_eq!(
            permission_state_label(ComputerUsePermissionState::Unsupported),
            "Unavailable"
        );
        let named = ComputerUseLockHolder {
            chat_id: "chat-1".into(),
            session_label: Some("  Fix Safari layout  ".into()),
            acquired_at_ms: 1,
            last_activity_at_ms: 2,
        };
        assert_eq!(lock_holder_label(&named), "Fix Safari layout");
        let blank = ComputerUseLockHolder {
            chat_id: "chat-fallback".into(),
            session_label: Some("   ".into()),
            acquired_at_ms: 1,
            last_activity_at_ms: 2,
        };
        assert_eq!(lock_holder_label(&blank), "chat-fallback");
    }

    #[test]
    fn unavailable_view_covers_remote_platform_and_headless_host() {
        let remote = unavailable_view(false, "Linux Dev", None).expect("remote target unavailable");
        assert!(remote.remote_target);
        assert!(remote.title.contains("Linux Dev"));

        let mut status = ComputerUseStubState::local_ready_but_off().status();
        assert!(unavailable_view(true, "This Mac", Some(&status)).is_none());

        status.platform_supported = false;
        status.reason = Some("Computer Use requires macOS 14.0 (Sonoma) or newer.".into());
        let old_os = unavailable_view(true, "This Mac", Some(&status)).expect("old OS unavailable");
        assert!(!old_os.remote_target);
        assert_eq!(old_os.title, "Unavailable on this platform");
        assert!(old_os.detail.contains("macOS 14.0"));

        status.platform_supported = true;
        status.desktop_host_active = false;
        status.reason = Some("Headless daemon".into());
        let headless =
            unavailable_view(true, "This Mac", Some(&status)).expect("headless host unavailable");
        assert!(!headless.remote_target);
        assert_eq!(headless.title, "Unavailable on this host");
        assert_eq!(headless.detail, "Headless daemon");
    }

    #[test]
    fn blocked_bundle_id_validation_add_remove_and_reset() {
        let mut settings = ComputerUseSettings::default();
        assert!(!has_custom_blocked_bundle_ids(&settings));
        assert!(add_blocked_bundle_id(&settings, "   ").is_err());
        assert!(add_blocked_bundle_id(&settings, "bad bundle id").is_err());
        assert!(
            add_blocked_bundle_id(&settings, DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS[0]).is_err()
        );

        settings = add_blocked_bundle_id(&settings, "com.apple.Notes").unwrap();
        assert!(has_custom_blocked_bundle_ids(&settings));
        assert!(
            settings
                .blocked_bundle_ids
                .iter()
                .any(|id| id == "com.apple.Notes")
        );
        // Case-insensitive duplicate rejected.
        assert!(add_blocked_bundle_id(&settings, "COM.APPLE.NOTES").is_err());

        // Default entries cannot be removed.
        let default_id = DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS[0];
        let still_protected = remove_blocked_bundle_id(&settings, default_id);
        assert!(
            still_protected
                .blocked_bundle_ids
                .iter()
                .any(|id| id == default_id)
        );

        // Custom entry can be removed.
        let removed = remove_blocked_bundle_id(&settings, "com.apple.Notes");
        assert!(!has_custom_blocked_bundle_ids(&removed));

        // Reset restores defaults while preserving enabled state.
        let mut enabled_custom = add_blocked_bundle_id(&settings, "com.example.Banking").unwrap();
        enabled_custom.enabled = true;
        let reset = reset_blocked_bundle_ids(&enabled_custom);
        assert!(reset.enabled);
        assert_eq!(
            reset.blocked_bundle_ids,
            default_computer_use_blocked_bundle_ids()
        );
    }

    #[gpui::test]
    fn computer_use_page_toggle_tcc_refresh_open_settings_blocklist_and_stop_lock(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let mut initial = ComputerUseStubState::local_ready_but_off();
        initial.active_lock = Some(ComputerUseLockHolder {
            chat_id: "chat-desktop".into(),
            session_label: Some("Fix billing UI".into()),
            acquired_at_ms: 100,
            last_activity_at_ms: 200,
        });
        let stub = ComputerUseStub::new(initial);
        let engine = {
            let _guard = rt.enter();
            crate::state::EngineHandle::for_service(stub.clone())
        };

        let (state, target) = cx.update(|cx| {
            gpui_tokio::init(cx);
            cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
            let state = cx.new(|_| {
                let mut s = AppState::new();
                s.set_engine_for_test(engine);
                s
            });
            let target = cx.new(|cx| DeviceTarget::new(state.clone(), cx));
            (state, target)
        });
        let window = cx.open_window(gpui::size(px(960.0), px(1600.0)), |_, cx| {
            ComputerUsePage::new(state.clone(), target.clone(), cx)
        });
        let page = window.root(cx).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);

        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| matches!(p.snapshot, Loadable::Ready(_)))
        });

        assert!(visual.debug_bounds("computer-use-active-lock").is_some());
        assert!(visual.debug_bounds("computer-use-stop-lock").is_some());
        assert!(visual.debug_bounds("computer-use-enable-toggle").is_some());
        assert!(
            visual
                .debug_bounds("computer-use-tcc-screen-recording")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("computer-use-tcc-accessibility")
                .is_some()
        );
        assert!(visual.debug_bounds("computer-use-unavailable").is_none());

        // 1. Toggle master enable on -> saves via SetComputerUseSettings.
        let toggle = visual
            .debug_bounds("computer-use-enable-toggle")
            .expect("enable toggle");
        visual.simulate_click(toggle.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.busy
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded) if loaded.settings.enabled && loaded.status.enabled
                    )
            })
        });
        assert!(stub.inner.lock().unwrap().settings.enabled);

        // 2. Click both one-click System Settings buttons.
        let open_sr = visual
            .debug_bounds("computer-use-open-screen-recording")
            .expect("Screen Recording Open Settings button");
        visual.simulate_click(open_sr.center(), Default::default());
        let open_ax = visual
            .debug_bounds("computer-use-open-accessibility")
            .expect("Accessibility Open Settings button");
        visual.simulate_click(open_ax.center(), Default::default());
        wait_until(&mut visual, |_| {
            stub.inner.lock().unwrap().opened_panes.len() == 2
        });
        assert_eq!(
            stub.inner.lock().unwrap().opened_panes,
            vec![
                ComputerUseSystemSettingsPane::ScreenRecording,
                ComputerUseSystemSettingsPane::Accessibility,
            ]
        );

        // 3. Grant TCC permissions externally and click Refresh.
        {
            let mut inner = stub.inner.lock().unwrap();
            inner.screen_recording = ComputerUsePermissionState::Granted;
            inner.accessibility = ComputerUsePermissionState::Granted;
        }
        let refresh = visual
            .debug_bounds("computer-use-refresh")
            .expect("Refresh button");
        visual.simulate_click(refresh.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.refreshing
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded)
                            if loaded.status.ready
                                && loaded.status.screen_recording == ComputerUsePermissionState::Granted
                                && loaded.status.accessibility == ComputerUsePermissionState::Granted
                    )
            })
        });

        // 4. Invalid bundle ID shows inline error without hitting RPC.
        page.update(&mut visual, |p, cx| {
            p.add_input
                .update(cx, |input, cx| input.set_text("invalid id", cx));
        });
        visual.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear();
        });
        let add_btn = visual
            .debug_bounds("computer-use-add-blocked")
            .expect("Add button");
        visual.simulate_click(add_btn.center(), Default::default());
        wait_until(&mut visual, |v| {
            v.debug_bounds("computer-use-blocklist-error").is_some()
        });

        // Add two custom bundle IDs.
        for custom in ["com.apple.Notes", "com.example.Finance"] {
            page.update(&mut visual, |p, cx| {
                p.add_input
                    .update(cx, |input, cx| input.set_text(custom, cx));
            });
            visual.update(|w, cx| {
                w.refresh();
                w.draw(cx).clear();
            });
            let add_btn = visual
                .debug_bounds("computer-use-add-blocked")
                .expect("Add button");
            visual.simulate_click(add_btn.center(), Default::default());
            wait_until(&mut visual, |v| {
                page.read_with(v, |p, _| {
                    !p.busy
                        && matches!(
                            &p.snapshot,
                            Loadable::Ready(loaded)
                                if loaded.settings.blocked_bundle_ids.iter().any(|id| id == custom)
                        )
                })
            });
        }

        // Remove one custom entry directly.
        let remove_notes = visual
            .debug_bounds("computer-use-remove-blocked-com.apple.Notes")
            .expect("Remove button for custom entry");
        visual.simulate_click(remove_notes.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.busy
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded)
                            if !loaded.settings.blocked_bundle_ids.iter().any(|id| id == "com.apple.Notes")
                                && loaded.settings.blocked_bundle_ids.iter().any(|id| id == "com.example.Finance")
                    )
            })
        });

        // Reset to defaults clears remaining custom entries and preserves enabled=true.
        let reset = visual
            .debug_bounds("computer-use-reset-blocked")
            .expect("Reset to defaults button");
        visual.simulate_click(reset.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.busy
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded)
                            if loaded.settings.enabled
                                && !has_custom_blocked_bundle_ids(&loaded.settings)
                    )
            })
        });

        // 5. Stop active desktop lock calls StopDesktopControl and clears lock card.
        let stop_btn = visual
            .debug_bounds("computer-use-stop-lock")
            .expect("Stop desktop control button");
        visual.simulate_click(stop_btn.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.stopping
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded) if loaded.status.active_lock.is_none()
                    )
            })
        });
        assert_eq!(stub.inner.lock().unwrap().stop_calls, 1);
        assert!(visual.debug_bounds("computer-use-active-lock").is_none());
    }

    #[gpui::test]
    fn computer_use_page_shows_unavailable_for_unsupported_platform_headless_and_remote_target(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let mut initial = ComputerUseStubState::local_ready_but_off();
        initial.platform_supported = false;
        initial.reason = Some("Computer Use requires macOS 14.0 (Sonoma) or newer.".into());
        let stub = ComputerUseStub::new(initial);
        let engine = {
            let _guard = rt.enter();
            crate::state::EngineHandle::for_service(stub.clone())
        };

        let (state, target) = cx.update(|cx| {
            gpui_tokio::init(cx);
            cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
            let state = cx.new(|_| {
                let mut s = AppState::new();
                s.set_engine_for_test(engine);
                s.devices.push(cypher_proto::Device {
                    id: "remote-linux".into(),
                    name: "Linux Server".into(),
                    platform: "linux".into(),
                    last_seen_at: Some(chrono::Utc::now()),
                    created_at: None,
                    version: Some("0.4.21".into()),
                });
                s
            });
            let target = cx.new(|cx| DeviceTarget::new(state.clone(), cx));
            (state, target)
        });
        let window = cx.open_window(gpui::size(px(960.0), px(900.0)), |_, cx| {
            ComputerUsePage::new(state.clone(), target.clone(), cx)
        });
        let page = window.root(cx).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);

        // Unsupported platform (Linux / macOS < 14).
        wait_until(&mut visual, |v| {
            v.debug_bounds("computer-use-unavailable").is_some()
        });
        assert!(visual.debug_bounds("computer-use-enable-toggle").is_none());

        // Headless desktop host (`desktop_host_active == false`).
        {
            let mut inner = stub.inner.lock().unwrap();
            inner.platform_supported = true;
            inner.desktop_host_active = false;
            inner.reason = Some("Unavailable in headless mode.".into());
        }
        let refresh = visual
            .debug_bounds("computer-use-refresh")
            .expect("Refresh on unavailable card");
        visual.simulate_click(refresh.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.refreshing
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded)
                            if loaded.status.platform_supported && !loaded.status.desktop_host_active
                    )
            })
        });
        assert!(visual.debug_bounds("computer-use-unavailable").is_some());
        assert!(visual.debug_bounds("computer-use-enable-toggle").is_none());

        // Switch DeviceTarget to a remote device: must NOT send remote RPCs
        // and must show the "Switch to this device" action.
        let calls_before_remote = stub.inner.lock().unwrap().rpc_calls.len();
        target.update(&mut visual, |t, cx| {
            t.select(Some("remote-linux".into()), cx).unwrap();
        });
        wait_until(&mut visual, |v| {
            v.debug_bounds("computer-use-switch-local").is_some()
        });
        assert_eq!(
            stub.inner.lock().unwrap().rpc_calls.len(),
            calls_before_remote,
            "Computer Use settings must never issue RPCs when a remote device is selected"
        );

        // Clicking "Switch to this device" returns to local target.
        let switch_btn = visual
            .debug_bounds("computer-use-switch-local")
            .expect("Switch to this device button");
        visual.simulate_click(switch_btn.center(), Default::default());
        wait_until(&mut visual, |v| target.read_with(v, |t, _| t.is_local()));
    }
}
