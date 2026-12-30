//! Standalone per-session Computer Use pill & popover (Model Plan A):
//! - Default execution model lives in `Settings → Computer Use` (`ComputerUseSettings::default_model`);
//! - Normal `HarnessModelPicker` stays pure with zero Computer Use chrome;
//! - A compact neutral standalone monitor pill (`PickerKind::ComputerUse`) appears
//!   beside the model chip ONLY once a session has invoked a Computer Use tool,
//!   currently holds the active desktop lock, or has an explicit per-session override.

use cypher_proto::ComputerUseModelChoice;

use super::render::{
    MODEL_RAIL_CARD_RADIUS, MODEL_RAIL_GAP, MODEL_RAIL_ICON, MODEL_RAIL_ITEM, MODEL_RAIL_MARGIN,
    MODEL_RAIL_PAD, MODEL_RAIL_RADIUS, MODEL_RAIL_WIDTH, empty_list_note, generic_provider_mark,
    rail_mark_color,
};
use super::*;

/// Fixed height of the compact effort bar inside the Computer Use popover.
const CU_EFFORT_BAR_HEIGHT: f32 = 40.0;

/// Bounded height of the scrollable cross-harness model picker body inside the
/// standalone Computer Use session popover.
const CU_BODY_HEIGHT: f32 = 204.0;

/// Neutral muted helper line shown when a dedicated Computer Use model's
/// effective harness is `HarnessId::Antigravity`.
pub(crate) const CU_ANTIGRAVITY_HINT_TEXT: &str =
    "Antigravity reads screenshots via a second step; Pi or Claude models run faster inline.";

/// Resolve the effective sub-runner [`HarnessId`] for an enabled dedicated
/// Computer Use configuration, mirroring `cypher_engine::computer_use::runner`.
pub(crate) fn effective_dedicated_cu_harness(
    parent_harness: Option<HarnessId>,
    cu: &ChatComputerUseConfig,
) -> Option<HarnessId> {
    if !cu.enabled {
        return None;
    }
    let model_id = cu.dedicated_model()?;
    match cu.harness {
        Some(HarnessId::Pi) => {
            if cypher_proto::claude_subscription_model(model_id)
                .is_some_and(|bare| !bare.is_empty())
            {
                Some(HarnessId::ClaudeCode)
            } else {
                Some(HarnessId::Pi)
            }
        }
        Some(harness) => Some(harness),
        None => {
            if cypher_proto::claude_subscription_model(model_id)
                .is_some_and(|bare| !bare.is_empty())
            {
                Some(HarnessId::ClaudeCode)
            } else if model_id
                .strip_prefix("antigravity/")
                .is_some_and(|bare| !bare.is_empty())
            {
                Some(HarnessId::Antigravity)
            } else {
                Some(parent_harness.unwrap_or(HarnessId::Pi))
            }
        }
    }
}

/// Whether a loaded session transcript contains any Computer Use tool call
/// (`desktop_windows`, `desktop_inspect_ui`, `desktop_screenshot`, `desktop_act`, `desktop_run`).
pub fn transcript_used_computer_use(transcript: &[cypher_doc::SessionMessageEntry]) -> bool {
    transcript.iter().any(|entry| {
        entry.parts.iter().any(|part| match part {
            cypher_doc::MessagePart::Tool { call, .. } => {
                cypher_proto::view::desktop_tool_kind(call).is_some()
            }
            _ => false,
        })
    })
}

impl Pickers {
    /// Whether this chat or new-session canvas is eligible for local Computer Use:
    /// - Not an ephemeral Side Chat fork;
    /// - Local macOS 14+ desktop host (non-headless) with global Computer Use enabled;
    /// - Target device is this local device (never a remote device);
    /// - Normal interactive chat (not a bot, child subagent, memory pass, or
    ///   workspace-started session).
    pub fn computer_use_eligible(&self, cx: &App) -> bool {
        if self.side_chat {
            return false;
        }
        let state = self.state.read(cx);
        let Some(status) = state.computer_use.as_ref() else {
            return false;
        };
        if !(status.eligible
            && status.platform_supported
            && status.desktop_host_active
            && status.enabled)
        {
            return false;
        }
        if let Some(chat) = state.selected_chat_row() {
            if chat.bot.is_some()
                || chat.child.is_some()
                || chat.memory.is_some()
                || chat.started_by.is_some()
            {
                return false;
            }
            return match state.local_device_id.as_deref() {
                Some(local) => chat.device_id == local,
                None => false,
            };
        }
        let target = state.effective_device_id();
        match (state.local_device_id.as_deref(), target.as_deref()) {
            (Some(local), Some(target)) => target == local,
            (Some(_), None) | (None, None) => true,
            (None, Some(_)) => false,
        }
    }

