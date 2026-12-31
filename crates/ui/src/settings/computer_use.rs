//! Settings → Computer Use: local macOS desktop control toggle, live TCC
//! permission status, editable sensitive-app blocklist, and active lock stop
//! control (`docs/design/computer-use.md`).
//!
//! Strictly local-only: Computer Use RPCs are never relayed to remote devices.
//! Selecting a remote host in the device switcher renders an explicit
//! unavailable state without issuing remote RPCs.

use std::collections::HashSet;

use cypher_engine::registry::HarnessDescriptor;
use cypher_proto::{
    ChatComputerUseConfig, ComputerUseLockHolder, ComputerUseModelChoice,
    ComputerUsePermissionState, ComputerUseSettings, ComputerUseStatus,
    ComputerUseSystemSettingsPane, DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS, HarnessId, Model,
    ReasoningLevel, default_computer_use_blocked_bundle_ids,
};
use cypher_rpc::{ComputerUsePermissionPromptOutcome, methods};
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable as _, KeyDownEvent, Render,
    SharedString, Subscription, Task, Window, div, prelude::*, px,
};

use super::device_target::DeviceTarget;
use super::widgets;
use crate::{
    kit::icons,
    kit::motion,
    kit::popover::{self, Loadable},
    kit::theme::{MonoStyled, Theme, ink},
    pickers::{
        MODEL_RAIL_CARD_RADIUS, MODEL_RAIL_GAP, MODEL_RAIL_ICON, MODEL_RAIL_ITEM,
        MODEL_RAIL_MARGIN, MODEL_RAIL_PAD, MODEL_RAIL_RADIUS, MODEL_RAIL_WIDTH, MODEL_TOP_HEIGHT,
        computer_use_default_summary, computer_use_model_matches, default_reasoning,
        empty_list_note, generic_provider_mark, group_detail, is_fast_computer_use_model,
        model_list_heading, model_provider_id, normalize_model_rows, offered_harnesses,
        provider_brand_icon, provider_display_name, rail_mark_color,
        slider::{
            CU_TOOLTIP_BACKGROUND_ONLY, CU_TOOLTIP_CURSOR, CU_TOOLTIP_FOLLOW_CHAT_SETTINGS,
            ThinkingSliderState, cu_icon_tile, cu_option_tooltip, cu_reasoning_levels_for_model,
            render_thinking_slider, soft_inset_tray,
        },
    },
    state::AppState,
    widgets::text_input::{TextInput, TextInputEvent},
};

