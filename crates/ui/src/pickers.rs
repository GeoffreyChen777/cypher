//! Composer pickers: RepoPicker (recents + search +
//! in-app folder browser + clone/create), BranchPicker (search + isolated-
//! worktree toggle), unified HarnessModelPicker (provider rail + single-line
//! model list + soft-inset Thinking slider & inline model options; model chip
//! carries the concise muted traits suffix), and standalone ComputerUsePicker.
//!
//! All selections accumulate into a [`DraftConfig`] the composer threads into
//! the Run command and the `Mutate createChat` call on first send.
//!
//! Pure logic (repo ordering, folder-browser navigation, traits summary) lives
//! in free functions with unit tests; RPC results land in [`Loadable`] slots
//! rendered as skeletons / inline errors with Retry.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable as _, KeyDownEvent, SharedString,
    Subscription, Task, Window, actions, div, prelude::*, px,
};

use cypher_engine::registry::HarnessDescriptor;
use cypher_proto::{
    ChatComputerUseConfig, ChatConfig, FolderListing, HarnessId, Model, ReasoningLevel, RepoRef,
    SandboxLevel, Space,
};
use cypher_rpc::methods;

// The space picker's "New project…" row opens the add-project palette. The
// action lives beside the picker (in the shell's action namespace, which its
// key binding and menu use) so the picker doesn't depend on the shell; the
// shell binds and handles it.
actions!(shell, [AddSpacePalette]);

/// Display cap for the ref list (t3code shows pages of 100 with a status
/// footer; a flat cap + "Showing X of Y refs" reads the same without
/// pagination plumbing).
const MAX_REF_ROWS: usize = 300;

use crate::kit::motion;
use crate::kit::popover::{self, Loadable, MenuKey};
use crate::kit::theme::Theme;
use crate::prefs::composer_defaults::ComposerDefaults;
use crate::state::{AppState, EngineHandle};
use crate::widgets::text_input::{TextInput, TextInputEvent};
mod pure;
pub use pure::*;
mod checkout;
mod computer_use;
mod keyboard;
mod loads;
mod render;
pub(crate) use render::{
    MODEL_RAIL_CARD_RADIUS, MODEL_RAIL_GAP, MODEL_RAIL_ICON, MODEL_RAIL_ITEM, MODEL_RAIL_MARGIN,
    MODEL_RAIL_PAD, MODEL_RAIL_RADIUS, MODEL_RAIL_WIDTH, MODEL_TOP_HEIGHT, empty_list_note,
    generic_provider_mark, rail_mark_color,
};
mod selections;
pub(crate) mod slider;
mod space;

// ---------------------------------------------------------------------------
// Catalog invalidation (Settings → Agents toggles)
// ---------------------------------------------------------------------------

/// Marker global: [`bump_harness_catalog`] pokes it whenever a Settings →
/// Agents toggle changes some device's enabled set, and every [`Pickers`]
/// observes it to force-refresh its cached harness catalog — without this the
/// composer served the boot-time list until restart (user report).
#[derive(Default)]
pub struct HarnessCatalogChanged;

impl gpui::Global for HarnessCatalogChanged {}

/// Notify all composers that some device's harness catalog changed. The
/// global carries no data — `set_global` notifies observers each time, and
/// they re-fetch from the engine (the source of truth).
pub fn bump_harness_catalog(cx: &mut App) {
    cx.set_global(HarnessCatalogChanged);
}

/// Something that decides whether a device's Antigravity chats can start
/// changed or was read afresh (Settings → Permissions saved, Settings →
/// Antigravity loaded or acted): every composer re-reads its host's agy
/// status, so its control line and Send follow without the model picker
/// (round 6 N3).
#[derive(Default)]
pub struct AgyControlChanged;

impl gpui::Global for AgyControlChanged {}

/// Notify all composers to re-read their host's agy status.
pub fn bump_agy_control(cx: &mut App) {
    cx.set_global(AgyControlChanged);
}

/// Global Computer Use status changed in Settings → Computer Use: every open
/// window (including project windows with their own `AppState`) refreshes its
/// live `computer_use` status so the composer and model popover follow without
/// restart.
#[derive(Default)]
pub struct ComputerUseStatusChanged;

impl gpui::Global for ComputerUseStatusChanged {}

/// Notify all composers/windows to refresh local Computer Use status.
pub fn bump_computer_use_status(cx: &mut App) {
    cx.set_global(ComputerUseStatusChanged);
}

#[derive(Clone)]
pub enum PickerEvent {
    OpenAgentSettings {
        target_device: String,
    },
    /// Settings → Permissions on that device (its Antigravity chats need
    /// permission control on).
    OpenPermissionSettings {
        target_device: String,
    },
    /// Settings → Providers → Antigravity on that device (its agy isn't
    /// connected or signed in).
    ManageAntigravity {
        target_device: String,
    },
    /// Settings → Computer Use on this local device (default execution model,
    /// macOS permissions, and blocked apps).
    OpenComputerUseSettings,
}

