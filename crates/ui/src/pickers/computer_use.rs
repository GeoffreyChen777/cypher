//! Scheme A Computer Use controls inside `HarnessModelPicker`:
//! live host/global eligibility, outer chip indicator & tooltip, fixed bottom
//! footer row with independent toggle, and in-place drill-in model + reasoning
//! effort subview.

use super::render::{
    MODEL_RAIL_CARD_RADIUS, MODEL_RAIL_GAP, MODEL_RAIL_ICON, MODEL_RAIL_ITEM, MODEL_RAIL_MARGIN,
    MODEL_RAIL_PAD, MODEL_RAIL_RADIUS, MODEL_RAIL_WIDTH, default_badge, empty_list_note,
    generic_provider_mark, rail_mark_color,
};
use super::*;

/// Fixed height of the Computer Use footer row at the bottom of the 360px
/// main model popover.
pub(super) const CU_FOOTER_HEIGHT: f32 = 42.0;

/// Total fixed height of the in-place `Computer Use` subview, matching the main
/// model popover + footer height (`346 + 42 = 388px`; `40 + 43 + 263 + 42`
/// without the Antigravity hint).
const CU_SUBVIEW_HEIGHT: f32 = 388.0;

/// Neutral muted helper line shown inside the Scheme A `Computer Use` subview
/// when a dedicated model's effective harness is `HarnessId::Antigravity`.
pub(super) const CU_ANTIGRAVITY_HINT_TEXT: &str =
    "Antigravity reads screenshots via a second step; Pi or Claude models run faster inline.";