    /// Whether the currently selected chat holds the device's active desktop control lock.
    pub fn computer_use_holds_active_lock(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        let Some(chat_id) = state.selected_chat.as_deref() else {
            return false;
        };
        state
            .computer_use
            .as_ref()
            .and_then(|s| s.active_lock.as_ref())
            .is_some_and(|holder| holder.chat_id == chat_id)
    }

    /// Whether the currently selected chat has used Computer Use, currently
    /// holds the active desktop lock, or carries an explicit per-session
    /// `ChatConfig.computer_use` override. Always `false` on the new-session canvas.
    pub fn computer_use_session_active_or_used(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        let Some(chat_id) = state.selected_chat.as_deref() else {
            return false;
        };
        let has_override = state
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
            .and_then(|c| c.computer_use.as_ref())
            .is_some();
        if has_override {
            return true;
        }
        let holds_lock = state
            .computer_use
            .as_ref()
            .and_then(|s| s.active_lock.as_ref())
            .is_some_and(|holder| holder.chat_id == chat_id);
        if holds_lock {
            return true;
        }
        transcript_used_computer_use(&state.transcript)
    }

    /// Whether the standalone Computer Use monitor pill renders beside the model
    /// chip in the composer right cluster.
    pub fn computer_use_pill_visible(&self, cx: &App) -> bool {
        self.computer_use_eligible(cx) && self.computer_use_session_active_or_used(cx)
    }

    /// Host-local default dedicated model configured in `Settings → Computer Use`
    /// (`None` = Follow chat model).
    pub fn host_default_computer_use(&self, cx: &App) -> Option<ComputerUseModelChoice> {
        self.state
            .read(cx)
            .computer_use
            .as_ref()
            .and_then(|s| s.default_model.clone())
            .and_then(|m| m.normalized())
    }

    /// Raw persisted per-session `ChatComputerUseConfig` override (`None` = inherit
    /// host default from `Settings → Computer Use`). New sessions always default
    /// to `None` so they inherit the host default rather than copying a sticky
    /// per-session override.
    pub fn effective_computer_use_raw(&self, cx: &App) -> Option<ChatComputerUseConfig> {
        let state = self.state.read(cx);
        let chat = state.selected_chat_row()?;
        chat.config.as_ref().and_then(|c| c.computer_use.clone())
    }

    /// Effective Computer Use configuration for the current session: explicit
    /// per-session override if set, else host-local default from
    /// `Settings → Computer Use`, else enabled Follow chat.
    pub fn effective_computer_use(&self, cx: &App) -> ChatComputerUseConfig {
        if let Some(override_cfg) = self.effective_computer_use_raw(cx) {
            return override_cfg;
        }
        if let Some(host_default) = self.host_default_computer_use(cx) {
            return host_default.to_chat_config();
        }
        ChatComputerUseConfig::follow_chat()
    }