impl gpui::EventEmitter<PickerEvent> for Pickers {}

fn missing_pi_runtime(harness: Option<HarnessId>, message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    harness == Some(HarnessId::Pi)
        && message.contains("harness binary not found")
        && message.contains("runtime")
        && message.contains("not installed")
}

fn runtime_install_guidance(device: &str, remote: bool) -> String {
    if remote {
        format!(
            "Agent Runtime is not installed on the remote device “{device}” that runs this chat. \
             Open Settings → Providers, select “{device}”, and click Download runtime. \
             Installing it on this Mac will not install it on the remote device."
        )
    } else {
        format!(
            "Agent Runtime is not installed on “{device}”. \
             Open Settings → Providers and click Download runtime."
        )
    }
}

fn concrete_pi_model(id: &str) -> bool {
    id.split_once('/').is_some_and(|(provider, model)| {
        !provider.is_empty() && !model.is_empty() && provider != "unknown" && model != "unknown"
    })
}

/// Pi catalogs use `provider/model`. Mock has no prefix; a `claude-code`
/// chat's bare Claude Code ids are the Claude subscription's
/// ([`native_claude_models`]).
pub(crate) fn model_provider_id(harness: HarnessId, model_id: &str) -> String {
    if harness == HarnessId::Mock {
        return "mock".into();
    }
    if harness == HarnessId::ClaudeCode {
        return CLAUDE_SUBSCRIPTION_PROVIDER.into();
    }
    if harness == HarnessId::Antigravity {
        return ANTIGRAVITY_PROVIDER.into();
    }
    model_id
        .split_once('/')
        .map(|(provider, _)| provider)
        .filter(|provider| !provider.is_empty() && *provider != "unknown")
        .unwrap_or("other")
        .to_string()
}

pub(crate) fn provider_display_name(id: &str) -> SharedString {
    SharedString::from(match id {
        "anthropic" | "claude-code" => "Claude",
        // Told apart from an Anthropic API key's "Claude": the same models,
        // billed to the owner's subscription (and, natively, run on it).
        "claude-bridge" => "Claude subscription",
        "openai-codex" | "openai" => "ChatGPT",
        "devin" => "Devin",
        ANTIGRAVITY_PROVIDER => "Antigravity",
        "mock" => "Mock",
        "other" => "Other",
        other => other,
    })
}

pub(crate) fn provider_brand_icon(id: &str) -> (&'static str, Option<gpui::Hsla>) {
    match id {
        "anthropic" | "claude-code" | "claude-bridge" => (
            crate::kit::icons::CLAUDE_MARK,
            Some(crate::kit::icons::claude_brand()),
        ),
        "openai-codex" | "openai" => (crate::kit::icons::OPENAI_MARK, None),
        "devin" => (crate::kit::icons::BOT_CHIP, None),
        ANTIGRAVITY_PROVIDER => (crate::kit::icons::ANTIGRAVITY_MARK, None),
        "mock" => (
            crate::kit::icons::CLAUDE_MARK,
            Some(crate::kit::icons::claude_brand()),
        ),
        _ => (crate::kit::icons::GLOBAL, None),
    }
}

// ---------------------------------------------------------------------------
// Entity
// ---------------------------------------------------------------------------

/// Sentinel for "no keyboard-highlighted row" (`active`): matches no index,
/// and `usize::MAX as isize == -1` — `menu_step` treats it like `None`, so
/// the first Down lands on row 0.
const NO_ACTIVE_ROW: usize = usize::MAX;

/// Which pane the model picker's icon rail is showing. `Provider` means
/// the models of [`Pickers::selected_provider`] (Pi `provider/model` prefix).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ModelRail {
    Favorites,
    #[default]
    Provider,
}

/// One row of the model list. Search and favorites mix providers; the
/// subline names the provider (t3code ModelListRow `showProvider`).
#[derive(Debug, Clone)]
struct ModelRowData {
    harness: HarnessId,
    provider_title: SharedString,
    model: Model,
}

/// Which picker popover is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    Branch,
    /// The checkout-kind dropdown in the composer footer (Current
    /// checkout/worktree | New worktree).
    Checkout,
    HarnessModel,
    /// New-session canvas only: which project the session mints into. A pick
    /// re-keys everything project-derived (refs, harness/model catalogs) via
    /// the state observer.
    Space,
    /// New-session canvas only: the device project-less sessions run on (a
    /// project pick implies its own host and overrides this).
    Device,
    /// The chat's permission level (Standard / Read only / Full access).
    Permissions,
    /// Per-session Computer Use pill (shown only after a session has used
    /// Computer Use, holds the active desktop lock, or has an explicit override).
    ComputerUse,
}