/// Resolve the effective sub-runner [`HarnessId`] for an enabled dedicated
/// Computer Use configuration, mirroring `cypher_engine::computer_use::runner`.
pub(super) fn effective_dedicated_cu_harness(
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

impl Pickers {
    /// Whether this chat or new-session canvas is eligible for Scheme A
    /// Computer Use controls:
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

    /// Raw persisted/draft `ChatComputerUseConfig` for the current chat or
    /// new-session canvas (`None` = default Follow chat or ineligible draft).
    pub fn effective_computer_use_raw(&self, cx: &App) -> Option<ChatComputerUseConfig> {
        let state = self.state.read(cx);
        if let Some(chat) = state.selected_chat_row() {
            return chat.config.as_ref().and_then(|c| c.computer_use.clone());
        }
        if !self.computer_use_eligible(cx) {
            return None;
        }
        self.config
            .computer_use
            .clone()
            .or_else(|| self.defaults.computer_use.clone())
    }

    /// Effective per-session Computer Use config with absent defaulting to
    /// enabled Mode A ("Follow chat").
    pub fn effective_computer_use(&self, cx: &App) -> ChatComputerUseConfig {
        self.effective_computer_use_raw(cx)
            .unwrap_or_else(ChatComputerUseConfig::follow_chat)
    }

    /// Whether the outer model trigger chip should show the subtle neutral
    /// monitor indicator: only when host-eligible, globally enabled, AND
    /// enabled for this session.
    pub fn computer_use_icon_visible(&self, cx: &App) -> bool {
        self.computer_use_eligible(cx) && self.effective_computer_use(cx).enabled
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

    /// Concise summary of the current session's Computer Use state
    /// (`Off` / `Follow chat` / `<ShortModel> · <Effort>`).
    pub fn computer_use_summary(&self, cx: &App) -> String {
        let cu = self.effective_computer_use(cx);
        computer_use_summary(Some(&cu), |id| self.lookup_cu_model_label(id))
    }

    /// Tooltip text for the outer model trigger chip (`None` when ineligible).
    pub fn computer_use_tooltip(&self, cx: &App) -> Option<String> {
        if !self.computer_use_eligible(cx) {
            return None;
        }
        let cu = self.effective_computer_use(cx);
        Some(computer_use_tooltip(Some(&cu), |id| {
            self.lookup_cu_model_label(id)
        }))
    }

    /// Whether the Scheme A `Computer Use` subview should display the neutral
    /// Antigravity speed note (only when an enabled dedicated model's effective
    /// harness is `HarnessId::Antigravity`).
    pub(super) fn computer_use_antigravity_hint_visible(&self, cx: &App) -> bool {
        let cu = self.effective_computer_use(cx);
        effective_dedicated_cu_harness(self.effective_harness(cx), &cu)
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
        // Include any explicit harness referenced by the current dedicated
        // selection (for example, Mock in dev rigs or ClaudeCode when Pi isn't
        // listed), without duplicating ClaudeCode when Pi already carries
        // `claude-bridge/*`.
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

    /// Provider tabs shown on the Computer Use subview's left rail across all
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

    /// Provider id corresponding to the currently selected dedicated Computer
    /// Use model, if any.
    fn cu_dedicated_provider(&self, cx: &App) -> Option<String> {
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

    /// Which provider tab the Computer Use subview is currently displaying.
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

    /// Visible model rows in the Computer Use subview (search spans every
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
        let cu = self.effective_computer_use(cx);
        if cu.dedicated_model().is_none() {
            return NO_ACTIVE_ROW;
        }
        self.cu_visible_model_rows(cx)
            .iter()
            .position(|row| computer_use_model_matches(&cu, row.harness, &row.model.id))
            .unwrap_or(NO_ACTIVE_ROW)
    }

    pub(super) fn cu_activate_model_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.cu_visible_model_rows(cx).into_iter().nth(ix) else {
            return;
        };
        self.pick_computer_use_model(row.harness, row.model.id, cx);
    }

    // -----------------------------------------------------------------------
    // Mutations & subview navigation
    // -----------------------------------------------------------------------

    /// Persist a Computer Use selection change:
    /// - Existing chat: optimistic row stamp + `Mutate setChatConfig` (which
    ///   retires any parked runtime in Step 2) without altering the chat's
    ///   harness/model/reasoning/sandbox.
    /// - New chat: updates draft config + persists into `ComposerDefaults`.
    fn write_computer_use(&mut self, next: Option<ChatComputerUseConfig>, cx: &mut Context<Self>) {
        let chat_id = self.state.read(cx).selected_chat.clone();
        match chat_id {
            Some(chat_id) => {
                let Some(mut config) = self
                    .state
                    .read(cx)
                    .selected_chat_row()
                    .and_then(|c| c.config.clone())
                    .or_else(|| self.resolved(cx).chat_config())
                else {
                    return;
                };
                config.computer_use = next;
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
            }
            None => {
                self.config.computer_use = next.clone();
                self.update_defaults(|defaults| defaults.computer_use = next);
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_computer_use_enabled(&mut self, cx: &mut Context<Self>) {
        if !self.computer_use_eligible(cx) {
            return;
        }
        let mut cu = self.effective_computer_use(cx);
        cu.enabled = !cu.enabled;
        self.write_computer_use(normalize_computer_use_config(cu), cx);
    }

    pub(super) fn pick_computer_use_follow_chat(&mut self, cx: &mut Context<Self>) {
        if !self.computer_use_eligible(cx) {
            return;
        }
        self.active = NO_ACTIVE_ROW;
        self.write_computer_use(None, cx);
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
        self.write_computer_use(normalize_computer_use_config(next), cx);
    }

    pub(super) fn pick_computer_use_reasoning(
        &mut self,
        level: ReasoningLevel,
        cx: &mut Context<Self>,
    ) {
        if !self.computer_use_eligible(cx) {
            return;
        }
        let mut cu = self.effective_computer_use(cx);
        if !cu.is_dedicated_model() {
            return;
        }
        cu.reasoning = Some(level);
        self.write_computer_use(normalize_computer_use_config(cu), cx);
    }

    pub(super) fn open_computer_use_subview(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.computer_use_eligible(cx) {
            return;
        }
        self.model_view = ModelPopoverView::ComputerUse;
        self.search_reset_muted = !self.search.read(cx).text().is_empty();
        self.search.update(cx, |input, cx| {
            input.set_placeholder("Search models…", cx);
            if !input.text().is_empty() {
                input.set_text("", cx);
            }
        });
        let handle = self.search.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        self.cu_model_rail = ModelRail::Provider;
        self.cu_selected_provider = self.cu_dedicated_provider(cx).or_else(|| {
            let tabs = self.cu_provider_tabs(cx);
            self.viewed_provider(cx)
                .filter(|p| tabs.contains(p))
                .or_else(|| tabs.into_iter().next())
        });
        self.active = self.cu_selected_model_index(cx);
        self.cu_model_scroll.set_offset(gpui::Point::default());
        if self.active != NO_ACTIVE_ROW {
            self.cu_model_scroll.scroll_to_item(self.active);
        }
        cx.notify();
    }

    pub(super) fn close_computer_use_subview(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model_view = ModelPopoverView::Main;
        self.search_reset_muted = !self.search.read(cx).text().is_empty();
        self.search.update(cx, |input, cx| {
            input.set_placeholder("Search models…", cx);
            if !input.text().is_empty() {
                input.set_text("", cx);
            }
        });
        let handle = self.search.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        self.active = self.selected_model_index(cx);
        self.model_scroll.set_offset(gpui::Point::default());
        self.model_scroll.scroll_to_item(self.active);
        cx.notify();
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
    // Rendering: fixed bottom footer row & in-place drill-in subview
    // -----------------------------------------------------------------------

    /// Fixed bottom footer row inside the 360px `HarnessModelPicker` popover:
    /// left clickable drill-in (`monitor` + `Computer Use ›` + concise summary),
    /// right independent session toggle switch.
    pub(super) fn render_computer_use_footer(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cu = self.effective_computer_use(cx);
        let summary: SharedString = self.computer_use_summary(cx).into();
        let enabled = cu.enabled;

        div()
            .id("model-cu-footer")
            .debug_selector(|| "model-cu-footer".into())
            .flex_none()
            .w_full()
            .h(px(CU_FOOTER_HEIGHT))
            .px(px(8.0))
            .border_t_1()
            .border_color(crate::kit::theme::hairline(0.08))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .id("model-cu-footer-open")
                    .debug_selector(|| "model-cu-footer-open".into())
                    .flex_1()
                    .min_w_0()
                    .h(px(30.0))
                    .px(px(6.0))
                    .rounded(px(7.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(crate::kit::theme::ink(0.05)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_computer_use_subview(window, cx);
                    }))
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
                            .flex_none()
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(if enabled {
                                theme.text
                            } else {
                                theme.text_muted
                            })
                            .child("Computer Use"),
                    )
                    .child(
                        crate::kit::icons::icon(crate::kit::icons::ALT_ARROW_RIGHT)
                            .size(px(11.0))
                            .flex_none()
                            .text_color(theme.text_muted.opacity(0.6)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .text_size(px(11.5))
                            .text_color(if enabled {
                                theme.text_muted
                            } else {
                                theme.text_faint
                            })
                            .child(summary),
                    ),
            )
            .child(
                crate::settings::widgets::toggle_switch(theme, enabled)
                    .id("model-cu-footer-toggle")
                    .debug_selector(|| "model-cu-footer-toggle".into())
                    .cursor_pointer()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_computer_use_enabled(cx);
                    })),
            )
            .into_any_element()
    }

    /// In-place drill-in Computer Use subview inside the 360px popover:
    /// header (`← Computer Use` + toggle), `Follow chat model` first row,
    /// cross-harness provider rail + searchable model list, and compact bottom
    /// `Minimal / Low / Medium` reasoning pills.
    pub(super) fn render_computer_use_subview(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let cu = self.effective_computer_use(cx);
        let enabled = cu.enabled;
        let follow_active = cu.dedicated_model().is_none();
        let dedicated_active = cu.is_dedicated_model();
        let active_effort = cu.reasoning.unwrap_or(ReasoningLevel::Low);

        let query = self.search.read(cx).text().trim().to_string();
        let searching = !query.is_empty();
        let favorites_view = !searching && self.cu_model_rail == ModelRail::Favorites;
        let provider_tabs = self.cu_provider_tabs(cx);
        let viewed_provider = self.cu_viewed_provider(cx);
        let rows = self.cu_visible_model_rows(cx);
        let active = self.active;
        let cu_scroll = self.cu_model_scroll.clone();

        // ── 1. Header: `← Computer Use` back button + independent toggle switch
        let header = div()
            .flex_none()
            .w_full()
            .h(px(40.0))
            .px(px(8.0))
            .border_b_1()
            .border_color(crate::kit::theme::hairline(0.08))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .id("model-cu-back")
                    .debug_selector(|| "model-cu-back".into())
                    .h(px(28.0))
                    .px(px(6.0))
                    .rounded(px(7.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(crate::kit::theme::ink(0.05)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_computer_use_subview(window, cx);
                    }))
                    .child(
                        crate::kit::icons::icon(crate::kit::icons::ARROW_LEFT)
                            .size(px(13.0))
                            .flex_none()
                            .text_color(theme.text_muted),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child("Computer Use"),
                    ),
            )
            .child(
                crate::settings::widgets::toggle_switch(&theme, enabled)
                    .id("model-cu-subview-toggle")
                    .debug_selector(|| "model-cu-subview-toggle".into())
                    .cursor_pointer()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_computer_use_enabled(cx);
                    })),
            );

        // ── 2. First row: `Follow chat model` with neutral `Default` badge when active
        let mut follow_row = div()
            .id("model-cu-follow-chat")
            .debug_selector(|| "model-cu-follow-chat".into())
            .w_full()
            .h(px(32.0))
            .px(px(8.0))
            .rounded(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| {
                this.pick_computer_use_follow_chat(cx);
            }));
        if enabled && follow_active {
            follow_row = follow_row
                .bg(crate::kit::theme::card_selected_bg())
                .shadow(crate::kit::theme::card_selected_shadows());
        } else {
            follow_row = follow_row.hover(|s| s.bg(crate::kit::theme::ink(0.05)));
        }
        follow_row = follow_row
            .when(!enabled, |el| el.opacity(0.6))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child("Follow chat model"),
            )
            .when(follow_active, |el| {
                el.child(
                    default_badge(&theme)
                        .id("model-cu-follow-default-badge")
                        .debug_selector(|| "model-cu-follow-default-badge".into()),
                )
            });

        let follow_section = div()
            .flex_none()
            .w_full()
            .px(px(8.0))
            .py(px(5.0))
            .border_b_1()
            .border_color(crate::kit::theme::hairline(0.08))
            .child(follow_row);

        // ── 3. Provider rail + searchable/scrollable cross-harness model list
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
                    self.cu_model_row(&cu, ix, active, searching, favorites_view, row, &theme, cx)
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
                div().flex_1().min_h_0().py(px(6.0)).child(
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
            .id("model-cu-body")
            .debug_selector(|| "model-cu-body".into())
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_row()
            .items_stretch()
            .when(!enabled, |el| el.opacity(0.6))
            .children(rail)
            .child(list_pane);

        // ── 4. Optional neutral helper note for dedicated Antigravity sub-runners
        let agy_hint = self.computer_use_antigravity_hint_visible(cx).then(|| {
            div()
                .id("model-cu-antigravity-hint")
                .debug_selector(|| "model-cu-antigravity-hint".into())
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

        // ── 5. Bottom compact reasoning effort pills: Minimal / Low / Medium
        let effort_bar = self.cu_effort_bar(dedicated_active, active_effort, &theme, cx);

        div()
            .id("model-cu-subview")
            .debug_selector(|| "model-cu-subview".into())
            .w_full()
            .h(px(CU_SUBVIEW_HEIGHT))
            .flex()
            .flex_col()
            .child(header)
            .child(follow_section)
            .child(body)
            .children(agy_hint)
            .child(effort_bar)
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
        cu: &ChatComputerUseConfig,
        ix: usize,
        active: usize,
        searching: bool,
        favorites_view: bool,
        row: &ModelRowData,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_selected = cu.enabled && computer_use_model_matches(cu, row.harness, &row.model.id);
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
                "model-cu-effort-minimal",
                "Minimal",
            ),
            (ReasoningLevel::Low, "model-cu-effort-low", "Low"),
            (ReasoningLevel::Medium, "model-cu-effort-medium", "Medium"),
        ];

        div()
            .id("model-cu-effort-bar")
            .debug_selector(|| "model-cu-effort-bar".into())
            .flex_none()
            .w_full()
            .h(px(CU_FOOTER_HEIGHT))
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