/// Concise one-line local-only scope & physical `Esc` safety note.
pub(crate) const SCOPE_AND_ESC_NOTE: &str =
    "Local macOS only · screenshots never sync · press Esc anytime to stop.";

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
/// the master enable state, default model, and CU options.
pub(crate) fn reset_blocked_bundle_ids(current: &ComputerUseSettings) -> ComputerUseSettings {
    ComputerUseSettings {
        enabled: current.enabled,
        blocked_bundle_ids: default_computer_use_blocked_bundle_ids(),
        default_model: current.default_model.clone(),
        background_only: current.background_only,
        show_cursor: current.show_cursor,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct DefaultModelOption {
    harness: HarnessId,
    harness_reasoning_levels: Vec<ReasoningLevel>,
    provider_id: String,
    provider_title: SharedString,
    model: Model,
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
    models: Loadable<Vec<DefaultModelOption>>,
    model_picker: popover::Popup<()>,
    model_picker_focus: FocusHandle,
    page_focus: FocusHandle,
    permission_confirm: Option<ComputerUseSystemSettingsPane>,
    permission_confirm_focus: FocusHandle,
    focus_permission_confirm: bool,
    selected_provider: Option<String>,
    model_scroll: gpui::ScrollHandle,
    thinking_slider: ThinkingSliderState,
    model_search: Entity<TextInput>,
    add_input: Entity<TextInput>,
    busy: bool,
    stopping: bool,
    refreshing: bool,
    error: Option<String>,
    input_error: Option<String>,
    was_window_active: Option<bool>,
    load_task: Option<Task<()>>,
    models_task: Option<Task<()>>,
    mutate_task: Option<Task<()>>,
    _target_observer: Subscription,
    _state_observer: Subscription,
    _catalog_observer: Subscription,
    _input_observer: Subscription,
    _model_search_observer: Subscription,
}

impl ComputerUsePage {
    pub fn new(
        state: Entity<AppState>,
        target: Entity<DeviceTarget>,
        cx: &mut Context<Self>,
    ) -> Self {
        let add_input = cx
            .new(|cx| TextInput::settings_field("Add bundle ID (e.g. com.apple.Notes)", false, cx));
        let model_search = cx.new(|cx| TextInput::new("Search models…", cx));
        let model_search_observer = cx.subscribe(&model_search, |_: &mut Self, _, event, cx| {
            if matches!(event, TextInputEvent::Edited) {
                cx.notify();
            }
        });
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
                page.model_picker = popover::Popup::default();
                page.permission_confirm = None;
                page.focus_permission_confirm = false;
                page.selected_provider = None;
                page.thinking_slider.reset();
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
        let catalog_observer =
            cx.observe_global::<crate::pickers::HarnessCatalogChanged>(|page: &mut Self, cx| {
                if page.target.read(cx).is_local()
                    && matches!(
                        &page.snapshot,
                        Loadable::Ready(loaded)
                            if loaded.status.platform_supported && loaded.status.desktop_host_active
                    )
                {
                    page.load_models(cx);
                }
            });
        let mut page = Self {
            state,
            target,
            generation,
            snapshot: Loadable::Idle,
            models: Loadable::Idle,
            model_picker: popover::Popup::default(),
            model_picker_focus: cx.focus_handle(),
            page_focus: cx.focus_handle(),
            permission_confirm: None,
            permission_confirm_focus: cx.focus_handle(),
            focus_permission_confirm: false,
            selected_provider: None,
            model_scroll: gpui::ScrollHandle::new(),
            thinking_slider: ThinkingSliderState::new(),
            model_search,
            add_input,
            busy: false,
            stopping: false,
            refreshing: false,
            error: None,
            input_error: None,
            was_window_active: None,
            load_task: None,
            models_task: None,
            mutate_task: None,
            _target_observer: target_observer,
            _state_observer: state_observer,
            _catalog_observer: catalog_observer,
            _input_observer: input_observer,
            _model_search_observer: model_search_observer,
        };
        page.load(cx);
        page
    }

    fn load_models(&mut self, cx: &mut Context<Self>) {
        if !self.target.read(cx).is_local() {
            self.models_task = None;
            self.models = Loadable::Idle;
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        if !matches!(self.models, Loadable::Ready(_)) {
            self.models = Loadable::Loading;
        }
        let expected_gen = self.generation;
        self.models_task = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            let descriptors = client
                .call(methods::LIST_HARNESSES, serde_json::json!({}))
                .await
                .ok()
                .and_then(|v| serde_json::from_value::<Vec<HarnessDescriptor>>(v).ok());
            let mut targets: Vec<(HarnessId, Vec<ReasoningLevel>)> = match descriptors.as_ref() {
                Some(list) => offered_harnesses(list)
                    .into_iter()
                    .map(|d| (d.id, d.reasoning_levels))
                    .collect(),
                None => vec![(HarnessId::Pi, Vec::new())],
            };
            if !targets.iter().any(|(id, _)| *id == HarnessId::Antigravity) {
                let agy_levels = descriptors
                    .as_ref()
                    .and_then(|list| list.iter().find(|d| d.id == HarnessId::Antigravity))
                    .map(|d| d.reasoning_levels.clone())
                    .unwrap_or_default();
                targets.push((HarnessId::Antigravity, agy_levels));
            }

            let mut rows = Vec::new();
            let mut had_any_success = false;
            let mut last_error: Option<String> = None;
            for (harness, harness_reasoning_levels) in targets {
                match client
                    .call(
                        methods::LIST_MODELS,
                        serde_json::json!({ "harness": harness }),
                    )
                    .await
                {
                    Ok(value) => match serde_json::from_value::<Vec<Model>>(value) {
                        Ok(list) => {
                            had_any_success = true;
                            for model in normalize_model_rows(list) {
                                let provider_id = model_provider_id(harness, &model.id);
                                rows.push(DefaultModelOption {
                                    harness,
                                    harness_reasoning_levels: harness_reasoning_levels.clone(),
                                    provider_title: provider_display_name(&provider_id),
                                    provider_id,
                                    model,
                                });
                            }
                        }
                        Err(err) => {
                            if harness != HarnessId::Antigravity {
                                last_error = Some(err.to_string());
                            }
                        }
                    },
                    Err(err) => {
                        // Antigravity refusal when off/signed out is expected, not an error.
                        if harness != HarnessId::Antigravity {
                            last_error = Some(err.to_string());
                        }
                    }
                }
            }
            let _ = this.update(cx, |page, cx| {
                if page.generation != expected_gen || !page.target.read(cx).is_local() {
                    return;
                }
                page.models = if had_any_success {
                    Loadable::Ready(rows)
                } else if let Some(err) = last_error {
                    Loadable::Error(err)
                } else {
                    Loadable::Ready(Vec::new())
                };
                cx.notify();
            });
        }));
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if !self.target.read(cx).is_local() {
            self.load_task = None;
            self.models_task = None;
            self.refreshing = false;
            self.snapshot = Loadable::Idle;
            self.models = Loadable::Idle;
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
                        let host_supported =
                            status.platform_supported && status.desktop_host_active;
                        state.update(cx, |s, cx| {
                            if s.apply_computer_use(status.clone()) {
                                cx.notify();
                            }
                        });
                        page.error = None;
                        if let Some(pane) = page.permission_confirm {
                            let granted = match pane {
                                ComputerUseSystemSettingsPane::ScreenRecording => {
                                    status.screen_recording == ComputerUsePermissionState::Granted
                                }
                                ComputerUseSystemSettingsPane::Accessibility => {
                                    status.accessibility == ComputerUsePermissionState::Granted
                                }
                            };
                            if granted {
                                page.permission_confirm = None;
                                page.focus_permission_confirm = false;
                            }
                        }
                        page.snapshot = Loadable::Ready(LoadedSnapshot { settings, status });
                        if host_supported {
                            page.load_models(cx);
                        } else {
                            page.models_task = None;
                            page.models = Loadable::Idle;
                        }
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

    fn lookup_model_label<'a>(&'a self, id: &str) -> Option<&'a str> {
        let rows = self.models.ready()?;
        if let Some(row) = rows.iter().find(|r| r.model.id == id) {
            return Some(row.model.label.as_str());
        }
        if let Some(bare) = cypher_proto::claude_subscription_model(id)
            && let Some(row) = rows.iter().find(|r| r.model.id == bare)
        {
            return Some(row.model.label.as_str());
        }
        if let Some(bare) = id.strip_prefix("antigravity/")
            && let Some(row) = rows.iter().find(|r| r.model.id == bare)
        {
            return Some(row.model.label.as_str());
        }
        rows.iter()
            .find(|r| cypher_proto::claude_subscription_model(&r.model.id) == Some(id))
            .map(|r| r.model.label.as_str())
    }

    fn pick_default_follow_chat(&mut self, cx: &mut Context<Self>) {
        let Loadable::Ready(loaded) = &self.snapshot else {
            return;
        };
        let mut next = loaded.settings.normalized();
        next.default_model = None;
        self.thinking_slider.reset();
        self.save_settings(next, false, cx);
    }

    fn toggle_default_background_only(&mut self, cx: &mut Context<Self>) {
        let Loadable::Ready(loaded) = &self.snapshot else {
            return;
        };
        let mut next = loaded.settings.normalized();
        next.background_only = Some(!next.effective_background_only());
        self.save_settings(next, false, cx);
    }

    fn toggle_default_show_cursor(&mut self, cx: &mut Context<Self>) {
        let Loadable::Ready(loaded) = &self.snapshot else {
            return;
        };
        let mut next = loaded.settings.normalized();
        next.show_cursor = Some(!next.effective_show_cursor());
        self.save_settings(next, false, cx);
    }

    fn pick_default_model(&mut self, harness: HarnessId, model_id: String, cx: &mut Context<Self>) {
        let Loadable::Ready(loaded) = &self.snapshot else {
            return;
        };
        let mut next = loaded.settings.normalized();
        let picked_entry = self.models.ready().and_then(|rows| {
            rows.iter()
                .find(|r| r.harness == harness && r.model.id == model_id)
        });
        let supported = cu_reasoning_levels_for_model(
            picked_entry.map(|r| &r.model),
            picked_entry.map_or(&[], |r| r.harness_reasoning_levels.as_slice()),
        );
        let effort = next
            .default_model
            .as_ref()
            .and_then(|m| m.reasoning)
            .filter(|level| supported.contains(level))
            .or_else(|| default_reasoning(&supported));
        self.selected_provider = Some(model_provider_id(harness, &model_id));
        self.thinking_slider.reset();
        next.default_model = Some(ComputerUseModelChoice::new(Some(harness), model_id, effort));
        self.save_settings(next, false, cx);
    }

    fn pick_default_reasoning(&mut self, level: ReasoningLevel, cx: &mut Context<Self>) {
        let Loadable::Ready(loaded) = &self.snapshot else {
            return;
        };
        let mut next = loaded.settings.normalized();
        let Some(choice) = next.default_model.as_mut() else {
            return;
        };
        choice.reasoning = Some(level);
        self.save_settings(next, false, cx);
    }

    fn close_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model_picker.begin_close() {
            self.thinking_slider.reset();
            if self.model_picker_focus.is_focused(window)
                || self
                    .model_search
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            {
                self.page_focus.focus(window, cx);
            }
            popover::reap_popup(cx, |page: &mut Self| &mut page.model_picker);
            cx.notify();
        }
    }

    fn toggle_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model_picker.take_press_was_open() || self.model_picker.is_open() {
            self.close_model_picker(window, cx);
            return;
        }
        self.thinking_slider.reset();
        self.model_search.update(cx, |input, cx| {
            if !input.text().is_empty() {
                input.set_text("", cx);
            }
        });
        self.selected_provider = self.dedicated_default_provider().or_else(|| {
            self.default_model_providers()
                .into_iter()
                .next()
                .map(|(pid, _)| pid)
        });
        self.model_scroll.set_offset(gpui::Point::default());
        self.model_picker.open(());
        let handle = self.model_search.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        if matches!(self.models, Loadable::Idle | Loadable::Error(_)) {
            self.load_models(cx);
        }
        cx.notify();
    }

    fn selected_default_model_entry(&self) -> Option<&DefaultModelOption> {
        let Loadable::Ready(loaded) = &self.snapshot else {
            return None;
        };
        let choice = loaded
            .settings
            .default_model
            .as_ref()
            .and_then(|c| c.normalized())?;
        let cfg = choice.to_chat_config();
        self.models
            .ready()?
            .iter()
            .find(|row| computer_use_model_matches(&cfg, row.harness, &row.model.id))
    }

    fn dedicated_default_provider(&self) -> Option<String> {
        if let Some(entry) = self.selected_default_model_entry() {
            return Some(entry.provider_id.clone());
        }
        let Loadable::Ready(loaded) = &self.snapshot else {
            return None;
        };
        let choice = loaded
            .settings
            .default_model
            .as_ref()
            .and_then(|c| c.normalized())?;
        let harness = choice.harness.unwrap_or(HarnessId::Pi);
        Some(model_provider_id(harness, &choice.model))
    }

    fn viewed_provider(&self) -> Option<String> {
        let providers = self.default_model_providers();
        if let Some(pid) = self.selected_provider.as_ref()
            && providers.iter().any(|(id, _)| id == pid)
        {
            return Some(pid.clone());
        }
        if let Some(pid) = self.dedicated_default_provider()
            && providers.iter().any(|(id, _)| id == &pid)
        {
            return Some(pid);
        }
        providers.into_iter().next().map(|(id, _)| id)
    }

    fn default_model_providers(&self) -> Vec<(String, SharedString)> {
        let Some(rows) = self.models.ready() else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for row in rows {
            if seen.insert(row.provider_id.clone()) {
                out.push((row.provider_id.clone(), row.provider_title.clone()));
            }
        }
        out
    }

    fn filtered_default_models(&self, cx: &App) -> Vec<DefaultModelOption> {
        let Some(rows) = self.models.ready() else {
            return Vec::new();
        };
        let query = self.model_search.read(cx).text().trim().to_string();
        if !query.is_empty() {
            let mut ranked: Vec<(usize, usize, usize, DefaultModelOption)> = Vec::new();
            for (ix, row) in rows.iter().enumerate() {
                let by_label = popover::match_rank(&query, &row.model.label);
                let by_provider = popover::match_rank(
                    &query,
                    &format!("{} {}", row.provider_title, row.model.label),
                )
                .map(|rank| rank + 2);
                let by_id = popover::match_rank(&query, &row.model.id).map(|rank| rank + 3);
                if let Some(rank) = by_label.into_iter().chain(by_provider).chain(by_id).min() {
                    let not_fast = !is_fast_computer_use_model(&row.model);
                    ranked.push((rank, not_fast as usize, ix, row.clone()));
                }
            }
            ranked.sort_by_key(|(rank, not_fast, ix, _)| (*rank, *not_fast, *ix));
            return ranked.into_iter().map(|(_, _, _, row)| row).collect();
        }
        let viewed = self.viewed_provider();
        rows.iter()
            .filter(|row| viewed.as_deref().is_none_or(|p| row.provider_id == p))
            .cloned()
            .collect()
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

    fn close_permission_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.permission_confirm.take().is_some() {
            self.focus_permission_confirm = false;
            if self.permission_confirm_focus.is_focused(window) {
                self.page_focus.focus(window, cx);
            }
            cx.notify();
        }
    }

    fn request_tcc_permission(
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
            let result = engine.client().request_computer_use_permission(pane).await;
            let _ = this.update(cx, |page, cx| {
                if page.generation != expected_gen || !page.target.read(cx).is_local() {
                    return;
                }
                match result {
                    Ok(outcome) => {
                        match outcome {
                            ComputerUsePermissionPromptOutcome::Granted
                            | ComputerUsePermissionPromptOutcome::PromptShown => {
                                page.permission_confirm = None;
                                page.focus_permission_confirm = false;
                            }
                            ComputerUsePermissionPromptOutcome::NeedsSystemSettings => {
                                page.permission_confirm = Some(pane);
                                page.focus_permission_confirm = true;
                            }
                        }
                        page.load(cx);
                    }
                    Err(err) => {
                        page.error = Some(format!("Couldn't request permission: {err}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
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

    fn render_execution_model_section(
        &self,
        settings: &ComputerUseSettings,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let choice = settings.default_model.as_ref().and_then(|c| c.normalized());
        let dedicated_cfg: Option<ChatComputerUseConfig> =
            choice.as_ref().map(ComputerUseModelChoice::to_chat_config);
        let summary_text =
            computer_use_default_summary(choice.as_ref(), |id| self.lookup_model_label(id));
        let selected_entry = self.selected_default_model_entry();
        let levels = cu_reasoning_levels_for_model(
            selected_entry.map(|e| &e.model),
            selected_entry.map_or(&[], |e| e.harness_reasoning_levels.as_slice()),
        );
        let active_effort = choice
            .as_ref()
            .and_then(|c| c.reasoning)
            .filter(|lvl| levels.contains(lvl))
            .or_else(|| {
                levels
                    .contains(&ReasoningLevel::Low)
                    .then_some(ReasoningLevel::Low)
            })
            .or_else(|| default_reasoning(&levels));
        let bg_only = settings.effective_background_only();
        let show_cursor = settings.effective_show_cursor();
        let can_edit = !self.busy;
        let picker_open = self.model_picker.is_open();
        let picker_mounted = self.model_picker.get().is_some();
        let closing = self.model_picker.closing_since();

        let trigger = div()
            .id("computer-use-default-model-trigger")
            .debug_selector(|| "computer-use-default-model-trigger".into())
            .flex_none()
            .max_w(px(280.0))
            .h(px(30.0))
            .px(px(10.0))
            .rounded(px(8.0))
            .bg(if picker_open { ink(0.09) } else { ink(0.045) })
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .opacity(if can_edit { 1.0 } else { 0.5 })
            .when(can_edit, |el| {
                el.cursor_pointer()
                    .hover(|s| s.bg(ink(0.08)))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|page, _, _, _| page.model_picker.note_trigger_press()),
                    )
                    .on_click(cx.listener(|page, _, window, cx| {
                        page.toggle_model_picker(window, cx);
                    }))
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(SharedString::from(summary_text)),
            )
            .child(
                icons::icon(icons::ALT_ARROW_DOWN)
                    .size(px(12.0))
                    .flex_none()
                    .text_color(theme.text_muted),
            );

        let menu_overlay: Option<AnyElement> = picker_mounted.then(|| {
            let providers = self.default_model_providers();
            let viewed_provider = self.viewed_provider();
            let searching = !self.model_search.read(cx).text().trim().is_empty();
            let filtered = self.filtered_default_models(cx);
            let follow_selected = choice.is_none();
            let scroll = self.model_scroll.clone();

            // Left floating provider icon rail (identical to composer CU popover; hidden while searching).
            let rail: Option<AnyElement> = (!searching && !providers.is_empty()).then(|| {
                let mut col = div()
                    .relative()
                    .w(px(MODEL_RAIL_WIDTH))
                    .flex_none()
                    .p(px(MODEL_RAIL_PAD))
                    .rounded(px(MODEL_RAIL_CARD_RADIUS))
                    .bg(theme.surface_raised)
                    .shadow_sm()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(MODEL_RAIL_GAP));
                for (ix, (pid, title)) in providers.iter().enumerate() {
                    let is_viewed = viewed_provider.as_deref() == Some(pid.as_str());
                    let (icon_path, tint) = provider_brand_icon(pid);
                    let fade: SharedString = format!("settings-cu-rail-{pid}").into();
                    let icon_color =
                        rail_mark_color(&fade, is_viewed, tint.unwrap_or(theme.text), theme);
                    let mark = if icon_path == icons::GLOBAL {
                        generic_provider_mark(icon_path, pid, is_viewed, icon_color, theme)
                    } else {
                        div().flex().items_center().justify_center().child(
                            icons::icon(icon_path)
                                .size(px(MODEL_RAIL_ICON))
                                .text_color(icon_color),
                        )
                    };
                    let selector = format!("settings-cu-provider-tab-{pid}");
                    let pick_pid = pid.clone();
                    col = col.child(
                        div()
                            .id(("settings-cu-provider-tab", ix))
                            .debug_selector(move || selector.clone())
                            .aria_label(title.to_string())
                            .size(px(MODEL_RAIL_ITEM))
                            .rounded(px(MODEL_RAIL_RADIUS))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .when(!is_viewed, |el| {
                                el.on_hover(motion::hover_listener(fade.clone()))
                            })
                            .on_click(cx.listener(move |page, _, _, cx| {
                                page.selected_provider = Some(pick_pid.clone());
                                page.model_scroll.set_offset(gpui::Point::default());
                                cx.notify();
                            }))
                            .child(mark),
                    );
                }
                div()
                    .flex_none()
                    .p(px(MODEL_RAIL_MARGIN))
                    .flex()
                    .flex_col()
                    .child(col)
                    .into_any_element()
            });

            let search_row = div()
                .flex_none()
                .h(px(46.0))
                .px(px(10.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    icons::icon(icons::MAGNIFER)
                        .size(px(14.0))
                        .flex_none()
                        .text_color(theme.text_muted.opacity(0.7)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.0))
                        .child(self.model_search.clone()),
                );

            let detail = group_detail(filtered.iter().map(|row| &row.model)).map(str::to_owned);
            let heading_text = model_list_heading(
                searching,
                false,
                viewed_provider.as_deref(),
                detail.as_deref(),
            )
            .or_else(|| searching.then(|| SharedString::from("Search")));
            let heading = heading_text
                .map(|name| div().px(px(6.0)).child(popover::menu_heading(theme, &name)));

            let list_children: Vec<AnyElement> = match &self.models {
                Loadable::Idle | Loadable::Loading => {
                    vec![empty_list_note(theme, "Loading models…")]
                }
                Loadable::Error(err) => {
                    vec![empty_list_note(
                        theme,
                        &format!("Couldn't load models: {err}"),
                    )]
                }
                Loadable::Ready(_) if filtered.is_empty() => vec![empty_list_note(
                    theme,
                    if searching {
                        "No models found"
                    } else {
                        "No models available — add a service in Settings → Providers"
                    },
                )],
                Loadable::Ready(_) => filtered
                    .into_iter()
                    .enumerate()
                    .map(|(ix, row)| {
                        let is_selected = dedicated_cfg.as_ref().is_some_and(|cfg| {
                            computer_use_model_matches(cfg, row.harness, &row.model.id)
                        });
                        let selector = format!("settings-cu-model-row-{ix}");
                        let harness = row.harness;
                        let model_id = row.model.id.clone();
                        let mut el = div()
                            .id(("settings-cu-model-row", ix))
                            .debug_selector(move || selector.clone())
                            .flex_none()
                            .h(px(40.0))
                            .px(px(11.0))
                            .rounded(px(9.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0));
                        if is_selected {
                            el = el
                                .bg(crate::kit::theme::card_selected_bg())
                                .shadow(crate::kit::theme::card_selected_shadows());
                        }
                        el = el
                            .when(can_edit, |el| {
                                el.cursor_pointer()
                                    .when(!is_selected, |el| el.hover(|s| s.bg(ink(0.05))))
                                    .on_click(cx.listener(move |page, _, _, cx| {
                                        page.pick_default_model(harness, model_id.clone(), cx);
                                    }))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(13.0))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .child(SharedString::from(row.model.label.clone())),
                                    )
                                    .when(searching, |el| {
                                        el.child(
                                            div()
                                                .flex_none()
                                                .text_size(px(11.5))
                                                .text_color(theme.text_muted.opacity(0.65))
                                                .child(row.provider_title.clone()),
                                        )
                                    }),
                            );
                        el.into_any_element()
                    })
                    .collect(),
            };

            let list_pane = div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .child(search_row)
                .children(heading)
                .child(
                    div().flex_1().min_h_0().py(px(4.0)).child(
                        div()
                            .id("settings-cu-model-scroll")
                            .size_full()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .px(px(6.0))
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .children(list_children),
                    ),
                );

            let top_area = div()
                .flex_none()
                .w_full()
                .h(px(MODEL_TOP_HEIGHT))
                .overflow_hidden()
                .flex()
                .flex_row()
                .items_stretch()
                .when(follow_selected, |el| el.opacity(0.45))
                .children(rail)
                .child(list_pane);

            // ── 2. Independent Liquid Glass Thinking slider block (zero dividers)
            let slider_disabled = follow_selected || !can_edit;
            let thinking_slider = render_thinking_slider(
                "settings-cu-thinking",
                &levels,
                active_effort,
                slider_disabled,
                &self.thinking_slider,
                theme,
                |page| &mut page.thinking_slider,
                ComputerUsePage::pick_default_reasoning,
                window,
                cx,
            );
            let thinking_block = thinking_slider.map(|el| {
                soft_inset_tray()
                    .id("settings-cu-thinking-block")
                    .debug_selector(|| "settings-cu-thinking-block".into())
                    .child(el)
            });

            // ── 3. Independent 3-column vertical icon tiles block (zero dividers)
            let follow_tile = cu_icon_tile(
                theme,
                "settings-cu-opt-follow-chat",
                icons::CHAT_ROUND_LINE,
                "Follow",
                follow_selected,
                !can_edit,
            )
            .id("settings-cu-opt-follow-chat")
            .debug_selector(|| "settings-cu-opt-follow-chat".into())
            .tooltip(cu_option_tooltip(
                CU_TOOLTIP_FOLLOW_CHAT_SETTINGS.0,
                CU_TOOLTIP_FOLLOW_CHAT_SETTINGS.1,
            ))
            .when(can_edit, |el| {
                el.on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|page, _, _, cx| {
                        cx.stop_propagation();
                        page.pick_default_follow_chat(cx);
                    }))
            });

            let bg_only_tile = cu_icon_tile(
                theme,
                "settings-cu-opt-background-only",
                icons::WINDOW_FRAME,
                "Bg only",
                bg_only,
                !can_edit,
            )
            .id("settings-cu-opt-background-only")
            .debug_selector(|| "settings-cu-opt-background-only".into())
            .tooltip(cu_option_tooltip(
                CU_TOOLTIP_BACKGROUND_ONLY.0,
                CU_TOOLTIP_BACKGROUND_ONLY.1,
            ))
            .when(can_edit, |el| {
                el.on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|page, _, _, cx| {
                        cx.stop_propagation();
                        page.toggle_default_background_only(cx);
                    }))
            });

            let cursor_tile = cu_icon_tile(
                theme,
                "settings-cu-opt-cursor",
                icons::TARGET,
                "Cursor",
                show_cursor,
                !can_edit,
            )
            .id("settings-cu-opt-cursor")
            .debug_selector(|| "settings-cu-opt-cursor".into())
            .tooltip(cu_option_tooltip(CU_TOOLTIP_CURSOR.0, CU_TOOLTIP_CURSOR.1))
            .when(can_edit, |el| {
                el.on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|page, _, _, cx| {
                        cx.stop_propagation();
                        page.toggle_default_show_cursor(cx);
                    }))
            });

            let options_block = div()
                .id("settings-cu-options-block")
                .debug_selector(|| "settings-cu-options-block".into())
                .flex_none()
                .mx(px(8.0))
                .mt(px(6.0))
                .flex()
                .flex_row()
                .gap(px(6.0))
                .child(follow_tile)
                .child(bg_only_tile)
                .child(cursor_tile);

            let menu_body = div()
                .id("computer-use-default-model-menu")
                .debug_selector(|| "computer-use-default-model-menu".into())
                .w_full()
                .pb(px(8.0))
                .flex()
                .flex_col()
                .child(top_area)
                .children(thinking_block)
                .child(options_block);

            let floating_card = popover::popover_card_flush(theme)
                .w(px(360.0))
                .track_focus(&self.model_picker_focus)
                .on_key_down(cx.listener(|page, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        page.close_model_picker(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .on_mouse_down_out(cx.listener(|page, _, window, cx| {
                    page.close_model_picker(window, cx);
                }))
                .flex()
                .flex_col()
                .child(menu_body)
                .into_any_element();

            popover::anchored_menu_below_end("settings-cu-model-menu-layer", floating_card, closing)
        });

        let trigger_wrap = div()
            .relative()
            .flex_none()
            .child(trigger)
            .when_some(menu_overlay, |el, overlay| el.child(overlay));

        let card = widgets::section_card(theme).mt(px(10.0)).child(
            widgets::card_row(theme, true)
                .child(widgets::row_tile(theme, icons::MONITOR))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(widgets::row_title(theme, "Model")),
                )
                .child(trigger_wrap),
        );

        div()
            .flex()
            .flex_col()
            .child(Self::section_header(theme, "Model", None))
            .child(card)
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
                              request_button_id: &'static str,
                              pane: ComputerUseSystemSettingsPane,
                              cx: &mut Context<Self>| {
            let needs_request = state == ComputerUsePermissionState::Denied;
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
                .when(needs_request, |row| {
                    row.child(
                        Self::ghost_button(theme, request_button_id, "Request", true)
                            .debug_selector(move || request_button_id.to_owned())
                            .text_color(theme.text)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .bg(ink(0.05))
                            .on_click(cx.listener(move |page, _, _, cx| {
                                page.request_tcc_permission(pane, cx);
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
                        "computer-use-request-screen-recording",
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
                        "computer-use-request-accessibility",
                        ComputerUseSystemSettingsPane::Accessibility,
                        cx,
                    )),
            )
            .into_any_element()
    }

    fn render_permission_confirm_dialog(
        &self,
        viewport: gpui::Size<gpui::Pixels>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pane = self.permission_confirm?;
        let (title, body) = match pane {
            ComputerUseSystemSettingsPane::ScreenRecording => (
                "Allow Screen Recording?",
                "macOS won't prompt again automatically for Screen Recording. Open System Settings → Privacy & Security → Screen & System Audio Recording to allow Cypher (if it's already listed from an earlier build, toggle it off and on).",
            ),
            ComputerUseSystemSettingsPane::Accessibility => (
                "Allow Accessibility?",
                "macOS didn't show a system prompt for Accessibility. Open System Settings → Privacy & Security → Accessibility to allow Cypher (if it's already listed from an earlier build, toggle it off and on).",
            ),
        };
        let card = popover::dialog_card(theme)
            .id("computer-use-permission-confirm-dialog")
            .debug_selector(|| "computer-use-permission-confirm-dialog".into())
            .role(gpui::Role::Dialog)
            .aria_label(title)
            .track_focus(&self.permission_confirm_focus)
            .on_mouse_down_out(cx.listener(|page, _, window, cx| {
                page.close_permission_confirm(window, cx);
            }))
            .on_key_down(cx.listener(|page, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    page.close_permission_confirm(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(popover::dialog_title(theme, title))
            .child(div().mt(px(6.0)).child(popover::dialog_body(theme, body)))
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        popover::btn_ghost(
                            theme,
                            "Cancel",
                            "computer-use-permission-confirm-cancel",
                        )
                        .id("computer-use-permission-confirm-cancel")
                        .debug_selector(|| "computer-use-permission-confirm-cancel".into())
                        .on_click(cx.listener(|page, _, window, cx| {
                            page.close_permission_confirm(window, cx);
                        })),
                    )
                    .child(
                        popover::btn_primary(theme, "Open System Settings")
                            .id("computer-use-permission-confirm-open")
                            .debug_selector(|| "computer-use-permission-confirm-open".into())
                            .on_click(cx.listener(move |page, _, window, cx| {
                                page.close_permission_confirm(window, cx);
                                page.open_system_settings(pane, cx);
                            })),
                    ),
            )
            .into_any_element();
        Some(popover::modal(
            "computer-use-permission-confirm-modal",
            viewport,
            card,
        ))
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
        // Returning from a macOS authorization prompt or System Settings
        // refreshes TCC indicators without requiring an extra click. Only fire
        // on an inactive -> active edge so the first frame after `new()` does
        // not duplicate the initial load.
        let active = window.is_window_active();
        if active && self.was_window_active == Some(false) && self.target.read(cx).is_local() {
            self.load(cx);
        }
        self.was_window_active = Some(active);

        if self.focus_permission_confirm {
            self.focus_permission_confirm = false;
            if self.permission_confirm.is_some() {
                self.permission_confirm_focus.focus(window, cx);
            }
        }

        let theme = Theme::of(cx).clone();
        let viewport = window.viewport_size();
        let permission_confirm_dialog = self.render_permission_confirm_dialog(viewport, &theme, cx);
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
                            .child(self.render_execution_model_section(
                                &loaded.settings,
                                &theme,
                                window,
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
            .track_focus(&self.page_focus)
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
            .when_some(permission_confirm_dialog, |el, dialog| el.child(dialog))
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
        requested_panes: Vec<ComputerUseSystemSettingsPane>,
        opened_panes: Vec<ComputerUseSystemSettingsPane>,
        prompt_outcomes: std::collections::HashMap<
            ComputerUseSystemSettingsPane,
            ComputerUsePermissionPromptOutcome,
        >,
        extra_codex_models: usize,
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
                requested_panes: Vec::new(),
                opened_panes: Vec::new(),
                prompt_outcomes: std::collections::HashMap::new(),
                extra_codex_models: 0,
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
                default_model: self.settings.default_model.clone(),
                background_only: self.settings.background_only,
                show_cursor: self.settings.show_cursor,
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
                    let prompt_only = params
                        .get("promptOnly")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    if prompt_only {
                        inner.requested_panes.push(pane);
                        let outcome = inner
                            .prompt_outcomes
                            .get(&pane)
                            .copied()
                            .unwrap_or(ComputerUsePermissionPromptOutcome::PromptShown);
                        RpcReply::value(&serde_json::json!({
                            "ok": true,
                            "outcome": outcome,
                        }))
                    } else {
                        inner.opened_panes.push(pane);
                        RpcReply::value(&serde_json::json!({ "ok": true }))
                    }
                }
                methods::STOP_DESKTOP_CONTROL => {
                    inner.stop_calls += 1;
                    let released = inner.active_lock.take().map(|h| h.chat_id);
                    RpcReply::value(&StopDesktopControlReply {
                        stopped: released.is_some(),
                        released_chat_id: released,
                    })
                }
                methods::LIST_HARNESSES => RpcReply::value(&vec![HarnessDescriptor {
                    id: HarnessId::Pi,
                    name: "Pi".into(),
                    supports_steering: true,
                    steering_mode: cypher_proto::SteeringMode::StepBoundary,
                    reasoning_levels: Vec::new(),
                    installed: true,
                    enabled: Some(true),
                }]),
                methods::LIST_MODELS => {
                    let harness = params
                        .get("harness")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let models = match harness {
                        "pi" => {
                            let mut list = vec![
                                Model {
                                    id: "openai-codex/gpt-6.1-terra".into(),
                                    label: "GPT-6.1 Terra".into(),
                                    description: None,
                                    group_detail: None,
                                    reasoning_levels: vec![
                                        ReasoningLevel::Minimal,
                                        ReasoningLevel::Low,
                                        ReasoningLevel::Medium,
                                        ReasoningLevel::High,
                                        ReasoningLevel::XHigh,
                                    ],
                                    options: Vec::new(),
                                },
                                Model {
                                    id: "claude-bridge/claude-haiku-5-5".into(),
                                    label: "Claude Haiku 5.5".into(),
                                    description: None,
                                    group_detail: None,
                                    reasoning_levels: Vec::new(),
                                    options: Vec::new(),
                                },
                            ];
                            for i in 0..inner.extra_codex_models {
                                list.push(Model {
                                    id: format!("openai-codex/gpt-6.1-extra-{i:02}"),
                                    label: format!("GPT-6.1 Extra {i:02}"),
                                    description: None,
                                    group_detail: None,
                                    reasoning_levels: vec![
                                        ReasoningLevel::Low,
                                        ReasoningLevel::High,
                                    ],
                                    options: Vec::new(),
                                });
                            }
                            list
                        }
                        "antigravity" => vec![Model {
                            id: "gemini-4-flash".into(),
                            label: "Gemini 4 Flash".into(),
                            description: None,
                            group_detail: Some("Google AI Ultra".into()),
                            reasoning_levels: vec![
                                ReasoningLevel::Low,
                                ReasoningLevel::Medium,
                                ReasoningLevel::High,
                                ReasoningLevel::Max,
                            ],
                            options: Vec::new(),
                        }],
                        _ => Vec::new(),
                    };
                    RpcReply::value(&models)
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

        // Reset restores defaults while preserving enabled state, default_model, and CU options.
        let mut enabled_custom = add_blocked_bundle_id(&settings, "com.example.Banking").unwrap();
        enabled_custom.enabled = true;
        enabled_custom.background_only = Some(true);
        enabled_custom.show_cursor = Some(false);
        enabled_custom.default_model = Some(ComputerUseModelChoice::new(
            Some(HarnessId::Pi),
            "openai-codex/gpt-6.1-terra",
            Some(ReasoningLevel::Low),
        ));
        let reset = reset_blocked_bundle_ids(&enabled_custom);
        assert!(reset.enabled);
        assert_eq!(reset.default_model, enabled_custom.default_model);
        assert_eq!(reset.background_only, Some(true));
        assert_eq!(reset.show_cursor, Some(false));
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

        // 2a. Single-button permissions UI: Denied rows show ONLY Request (no
        //     separate Open Settings button).
        assert!(
            visual
                .debug_bounds("computer-use-open-screen-recording")
                .is_none(),
            "separate Open Settings button must be removed"
        );
        assert!(
            visual
                .debug_bounds("computer-use-open-accessibility")
                .is_none(),
            "separate Open Settings button must be removed"
        );
        {
            let mut inner = stub.inner.lock().unwrap();
            inner.prompt_outcomes.insert(
                ComputerUseSystemSettingsPane::Accessibility,
                ComputerUsePermissionPromptOutcome::PromptShown,
            );
            inner.prompt_outcomes.insert(
                ComputerUseSystemSettingsPane::ScreenRecording,
                ComputerUsePermissionPromptOutcome::NeedsSystemSettings,
            );
        }

        // Accessibility returns `prompt_shown` -> no confirmation dialog and no openSystemSettings(false).
        let req_ax = visual
            .debug_bounds("computer-use-request-accessibility")
            .expect("Accessibility Request button");
        visual.simulate_click(req_ax.center(), Default::default());
        wait_until(&mut visual, |v| {
            stub.inner.lock().unwrap().requested_panes.len() == 1
                && page.read_with(v, |p, _| !p.refreshing)
        });
        assert!(
            visual
                .debug_bounds("computer-use-permission-confirm-dialog")
                .is_none(),
            "prompt_shown must not open a redundant confirmation dialog"
        );
        assert!(
            stub.inner.lock().unwrap().opened_panes.is_empty(),
            "prompt_shown must not launch System Settings"
        );

        // 2b. Screen Recording returns `needs_system_settings` -> opens Cypher
        //     confirmation dialog without immediately launching System Settings.
        let req_sr = visual
            .debug_bounds("computer-use-request-screen-recording")
            .expect("Screen Recording Request button");
        visual.simulate_click(req_sr.center(), Default::default());
        wait_until(&mut visual, |v| {
            v.debug_bounds("computer-use-permission-confirm-dialog")
                .is_some()
        });
        assert!(
            stub.inner.lock().unwrap().opened_panes.is_empty(),
            "needs_system_settings must wait for user confirmation before opening System Settings"
        );

        // Clicking Cancel closes the dialog without opening System Settings.
        let cancel_btn = visual
            .debug_bounds("computer-use-permission-confirm-cancel")
            .expect("Cancel button on confirmation dialog");
        visual.simulate_click(cancel_btn.center(), Default::default());
        wait_until(&mut visual, |v| {
            v.debug_bounds("computer-use-permission-confirm-dialog")
                .is_none()
        });
        assert!(
            stub.inner.lock().unwrap().opened_panes.is_empty(),
            "Cancel must not open System Settings"
        );

        // Clicking Request again -> confirming Open System Settings dispatches promptOnly: false.
        let req_sr_again = visual
            .debug_bounds("computer-use-request-screen-recording")
            .expect("Screen Recording Request button");
        visual.simulate_click(req_sr_again.center(), Default::default());
        wait_until(&mut visual, |v| {
            v.debug_bounds("computer-use-permission-confirm-open")
                .is_some()
        });
        let open_confirm_btn = visual
            .debug_bounds("computer-use-permission-confirm-open")
            .expect("Open System Settings button on confirmation dialog");
        visual.simulate_click(open_confirm_btn.center(), Default::default());
        wait_until(&mut visual, |v| {
            stub.inner.lock().unwrap().opened_panes.len() == 1
                && v.debug_bounds("computer-use-permission-confirm-dialog")
                    .is_none()
        });
        assert_eq!(
            stub.inner.lock().unwrap().opened_panes,
            vec![ComputerUseSystemSettingsPane::ScreenRecording]
        );
        assert_eq!(
            stub.inner.lock().unwrap().requested_panes,
            vec![
                ComputerUseSystemSettingsPane::Accessibility,
                ComputerUseSystemSettingsPane::ScreenRecording,
                ComputerUseSystemSettingsPane::ScreenRecording,
            ]
        );

        // 3. Grant TCC permissions externally and click Refresh:
        //    Granted rows show status pill only — ZERO buttons!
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
        assert!(
            visual
                .debug_bounds("computer-use-request-screen-recording")
                .is_none(),
            "Granted Screen Recording row must not show Request"
        );
        assert!(
            visual
                .debug_bounds("computer-use-request-accessibility")
                .is_none(),
            "Granted Accessibility row must not show Request"
        );
        assert!(
            visual
                .debug_bounds("computer-use-open-screen-recording")
                .is_none(),
            "Granted Screen Recording row must have zero buttons"
        );
        assert!(
            visual
                .debug_bounds("computer-use-open-accessibility")
                .is_none(),
            "Granted Accessibility row must have zero buttons"
        );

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
        assert!(
            visual
                .debug_bounds("computer-use-request-screen-recording")
                .is_none()
        );
        assert!(
            visual
                .debug_bounds("computer-use-open-screen-recording")
                .is_none()
        );
        page.update(&mut visual, |p, cx| {
            p.request_tcc_permission(ComputerUseSystemSettingsPane::ScreenRecording, cx);
            p.open_system_settings(ComputerUseSystemSettingsPane::Accessibility, cx);
        });
        visual.run_until_parked();
        assert_eq!(
            stub.inner.lock().unwrap().rpc_calls.len(),
            calls_before_remote,
            "Permission actions must never issue RPCs when a remote device is selected"
        );

        // Clicking "Switch to this device" returns to local target.
        let switch_btn = visual
            .debug_bounds("computer-use-switch-local")
            .expect("Switch to this device button");
        visual.simulate_click(switch_btn.center(), Default::default());
        wait_until(&mut visual, |v| target.read_with(v, |t, _| t.is_local()));
    }

    #[gpui::test]
    fn computer_use_page_unified_soft_inset_model_picker_slider_and_options(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let mut initial = ComputerUseStubState::local_ready_but_off();
        initial.settings.enabled = true;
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
        let window = cx.open_window(gpui::size(px(960.0), px(1800.0)), |_, cx| {
            ComputerUsePage::new(state.clone(), target.clone(), cx)
        });
        let page = window.root(cx).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);

        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                matches!(p.snapshot, Loadable::Ready(_)) && matches!(p.models, Loadable::Ready(_))
            })
        });

        // Initially collapsed: single clean Model trigger, zero separate effort row or Antigravity hint.
        assert!(
            visual
                .debug_bounds("computer-use-default-model-trigger")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("computer-use-default-effort-low")
                .is_none()
        );
        assert!(
            visual
                .debug_bounds("computer-use-default-antigravity-hint")
                .is_none()
        );

        // Open unified 360px floating frosted CU popover.
        let permissions_top_before = visual
            .debug_bounds("computer-use-tcc-screen-recording")
            .expect("permissions row before open")
            .top();
        let trigger = visual
            .debug_bounds("computer-use-default-model-trigger")
            .expect("default model trigger");
        visual.simulate_click(trigger.center(), Default::default());
        wait_until(&mut visual, |v| {
            v.debug_bounds("settings-cu-model-row-0").is_some()
        });
        let menu_bounds = visual
            .debug_bounds("computer-use-default-model-menu")
            .expect("floating 360px default model popover");
        let menu_width = f32::from(menu_bounds.size.width);
        assert!(
            (354.0..=362.0).contains(&menu_width),
            "Settings CU model popover must match 360px floating width (never stretched to 720px), got {menu_width}"
        );
        let permissions_top_after = visual
            .debug_bounds("computer-use-tcc-screen-recording")
            .expect("permissions row after open")
            .top();
        assert!(
            (f32::from(permissions_top_after) - f32::from(permissions_top_before)).abs() <= 0.5,
            "opening floating CU popover must not push down Settings cards below"
        );
        // Follow chat (`default_model: None`) must NOT render an empty Thinking tray.
        assert!(
            visual.debug_bounds("settings-cu-thinking-block").is_none(),
            "Follow chat must hide settings-cu-thinking-block instead of rendering an empty tray"
        );
        assert!(visual.debug_bounds("settings-cu-thinking-slider").is_none());
        let tile_follow = visual
            .debug_bounds("settings-cu-opt-follow-chat")
            .expect("Settings Follow tile");
        let tile_bg = visual
            .debug_bounds("settings-cu-opt-background-only")
            .expect("Settings Bg only tile");
        let tile_cursor = visual
            .debug_bounds("settings-cu-opt-cursor")
            .expect("Settings Cursor tile");
        for tile in [tile_follow, tile_bg, tile_cursor] {
            let tile_w = f32::from(tile.size.width);
            assert!(
                (106.0..=114.0).contains(&tile_w),
                "Settings CU icon tile width inside 360px popover must be ~110px, got {tile_w}"
            );
            assert!(
                (f32::from(tile.size.height) - 56.0).abs() <= 1.0,
                "Settings CU icon tile height must be ~56px, got {:?}",
                tile.size.height
            );
            assert!(
                (f32::from(tile.top()) - f32::from(tile_follow.top())).abs() <= 1.0,
                "all 3 Settings CU tiles must sit on one horizontal row"
            );
            assert!(
                (f32::from(tile.size.width) - f32::from(tile_follow.size.width)).abs() <= 1.5,
                "all 3 Settings CU tiles must be equal width: {:?} vs {:?}",
                tile.size.width,
                tile_follow.size.width
            );
        }
        let row0 = visual
            .debug_bounds("settings-cu-model-row-0")
            .expect("single-line model row 0");
        assert!(
            f32::from(row0.size.height) >= 39.0
                && (f32::from(row0.size.height) - 40.0).abs() <= 1.0,
            "Settings CU model rows must be spacious 40px rows, got {:?}",
            row0.size.height
        );

        // 1. Pick GPT-6.1 Terra (row 0, full 5-level ladder Minimal..XHigh) -> defaults to High
        //    and reveals the independent Thinking block strictly above the 3-col tile block.
        visual.simulate_click(row0.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.busy
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded)
                            if loaded.settings.default_model.as_ref().map(|m| (m.model.as_str(), m.reasoning))
                                == Some(("openai-codex/gpt-6.1-terra", Some(ReasoningLevel::High)))
                    )
            })
        });
        assert!(
            visual
                .debug_bounds("computer-use-default-model-menu")
                .is_some()
        );
        assert!(
            visual
                .debug_bounds("computer-use-default-antigravity-hint")
                .is_none()
        );
        let thinking_block = visual
            .debug_bounds("settings-cu-thinking-block")
            .expect("independent Settings CU Thinking block");
        let options_block = visual
            .debug_bounds("settings-cu-options-block")
            .expect("independent Settings CU options tile block");
        assert!(
            options_block.top() > thinking_block.bottom(),
            "Settings CU options block must sit strictly below Thinking block without overlap"
        );
        assert!(visual.debug_bounds("settings-cu-thinking-slider").is_some());
        assert!(
            visual.debug_bounds("settings-cu-thinking-high").is_some(),
            "High tick must be offered without Medium cap"
        );
        assert!(
            visual.debug_bounds("settings-cu-thinking-xhigh").is_some(),
            "XHigh tick must be offered without Medium cap"
        );

        // 2. Drag Thinking slider to right edge -> persists reasoning=XHigh (above Medium)!
        let track = visual
            .debug_bounds("settings-cu-thinking-track")
            .expect("Settings Thinking slider track");
        let left_pt = gpui::point(track.left() + px(10.0), track.center().y);
        let right_pt = gpui::point(track.right() - px(4.0), track.center().y);
        visual.simulate_mouse_down(left_pt, gpui::MouseButton::Left, Default::default());
        visual.simulate_mouse_move(right_pt, Some(gpui::MouseButton::Left), Default::default());
        visual.simulate_mouse_up(right_pt, gpui::MouseButton::Left, Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.busy
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded)
                            if loaded.settings.default_model.as_ref().and_then(|m| m.reasoning)
                                == Some(ReasoningLevel::XHigh)
                    )
            })
        });

        // 3. Toggle Background only & Cursor option pills -> persist & propagate into status!
        let bg_btn = visual
            .debug_bounds("settings-cu-opt-background-only")
            .expect("Background only option");
        visual.simulate_click(bg_btn.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.busy
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded) if loaded.settings.background_only == Some(true)
                    )
            })
        });
        let cursor_btn = visual
            .debug_bounds("settings-cu-opt-cursor")
            .expect("Cursor option");
        visual.simulate_click(cursor_btn.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.busy
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded) if loaded.settings.show_cursor == Some(false)
                    )
            })
        });

        // 4. Switch provider via left icon rail to Antigravity, select Gemini 4 Flash (Low..Max)
        //    -> ZERO hint, defaults to High, and clicking Max tick persists Max!
        let agy_tab = visual
            .debug_bounds("settings-cu-provider-tab-antigravity")
            .expect("antigravity rail icon");
        visual.simulate_click(agy_tab.center(), Default::default());
        wait_until(&mut visual, |v| {
            v.debug_bounds("settings-cu-model-row-0").is_some()
        });
        let agy_row = visual
            .debug_bounds("settings-cu-model-row-0")
            .expect("antigravity model row");
        visual.simulate_click(agy_row.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.busy
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded)
                            if loaded.settings.default_model.as_ref().map(|m| (m.model.as_str(), m.reasoning))
                                == Some(("gemini-4-flash", Some(ReasoningLevel::High)))
                    )
            })
        });
        let max_tick = visual
            .debug_bounds("settings-cu-thinking-max")
            .expect("Max tick on Settings CU slider");
        visual.simulate_click(max_tick.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.busy
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded)
                            if loaded.settings.default_model.as_ref().and_then(|m| m.reasoning)
                                == Some(ReasoningLevel::Max)
                    )
            })
        });
        assert!(
            visual
                .debug_bounds("computer-use-default-antigravity-hint")
                .is_none(),
            "Antigravity hint must remain completely removed"
        );
        assert_eq!(
            state.read_with(&visual, |s, _| {
                let c = s.computer_use.as_ref().unwrap();
                (c.default_model.clone(), c.background_only, c.show_cursor)
            }),
            (
                Some(ComputerUseModelChoice::new(
                    Some(HarnessId::Antigravity),
                    "gemini-4-flash",
                    Some(ReasoningLevel::Max),
                )),
                Some(true),
                Some(false),
            )
        );

        // 4b. Pick a ladder-less model (Claude Haiku 5.5) -> persists reasoning=None and hides empty Thinking tray!
        let claude_tab = visual
            .debug_bounds("settings-cu-provider-tab-claude-bridge")
            .expect("claude-bridge rail icon");
        visual.simulate_click(claude_tab.center(), Default::default());
        wait_until(&mut visual, |v| {
            v.debug_bounds("settings-cu-model-row-0").is_some()
        });
        let haiku_row = visual
            .debug_bounds("settings-cu-model-row-0")
            .expect("Claude Haiku row");
        visual.simulate_click(haiku_row.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.busy
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded)
                            if loaded.settings.default_model.as_ref().map(|m| (m.model.as_str(), m.reasoning))
                                == Some(("claude-bridge/claude-haiku-5-5", None))
                    )
            })
        });
        assert!(
            visual.debug_bounds("settings-cu-thinking-block").is_none(),
            "ladder-less model must not render an empty Settings CU Thinking tray"
        );

        // 5. Click Follow chat -> clears default_model while preserving background_only & show_cursor!
        let follow = visual
            .debug_bounds("settings-cu-opt-follow-chat")
            .expect("Follow chat pill");
        visual.simulate_click(follow.center(), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                !p.busy
                    && matches!(
                        &p.snapshot,
                        Loadable::Ready(loaded)
                            if loaded.settings.default_model.is_none()
                                && loaded.settings.background_only == Some(true)
                                && loaded.settings.show_cursor == Some(false)
                    )
            })
        });
        assert!(visual.debug_bounds("settings-cu-thinking-block").is_none());
        assert!(
            visual
                .debug_bounds("computer-use-default-antigravity-hint")
                .is_none()
        );

        // 6. Clicking outside closes the floating popover cleanly (`on_mouse_down_out`).
        visual.simulate_click(gpui::point(px(12.0), px(12.0)), Default::default());
        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| !p.model_picker.is_open())
        });
    }

    #[gpui::test]
    fn computer_use_page_popover_keeps_40px_rows_with_many_models_and_closes_on_remote_switch(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let mut initial = ComputerUseStubState::local_ready_but_off();
        initial.settings.enabled = true;
        // 1 base openai-codex model + 12 extra = 13 models (> 276px viewport).
        initial.extra_codex_models = 12;
        let stub = ComputerUseStub::new(initial);
        let engine = {
            let _guard = rt.enter();
            crate::state::EngineHandle::for_service(stub.clone())
        };

        let (state, target) = cx.update(|cx| {
            gpui_tokio::init(cx);
            cx.set_reduce_motion(true);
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
        let window = cx.open_window(gpui::size(px(960.0), px(1200.0)), |_, cx| {
            ComputerUsePage::new(state.clone(), target.clone(), cx)
        });
        let page = window.root(cx).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);

        wait_until(&mut visual, |v| {
            page.read_with(v, |p, _| {
                matches!(p.snapshot, Loadable::Ready(_)) && matches!(p.models, Loadable::Ready(_))
            })
        });

        let trigger = visual
            .debug_bounds("computer-use-default-model-trigger")
            .expect("default model trigger");
        visual.simulate_click(trigger.center(), Default::default());
        wait_until(&mut visual, |v| {
            v.debug_bounds("settings-cu-model-row-0").is_some()
        });

        let menu = visual
            .debug_bounds("computer-use-default-model-menu")
            .expect("360px popover");
        let width = f32::from(menu.size.width);
        assert!(
            (354.0..=362.0).contains(&width),
            "popover width must stay ~360px, got {width}"
        );

        const SETTINGS_CU_ROW_SELECTORS: [&str; 13] = [
            "settings-cu-model-row-0",
            "settings-cu-model-row-1",
            "settings-cu-model-row-2",
            "settings-cu-model-row-3",
            "settings-cu-model-row-4",
            "settings-cu-model-row-5",
            "settings-cu-model-row-6",
            "settings-cu-model-row-7",
            "settings-cu-model-row-8",
            "settings-cu-model-row-9",
            "settings-cu-model-row-10",
            "settings-cu-model-row-11",
            "settings-cu-model-row-12",
        ];
        let mut checked_rows = 0usize;
        for sel in SETTINGS_CU_ROW_SELECTORS {
            if let Some(bounds) = visual.debug_bounds(sel) {
                let h = f32::from(bounds.size.height);
                assert!(
                    (39.0..=41.0).contains(&h),
                    "Settings {sel} must stay 40px tall (flex_none) with 13 models, got {h}"
                );
                checked_rows += 1;
            }
        }
        assert!(
            checked_rows >= 10,
            "expected >= 10 laid-out Settings CU model rows, checked {checked_rows}"
        );

        // Switching to a remote device closes the popover and clears any modal with ZERO RPCs.
        let calls_before = stub.inner.lock().unwrap().rpc_calls.len();
        target.update(&mut visual, |t, cx| {
            t.select(Some("remote-linux".into()), cx).unwrap();
        });
        wait_until(&mut visual, |v| {
            v.debug_bounds("computer-use-switch-local").is_some()
        });
        assert!(
            page.read_with(&visual, |p, _| !p.model_picker.is_open()
                && p.model_picker.get().is_none()
                && p.permission_confirm.is_none()),
            "switching to remote device must close model popover and clear permission modal"
        );
        assert!(
            visual
                .debug_bounds("computer-use-default-model-menu")
                .is_none(),
            "model popover must unmount when switching to remote device"
        );
        assert_eq!(
            stub.inner.lock().unwrap().rpc_calls.len(),
            calls_before,
            "switching to remote device must issue zero extra RPCs"
        );
    }
}