pub struct Pickers {
    state: Entity<AppState>,
    /// A temporary Side Chat's composer: the model/traits chips start on the
    /// inherited values and picks stamp the fork's synthetic row LOCALLY —
    /// never `setChatConfig` (the row is engine-owned until promotion, which
    /// carries the picked config over). Checkout/ref/project chips stay inert.
    side_chat: bool,
    /// The composer is narrow (a small tile): the Traits chip steps aside so
    /// the model chip keeps a readable label ([`Self::set_narrow`]).
    narrow: bool,
    config: DraftConfig,
    /// Sticky last-used picks (zeron `zeron.composer.defaults:v1`): seeds the
    /// new-chat chips and is rewritten on every new-chat pick.
    defaults: ComposerDefaults,
    /// Where [`Self::defaults`] persists (`{data_dir}/composer-defaults.json`);
    /// `None` before bootstrap stamps the state (writes are skipped).
    data_dir: Option<PathBuf>,
    /// Selection the draft picks belong to — switching chats drops them so a
    /// pick made in one chat never leaks into another.
    draft_owner: Option<String>,
    /// Space the branch draft/cache belong to (see the state observer).
    space_owner: Option<String>,
    /// Programmatic checkout target (the sidebar's hover add buttons) —
    /// space-scoped and authoritative without refs; see [`PinnedCheckout`].
    pinned: Option<PinnedCheckout>,
    open: popover::Popup<PickerKind>,
    /// The model picker's rail selection (favorites vs one provider).
    /// Re-primed on every open.
    model_rail: ModelRail,
    /// Provider id (`anthropic`, `openai-codex`, a custom gateway, or `mock`)
    /// shown when [`ModelRail::Provider`] is selected.
    selected_provider: Option<String>,
    /// Rail selection inside the standalone Computer Use popover.
    cu_model_rail: ModelRail,
    /// Provider tab shown inside the standalone Computer Use popover.
    cu_selected_provider: Option<String>,
    /// Scroll handle for the standalone Computer Use popover's model list.
    cu_model_scroll: gpui::ScrollHandle,
    /// Drag state for the Chat Model Picker's Thinking slider.
    model_thinking_slider: slider::ThinkingSliderState,
    /// Drag state for the standalone Computer Use popover's Thinking slider.
    cu_thinking_slider: slider::ThinkingSliderState,
    harnesses: Loadable<Vec<HarnessDescriptor>>,
    models: HashMap<HarnessId, Loadable<Vec<Model>>>,
    /// Failed catalog loads and when each may run again on its own.
    retries: loads::CatalogRetries,
    /// The catalog host's `AgyStatus.permissionControl` (by the target it
    /// was asked of), fetched when its Antigravity rows load: the picker and
    /// the composer say before the first send that agy chats can't start.
    agy_control: Option<(Option<String>, String)>,
    model_generation: u64,
    catalog_owner: Option<String>,
    refs: Loadable<Vec<RepoRef>>,
    /// Space id the `refs` slot belongs to (invalidated on space change).
    refs_space: Option<String>,
    /// Highlighted row in the open list (keyboard nav).
    active: usize,
    /// Models-list scroll — keyboard nav keeps the highlighted row in view
    /// (`scroll_to_item`; the add-space palette standard).
    model_scroll: gpui::ScrollHandle,
    /// Shared search / URL / name input, reused across popovers.
    search: Entity<TextInput>,
    /// One-shot mute for the next Edited event's highlight reset — armed by
    /// [`Self::toggle`]'s programmatic clear (see the subscription).
    search_reset_muted: bool,
    focus: FocusHandle,
    load_task: Option<Task<()>>,
    /// Own slot: the refs load runs concurrently with the eager
    /// harness/model loads — sharing `load_task` would abort one mid-flight.
    refs_task: Option<Task<()>>,
    /// In-flight mid-session `SwitchRef` (the ref being switched to).
    switching: Option<String>,
    switch_task: Option<Task<()>>,
    /// Last mid-session switch failure (shown in the ref popover).
    switch_error: Option<String>,
    mutate_task: Option<Task<()>>,
    _search_events: Subscription,
    _state_observe: Subscription,
    _catalog_observe: Subscription,
    _agy_control_observe: Subscription,
    _cu_status_observe: Subscription,
    /// The chat selection the agy status was last re-read for.
    agy_control_chat: Option<String>,
}