    /// Resolve a display label for a dedicated Computer Use model id across
    /// all ready harness catalogs and cached labels.
    fn lookup_cu_model_label<'a>(&'a self, id: &str) -> Option<&'a str> {
        for slot in self.models.values() {
            if let Some(models) = slot.ready() {
                if let Some(model) = models.iter().find(|m| m.id == id) {
                    return Some(model.label.as_str());
                }
                if let Some(bare) = cypher_proto::claude_subscription_model(id)
                    && let Some(model) = models.iter().find(|m| m.id == bare)
                {
                    return Some(model.label.as_str());
                }
                if let Some(bare) = id.strip_prefix("antigravity/")
                    && let Some(model) = models.iter().find(|m| m.id == bare)
                {
                    return Some(model.label.as_str());
                }
                // Match bare Claude id against Pi's `claude-bridge/<id>` row.
                if let Some(model) = models
                    .iter()
                    .find(|m| cypher_proto::claude_subscription_model(&m.id) == Some(id))
                {
                    return Some(model.label.as_str());
                }
            }
        }
        self.defaults.label_for(id)
    }

    /// Concise summary of the host default configured in `Settings → Computer Use`.
    pub fn host_default_computer_use_summary(&self, cx: &App) -> String {
        let host = self.host_default_computer_use(cx);
        computer_use_default_summary(host.as_ref(), |id| self.lookup_cu_model_label(id))
    }

    /// Tooltip text for the standalone Computer Use monitor pill (`None` when hidden).
    pub fn computer_use_tooltip(&self, cx: &App) -> Option<String> {
        if !self.computer_use_pill_visible(cx) {
            return None;
        }
        let raw = self.effective_computer_use_raw(cx);
        let host = self.host_default_computer_use(cx);
        Some(computer_use_pill_tooltip(raw.as_ref(), host.as_ref(), |id| {
            self.lookup_cu_model_label(id)
        }))
    }

    /// Whether the Computer Use popover should display the neutral Antigravity
    /// speed note (when an enabled per-session dedicated override resolves to
    /// `HarnessId::Antigravity`).
    pub(super) fn computer_use_antigravity_hint_visible(&self, cx: &App) -> bool {
        let Some(raw) = self.effective_computer_use_raw(cx) else {
            return false;
        };
        effective_dedicated_cu_harness(self.effective_harness(cx), &raw)
            == Some(HarnessId::Antigravity)
    }

    /// Every harness configured on this local host that can back a dedicated
    /// cross-harness Computer Use sub-runner (never restricted by the parent
    /// chat's locked harness).
    pub(super) fn cu_listed_descriptors(&self, cx: &App) -> Vec<HarnessDescriptor> {
        let mut descriptors = match self.harnesses.ready() {
            Some(list) => offered_harnesses(list),
            None => Vec::new(),
        };
        if self.agy_offered() && !descriptors.iter().any(|d| d.id == HarnessId::Antigravity) {
            descriptors.push(antigravity_descriptor());
        }
        let cu = self.effective_computer_use(cx);
        if let Some(cu_harness) = cu.harness
            && !descriptors.iter().any(|d| d.id == cu_harness)
            && !(cu_harness == HarnessId::ClaudeCode
                && descriptors.iter().any(|d| d.id == HarnessId::Pi))
            && let Some(list) = self.harnesses.ready()
        {
            if let Some(desc) = list.iter().find(|d| d.id == cu_harness) {
                descriptors.push(desc.clone());
            } else if cu_harness == HarnessId::ClaudeCode
                && self
                    .models
                    .get(&HarnessId::ClaudeCode)
                    .and_then(|slot| slot.ready())
                    .is_some_and(|rows| !rows.is_empty())
            {
                descriptors.push(claude_chat_descriptor());
            }
        }
        descriptors
    }

    /// Provider tabs shown on the Computer Use popover's left rail across all
    /// configured harnesses.
    pub(super) fn cu_provider_tabs(&self, cx: &App) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut tabs = Vec::new();
        for descriptor in &self.cu_listed_descriptors(cx) {
            let Some(models) = self.models.get(&descriptor.id).and_then(|l| l.ready()) else {
                if descriptor.id == HarnessId::Mock && seen.insert("mock".into()) {
                    tabs.push("mock".into());
                }
                continue;
            };
            for model in models {
                let id = model_provider_id(descriptor.id, &model.id);
                if seen.insert(id.clone()) {
                    tabs.push(id);
                }
            }
        }
        tabs
    }

    /// Provider id corresponding to the currently selected dedicated session
    /// override model (falling back to host default), if any.
    pub(super) fn cu_dedicated_provider(&self, cx: &App) -> Option<String> {
        let cu = self.effective_computer_use(cx);
        let model_id = cu.dedicated_model()?;
        for descriptor in &self.cu_listed_descriptors(cx) {
            if let Some(models) = self.models.get(&descriptor.id).and_then(|l| l.ready())
                && let Some(found) = models
                    .iter()
                    .find(|m| computer_use_model_matches(&cu, descriptor.id, &m.id))
            {
                return Some(model_provider_id(descriptor.id, &found.id));
            }
        }
        let harness = cu.harness.unwrap_or_else(|| {
            if cypher_proto::claude_subscription_model(model_id).is_some() {
                HarnessId::Pi
            } else if model_id.starts_with("antigravity/") {
                HarnessId::Antigravity
            } else {
                self.effective_harness(cx).unwrap_or(HarnessId::Pi)
            }
        });
        Some(model_provider_id(harness, model_id))
    }

    /// Which provider tab the Computer Use popover is currently displaying.
    pub(super) fn cu_viewed_provider(&self, cx: &App) -> Option<String> {
        let tabs = self.cu_provider_tabs(cx);
        if let Some(id) = self.cu_selected_provider.as_ref()
            && tabs.contains(id)
        {
            return Some(id.clone());
        }
        if let Some(id) = self.cu_dedicated_provider(cx)
            && tabs.contains(&id)
        {
            return Some(id);
        }
        if let Some(id) = self.viewed_provider(cx)
            && tabs.contains(&id)
        {
            return Some(id);
        }
        tabs.into_iter().next()
    }

    /// Visible model rows in the Computer Use popover (search spans every
    /// configured harness; rail selects Favorites or one provider).
    pub(super) fn cu_visible_model_rows(&self, cx: &App) -> Vec<ModelRowData> {
        let descriptors = self.cu_listed_descriptors(cx);
        let make_row = |descriptor: &HarnessDescriptor, model: &Model| {
            let provider_id = model_provider_id(descriptor.id, &model.id);
            ModelRowData {
                harness: descriptor.id,
                provider_title: provider_display_name(&provider_id),
                provider_id,
                model: model.clone(),
            }
        };
        let query = self.search.read(cx).text().trim().to_string();
        if !query.is_empty() {
            let mut ranked: Vec<(usize, usize, usize, ModelRowData)> = Vec::new();
            let mut input_ix = 0usize;
            for descriptor in &descriptors {
                let Some(models) = self.models.get(&descriptor.id).and_then(|l| l.ready()) else {
                    continue;
                };
                for model in models {
                    let provider =
                        provider_display_name(&model_provider_id(descriptor.id, &model.id));
                    let by_label = popover::match_rank(&query, &model.label);
                    let by_provider =
                        popover::match_rank(&query, &format!("{provider} {}", model.label))
                            .map(|rank| rank + 2);
                    if let Some(rank) = by_label.into_iter().chain(by_provider).min() {
                        let not_fast = !is_fast_computer_use_model(model);
                        ranked.push((
                            rank,
                            not_fast as usize,
                            input_ix,
                            make_row(descriptor, model),
                        ));
                    }
                    input_ix += 1;
                }
            }
            ranked.sort_by_key(|(rank, not_fast, ix, _)| (*rank, *not_fast, *ix));
            return ranked.into_iter().map(|(_, _, _, row)| row).collect();
        }
        match self.cu_model_rail {
            ModelRail::Favorites => {
                let mut rows = Vec::new();
                for descriptor in &descriptors {
                    let Some(models) = self.models.get(&descriptor.id).and_then(|l| l.ready())
                    else {
                        continue;
                    };
                    for model in models {
                        if self.defaults.is_favorite(descriptor.id, &model.id) {
                            rows.push(make_row(descriptor, model));
                        }
                    }
                }
                rows
            }
            ModelRail::Provider => {
                let viewed = self.cu_viewed_provider(cx);
                let (mut starred, mut rest) = (Vec::new(), Vec::new());
                for descriptor in &descriptors {
                    let Some(models) = self.models.get(&descriptor.id).and_then(|l| l.ready())
                    else {
                        continue;
                    };
                    for model in models {
                        if Some(model_provider_id(descriptor.id, &model.id).as_str())
                            == viewed.as_deref()
                        {
                            if self.defaults.is_favorite(descriptor.id, &model.id) {
                                starred.push(make_row(descriptor, model));
                            } else {
                                rest.push(make_row(descriptor, model));
                            }
                        }
                    }
                }
                starred.into_iter().chain(rest).collect()
            }
        }
    }

    pub(super) fn cu_selected_model_index(&self, cx: &App) -> usize {
        let Some(raw) = self.effective_computer_use_raw(cx) else {
            return NO_ACTIVE_ROW;
        };
        if !raw.is_dedicated_model() {
            return NO_ACTIVE_ROW;
        }
        self.cu_visible_model_rows(cx)
            .iter()
            .position(|row| computer_use_model_matches(&raw, row.harness, &row.model.id))
            .unwrap_or(NO_ACTIVE_ROW)
    }

    pub(super) fn cu_activate_model_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.cu_visible_model_rows(cx).into_iter().nth(ix) else {
            return;
        };
        self.pick_computer_use_model(row.harness, row.model.id, cx);
    }

    // -----------------------------------------------------------------------
    // Mutations (strictly per-session on existing chats; never ComposerDefaults)
    // -----------------------------------------------------------------------

    /// Persist a per-session Computer Use selection change on the selected chat:
    /// optimistic row stamp + `Mutate setChatConfig` (which retires any parked
    /// runtime) without altering the chat's harness/model/reasoning/sandbox.
    fn write_computer_use(&mut self, next: Option<ChatComputerUseConfig>, cx: &mut Context<Self>) {
        let Some(chat_id) = self.state.read(cx).selected_chat.clone() else {
            return;
        };
        let Some(mut config) = self
            .state
            .read(cx)
            .selected_chat_row()
            .and_then(|c| c.config.clone())
            .or_else(|| self.resolved(cx).chat_config())
        else {
            return;
        };
        config.computer_use = next.map(normalize_computer_use_config);
        self.state.update(cx, |state, cx| {
            state.set_chat_config_optimistic(&chat_id, config.clone(), cx);
        });
        if !self.side_chat
            && let Some(engine) = self.engine(cx)
        {
            self.mutate_task = Some(cx.spawn(async move |_, _| {
                let params = serde_json::json!({
                    "op": "setChatConfig",
                    "chatId": chat_id,
                    "config": config,
                });
                if let Err(err) = engine.client().call(methods::MUTATE, params).await {
                    tracing::warn!(error = %err, "setChatConfig (computerUse) failed");
                }
            }));
        }
        cx.notify();
    }

    pub(super) fn toggle_computer_use_enabled(&mut self, cx: &mut Context<Self>) {
        if !self.computer_use_eligible(cx) {
            return;
        }
        let currently_enabled = self.effective_computer_use(cx).enabled;
        if currently_enabled {
            self.write_computer_use(Some(ChatComputerUseConfig::disabled()), cx);
        } else {
            // Re-enabling returns cleanly to host default (`Settings → Computer Use`).
            self.write_computer_use(None, cx);
        }
    }

    pub(super) fn pick_computer_use_default(&mut self, cx: &mut Context<Self>) {
        if !self.computer_use_eligible(cx) {
            return;
        }
        self.active = NO_ACTIVE_ROW;
        self.write_computer_use(None, cx);
    }

    pub(super) fn pick_computer_use_follow_chat(&mut self, cx: &mut Context<Self>) {
        if !self.computer_use_eligible(cx) {
            return;
        }
        self.active = NO_ACTIVE_ROW;
        self.write_computer_use(Some(ChatComputerUseConfig::follow_chat()), cx);
    }

    pub(super) fn pick_computer_use_model(
        &mut self,
        harness: HarnessId,
        model_id: String,
        cx: &mut Context<Self>,
    ) {
        if !self.computer_use_eligible(cx) {
            return;
        }
        let current = self.effective_computer_use(cx);
        let reasoning = current
            .reasoning
            .filter(|level| COMPUTER_USE_REASONING_LEVELS.contains(level))
            .unwrap_or(ReasoningLevel::Low);
        if let Some(label) = self
            .models
            .get(&harness)
            .and_then(|slot| slot.ready())
            .and_then(|models| models.iter().find(|m| m.id == model_id))
            .map(|m| m.label.clone())
            && self.defaults.label_for(&model_id) != Some(label.as_str())
        {
            self.update_defaults(|defaults| {
                defaults.remember_labels(std::iter::once((model_id.as_str(), label.as_str())));
            });
        }
        self.cu_selected_provider = Some(model_provider_id(harness, &model_id));
        let next = ChatComputerUseConfig::dedicated(Some(harness), model_id, Some(reasoning));
        self.write_computer_use(Some(next), cx);
    }

    pub(super) fn pick_computer_use_reasoning(
        &mut self,
        level: ReasoningLevel,
        cx: &mut Context<Self>,
    ) {
        if !self.computer_use_eligible(cx) {
            return;
        }
        let Some(mut raw) = self.effective_computer_use_raw(cx) else {
            return;
        };
        if !raw.is_dedicated_model() {
            return;
        }
        raw.reasoning = Some(level);
        self.write_computer_use(Some(raw), cx);
    }

    fn stop_computer_use_lock(&mut self, cx: &mut Context<Self>) {
        let Some(chat_id) = self.state.read(cx).selected_chat.clone() else {
            return;
        };
        let task = self
            .state
            .update(cx, |s, cx| s.stop_desktop_control(Some(chat_id), cx));
        cx.spawn(async move |this, cx| {
            let _ = task.await;
            let _ = this.update(cx, |pickers, cx| {
                let root = pickers
                    .state
                    .read(cx)
                    .parent()
                    .unwrap_or_else(|| pickers.state.clone());
                root.update(cx, |s, cx| s.refresh_computer_use(cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_cu_provider(&mut self, provider: String, cx: &mut Context<Self>) {
        self.cu_model_rail = ModelRail::Provider;
        self.cu_selected_provider = Some(provider);
        self.cu_model_scroll.set_offset(gpui::Point::default());
        self.active = self.cu_selected_model_index(cx);
        if self.active != NO_ACTIVE_ROW {
            self.cu_model_scroll.scroll_to_item(self.active);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Rendering: standalone per-session Computer Use popover
    // -----------------------------------------------------------------------

    pub(super) fn render_computer_use_popover(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let raw = self.effective_computer_use_raw(cx);
        let effective = self.effective_computer_use(cx);
        let enabled = effective.enabled;
        let holds_lock = self.computer_use_holds_active_lock(cx);

        let using_default = enabled && raw.is_none();
        let explicit_follow = enabled
            && raw
                .as_ref()
                .is_some_and(|c| c.enabled && c.dedicated_model().is_none());
        let dedicated_override = raw.as_ref().filter(|c| c.is_dedicated_model());
        let dedicated_active = dedicated_override.is_some();
        let active_effort = dedicated_override
            .and_then(|c| c.reasoning)
            .unwrap_or(ReasoningLevel::Low);
        let default_summary: SharedString = self.host_default_computer_use_summary(cx).into();

        let query = self.search.read(cx).text().trim().to_string();
        let searching = !query.is_empty();
        let favorites_view = !searching && self.cu_model_rail == ModelRail::Favorites;
        let provider_tabs = self.cu_provider_tabs(cx);
        let viewed_provider = self.cu_viewed_provider(cx);
        let rows = self.cu_visible_model_rows(cx);
        let active = self.active;
        let cu_scroll = self.cu_model_scroll.clone();

        // ── 1. Header: Monitor icon + "Computer Use" + session enable toggle
        let header = div()
            .flex_none()
            .w_full()
            .h(px(40.0))
            .px(px(10.0))
            .border_b_1()
            .border_color(crate::kit::theme::hairline(0.08))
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
                    .child(
                        crate::kit::icons::icon(crate::kit::icons::MONITOR)
                            .size(px(14.0))
                            .flex_none()
                            .text_color(if enabled {
                                theme.text_muted
                            } else {
                                theme.text_faint
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child("Computer Use"),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted.opacity(0.75))
                            .child("This session"),
                    ),
            )
            .child(
                crate::settings::widgets::toggle_switch(&theme, enabled)
                    .id("cu-popover-session-toggle")
                    .debug_selector(|| "cu-popover-session-toggle".into())
                    .cursor_pointer()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_computer_use_enabled(cx);
                    })),
            );

        // ── 2. Live active lock banner with Stop button (only when this chat holds the lock)
        let lock_banner = holds_lock.then(|| {
            div()
                .id("cu-popover-active-lock")
                .debug_selector(|| "cu-popover-active-lock".into())
                .flex_none()
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .border_b_1()
                .border_color(crate::kit::theme::hairline(0.08))
                .bg(crate::kit::theme::ink(0.03))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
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
                                .flex_none()
                                .size(px(6.0))
                                .rounded_full()
                                .bg(theme.text_muted),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(theme.text)
                                .child("Desktop control active · Esc to stop"),
                        ),
                )
                .child(
                    div()
                        .id("cu-popover-stop-lock")
                        .debug_selector(|| "cu-popover-stop-lock".into())
                        .flex_none()
                        .px(px(9.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(theme.solid)
                        .text_color(theme.on_solid)
                        .text_size(px(11.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.88))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.stop_computer_use_lock(cx);
                        }))
                        .child("Stop"),
                )
        });

        // ── 3. Mode rows: Use default (Settings) & Follow chat (explicit Direct)
        let mode_row = |id: &'static str,
                        title: &'static str,
                        subtitle: SharedString,
                        selected: bool,
                        on_pick: fn(&mut Pickers, &mut Context<Pickers>),
                        cx: &mut Context<Self>| {
            let mut row = div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .w_full()
                .h(px(30.0))
                .px(px(8.0))
                .rounded(px(7.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    on_pick(this, cx);
                }));
            if selected {
                row = row
                    .bg(crate::kit::theme::card_selected_bg())
                    .shadow(crate::kit::theme::card_selected_shadows());
            } else {
                row = row.hover(|s| s.bg(crate::kit::theme::ink(0.05)));
            }
            row.when(!enabled, |el| el.opacity(0.55))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(title),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_right()
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child(subtitle),
                )
                .child(div().w(px(14.0)).flex_none().when(selected, |el| {
                    el.child(
                        crate::kit::icons::icon(crate::kit::icons::CHECK)
                            .size(px(12.0))
                            .text_color(theme.text),
                    )
                }))
        };

        let modes_section = div()
            .flex_none()
            .w_full()
            .px(px(8.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(crate::kit::theme::hairline(0.08))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(mode_row(
                "cu-mode-default",
                "Use default",
                default_summary,
                using_default,
                Pickers::pick_computer_use_default,
                cx,
            ))
            .child(mode_row(
                "cu-mode-follow-chat",
                "Follow chat",
                SharedString::from("Direct desktop tools"),
                explicit_follow,
                Pickers::pick_computer_use_follow_chat,
                cx,
            ));

        // ── 4. Session override: cross-harness provider rail + search + model list
        let detail = group_detail(rows.iter().map(|row| &row.model)).map(str::to_owned);
        let heading = model_list_heading(
            searching,
            favorites_view,
            viewed_provider.as_deref(),
            detail.as_deref(),
        )
        .map(|name| {
            div()
                .px(px(6.0))
                .child(popover::menu_heading(&theme, &name))
        });

        let rail: Option<AnyElement> = (!searching).then(|| {
            div()
                .flex_none()
                .p(px(MODEL_RAIL_MARGIN))
                .flex()
                .flex_col()
                .child(self.cu_model_rail(
                    favorites_view,
                    &provider_tabs,
                    viewed_provider,
                    &theme,
                    cx,
                ))
                .into_any_element()
        });
        let search_row = self.model_search_row(&theme);

        let list_children: Vec<AnyElement> = if !rows.is_empty() {
            rows.iter()
                .enumerate()
                .map(|(ix, row)| {
                    self.cu_model_row(
                        dedicated_override,
                        ix,
                        active,
                        searching,
                        favorites_view,
                        row,
                        &theme,
                        cx,
                    )
                })
                .collect()
        } else if searching {
            vec![empty_list_note(&theme, "No models found")]
        } else if favorites_view {
            vec![empty_list_note(
                &theme,
                "No starred models yet — star models in the main picker",
            )]
        } else {
            vec![empty_list_note(
                &theme,
                "No models available — add a service in Settings → Providers",
            )]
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
                        .id("cu-model-menu-scroll")
                        .size_full()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .px(px(6.0))
                        .overflow_y_scroll()
                        .track_scroll(&cu_scroll)
                        .children(list_children),
                ),
            );

        let body = div()
            .id("cu-popover-body")
            .debug_selector(|| "cu-popover-body".into())
            .flex_none()
            .w_full()
            .h(px(CU_BODY_HEIGHT))
            .overflow_hidden()
            .flex()
            .flex_row()
            .items_stretch()
            .when(!enabled, |el| el.opacity(0.55))
            .children(rail)
            .child(list_pane);

        // ── 5. Optional neutral helper note for dedicated Antigravity session override
        let agy_hint = self.computer_use_antigravity_hint_visible(cx).then(|| {
            div()
                .id("cu-popover-antigravity-hint")
                .debug_selector(|| "cu-popover-antigravity-hint".into())
                .flex_none()
                .w_full()
                .px(px(12.0))
                .py(px(6.0))
                .border_t_1()
                .border_color(crate::kit::theme::hairline(0.08))
                .child(
                    div()
                        .w_full()
                        .text_size(px(11.0))
                        .line_height(px(14.5))
                        .text_color(theme.text_muted)
                        .child(CU_ANTIGRAVITY_HINT_TEXT),
                )
        });

        // ── 6. Bottom compact reasoning effort pills: Minimal / Low / Medium
        let effort_bar = self.cu_effort_bar(dedicated_active, active_effort, &theme, cx);

        // ── 7. Footer quick link to Settings → Computer Use
        let settings_footer = div()
            .flex_none()
            .w_full()
            .px(px(8.0))
            .py(px(5.0))
            .border_t_1()
            .border_color(crate::kit::theme::hairline(0.08))
            .child(
                div()
                    .id("cu-popover-open-settings")
                    .debug_selector(|| "cu-popover-open-settings".into())
                    .w_full()
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(7.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .hover(|s| s.bg(crate::kit::theme::ink(0.05)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.close(cx);
                        cx.emit(PickerEvent::OpenComputerUseSettings);
                    }))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text_muted)
                            .child("Settings → Computer Use"),
                    )
                    .child(
                        crate::kit::icons::icon(crate::kit::icons::ALT_ARROW_RIGHT)
                            .size(px(11.0))
                            .flex_none()
                            .text_color(theme.text_muted.opacity(0.6)),
                    ),
            );

        div()
            .id("cu-session-popover")
            .debug_selector(|| "cu-session-popover".into())
            .w_full()
            .flex()
            .flex_col()
            .child(header)
            .children(lock_banner)
            .child(modes_section)
            .child(body)
            .children(agy_hint)
            .child(effort_bar)
            .child(settings_footer)
            .into_any_element()
    }

    fn cu_model_rail(
        &self,
        favorites_view: bool,
        provider_tabs: &[String],
        viewed_provider: Option<String>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut column = div()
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
        let star_fade: SharedString = "cu-model-rail-star".into();
        column = column.child(
            div()
                .id("cu-model-rail-favorites")
                .debug_selector(|| "cu-model-rail-favorites".into())
                .size(px(MODEL_RAIL_ITEM))
                .rounded(px(MODEL_RAIL_RADIUS))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_hover(motion::hover_listener(star_fade.clone()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.cu_model_rail = ModelRail::Favorites;
                    this.active = this.cu_selected_model_index(cx);
                    this.cu_model_scroll.set_offset(gpui::Point::default());
                    if this.active != NO_ACTIVE_ROW {
                        this.cu_model_scroll.scroll_to_item(this.active);
                    }
                    cx.notify();
                }))
                .child(
                    crate::kit::icons::icon(crate::kit::icons::STAR_BOLD)
                        .size(px(MODEL_RAIL_ICON))
                        .text_color(rail_mark_color(
                            &star_fade,
                            favorites_view,
                            theme.text,
                            theme,
                        )),
                ),
        );
        for (ix, provider) in provider_tabs.iter().enumerate() {
            let provider = provider.clone();
            let selector = format!("cu-provider-tab-{provider}");
            let is_viewed =
                !favorites_view && viewed_provider.as_deref() == Some(provider.as_str());
            let (icon_path, tint) = provider_brand_icon(&provider);
            let fade: SharedString = format!("cu-model-rail-provider-{provider}").into();
            let icon_color = rail_mark_color(&fade, is_viewed, tint.unwrap_or(theme.text), theme);
            let label = if icon_path == crate::kit::icons::GLOBAL {
                generic_provider_mark(icon_path, &provider, is_viewed, icon_color, theme)
            } else {
                div().flex().items_center().justify_center().child(
                    crate::kit::icons::icon(icon_path)
                        .size(px(MODEL_RAIL_ICON))
                        .text_color(icon_color),
                )
            };
            column = column.child(
                div()
                    .id(("cu-provider-tab", ix))
                    .debug_selector(move || selector.clone())
                    .aria_label(provider_display_name(&provider).to_string())
                    .size(px(MODEL_RAIL_ITEM))
                    .rounded(px(MODEL_RAIL_RADIUS))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .when(!is_viewed, |el| {
                        el.on_hover(motion::hover_listener(fade.clone()))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick_cu_provider(provider.clone(), cx);
                    }))
                    .child(label),
            );
        }
        column.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn cu_model_row(
        &self,
        dedicated_override: Option<&ChatComputerUseConfig>,
        ix: usize,
        active: usize,
        searching: bool,
        favorites_view: bool,
        row: &ModelRowData,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_selected = dedicated_override
            .is_some_and(|cu| computer_use_model_matches(cu, row.harness, &row.model.id));
        let is_active = ix == active;
        let is_fast = is_fast_computer_use_model(&row.model);
        let (icon_path, tint) = provider_brand_icon(&row.provider_id);
        let label: SharedString = row.model.label.clone().into();
        let subline: SharedString = match &row.model.description {
            Some(description) if !favorites_view && !searching => description.clone().into(),
            Some(description) => format!("{} · {description}", row.provider_title).into(),
            None => row.provider_title.clone(),
        };
        let harness = row.harness;
        let model_id = row.model.id.clone();
        let selector = format!("cu-model-row-{ix}");

        let mut el = div()
            .id(("cu-model-row", ix))
            .debug_selector(move || selector.clone())
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .cursor_pointer();
        if is_selected {
            el = el
                .bg(crate::kit::theme::card_selected_bg())
                .shadow(crate::kit::theme::card_selected_shadows());
        } else if is_active {
            el = el.bg(crate::kit::theme::ink(0.05));
        }
        el = el
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered && this.active != ix {
                    this.active = ix;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.pick_computer_use_model(harness, model_id.clone(), cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(label),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                crate::kit::icons::icon(icon_path)
                                    .size(px(11.0))
                                    .flex_none()
                                    .text_color(tint.unwrap_or(theme.text_muted.opacity(0.7))),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.0))
                                    .text_color(theme.text_muted.opacity(0.7))
                                    .child(subline),
                            ),
                    ),
            )
            .when(is_fast, |el| {
                el.child(
                    div()
                        .flex_none()
                        .px(px(6.0))
                        .py(px(1.5))
                        .rounded_full()
                        .bg(crate::kit::theme::ink(0.06))
                        .text_size(px(10.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.text_muted)
                        .child("Fast"),
                )
            });
        el.into_any_element()
    }

    fn cu_effort_bar(
        &self,
        dedicated_active: bool,
        active_effort: ReasoningLevel,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pills = [
            (
                ReasoningLevel::Minimal,
                "cu-popover-effort-minimal",
                "Minimal",
            ),
            (ReasoningLevel::Low, "cu-popover-effort-low", "Low"),
            (ReasoningLevel::Medium, "cu-popover-effort-medium", "Medium"),
        ];

        div()
            .id("cu-popover-effort-bar")
            .debug_selector(|| "cu-popover-effort-bar".into())
            .flex_none()
            .w_full()
            .h(px(CU_EFFORT_BAR_HEIGHT))
            .px(px(12.0))
            .border_t_1()
            .border_color(crate::kit::theme::hairline(0.08))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.5))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(if dedicated_active {
                        theme.text_muted
                    } else {
                        theme.text_faint
                    })
                    .child("Effort"),
            )
            .child(
                div()
                    .p(px(2.0))
                    .rounded(px(8.0))
                    .bg(crate::kit::theme::ink(0.045))
                    .when(!dedicated_active, |el| el.opacity(0.5))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(2.0))
                    .children(pills.into_iter().map(|(level, id, label)| {
                        let is_selected = dedicated_active && active_effort == level;
                        let mut pill = div()
                            .id(id)
                            .debug_selector(move || id.to_owned())
                            .h(px(22.0))
                            .px(px(9.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5));
                        if is_selected {
                            pill = pill
                                .bg(crate::kit::theme::card_selected_bg())
                                .shadow(crate::kit::theme::card_selected_shadows())
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .cursor_pointer();
                        } else if dedicated_active {
                            let hover_text = theme.text;
                            pill = pill.text_color(theme.text_muted).cursor_pointer().hover(
                                move |s| s.bg(crate::kit::theme::ink(0.05)).text_color(hover_text),
                            );
                        } else {
                            pill = pill.text_color(theme.text_faint).cursor_default();
                        }
                        if dedicated_active {
                            pill = pill.on_click(cx.listener(move |this, _, _, cx| {
                                this.pick_computer_use_reasoning(level, cx);
                            }));
                        }
                        pill.child(SharedString::from(label))
                    })),
            )
            .into_any_element()
    }
}