impl Pickers {
    /// Composer-driven width gate (see `narrow`); the chips also ellipsize
    /// under row pressure either way.
    pub fn set_narrow(&mut self, narrow: bool, cx: &mut Context<Self>) {
        if self.narrow != narrow {
            self.narrow = narrow;
            cx.notify();
        }
    }

    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextInput::new("Search…", cx));
        let search_events = cx.subscribe(&search, |this: &mut Self, _, event, cx| match event {
            TextInputEvent::Edited => {
                // Typing in a filter resets the highlight to the top of the
                // fresh results. `set_text` emits Edited on programmatic
                // clears too, and this subscription runs AFTER `toggle`
                // returns — an unmuted reset clobbers the just-anchored
                // selected row back to 0, leaving the top row wearing a
                // second highlight next to the selection (user report;
                // `toggle` arms the mute right before its clear).
                if !std::mem::take(&mut this.search_reset_muted) {
                    if this.open_kind() == Some(PickerKind::Branch) {
                        this.active = 0;
                    }
                    if this.open_kind() == Some(PickerKind::HarnessModel) {
                        this.active = 0;
                        this.model_scroll.set_offset(gpui::Point::default());
                    }
                    if this.open_kind() == Some(PickerKind::ComputerUse) {
                        this.active = 0;
                        this.cu_model_scroll.set_offset(gpui::Point::default());
                    }
                }
                cx.notify();
            }
            TextInputEvent::Submitted => this.on_search_submit(cx),
            // Pasted images/files don't apply to a search box.
            TextInputEvent::ModSubmitted
            | TextInputEvent::PastedImages(_)
            | TextInputEvent::PastedPaths(_)
            | TextInputEvent::CursorMoved
            | TextInputEvent::ViewportChanged
            | TextInputEvent::MentionNavigate(_)
            | TextInputEvent::MentionAccept
            | TextInputEvent::MentionDismiss => {}
        });
        // Chat selection / config changes must re-render the chips (child views
        // only re-render on their own notify). A selection change also drops
        // the draft picks — they belonged to the previous chat/new-chat canvas.
        // The transitions are delegated to [`Self::sync_draft_owner`] /
        // [`Self::sync_space_owner`] — the SAME helpers `target_checkout` runs
        // synchronously — so a deferred run here never re-clears a fresh pin
        // whose owners were already synchronized (see `target_checkout`).
        let state_observe = cx.observe(&state, |this: &mut Self, state, cx| {
            let state = state.read(cx);
            // Another chat in front: its host's agy status is read afresh
            // when one was read before (round 6 N3).
            let selected = state.selected_chat.clone();
            let reread = Self::agy_control_reread_wanted(
                this.agy_control.is_some(),
                &this.agy_control_chat,
                &selected,
            );
            this.agy_control_chat = selected;
            this.sync_draft_owner(state.selected_chat.clone());
            this.sync_space_owner(state.selected_space.clone());
            // An explicit no-project opt-out INVALIDATES the programmatic
            // checkout pin even when the raw selected-space id did not change
            // (the opt-out leaves the id in place): the pin must be cleared,
            // not merely masked by `pinned_plan` — a later re-pick of the same
            // project must not revive it.
            if Self::no_project_invalidates_pin(this.pinned.is_some(), state.no_project) {
                this.clear_pinned_target();
            }
            this.sync_catalog_owner(cx);
            if this.open_kind() == Some(PickerKind::ComputerUse)
                && !this.computer_use_pill_visible(cx)
            {
                this.animate_close(cx);
            }
            if reread {
                this.load_agy_control(cx);
            }
            cx.notify();
        });
        let agy_control_observe = cx.observe_global::<AgyControlChanged>(|this: &mut Self, cx| {
            if this.agy_control.is_some() {
                this.load_agy_control(cx);
            }
        });
        let cu_status_observe =
            cx.observe_global::<ComputerUseStatusChanged>(|this: &mut Self, cx| {
                // Session contexts mirror `main`; only root window states
                // (main window / project windows) fetch afresh.
                if this.state.read(cx).parent().is_none() {
                    this.state.update(cx, |s, cx| s.refresh_computer_use(cx));
                }
                cx.notify();
            });
        // A Settings → Agents toggle changed some device's enabled set:
        // force-refresh the cached catalog so the rail/chips follow without a
        // restart (stale rows stay visible while the reload runs).
        let catalog_observe = cx.observe_global::<HarnessCatalogChanged>(|this: &mut Self, cx| {
            this.model_generation = this.model_generation.wrapping_add(1);
            this.models.clear();
            this.retries.clear();
            // Cancel an older in-flight catalog request as well. Otherwise its
            // generation is stale, but Loading prevents the fresh request.
            this.load_task = None;
            this.harnesses = Loadable::Idle;
            this.ensure_harnesses(true, cx);
            cx.notify();
        });
        // Sticky last-used picks: loaded synchronously so the very first frame
        // shows the remembered harness/model/reasoning, never a placeholder.
        let data_dir = state.read(cx).data_dir.clone();
        let defaults = data_dir
            .as_deref()
            .map(ComposerDefaults::load)
            .unwrap_or_default();
        // Restore the last device/project picks (the canvas's "defaults to
        // last selected" rule). Vanished rows heal in `apply_spaces`. A
        // remembered "Don't work in a project" opt-out is deliberately NOT
        // restored: the menu row is gone, so a stale saved opt-out would
        // strand the canvas in a state the picker can no longer express.
        {
            let device = defaults.device.clone();
            let project = defaults.project.clone();
            state.update(cx, |s, _| {
                if s.selected_device.is_none() {
                    s.selected_device = device;
                }
                if s.selected_space.is_none() {
                    s.selected_space = project;
                }
            });
        }
        let draft_owner = state.read(cx).selected_chat.clone();
        let space_owner = state.read(cx).selected_space.clone();
        Self {
            state,
            side_chat: false,
            narrow: false,
            space_owner,
            config: DraftConfig::default(),
            defaults,
            data_dir,
            draft_owner,
            open: popover::Popup::default(),
            model_rail: ModelRail::default(),
            selected_provider: None,
            cu_model_rail: ModelRail::default(),
            cu_selected_provider: None,
            cu_model_scroll: gpui::ScrollHandle::new(),
            model_thinking_slider: slider::ThinkingSliderState::new(),
            cu_thinking_slider: slider::ThinkingSliderState::new(),
            harnesses: Loadable::Idle,
            models: HashMap::new(),
            retries: loads::CatalogRetries::default(),
            agy_control: None,
            model_generation: 0,
            catalog_owner: None,
            refs: Loadable::Idle,
            refs_space: None,
            pinned: None,
            active: 0,
            model_scroll: gpui::ScrollHandle::new(),
            search,
            search_reset_muted: false,
            focus: cx.focus_handle(),
            load_task: None,
            refs_task: None,
            switching: None,
            switch_task: None,
            switch_error: None,
            mutate_task: None,
            _search_events: search_events,
            _state_observe: state_observe,
            _catalog_observe: catalog_observe,
            _agy_control_observe: agy_control_observe,
            _cu_status_observe: cu_status_observe,
            agy_control_chat: None,
        }
    }

    /// Apply one change to the sticky defaults and persist it (best-effort;
    /// picks are rare and tiny). Every tile's composer holds its own copy, so
    /// saving that copy whole would drop picks other tiles made since it
    /// loaded: the file is re-read, only `change` is applied on top, and the
    /// merged result refreshes this copy.
    fn update_defaults(&mut self, change: impl FnOnce(&mut ComposerDefaults)) {
        let Some(dir) = self.data_dir.as_deref() else {
            change(&mut self.defaults);
            return;
        };
        let mut merged = ComposerDefaults::load(dir);
        change(&mut merged);
        if let Err(err) = merged.save(dir) {
            tracing::warn!(error = %err, "composer-defaults save failed");
        }
        self.defaults = merged;
    }

    /// Bind the pickers to a temporary Side Chat's fork: only the model and
    /// traits popovers open, and their picks stay on the fork's synthetic row
    /// ([`Self::update_chat_config`]).
    pub fn set_side_chat(&mut self) {
        self.side_chat = true;
    }

    /// Harness is locked once the chat exists.
    fn harness_locked(&self, cx: &App) -> bool {
        self.state.read(cx).selected_chat.is_some()
    }

    fn engine(&self, cx: &App) -> Option<EngineHandle> {
        self.state.read(cx).engine().cloned()
    }

    /// The catalog host device when it differs from the connected engine's
    /// own — harness/model catalogs come from the device that RUNS the agents
    /// (the CLIs live there; the viewer may have neither claude nor codex
    /// installed — user report: "can't load codex models/traits anywhere"
    /// from a Mac without codex). Prefers the selected chat's OWN host device
    /// (a side chat's synthetic row names its parent's device — including a
    /// remote PROJECT-LESS side chat, which has no space row to target); a
    /// new-chat canvas targets its picked project's host.
    fn sync_catalog_owner(&mut self, cx: &App) {
        let owner = self
            .space_target(cx)
            .or_else(|| self.state.read(cx).local_device_id.clone());
        if owner != self.catalog_owner {
            self.catalog_owner = owner;
            self.model_generation = self.model_generation.wrapping_add(1);
            self.models.clear();
            self.retries.clear();
            self.harnesses = Loadable::Idle;
            self.load_task = None;
        }
    }

    fn space_target(&self, cx: &App) -> Option<String> {
        let state = self.state.read(cx);
        let device = state
            .selected_chat_row()
            .map(|c| c.device_id.clone())
            .or_else(|| state.selected_space_row().map(|s| s.device_id.clone()))
            // A quick-chat canvas has no project: its models come from the
            // device the chat will run on.
            .or_else(|| {
                state
                    .scratch_pending
                    .then(|| state.effective_device_id())
                    .flatten()
            })?;
        (state.local_device_id.as_deref() != Some(device.as_str())).then_some(device)
    }

    /// Whether this picker set belongs to a Side Chat composer.
    pub fn is_side_chat(&self) -> bool {
        self.side_chat
    }

    /// Whether the catalog host offers Antigravity: its `ListModels` answered
    /// with rows (it refuses while Antigravity is off there, and older hosts
    /// don't know the harness).
    fn agy_offered(&self) -> bool {
        self.models
            .get(&HarnessId::Antigravity)
            .and_then(|slot| slot.ready())
            .is_some_and(|models| !models.is_empty())
    }

    /// The selected chat's row harness.
    fn row_harness(&self, cx: &App) -> Option<HarnessId> {
        self.state
            .read(cx)
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
            .map(|c| c.harness)
    }

    /// A committed chat's pick that crosses into or out of Antigravity and
    /// waits in the draft for the send ([`agy_crossing`]).
    fn crossing_draft(&self, cx: &App) -> bool {
        self.state.read(cx).selected_chat.is_some()
            && matches!(
                (self.row_harness(cx), self.config.harness),
                (Some(row), Some(draft)) if agy_crossing(row, draft)
            )
    }

    /// Effective harness: picked, or the chat's config, or the first listed.
    pub fn effective_harness(&self, cx: &App) -> Option<HarnessId> {
        if let Some(harness) = self.config.harness {
            return Some(harness);
        }
        if let Some(config) = self
            .state
            .read(cx)
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
        {
            return Some(config.harness);
        }
        // New-chat canvas: the remembered last-used harness (sticky defaults),
        // when the loaded catalog still offers it (the device may have
        // disabled it in Settings → Agents since).
        if let Some(harness) = self.defaults.harness {
            let offered = match self.harnesses.ready() {
                Some(_) if harness == HarnessId::Antigravity => self.agy_offered(),
                Some(list) => offered_harnesses(list).iter().any(|d| d.id == harness),
                None => true, // catalog not loaded yet — trust the memory
            };
            if offered {
                return Some(harness);
            }
        }
        // Fall back to the first OFFERED harness: the registry lists the mock
        // harness first, and resolving chips against it would boot the
        // new-chat canvas onto "Mock" instead of Pi + its default model (it
        // stays available under `CYPHER_HARNESS=mock`).
        self.harnesses
            .ready()
            .and_then(|list| offered_harnesses(list).first().map(|d| d.id))
    }

    /// Effective model id: the draft pick, the selected chat's config, or (on
    /// the new-chat canvas) the remembered last-used model for the harness.
    fn effective_model_id<'a>(&'a self, cx: &'a App) -> Option<&'a str> {
        if let Some(id) = self.config.model.as_deref() {
            return Some(id);
        }
        if let Some(chat) = self.state.read(cx).selected_chat_row() {
            return chat.config.as_ref().and_then(|c| c.model.as_deref());
        }
        let harness = self.effective_harness(cx)?;
        self.defaults.model_for(harness).map(|m| m.id.as_str())
    }

    /// Effective reasoning — always concrete once the model is known: the
    /// draft pick / chat config / remembered default, clamped to the selected
    /// model's ladder, falling back to the model's default level.
    fn effective_reasoning(&self, cx: &App) -> Option<ReasoningLevel> {
        let explicit = self.config.reasoning.or_else(|| {
            match self.state.read(cx).selected_chat_row() {
                Some(chat) => chat.config.as_ref().and_then(|c| c.reasoning),
                // New chat: the remembered last-used level.
                None => self.defaults.reasoning,
            }
        });
        if self.selected_model(cx).is_none() {
            // Catalog not loaded yet: show the explicit value as-is (nothing
            // to clamp against); it resolves to a concrete level on load.
            return explicit;
        }
        clamp_reasoning(explicit, &self.trait_ladder(cx))
    }

    /// The selected model — concrete from the moment the list loads: the
    /// effective id when the list still offers it, else the harness default.
    /// Pi keeps a missing explicit selection unresolved rather than silently
    /// sending the next prompt to a different provider.
    fn selected_model<'a>(&'a self, cx: &'a App) -> Option<&'a Model> {
        let harness = self.effective_harness(cx)?;
        let models = self.models.get(&harness)?.ready()?;
        match self.effective_model_id(cx) {
            Some(id) if harness == HarnessId::Pi && concrete_pi_model(id) => {
                models.iter().find(|m| m.id == id)
            }
            // A Claude chat runs the model its row names whatever the
            // catalog lists: never show another one in its place.
            Some(id) if harness == HarnessId::ClaudeCode => models.iter().find(|m| m.id == id),
            Some(id) => models
                .iter()
                .find(|m| m.id == id)
                .or_else(|| default_model(models)),
            None => default_model(models),
        }
    }

    /// Removing credentials or a provider must not silently select a different
    /// service for the next user message.
    pub fn unavailable_pi_model<'a>(&'a self, cx: &'a App) -> Option<&'a str> {
        if self.effective_harness(cx) != Some(HarnessId::Pi) {
            return None;
        }
        let id = self.effective_model_id(cx)?;
        let models = self.models.get(&HarnessId::Pi)?.ready()?;
        (concrete_pi_model(id) && !models.iter().any(|m| m.id == id)).then_some(id)
    }

    /// The explicit (non-default) option picks: the chat's persisted
    /// selections for existing chats, the draft's for the new-chat canvas.
    fn explicit_options(&self, cx: &App) -> serde_json::Map<String, serde_json::Value> {
        if self.crossing_draft(cx) {
            return self.config.model_options.clone();
        }
        match self
            .state
            .read(cx)
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
        {
            Some(config) => config.model_options.clone(),
            None => self.config.model_options.clone(),
        }
    }

    /// The fully-resolved config the composer threads into the Run request and
    /// `Mutate createChat`: concrete model + reasoning whenever the catalog is
    /// loaded (no "engine picks a default" passthrough).
    /// The resolved harness's steering mode, from the loaded descriptor list.
    /// `None` while the catalog is loading (callers should assume the common
    /// StepBoundary case and show nothing).
    pub fn resolved_steering_mode(&self, cx: &App) -> Option<cypher_proto::SteeringMode> {
        let harness = self.effective_harness(cx)?;
        self.harnesses
            .ready()
            .and_then(|list| list.iter().find(|d| d.id == harness))
            .map(|d| d.steering_mode)
    }

    pub fn resolved(&self, cx: &App) -> ResolvedRunConfig {
        ResolvedRunConfig {
            harness: self.effective_harness(cx),
            model: self
                .selected_model(cx)
                .map(|m| m.id.clone())
                // Catalog not loaded (offline): still send the id we know.
                .or_else(|| self.effective_model_id(cx).map(str::to_string)),
            reasoning: self.effective_reasoning(cx),
            model_options: {
                let mut options = self.explicit_options(cx);
                if switch_runtime_needed(self.row_harness(cx), self.effective_harness(cx)) {
                    options.insert(
                        cypher_proto::SWITCH_RUNTIME_OPTION.into(),
                        serde_json::Value::Bool(true),
                    );
                }
                options
            },
            sandbox: Some(self.effective_sandbox(cx)),
            computer_use: self.effective_computer_use_raw(cx),
        }
    }

    /// The chat's permission level: the selected chat's row, else the draft
    /// pick, else Standard.
    pub fn effective_sandbox(&self, cx: &App) -> SandboxLevel {
        let state = self.state.read(cx);
        if state.selected_chat.is_some()
            && let Some(config) = state.selected_chat_row().and_then(|c| c.config.as_ref())
        {
            return config.sandbox;
        }
        self.config.sandbox.unwrap_or(SandboxLevel::WorkspaceWrite)
    }

    // ---- open/close ----

    /// The picker that's open AND interactive — `None` while one animates out.
    fn open_kind(&self) -> Option<PickerKind> {
        self.open.as_open().copied()
    }

    /// The picker to render: open or mid-exit.
    fn mounted_kind(&self) -> Option<PickerKind> {
        self.open.get().copied()
    }

    /// Begin the exit animation (shared by every close path).
    fn animate_close(&mut self, cx: &mut Context<Self>) {
        self.model_thinking_slider.reset();
        self.cu_thinking_slider.reset();
        if self.open.begin_close() {
            cx.spawn(async move |view, cx| {
                cx.background_executor()
                    .timer(
                        motion::MENU_OUT
                            .total()
                            .saturating_add(std::time::Duration::from_millis(20)),
                    )
                    .await;
                view.update(cx, |pickers: &mut Self, cx| {
                    pickers.open.finish_close();
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.animate_close(cx);
        cx.notify();
    }

    /// Capture knob (`CYPHER_OPEN_DIALOG=model`): open the combined
    /// harness/model menu programmatically.
    pub fn open_model_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_kind() != Some(PickerKind::HarnessModel) {
            self.toggle(PickerKind::HarnessModel, window, cx);
        }
    }

    fn toggle(&mut self, kind: PickerKind, window: &mut Window, cx: &mut Context<Self>) {
        // Temporary Side Chat: only the unified model picker (which includes
        // Thinking + model options) is live — checkout/target stay fixed.
        if self.side_chat && kind != PickerKind::HarnessModel {
            return;
        }
        self.model_thinking_slider.reset();
        self.cu_thinking_slider.reset();
        // A press that found this picker open closes it — the card's
        // `on_mouse_down_out` already began the close on that same press,
        // so by click time the popup reads as closed and a plain toggle
        // would reopen it. A press while a DIFFERENT picker is open doesn't
        // count (see note_trigger_press_matching): that click switches.
        let pressed_open = self.open.take_press_was_open();
        if self.open_kind() == Some(kind) || pressed_open {
            self.animate_close(cx);
            cx.notify();
            return;
        }
        self.open.open(kind);
        // Clearing stale text emits Edited AFTER this function returns —
        // mute that one event so its reset can't clobber the highlight
        // anchored below (the no-op clear is also skipped for the same
        // reason).
        self.search_reset_muted = !self.search.read(cx).text().is_empty();
        self.search.update(cx, |input, cx| {
            input.set_placeholder("Search…", cx);
            if !input.text().is_empty() {
                input.set_text("", cx);
            }
        });
        // Prime the model picker's rail BEFORE anchoring the highlight (the
        // visible rows depend on it): the favorites view when stars exist —
        // t3 ModelPickerContent's initial selection — else the effective
        // harness. Locked chats stay on their own harness.
        if kind == PickerKind::HarnessModel {
            // A failure is not a permanent catalog: the remote device may
            // have installed its Runtime or connected a provider elsewhere.
            self.models
                .retain(|_, slot| !matches!(slot, Loadable::Error(_)));
            // Neither is a success: the host may have taken a background
            // Runtime update that bundles a new provider package
            // since this list was cached — nothing on the desktop observes
            // a remote host's Runtime version, so revalidate on open.
            self.revalidate_ready_models(cx);
            self.prefetch_models(cx);
            self.model_rail = if !self.harness_locked(cx) && !self.defaults.favorites.is_empty() {
                ModelRail::Favorites
            } else {
                ModelRail::Provider
            };
            if self.selected_provider.is_none() {
                self.selected_provider = self.viewed_provider(cx);
            }
        }
        if kind == PickerKind::ComputerUse {
            if self.state.read(cx).computer_use.is_none() {
                let root = self
                    .state
                    .read(cx)
                    .parent()
                    .unwrap_or_else(|| self.state.clone());
                root.update(cx, |s, cx| s.refresh_computer_use(cx));
            }
            self.models
                .retain(|_, slot| !matches!(slot, Loadable::Error(_)));
            self.revalidate_ready_models(cx);
            self.prefetch_models(cx);
            self.cu_model_rail = ModelRail::Provider;
            self.cu_selected_provider = self.cu_dedicated_provider(cx).or_else(|| {
                let tabs = self.cu_provider_tabs(cx);
                self.viewed_provider(cx)
                    .filter(|p| tabs.contains(p))
                    .or_else(|| tabs.into_iter().next())
            });
        }
        // The keyboard-nav highlight starts ON the selected row — row 0
        // otherwise reads as a second active row (user report).
        self.active = match kind {
            PickerKind::Checkout => match self.config.checkout {
                CheckoutKind::Local => 0,
                CheckoutKind::NewWorktree => 1,
            },
            PickerKind::Branch => self.selected_ref_index(cx),
            PickerKind::HarnessModel => self.selected_model_index(cx),
            PickerKind::ComputerUse => self.cu_selected_model_index(cx),
            PickerKind::Space => self.selected_space_index(cx),
            PickerKind::Device => self.selected_device_index(cx),
            PickerKind::Permissions => {
                let current = self.effective_sandbox(cx);
                PERMISSION_LEVELS
                    .iter()
                    .position(|entry| entry.level == current)
                    .unwrap_or(1)
            }
        };
        if kind == PickerKind::HarnessModel {
            self.model_scroll.set_offset(gpui::Point::default());
            self.model_scroll.scroll_to_item(self.active);
        }
        if kind == PickerKind::ComputerUse {
            self.cu_model_scroll.set_offset(gpui::Point::default());
            if self.active != NO_ACTIVE_ROW {
                self.cu_model_scroll.scroll_to_item(self.active);
            }
        }
        // Searchable pickers focus the filter input (it sits inside the frame,
        // so the frame's key handler still sees arrows/Enter); the rest focus
        // the frame itself for pure keyboard nav.
        match kind {
            PickerKind::Branch => {
                self.switch_error = None; // stale mid-session failures don't linger
                let handle = self.search.read(cx).focus_handle(cx);
                self.search.update(cx, |input, cx| {
                    input.set_placeholder("Search refs…", cx);
                });
                window.focus(&handle, cx);
            }
            PickerKind::Space => {
                let handle = self.search.read(cx).focus_handle(cx);
                self.search.update(cx, |input, cx| {
                    input.set_placeholder("Search projects…", cx);
                });
                window.focus(&handle, cx);
            }
            PickerKind::Device => {
                let handle = self.search.read(cx).focus_handle(cx);
                self.search.update(cx, |input, cx| {
                    input.set_placeholder("Search devices…", cx);
                });
                window.focus(&handle, cx);
            }
            PickerKind::HarnessModel | PickerKind::ComputerUse => {
                let handle = self.search.read(cx).focus_handle(cx);
                self.search.update(cx, |input, cx| {
                    input.set_placeholder("Search models…", cx);
                });
                window.focus(&handle, cx);
            }
            _ => window.focus(&self.focus, cx),
        }
        match kind {
            // Force: the checkout state moves under us (a send mints a
            // worktree+branch, terminals switch refs) — every open
            // revalidates, keeping stale rows visible until fresh ones land.
            PickerKind::Branch | PickerKind::Checkout => self.ensure_refs(true, cx),
            PickerKind::HarnessModel | PickerKind::ComputerUse => {
                // Force: the enabled set moves under us (Settings → Agents,
                // possibly from another viewer) — every open revalidates,
                // keeping current rows visible until the fresh catalog lands.
                self.ensure_harnesses(true, cx);
                self.prefetch_models(cx);
            }
            // Projects, devices and levels are already synced state — nothing to load.
            PickerKind::Space | PickerKind::Device | PickerKind::Permissions => {}
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests;
