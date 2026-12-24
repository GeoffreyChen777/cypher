//! HarnessRegistry — the engine's harness catalog: eager instances (mock) plus lazy
//! slots resolved on first use (Pi). Lazy slots carry a static descriptor so
//! `ListHarnesses` never forces a spawn.
//!
//! Also owns the device's harness ENABLEMENT (Settings → Agents): which harnesses
//! this device's composer offers, persisted in `{data_dir}/harness-prefs.json`.
//! Per-device because CLI installs are — a viewer retargets the settings page at
//! another device and edits THAT device's set over the forwarded RPCs.
//!
//! The native Claude runtime (docs/design/runtimes.md, D1) revives the
//! `claude-code` id. Its slot is HIDDEN: never listed by `ListHarnesses`,
//! never in the enabled set, so no picker offers it as a harness. Chats reach
//! it through the host's routing ([`route_claude_native`]): every
//! Claude-subscription pick (`claude-bridge/<id>`) runs on it, since phase 4b
//! deleted Pi's bridge and Settings → Agents' "Run Claude models natively"
//! with it (docs/design/runtimes.md §15.14); a `claude-code` chat without the
//! native marker, or a Pi chat with history on such a pick, hands off on its
//! next send (`session::native::runtime_switch`). With no driver in the
//! installed Runtime (1.5.2.6 and older) such a chat's run fails saying the
//! Runtime needs its update, which Cypher installs by itself.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::util::lock;
use cypher_harness::{Harness, HarnessError, mock::MockHarness};
use cypher_proto::{AgentEvent, DoneStatus, HarnessId, ReasoningLevel, SteeringMode};

/// Display name of a retired harness. Its id still decodes so legacy chats
/// load and sync, but no driver is registered for it.
fn retired_harness_name(id: HarnessId) -> Option<&'static str> {
    match id {
        HarnessId::ClaudeCode => Some("Claude Code"),
        HarnessId::Codex => Some("Codex"),
        HarnessId::Cursor => Some("Cursor"),
        HarnessId::Grok => Some("Grok"),
        HarnessId::Hermes => Some("Hermes"),
        HarnessId::Pi | HarnessId::Mock | HarnessId::Antigravity => None,
    }
}

/// What `ListHarnesses` reports per harness.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessDescriptor {
    pub id: HarnessId,
    pub name: String,
    pub supports_steering: bool,
    pub steering_mode: SteeringMode,
    pub reasoning_levels: Vec<ReasoningLevel>,
    /// Whether the agent's CLI is present on the listing device (the settings
    /// enable-gate). Defaults true so catalogs from engines predating the
    /// field never read as uninstallable.
    #[serde(default = "default_installed")]
    pub installed: bool,
    /// Whether the listing device offers this harness (Settings → Agents).
    /// `None` — the catalog came from an engine predating the setting — means
    /// "unknown": consumers fall back to [`default_enabled`] membership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

fn default_installed() -> bool {
    true
}

/// The out-of-the-box enabled set. Pi is the only production harness.
pub fn default_enabled() -> Vec<HarnessId> {
    vec![HarnessId::Pi]
}

/// A descriptor's effective enabled flag ([`default_enabled`] membership when
/// the catalog predates the setting).
pub fn descriptor_enabled(descriptor: &HarnessDescriptor) -> bool {
    descriptor
        .enabled
        .unwrap_or_else(|| default_enabled().contains(&descriptor.id))
}

fn describe(harness: &dyn Harness) -> HarnessDescriptor {
    HarnessDescriptor {
        id: harness.id(),
        name: harness.display_name().to_string(),
        supports_steering: harness.supports_steering(),
        steering_mode: harness.steering_mode(),
        reasoning_levels: harness.reasoning_levels().to_vec(),
        installed: harness.installed(),
        enabled: None,
    }
}

/// The persisted shape of `harness-prefs.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct HarnessPrefsFile {
    /// `None` = the user never touched the setting → the default set.
    /// (A `claudeNative` key that Settings → Agents' "Run Claude models
    /// natively" wrote before phase 4b is ignored.)
    enabled: Option<Vec<HarnessId>>,
    /// Settings → Providers → Antigravity (beta): `None` until either auto-
    /// connected (when the local agy CLI is already signed in) or explicitly
    /// turned off (`Some(false)` via Disconnect). Persisting `Some(false)`
    /// ensures Cypher respects Disconnect instead of reconnecting on its own.
    /// Kept apart from `enabled`, whose ids a shipped client decodes
    /// strictly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    antigravity: Option<bool>,
}

/// Outcome of [`HarnessRegistry::probe_and_auto_connect_agy`].
pub struct AgyProbeOutcome {
    pub reply: Result<cypher_harness::agy::probe::ProbeReply, HarnessError>,
    /// Set when the CLI was signed in and auto-connect tried to install or
    /// update Cypher's agy plugin, and `agy plugin install` failed.
    pub plugin_error: Option<String>,
}

/// What an Antigravity run says while the setting is off.
pub const AGY_OFF: &str =
    "Antigravity is off on this computer. Connect it in Settings → Providers → Antigravity (beta).";

/// Dev override of the agy driver entry point (a worktree's
/// `pi-runtime/agy-driver/main.mjs`).
const AGY_DRIVER_ENV: &str = "AGY_DRIVER";

/// Dev override of the driver entry point (a worktree's
/// `pi-runtime/claude-driver/main.mjs` instead of the installed Runtime's).
const CLAUDE_DRIVER_ENV: &str = "CLAUDE_DRIVER";

/// The error a legacy (unmarked) `claude-code` chat's send gets: what every
/// retired harness answers.
pub fn legacy_claude_error() -> HarnessError {
    HarnessError::Unsupported(format!(
        "{} chats are no longer supported; start a new Pi chat",
        retired_harness_name(HarnessId::ClaudeCode).unwrap_or("Claude Code")
    ))
}

/// The CC model a native Claude chat runs: the pick with `claude-bridge/`
/// stripped, a bare CC id as is, else (a pick of another provider, or
/// none) the chat's own model, stripped the same way.
pub fn native_claude_model(picked: Option<&str>, chat_model: Option<&str>) -> Option<String> {
    let cc = |model: &str| -> Option<String> {
        let model = cypher_proto::claude_subscription_model(model).unwrap_or(model);
        (!model.is_empty() && !model.contains('/')).then(|| model.to_string())
    };
    picked.and_then(cc).or_else(|| chat_model.and_then(cc))
}

/// Where a one-shot run of a configured helper model goes (the title model,
/// Context recovery's model, the handoff summary): a Claude-subscription
/// pick (`claude-bridge/<id>`) runs on the Claude runtime as its CC id, any
/// other model on Pi (docs/design/runtimes.md §15.14). Pi has no Claude
/// provider: with no driver in the Runtime the run fails there, saying so.
pub fn one_shot_route(model: &str) -> (HarnessId, String) {
    match cypher_proto::claude_subscription_model(model) {
        Some(cc) => (HarnessId::ClaudeCode, cc.to_owned()),
        None => (HarnessId::Pi, model.to_owned()),
    }
}

/// The routing rule for a run the host is about to dispatch
/// (docs/design/runtimes.md §13, §15.14), after any handoff:
///
/// - a chat marked native ([`cypher_proto::Chat::is_claude_native`]) runs on
///   `claude-code` whatever the request says, its model the CC id (a
///   `claude-bridge/` pick is stripped; a pick of another provider keeps the
///   chat's own model — switching class is the handoff's);
/// - a chat's FIRST run (`fresh`: no harness session yet) on Pi with a
///   `claude-bridge/<model>` pick (the Claude subscription's wire name, which
///   shipped clients send) becomes a native chat: `claude-code`, model
///   `<model>`, and the caller stamps the marker;
/// - anything else is unchanged (a legacy `claude-code` chat stays retired).
///
/// Returns the harness to dispatch on and whether to stamp the marker.
pub fn route_claude_native(
    native_chat: bool,
    chat_model: Option<&str>,
    fresh: bool,
    harness: HarnessId,
    request: &mut cypher_proto::RunRequest,
) -> (HarnessId, bool) {
    let picked = request.model.as_deref().unwrap_or("");
    if native_chat {
        request.model = native_claude_model(request.model.as_deref(), chat_model);
        request.harness = Some(HarnessId::ClaudeCode);
        return (HarnessId::ClaudeCode, false);
    }
    if fresh
        && harness == HarnessId::Pi
        && let Some(model) = cypher_proto::claude_subscription_model(picked)
    {
        request.model = Some(model.to_string());
        request.harness = Some(HarnessId::ClaudeCode);
        return (HarnessId::ClaudeCode, true);
    }
    (harness, false)
}

type Factory = Box<dyn Fn() -> Result<Arc<dyn Harness>, HarnessError> + Send + Sync>;
type InstalledProbe = Box<dyn Fn() -> bool + Send + Sync>;

enum Slot {
    Ready(Arc<dyn Harness>),
    Lazy {
        descriptor: HarnessDescriptor,
        /// Re-run on every `descriptors()` call — a CLI installed mid-session
        /// shows up on the next settings/picker open, no restart needed.
        installed: InstalledProbe,
        factory: Factory,
    },
}

pub struct HarnessRegistry {
    slots: Mutex<HashMap<HarnessId, Slot>>,
    order: Mutex<Vec<HarnessId>>,
    /// This device's enabled set; `None` inner value = the default set.
    prefs: Mutex<HarnessPrefsFile>,
    /// Where the prefs persist; `None` (tests, bare registries) skips writes.
    prefs_path: Mutex<Option<PathBuf>>,
    /// The Antigravity harness, when this host has a Runtime: its slot's
    /// instance, kept typed for Settings (status, sign-in, plugin).
    agy: Mutex<Option<Arc<cypher_harness::agy::AgyHarness>>>,
    /// Serializes Antigravity probes and auto-connect plugin installs so
    /// concurrent `ListModels` and `GetAntigravityStatus` calls never race
    /// `agy plugin install` or double-spawn probes.
    agy_connect_lock: tokio::sync::Mutex<()>,
    /// Last time a passive auto-connect probe saw agy signed out or failed,
    /// so repeated picker opens don't spam-spawn agy while signed out.
    agy_last_miss: Mutex<Option<std::time::Instant>>,
    /// The background model service of helper completions (progress
    /// readings, titles, summaries); `None` without a Runtime.
    model_service: Mutex<Option<crate::session::model_service::ModelService>>,
    /// The display names of the models `ListModels` has answered with, by
    /// id and by bare id (the part after the provider), for the message
    /// strip's answered-model label (round 7, A12).
    model_labels: Mutex<HashMap<String, String>>,
}

/// Ids whose slot is never listed nor offered (see the module docs).
/// Antigravity's too: `ListHarnesses` decodes strictly on shipped clients
/// (an unknown id fails the whole list), so new clients learn of it from
/// `GetAntigravityStatus` instead.
fn hidden(id: HarnessId) -> bool {
    matches!(id, HarnessId::ClaudeCode | HarnessId::Antigravity)
}

impl Default for HarnessRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl HarnessRegistry {
    pub fn new() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
            prefs: Mutex::new(HarnessPrefsFile::default()),
            prefs_path: Mutex::new(None),
            agy: Mutex::new(None),
            agy_connect_lock: tokio::sync::Mutex::new(()),
            agy_last_miss: Mutex::new(None),
            model_service: Mutex::new(None),
            model_labels: Mutex::new(HashMap::new()),
        }
    }

    /// Remember the display names of listed models (round 7, A12).
    fn note_labels(&self, models: &[cypher_proto::Model]) {
        let mut labels = lock(&self.model_labels);
        for model in models {
            let label = model.label.trim();
            if label.is_empty() || label == model.id {
                continue;
            }
            labels.insert(model.id.clone(), label.to_owned());
            if let Some((_, bare)) = model.id.rsplit_once('/') {
                labels
                    .entry(bare.to_owned())
                    .or_insert_with(|| label.to_owned());
            }
        }
    }

    /// The display name of an answering model id, when a listing named it:
    /// the exact id first, then its bare id (a harness reports `gpt-5` for
    /// the catalogue's `openai/gpt-5`).
    pub fn model_label(&self, id: &str) -> Option<String> {
        let labels = lock(&self.model_labels);
        labels.get(id).cloned().or_else(|| {
            id.rsplit_once('/')
                .and_then(|(_, bare)| labels.get(bare).cloned())
        })
    }

    /// Serve helper completions from `service` ([`crate::session::helper_model`]).
    pub fn set_model_service(&self, service: crate::session::model_service::ModelService) {
        *lock(&self.model_service) = Some(service);
    }

    /// The background model service, when this registry has one.
    pub fn model_service(&self) -> Option<crate::session::model_service::ModelService> {
        lock(&self.model_service).clone()
    }

    /// Install the Antigravity harness in its hidden slot.
    pub fn register_agy(&self, harness: Arc<cypher_harness::agy::AgyHarness>) {
        *lock(&self.agy) = Some(harness.clone());
        self.slots().insert(
            HarnessId::Antigravity,
            Slot::Ready(harness as Arc<dyn Harness>),
        );
    }

    /// The Antigravity harness, whether or not it is enabled.
    pub fn agy(&self) -> Option<Arc<cypher_harness::agy::AgyHarness>> {
        lock(&self.agy).clone()
    }

    /// Settings → Providers → Antigravity (beta): on while connected.
    pub fn agy_enabled(&self) -> bool {
        self.prefs().antigravity == Some(true)
    }

    /// Whether the owner explicitly clicked Disconnect (`"antigravity": false`
    /// in `harness-prefs.json`). Suppresses auto-connect until they Connect.
    pub fn agy_explicitly_disabled(&self) -> bool {
        self.prefs().antigravity == Some(false)
    }

    /// Whether Cypher may automatically connect Antigravity when the local
    /// `agy` CLI is signed in: true unless the owner explicitly disconnected.
    pub fn agy_auto_connect_allowed(&self) -> bool {
        !self.agy_explicitly_disabled()
    }

    /// Turn Antigravity on or off and persist. Turning it on needs the
    /// driver in the Runtime and the owner's agy.
    pub fn set_agy_enabled(&self, on: bool) -> Result<(), String> {
        self.validate_agy_enable(on)?;
        if let Some(agy) = self.agy() {
            agy.forget_models();
        }
        *lock(&self.agy_last_miss) = None;
        self.prefs().antigravity = Some(on);
        self.persist_prefs();
        Ok(())
    }

    fn validate_agy_enable(&self, on: bool) -> Result<(), String> {
        if on {
            let Some(agy) = self.agy() else {
                return Err(cypher_harness::agy::NEEDS_RUNTIME_UPDATE.into());
            };
            if !agy.driver_present() {
                return Err(cypher_harness::agy::NEEDS_RUNTIME_UPDATE.into());
            }
            if agy.agy_path().is_none() {
                return Err(cypher_harness::agy::AGY_NOT_INSTALLED.into());
            }
        }
        Ok(())
    }

    /// Enable Antigravity after auto-connect without dropping the freshly
    /// cached model list from the probe that just succeeded.
    fn enable_agy_keeping_cache(&self) -> Result<(), String> {
        self.validate_agy_enable(true)?;
        *lock(&self.agy_last_miss) = None;
        self.prefs().antigravity = Some(true);
        self.persist_prefs();
        Ok(())
    }

    /// Whether Cypher's agy plugin needs installing or updating for `harness`.
    fn agy_plugin_needs_connect(harness: &cypher_harness::agy::AgyHarness) -> bool {
        harness.plugins_home().as_deref().is_some_and(|home| {
            cypher_harness::agy::detect::plugin_status(home, harness.plugin_bundle().as_deref())
                .state
                != "connected"
        })
    }

    /// Probe the local `agy` CLI over ACP (`listModels`, no prompt, no quota,
    /// never reading tokens) and, when the CLI is signed in and the owner has
    /// not explicitly disconnected, automatically install/update Cypher's
    /// gate plugin and enable Antigravity.
    ///
    /// When `passive` is true (called from `ListModels`), returns `None`
    /// without spawning if auto-connect is suppressed, already connected with
    /// an up-to-date plugin, within the 30s signed-out cooldown, or if `agy`
    /// is missing/unsupported. When `passive` is false (explicit Settings
    /// probe), always probes live and still auto-connects when allowed.
    pub async fn probe_and_auto_connect_agy(&self, passive: bool) -> Option<AgyProbeOutcome> {
        const COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);
        let _guard = self.agy_connect_lock.lock().await;
        let harness = self.agy()?;
        if !harness.driver_present() {
            return None;
        }
        let agy_path = harness.agy_path()?;
        if passive {
            if !self.agy_auto_connect_allowed() {
                return None;
            }
            if self.agy_enabled() && !Self::agy_plugin_needs_connect(&harness) {
                return None;
            }
            if lock(&self.agy_last_miss).is_some_and(|at| at.elapsed() < COOLDOWN) {
                return None;
            }
        }
        let version = cypher_harness::agy::detect::agy_version(&agy_path).await;
        let supported = version.as_deref().is_some_and(|v| {
            cypher_harness::agy::detect::version_at_least(
                v,
                cypher_harness::agy::detect::MIN_AGY_VERSION,
            )
        });
        if passive && !supported {
            return None;
        }
        let cwd = std::env::temp_dir().display().to_string();
        let reply = harness.list_models(&cwd).await;
        let mut plugin_error = None;
        match &reply {
            Ok(cypher_harness::agy::probe::ProbeReply::Models(frame)) => {
                *lock(&self.agy_last_miss) = None;
                harness.cache_models_from_frame(frame);
                if self.agy_auto_connect_allowed() && supported {
                    let mut plugin_ok = true;
                    if Self::agy_plugin_needs_connect(&harness) {
                        match harness.plugin_bundle() {
                            Some(bundle) => {
                                if let Err(err) =
                                    cypher_harness::agy::detect::connect_plugin(&agy_path, &bundle)
                                        .await
                                {
                                    tracing::warn!(
                                        error = %err,
                                        "Antigravity auto-connect plugin install failed"
                                    );
                                    plugin_error = Some(err);
                                    plugin_ok = false;
                                }
                            }
                            None => {
                                plugin_ok = false;
                            }
                        }
                    }
                    if plugin_ok && !self.agy_enabled() {
                        if let Err(err) = self.enable_agy_keeping_cache() {
                            tracing::warn!(error = %err, "Antigravity auto-connect enable failed");
                        } else {
                            tracing::info!("Antigravity auto-connected (local CLI signed in)");
                        }
                    }
                }
            }
            Ok(cypher_harness::agy::probe::ProbeReply::Auth {
                signed_in: false, ..
            })
            | Err(_) => {
                *lock(&self.agy_last_miss) = Some(std::time::Instant::now());
            }
            Ok(_) => {}
        }
        Some(AgyProbeOutcome {
            reply,
            plugin_error,
        })
    }

    fn slots(&self) -> MutexGuard<'_, HashMap<HarnessId, Slot>> {
        lock(&self.slots)
    }

    fn order(&self) -> MutexGuard<'_, Vec<HarnessId>> {
        lock(&self.order)
    }

    fn prefs(&self) -> MutexGuard<'_, HarnessPrefsFile> {
        lock(&self.prefs)
    }

    /// Load `harness-prefs.json` from the engine data dir and remember the
    /// path for writes. Corrupt/missing files fall back to the default set.
    pub fn load_prefs(&self, data_dir: &Path) {
        let path = data_dir.join("harness-prefs.json");
        let loaded = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<HarnessPrefsFile>(&text).ok())
            .unwrap_or_default();
        *self.prefs() = loaded;
        *lock(&self.prefs_path) = Some(path);
    }

    /// The enabled set in effect (the default set until the user edits it).
    /// Ids no longer registered (a retired harness in an old prefs file) are
    /// ignored; a set left empty by that falls back to the default set.
    pub fn enabled_set(&self) -> Vec<HarnessId> {
        let set: Vec<HarnessId> = self.prefs().enabled.clone().unwrap_or_else(default_enabled);
        let slots = self.slots();
        let set: Vec<HarnessId> = set
            .into_iter()
            .filter(|id| slots.contains_key(id) && !hidden(*id))
            .collect();
        if set.is_empty() {
            default_enabled()
        } else {
            set
        }
    }

    /// Whether this device's CLI probe passes for `id` (no spawn, no resolve).
    fn installed_for(&self, id: HarnessId) -> bool {
        match self.slots().get(&id) {
            Some(Slot::Ready(harness)) => harness.installed(),
            Some(Slot::Lazy { installed, .. }) => installed(),
            None => false,
        }
    }

    /// Flip one harness's enablement and persist. Refuses unknown harnesses,
    /// enabling one whose CLI is missing (the settings gate, enforced where
    /// the state lives), and disabling the last enabled harness.
    pub fn set_enabled(&self, id: HarnessId, on: bool) -> Result<(), String> {
        if !self.slots().contains_key(&id) || hidden(id) {
            return Err(format!("unknown harness {id:?}"));
        }
        if on && !self.installed_for(id) {
            return Err(format!("{id:?} CLI is not installed on this device"));
        }
        let mut set = self.enabled_set();
        match (on, set.contains(&id)) {
            (true, false) => set.push(id),
            (false, true) => {
                if set.len() == 1 {
                    return Err("cannot disable the last enabled harness".into());
                }
                set.retain(|h| *h != id);
            }
            _ => return Ok(()),
        }
        self.prefs().enabled = Some(set);
        self.persist_prefs();
        Ok(())
    }

    /// Whether `id`'s slot is there and its presence probe passes (a stat or
    /// two; never spawns).
    pub fn installed(&self, id: HarnessId) -> bool {
        self.installed_for(id)
    }

    /// Whether the Claude runtime can run here: its slot is there and the
    /// installed Runtime has the driver (a stat or two; never spawns).
    pub fn claude_runtime_installed(&self) -> bool {
        self.installed_for(HarnessId::ClaudeCode)
    }

    /// [`one_shot_route`] on this device.
    pub fn one_shot_route(&self, model: &str) -> (HarnessId, String) {
        one_shot_route(model)
    }

    /// Best-effort atomic write (temp + rename, the ui-settings pattern).
    fn persist_prefs(&self) {
        let Some(path) = lock(&self.prefs_path).clone() else {
            return;
        };
        let json = match serde_json::to_string_pretty(&*self.prefs()) {
            Ok(json) => json,
            Err(err) => {
                tracing::warn!(error = %err, "harness-prefs serialize failed");
                return;
            }
        };
        let tmp = path.with_extension("json.tmp");
        if let Err(err) = std::fs::write(&tmp, json).and_then(|()| std::fs::rename(&tmp, &path)) {
            tracing::warn!(error = %err, "harness-prefs save failed");
        }
    }

    /// Register a slot that is resolved like any other but never listed
    /// (the native Claude runtime's). `installed` is its presence probe, as
    /// for [`Self::register_lazy`].
    fn register_hidden_lazy(&self, id: HarnessId, installed: InstalledProbe, factory: Factory) {
        self.slots().insert(
            id,
            Slot::Lazy {
                descriptor: HarnessDescriptor {
                    id,
                    name: String::new(),
                    supports_steering: true,
                    steering_mode: SteeringMode::StepBoundary,
                    reasoning_levels: Vec::new(),
                    installed: true,
                    enabled: None,
                },
                installed,
                factory,
            },
        );
    }

    pub fn register(&self, harness: Arc<dyn Harness>) {
        let id = harness.id();
        if self.slots().insert(id, Slot::Ready(harness)).is_none() {
            self.order().push(id);
        }
    }

    /// Register a slot resolved on first `resolve` (the factory result is
    /// cached). `installed` is the CLI-presence probe run per `descriptors()`
    /// call; it must never spawn.
    pub fn register_lazy(
        &self,
        descriptor: HarnessDescriptor,
        installed: InstalledProbe,
        factory: Factory,
    ) {
        let id = descriptor.id;
        if self
            .slots()
            .insert(
                id,
                Slot::Lazy {
                    descriptor,
                    installed,
                    factory,
                },
            )
            .is_none()
        {
            self.order().push(id);
        }
    }

    /// Swap an existing lazy slot's factory in place, leaving its order entry
    /// and descriptor untouched. Used by [`default_registry_with_bridge`] to
    /// arm the Pi slot with the engine bridge URL — `remove` + `register_lazy`
    /// would push a second order entry (Pi listed twice).
    fn replace_lazy_factory(&self, id: HarnessId, factory: Factory) {
        let mut slots = self.slots();
        match slots.get_mut(&id) {
            Some(Slot::Lazy { factory: slot, .. }) => *slot = factory,
            _ => panic!("replace_lazy_factory: {id:?} has no lazy slot to replace"),
        }
    }

    /// Drop cached model/command discovery for an already-resolved harness.
    /// Lazy slots are left untouched — they have nothing cached yet.
    pub fn invalidate_discovery(&self, id: HarnessId) {
        let slots = self.slots();
        if let Some(Slot::Ready(harness)) = slots.get(&id) {
            harness.invalidate_discovery();
        }
    }

    pub fn resolve(&self, id: HarnessId) -> Result<Arc<dyn Harness>, HarnessError> {
        // Off by default: no run, model list or command list of the
        // production agy slot ([`Self::register_agy`]) until the owner turns
        // it on. (A harness a test registers under the id is its own.)
        if id == HarnessId::Antigravity && self.agy().is_some() && !self.agy_enabled() {
            return Err(HarnessError::Unsupported(AGY_OFF.into()));
        }
        let mut slots = self.slots();
        match slots.get(&id) {
            Some(Slot::Ready(harness)) => Ok(harness.clone()),
            Some(Slot::Lazy { factory, .. }) => {
                let harness = factory()?;
                slots.insert(id, Slot::Ready(harness.clone()));
                Ok(harness)
            }
            None => Err(match retired_harness_name(id) {
                Some(name) => HarnessError::Unsupported(format!(
                    "{name} chats are no longer supported; start a new Pi chat"
                )),
                None => HarnessError::NotInstalled(format!("{id:?}")),
            }),
        }
    }

    /// Return the already-instantiated harness for `id`, without triggering
    /// lazy factories or enablement errors. Used by fast read-only probes
    /// (such as background-activity checks during warm-pool eviction).
    pub fn resolved(&self, id: HarnessId) -> Option<Arc<dyn Harness>> {
        match self.slots().get(&id) {
            Some(Slot::Ready(harness)) => Some(harness.clone()),
            _ => None,
        }
    }

    /// Every already-instantiated harness registered in this registry.
    pub fn ready_harnesses(&self) -> Vec<Arc<dyn Harness>> {
        self.slots()
            .values()
            .filter_map(|slot| match slot {
                Slot::Ready(harness) => Some(harness.clone()),
                Slot::Lazy { .. } => None,
            })
            .collect()
    }

    /// The models `ListModels` answers for `id`. Pi's catalogue also lists
    /// the Claude runtime's own models under the Claude subscription's wire
    /// name (`claude-bridge/<cc id>`, [`cypher_proto::CLAUDE_SUBSCRIPTION_PROVIDER`],
    /// docs/design/runtimes.md §15.14), the rows every shipped client lists,
    /// picks and names Claude models by, while the Runtime carries the
    /// driver (with none, there is nothing to run them on). Pi's own rows of
    /// that provider never show: an older Runtime's pi-claude-bridge still
    /// lists them, but this host runs every such pick on the Claude runtime.
    ///
    /// The two runtimes list side by side, and neither one's failure hides
    /// the other's rows (docs/design/relay-links-2.md): the Claude list never
    /// fails Pi's (no rows are no Claude models), and a Pi that can't list
    /// still answers with the Claude rows, its error logged. The reply is a
    /// bare list on the wire, so only with no rows at all is Pi's error the
    /// answer, as before.
    pub async fn list_models(
        &self,
        id: HarnessId,
    ) -> Result<Vec<cypher_proto::Model>, HarnessError> {
        let models = self.list_models_unlabelled(id).await?;
        self.note_labels(&models);
        Ok(models)
    }

    async fn list_models_unlabelled(
        &self,
        id: HarnessId,
    ) -> Result<Vec<cypher_proto::Model>, HarnessError> {
        if id == HarnessId::Antigravity && self.agy().is_some() {
            let _ = self.probe_and_auto_connect_agy(true).await;
        }
        let harness = self.resolve(id)?;
        if id != HarnessId::Pi {
            return harness.models().await;
        }
        let claude = async {
            if !self.installed_for(HarnessId::ClaudeCode) {
                return Vec::new();
            }
            match self.resolve(HarnessId::ClaudeCode) {
                Ok(harness) => harness.models().await.unwrap_or_default(),
                Err(_) => Vec::new(),
            }
        };
        let (pi, claude) = futures::join!(harness.models(), claude);
        let claude: Vec<_> = claude
            .into_iter()
            .map(|model| cypher_proto::Model {
                id: format!(
                    "{}/{}",
                    cypher_proto::CLAUDE_SUBSCRIPTION_PROVIDER,
                    model.id
                ),
                ..model
            })
            .collect();
        let mut models = match pi {
            Ok(models) => models,
            Err(err) if !claude.is_empty() => {
                tracing::warn!(error = %err, "Pi's models couldn't be listed; listing the Claude runtime's alone");
                Vec::new()
            }
            Err(err) => return Err(err),
        };
        models.retain(|model| cypher_proto::claude_subscription_model(&model.id).is_none());
        models.extend(claude);
        Ok(models)
    }

    /// Catalog for `ListHarnesses` — never forces a lazy resolve.
    pub fn descriptors(&self) -> Vec<HarnessDescriptor> {
        let enabled = self.enabled_set();
        let slots = self.slots();
        self.order()
            .iter()
            .filter_map(|id| {
                let mut descriptor = match slots.get(id) {
                    Some(Slot::Ready(harness)) => describe(harness.as_ref()),
                    Some(Slot::Lazy {
                        descriptor,
                        installed,
                        ..
                    }) => HarnessDescriptor {
                        installed: installed(),
                        ..descriptor.clone()
                    },
                    None => return None,
                };
                descriptor.enabled = Some(enabled.contains(id));
                Some(descriptor)
            })
            .collect()
    }
}

/// The production registry: MockHarness (hidden from production pickers) plus lazy
/// slots resolved through `cypher_harness` on first use (subprocess discovery only
/// happens when a run/model call actually needs it).
///
/// `pi_sessions_root` is the cypher-owned pi session store the pi harness points
/// `pi --mode rpc --session-dir` at (callers pass
/// `profile.store_root().join("agent-sessions")`).
/// [`default_registry`] with the optional Cypher bridge: production assembly
/// passes the instance's private Unix socket path so pi children get `CYPHER_ENGINE_SOCKET`
/// and the subagents extension can reach the engine's `StartSubagent` /
/// `WatchAgentEvents` bridge. Test-only assembly keeps `None` (no IPC server).
pub fn default_registry_with_bridge(
    pi_sessions_root: PathBuf,
    engine_socket: Option<String>,
) -> HarnessRegistry {
    default_registry_with_bridge_and_runtime(pi_sessions_root, engine_socket, None)
}

/// Production registry with a Cypher-owned Pi runtime. The executable path is
/// fixed even before first-run installation; the Pi descriptor therefore
/// transitions from unavailable to available as soon as the runtime manager
/// atomically publishes `current`, without ever falling back to system Pi.
pub fn default_registry_with_bridge_and_runtime(
    pi_sessions_root: PathBuf,
    engine_socket: Option<String>,
    runtime: Option<crate::pi::runtime::PiRuntimePaths>,
) -> HarnessRegistry {
    let registry = default_registry_with_runtime(pi_sessions_root.clone(), runtime.clone());
    if let Some(runtime) = &runtime {
        register_claude(&registry, runtime, engine_socket.clone());
        register_agy(&registry, runtime, engine_socket.clone());
        registry.set_model_service(crate::session::model_service::ModelService::for_runtime(
            runtime,
        ));
    }
    if let Some(url) = engine_socket {
        // Re-arm the plain Pi slot IN PLACE with a bridge-aware PiHarness:
        // every pi child gets the local engine IPC WebSocket as
        // `CYPHER_ENGINE_SOCKET` (the subagents extension's StartSubagent /
        // WatchAgentEvents bridge). The slot's order entry is untouched, so
        // Pi stays listed exactly once.
        let pi_sessions = pi_sessions_root;
        registry.replace_lazy_factory(
            HarnessId::Pi,
            Box::new(move || {
                let mut harness = cypher_harness::pi::PiHarness::new(pi_sessions.clone())
                    .with_engine_bridge(Some(url.clone()));
                if let Some(runtime) = &runtime {
                    harness = harness
                        .with_executable(runtime.executable.clone())
                        .with_runtime_environment(
                            runtime.agent_dir.clone(),
                            runtime.package_dir.clone(),
                        )
                        .with_support_dir(runtime.support_dir());
                }
                Ok(Arc::new(harness) as Arc<dyn Harness>)
            }),
        );
    }
    registry
}

/// The native Claude runtime's hidden slot: `node <runtime>/claude-driver/
/// main.mjs` (or `CYPHER_CLAUDE_DRIVER`), per-chat state under the device
/// root. Also sweeps the `bash` groups a previous engine's drivers left
/// (§6.3), off the boot path.
fn register_claude(
    registry: &HarnessRegistry,
    runtime: &crate::pi::runtime::PiRuntimePaths,
    engine_socket: Option<String>,
) {
    let state_dir = runtime
        .root
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| runtime.root.clone());
    let build = {
        let runtime = runtime.clone();
        move || {
            cypher_harness::claude::ClaudeHarness::new(state_dir.clone())
                .with_runtime(runtime.current.clone(), runtime.agent_dir.clone())
                .with_support_dir(runtime.support_dir())
                .with_driver(cypher_env::var(CLAUDE_DRIVER_ENV).map(PathBuf::from))
                .with_engine_bridge(engine_socket.clone())
        }
    };
    let sweeper = build();
    // The driver's presence, re-checked per routing decision like any
    // slot's CLI probe (a stat or two; never spawns).
    let probe = build.clone();
    std::thread::Builder::new()
        .name("claude-reap".into())
        .spawn(move || {
            let reaped = sweeper.sweep_stale_groups();
            if !reaped.is_empty() {
                tracing::info!(
                    groups = reaped.len(),
                    "reaped Claude runtime process groups at boot"
                );
            }
        })
        .ok();
    registry.register_hidden_lazy(
        HarnessId::ClaudeCode,
        Box::new(move || probe().installed()),
        Box::new(move || Ok(Arc::new(build()) as Arc<dyn Harness>)),
    );
}

/// The Antigravity slot (docs/design/antigravity.md): `node <runtime>/
/// agy-driver/main.mjs` (or `CYPHER_AGY_DRIVER`) over the owner's agy,
/// per-chat state under the device root, hidden and off until enabled.
fn register_agy(
    registry: &HarnessRegistry,
    runtime: &crate::pi::runtime::PiRuntimePaths,
    engine_socket: Option<String>,
) {
    let state_dir = runtime
        .root
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| runtime.root.clone());
    let harness = Arc::new(
        cypher_harness::agy::AgyHarness::new(state_dir)
            .with_runtime(runtime.current.clone(), runtime.agent_dir.clone())
            .with_support_dir(runtime.support_dir())
            .with_driver(cypher_env::var(AGY_DRIVER_ENV).map(PathBuf::from))
            .with_engine_bridge(engine_socket),
    );
    let sweeper = harness.clone();
    std::thread::Builder::new()
        .name("agy-reap".into())
        .spawn(move || {
            let reaped = sweeper.sweep_stale_groups();
            if !reaped.is_empty() {
                tracing::info!(
                    groups = reaped.len(),
                    "reaped Antigravity process groups at boot"
                );
            }
        })
        .ok();
    registry.register_agy(harness);
}

pub fn default_registry(pi_sessions_root: PathBuf) -> HarnessRegistry {
    default_registry_with_runtime(pi_sessions_root, None)
}

fn default_registry_with_runtime(
    pi_sessions_root: PathBuf,
    runtime: Option<crate::pi::runtime::PiRuntimePaths>,
) -> HarnessRegistry {
    // Warm the login-shell PATH snapshot in the background so the first
    // CLI resolve doesn't pay the shell-startup latency inline.
    cypher_harness::shell_env::prewarm();
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(MockHarness {
        script: vec![
            AgentEvent::TextDelta {
                text: "## Streaming pipeline\n\nEvery turn flows through the same path:\n\n".into(),
            },
            AgentEvent::TextDelta {
                text: "1. **Doc command** — the composer queues a durable `run` entry\n2. **Host executor** — the chat's host device marks it processed, then dispatches\n3. **Fold** — events fold into parts and diff into the Loro doc every 120ms\n\n".into(),
            },
            AgentEvent::ToolCall {
                id: "mock-tool-1".into(),
                call: cypher_proto::ToolCall::Exec {
                    command: "cargo test --workspace".into(),
                },
            },
            AgentEvent::ToolResult {
                id: "mock-tool-1".into(),
                is_error: false,
                output: None,
                diff: None,
                permission: None,
            },
            AgentEvent::ToolCall {
                id: "mock-tool-2".into(),
                call: cypher_proto::ToolCall::Exec {
                    command: "git log -5 --oneline --decorate && git merge-base HEAD origin/main"
                        .into(),
                },
            },
            AgentEvent::ToolResult {
                id: "mock-tool-2".into(),
                is_error: false,
                output: None,
                diff: None,
                permission: None,
            },
            AgentEvent::TextDelta {
                text: "The `SegmentWriter` appends into `LoroText`, so the oplog stays RLE-merged:\n\n```rust\nfold_event_into_parts(&mut folded, &event);\nwriter.sync(&folded)?; // commits coalesce every 120ms\n```\n\nWith sync on, each commit reaches your other devices through the chat's relay room.".into(),
            },
            AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: None,
            },
        ],
    }));
    let runtime_for_installed = runtime.clone();
    let runtime_for_factory = runtime;
    // pi over its native RPC (`pi --mode rpc`, the `crates/harness/src/pi`
    // harness), lazy: the static descriptor mirrors PiHarness exactly — step-boundary steering (pi delivers a steer
    // after the current assistant message's tool calls, before the next LLM
    // call), pi's thinking ladder minus its "off" tier. The lazy closure
    // captures the cypher-owned session root for `--session-dir`.
    let pi_sessions = pi_sessions_root.clone();
    registry.register_lazy(
        HarnessDescriptor {
            id: HarnessId::Pi,
            name: "Pi".into(),
            supports_steering: true,
            steering_mode: SteeringMode::StepBoundary,
            reasoning_levels: vec![
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
                ReasoningLevel::Max,
            ],
            installed: true,
            enabled: None,
        },
        Box::new(move || {
            let mut harness = cypher_harness::pi::PiHarness::new(pi_sessions_root.clone());
            if let Some(runtime) = &runtime_for_installed {
                harness = harness
                    .with_executable(runtime.executable.clone())
                    .with_runtime_environment(
                        runtime.agent_dir.clone(),
                        runtime.package_dir.clone(),
                    )
                    .with_support_dir(runtime.support_dir());
            }
            harness.installed()
        }),
        Box::new(move || {
            let mut harness = cypher_harness::pi::PiHarness::new(pi_sessions.clone());
            if let Some(runtime) = &runtime_for_factory {
                harness = harness
                    .with_executable(runtime.executable.clone())
                    .with_runtime_environment(
                        runtime.agent_dir.clone(),
                        runtime.package_dir.clone(),
                    )
                    .with_support_dir(runtime.support_dir());
            }
            Ok(Arc::new(harness) as Arc<dyn Harness>)
        }),
    );
    registry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_slot_lists_without_resolving() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let registry = HarnessRegistry::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        registry.register_lazy(
            HarnessDescriptor {
                id: HarnessId::Mock,
                name: "Lazy Mock".into(),
                supports_steering: true,
                steering_mode: SteeringMode::StepBoundary,
                reasoning_levels: vec![],
                installed: true,
                enabled: None,
            },
            Box::new(|| false),
            Box::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                Err(HarnessError::NotInstalled("nope".into()))
            }),
        );
        let listed = registry.descriptors();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "Lazy Mock");
        // The listing runs the probe, not the stored placeholder.
        assert!(!listed[0].installed);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "listing must not force a resolve"
        );
        assert!(registry.resolve(HarnessId::Mock).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn default_registry_lists_mock_and_pi_slots() {
        let dir = tempfile::tempdir().unwrap();
        let registry = default_registry(dir.path().join("agent-sessions"));
        let ids: Vec<HarnessId> = registry.descriptors().iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![HarnessId::Mock, HarnessId::Pi]);
        assert!(registry.resolve(HarnessId::Mock).is_ok());
        let pi = registry.resolve(HarnessId::Pi).unwrap();
        assert_eq!(pi.id(), HarnessId::Pi);
        assert_eq!(pi.display_name(), "Pi");
        // Native RPC harness: steer lands mid-turn (after the current
        // assistant message's tool calls), so the descriptor is StepBoundary.
        assert_eq!(pi.steering_mode(), SteeringMode::StepBoundary);
        // Pi ladders are per model (its `thinkingLevelMap`), never harness-wide.
        assert!(pi.reasoning_levels().is_empty());
    }

    /// Retired harness ids still decode, but resolving one fails with a
    /// user-facing "start a new Pi chat" message instead of a missing binary.
    #[test]
    fn retired_harnesses_resolve_to_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let registry = default_registry(dir.path().join("agent-sessions"));
        let Err(err) = registry.resolve(HarnessId::ClaudeCode) else {
            panic!("claude-code must not resolve");
        };
        assert_eq!(
            err.to_string(),
            "Claude Code chats are no longer supported; start a new Pi chat"
        );
        // A rejected legacy send shows the message without the "harness: "
        // prefix other harness errors keep.
        assert_eq!(
            crate::EngineError::from(err).to_string(),
            "Claude Code chats are no longer supported; start a new Pi chat"
        );
        assert_eq!(
            crate::EngineError::from(HarnessError::Protocol("x".into())).to_string(),
            "harness: harness protocol error: x"
        );
        for id in [
            HarnessId::Codex,
            HarnessId::Cursor,
            HarnessId::Grok,
            HarnessId::Hermes,
        ] {
            assert!(matches!(
                registry.resolve(id),
                Err(HarnessError::Unsupported(_))
            ));
        }
    }

    /// `default_registry_with_bridge` re-arms the Pi slot IN PLACE: Pi must be
    /// listed exactly once, in the same position as the plain default registry
    /// (no duplicate order entry from a remove + re-register), and the resolved
    /// slot is still the native RPC PiHarness (bridge-armed).
    #[test]
    fn bridge_registry_lists_pi_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("agent-sessions");
        let plain = default_registry(sessions.clone());
        let bridge = default_registry_with_bridge(
            sessions,
            Some("/tmp/cypher-ipc-fixture/agent.sock".into()),
        );
        let plain_ids: Vec<HarnessId> = plain.descriptors().iter().map(|d| d.id).collect();
        let bridge_ids: Vec<HarnessId> = bridge.descriptors().iter().map(|d| d.id).collect();
        assert_eq!(
            bridge_ids, plain_ids,
            "the bridge must not disturb the catalog order"
        );
        let pi_count = |ids: &[HarnessId]| ids.iter().filter(|id| **id == HarnessId::Pi).count();
        assert_eq!(pi_count(&bridge_ids), 1, "Pi listed exactly once");
        assert_eq!(pi_count(&bridge_ids), pi_count(&plain_ids));
        // The resolved slot is the native RPC harness, still bridge-armed.
        let pi = bridge.resolve(HarnessId::Pi).unwrap();
        assert_eq!(pi.id(), HarnessId::Pi);
        assert_eq!(pi.display_name(), "Pi");
        assert_eq!(pi.steering_mode(), SteeringMode::StepBoundary);
    }

    /// Catalogs serialized by engines that predate the `installed`/`enabled`
    /// fields must keep deserializing — installed, and enabled per the
    /// default-set fallback (Pi yes, anything else no).
    #[test]
    fn descriptor_without_new_fields_parses_with_fallbacks() {
        let parse = |id: &str| -> HarnessDescriptor {
            serde_json::from_str(&format!(
                r#"{{
                    "id": "{id}",
                    "name": "x",
                    "supportsSteering": true,
                    "steeringMode": "step-boundary",
                    "reasoningLevels": []
                }}"#
            ))
            .unwrap()
        };
        let pi = parse("pi");
        assert!(pi.installed);
        assert_eq!(pi.enabled, None);
        assert!(descriptor_enabled(&pi));
        assert!(!descriptor_enabled(&parse("mock")));
    }

    /// A registry slot for the tests below: installed probe fixed, factory
    /// never expected to run.
    fn test_slot(registry: &HarnessRegistry, id: HarnessId, installed: bool) {
        registry.register_lazy(
            HarnessDescriptor {
                id,
                name: format!("{id:?}"),
                supports_steering: true,
                steering_mode: SteeringMode::StepBoundary,
                reasoning_levels: vec![],
                installed: true,
                enabled: None,
            },
            Box::new(move || installed),
            Box::new(|| Err(HarnessError::NotInstalled("test slot".into()))),
        );
    }

    /// `descriptors()` stamps the per-device enabled flag; `set_enabled`
    /// guards the gate (no enabling missing CLIs, no disabling the last one)
    /// and persists across a reload.
    #[test]
    fn enablement_stamps_guards_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        test_slot(&registry, HarnessId::Mock, true);
        test_slot(&registry, HarnessId::Pi, true);

        // Default set stamped: Pi on, everything else off.
        let flags: Vec<(HarnessId, Option<bool>)> = registry
            .descriptors()
            .into_iter()
            .map(|d| (d.id, d.enabled))
            .collect();
        assert_eq!(
            flags,
            vec![(HarnessId::Mock, Some(false)), (HarnessId::Pi, Some(true))]
        );

        // Unregistered ids refuse; enabling an enabled harness is a no-op.
        assert!(registry.set_enabled(HarnessId::Hermes, true).is_err());
        assert!(registry.set_enabled(HarnessId::Pi, true).is_ok());
        // Installed CLIs toggle both ways; no-op flips are fine.
        registry.set_enabled(HarnessId::Mock, true).unwrap();
        registry.set_enabled(HarnessId::Mock, true).unwrap();
        // Pi can't be disabled while it is the last enabled harness.
        registry.set_enabled(HarnessId::Mock, false).unwrap();
        assert!(registry.set_enabled(HarnessId::Pi, false).is_err());
        assert_eq!(registry.enabled_set(), vec![HarnessId::Pi]);

        // A fresh registry over the same data dir reads the persisted set.
        let reloaded = HarnessRegistry::new();
        reloaded.load_prefs(dir.path());
        assert_eq!(reloaded.enabled_set(), vec![HarnessId::Pi]);
    }

    /// A prefs file naming a retired harness: the stale id neither counts
    /// toward the last-enabled guard nor leaves the catalog with nothing on.
    #[test]
    fn retired_ids_in_prefs_do_not_count_as_enabled() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("harness-prefs.json"),
            r#"{"enabled":["pi","claude-code"]}"#,
        )
        .unwrap();
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        test_slot(&registry, HarnessId::Mock, true);
        test_slot(&registry, HarnessId::Pi, true);
        assert_eq!(registry.enabled_set(), vec![HarnessId::Pi]);
        assert!(registry.set_enabled(HarnessId::Pi, false).is_err());
        assert!(
            registry
                .descriptors()
                .iter()
                .any(|d| d.id == HarnessId::Pi && d.enabled == Some(true))
        );

        // Only retired ids left: the default set applies.
        std::fs::write(
            dir.path().join("harness-prefs.json"),
            r#"{"enabled":["claude-code"]}"#,
        )
        .unwrap();
        registry.load_prefs(dir.path());
        assert_eq!(registry.enabled_set(), vec![HarnessId::Pi]);
        assert!(registry.set_enabled(HarnessId::Pi, false).is_err());
    }

    fn native_request(model: &str) -> cypher_proto::RunRequest {
        serde_json::from_value(serde_json::json!({
            "prompt": "hi",
            "model": model,
            "reasoning": null,
            "cwd": "/tmp",
            "sandbox": "workspace-write",
            "resume": null,
        }))
        .unwrap()
    }

    /// The routing table: (native chat, chat model, fresh, harness, picked
    /// model) -> (harness, stamp, model).
    #[test]
    fn claude_native_routing() {
        use HarnessId::{ClaudeCode, Pi};
        let bridge = "claude-bridge/claude-opus-5-5";
        type Case<'a> = (
            bool,
            Option<&'a str>,
            bool,
            HarnessId,
            &'a str,
            HarnessId,
            bool,
            &'a str,
        );
        let cases: [Case; 8] = [
            // A new chat's first run of a Claude pick: native.
            (
                false,
                None,
                true,
                Pi,
                bridge,
                ClaudeCode,
                true,
                "claude-opus-5-5",
            ),
            // A chat that already ran on Pi: the handoff's to move
            // (session::native::runtime_switch), not this rule's.
            (false, Some(bridge), false, Pi, bridge, Pi, false, bridge),
            // A Pi model: stays.
            (
                false,
                None,
                true,
                Pi,
                "openai/gpt-5",
                Pi,
                false,
                "openai/gpt-5",
            ),
            // A legacy claude-code chat: unchanged (dispatch refuses it).
            (
                false,
                None,
                true,
                ClaudeCode,
                "claude-opus-4-6",
                ClaudeCode,
                false,
                "claude-opus-4-6",
            ),
            // A native chat, whatever the client sends.
            (
                true,
                Some("claude-opus-5-5"),
                false,
                Pi,
                bridge,
                ClaudeCode,
                false,
                "claude-opus-5-5",
            ),
            (
                true,
                Some("claude-opus-5-5"),
                false,
                ClaudeCode,
                "claude-haiku-5-5",
                ClaudeCode,
                false,
                "claude-haiku-5-5",
            ),
            // ...a pick of another provider keeps the chat's model (the
            // handoff moves it first).
            (
                true,
                Some("claude-opus-5-5"),
                false,
                Pi,
                "openai/gpt-5",
                ClaudeCode,
                false,
                "claude-opus-5-5",
            ),
            (
                true,
                Some(bridge),
                false,
                Pi,
                "",
                ClaudeCode,
                false,
                "claude-opus-5-5",
            ),
        ];
        for (i, (native, chat_model, fresh, harness, picked, want, stamp, model)) in
            cases.into_iter().enumerate()
        {
            let mut request = native_request(picked);
            if picked.is_empty() {
                request.model = None;
            }
            let got = route_claude_native(native, chat_model, fresh, harness, &mut request);
            assert_eq!(got, (want, stamp), "case {i}");
            assert_eq!(request.model.as_deref(), Some(model), "case {i}");
        }
    }

    /// The `claude-code` slot is hidden: never listed, never enabled, never
    /// toggled. Whether it can run is the Runtime's driver, re-probed per
    /// call (a Runtime update brings it without a restart). A prefs file with
    /// the retired switch's `claudeNative` key still loads, and the key goes
    /// with the next write.
    #[test]
    fn the_claude_slot_is_hidden_and_follows_the_driver() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("harness-prefs.json"),
            r#"{ "enabled": ["pi"], "claudeNative": false }"#,
        )
        .unwrap();
        let installed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        test_slot(&registry, HarnessId::Pi, true);
        test_slot(&registry, HarnessId::Mock, true);
        assert!(!registry.claude_runtime_installed(), "no slot");
        let probe = installed.clone();
        registry.register_hidden_lazy(
            HarnessId::ClaudeCode,
            Box::new(move || probe.load(std::sync::atomic::Ordering::SeqCst)),
            Box::new(|| Err(HarnessError::NotInstalled("test".into()))),
        );
        let ids: Vec<HarnessId> = registry.descriptors().iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![HarnessId::Pi, HarnessId::Mock]);
        assert!(registry.set_enabled(HarnessId::ClaudeCode, true).is_err());
        assert_eq!(registry.enabled_set(), vec![HarnessId::Pi]);
        assert!(!registry.claude_runtime_installed());
        installed.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(registry.claude_runtime_installed());
        registry.set_enabled(HarnessId::Mock, true).unwrap();
        let text = std::fs::read_to_string(dir.path().join("harness-prefs.json")).unwrap();
        assert!(!text.contains("claudeNative"), "{text}");
    }

    /// With a Runtime, the production registry has the hidden slot; without
    /// one (tests), `claude-code` stays retired.
    #[test]
    fn the_production_registry_has_the_claude_slot_only_with_a_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::pi::runtime::PiRuntimePaths::for_data_dir(dir.path());
        let registry = default_registry_with_bridge_and_runtime(
            dir.path().join("agent-sessions"),
            None,
            Some(paths),
        );
        let ids: Vec<HarnessId> = registry.descriptors().iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![HarnessId::Mock, HarnessId::Pi]);
        let claude = registry.resolve(HarnessId::ClaudeCode).unwrap();
        assert_eq!(claude.id(), HarnessId::ClaudeCode);
        // No driver in this (empty) Runtime.
        assert!(!claude.installed());
        assert!(!registry.claude_runtime_installed());
        let bare = default_registry(dir.path().join("s2"));
        assert!(bare.resolve(HarnessId::ClaudeCode).is_err());
    }

    /// A harness that only lists models (the Pi slot of the tests below):
    /// its rows or an error, after `delay`.
    struct Listing {
        id: HarnessId,
        models: Result<Vec<cypher_proto::Model>, &'static str>,
        delay: std::time::Duration,
    }

    impl Listing {
        fn pi(models: Vec<cypher_proto::Model>) -> Self {
            Self {
                id: HarnessId::Pi,
                models: Ok(models),
                delay: std::time::Duration::ZERO,
            }
        }
    }

    #[async_trait::async_trait]
    impl Harness for Listing {
        fn id(&self) -> HarnessId {
            self.id
        }
        fn display_name(&self) -> &str {
            "Pi"
        }
        fn supports_steering(&self) -> bool {
            true
        }
        fn steering_mode(&self) -> SteeringMode {
            SteeringMode::StepBoundary
        }
        fn reasoning_levels(&self) -> &[ReasoningLevel] {
            &[]
        }
        async fn models(&self) -> Result<Vec<cypher_proto::Model>, HarnessError> {
            tokio::time::sleep(self.delay).await;
            self.models
                .clone()
                .map_err(|err| HarnessError::Protocol(err.into()))
        }
        async fn run(
            &self,
            _request: cypher_proto::RunRequest,
            _controls: cypher_harness::RunControls,
        ) -> Result<
            futures::stream::BoxStream<'static, Result<AgentEvent, HarnessError>>,
            HarnessError,
        > {
            Err(HarnessError::NotInstalled("listing only".into()))
        }
    }

    /// Round 7, A12: what `ListModels` answered names the answering model
    /// in the message strip, by its id or its bare id.
    #[test]
    fn listed_models_name_the_answering_model() {
        let registry = HarnessRegistry::new();
        registry.note_labels(&[
            row("openai-codex/gpt-6-astra", "GPT-6.3 Astra"),
            row("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
            row("unnamed", "unnamed"),
        ]);
        assert_eq!(
            registry.model_label("gemini-4-hydrogen").as_deref(),
            Some("Gemini 4 Hydrogen")
        );
        assert_eq!(
            registry.model_label("gpt-6-astra").as_deref(),
            Some("GPT-6.3 Astra")
        );
        assert_eq!(
            registry.model_label("other/gpt-6-astra").as_deref(),
            Some("GPT-6.3 Astra")
        );
        assert_eq!(registry.model_label("unnamed"), None);
        assert_eq!(registry.model_label("nobody"), None);
    }

    fn row(id: &str, label: &str) -> cypher_proto::Model {
        cypher_proto::Model {
            group_detail: None,
            id: id.into(),
            label: label.into(),
            description: None,
            reasoning_levels: Vec::new(),
            options: Vec::new(),
        }
    }

    /// Pi's catalogue lists the Claude runtime's own models under the
    /// subscription's wire name (§15.14), in place of any Pi rows of that
    /// provider, and only while the Runtime has the driver; the
    /// `claude-code` harness lists them under their CC ids.
    #[tokio::test]
    async fn pis_catalogue_lists_the_claude_runtimes_own_models() {
        let dir = tempfile::tempdir().unwrap();
        let driver = dir.path().join("claude-driver");
        std::fs::create_dir_all(&driver).unwrap();
        std::fs::write(driver.join("main.mjs"), "").unwrap();
        std::fs::write(
            driver.join("models.json"),
            r#"{"models":[{"id":"claude-opus-5-5","name":"Claude Opus 5.5 1M","reasoning":true,"contextWindow":1000000,"thinkingLevelMap":{"minimal":null,"xhigh":"xhigh","max":"max"}},{"id":"claude-haiku-5-5","name":"Claude Haiku 5.5 1M","reasoning":false,"contextWindow":1000000}]}"#,
        )
        .unwrap();
        let installed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let registry = HarnessRegistry::new();
        registry.register(Arc::new(Listing::pi(vec![
            row("openai-codex/gpt-5.5", "GPT-5.5"),
            row(
                "claude-bridge/claude-opus-5-5",
                "Claude Opus 5.5 (a Pi row)",
            ),
        ])));
        let probe = installed.clone();
        let entry = driver.join("main.mjs");
        registry.register_hidden_lazy(
            HarnessId::ClaudeCode,
            Box::new(move || probe.load(std::sync::atomic::Ordering::SeqCst)),
            Box::new(move || {
                Ok(Arc::new(
                    cypher_harness::claude::ClaudeHarness::new(std::env::temp_dir())
                        .with_driver(Some(entry.clone())),
                ) as Arc<dyn Harness>)
            }),
        );
        let ids = |models: Vec<cypher_proto::Model>| -> Vec<String> {
            models.into_iter().map(|m| m.id).collect()
        };
        // No driver: no Claude models, and never Pi's own rows of the
        // subscription (an older Runtime's bridge, which this host never runs).
        assert_eq!(
            ids(registry.list_models(HarnessId::Pi).await.unwrap()),
            ["openai-codex/gpt-5.5"]
        );
        installed.store(true, std::sync::atomic::Ordering::SeqCst);
        let pi = registry.list_models(HarnessId::Pi).await.unwrap();
        assert_eq!(
            ids(pi.clone()),
            [
                "openai-codex/gpt-5.5",
                "claude-bridge/claude-opus-5-5",
                "claude-bridge/claude-haiku-5-5"
            ]
        );
        assert_eq!(
            pi[1].label, "Claude Opus 5.5 1M",
            "the Claude runtime's row"
        );
        assert_eq!(
            pi[1].description.as_deref(),
            Some("claude-bridge · 1M context")
        );
        assert_eq!(
            pi[1].reasoning_levels,
            [
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
                ReasoningLevel::Max
            ]
        );
        let native = registry.list_models(HarnessId::ClaudeCode).await.unwrap();
        assert_eq!(ids(native), ["claude-opus-5-5", "claude-haiku-5-5"]);
    }

    /// Pi's catalogue next to the Claude runtime's, as a host lists it.
    fn listing_registry(pi: Listing, claude: Listing) -> HarnessRegistry {
        let registry = HarnessRegistry::new();
        registry.register(Arc::new(pi));
        let claude: Arc<dyn Harness> = Arc::new(claude);
        registry.register_hidden_lazy(
            HarnessId::ClaudeCode,
            Box::new(|| true),
            Box::new(move || Ok(claude.clone())),
        );
        registry
    }

    /// One runtime that can't list never hides the other's rows
    /// (docs/design/relay-links-2.md): a failing Pi still answers with the
    /// Claude runtime's models. Only with no rows at all is Pi's error the
    /// answer, as before.
    #[tokio::test]
    async fn a_failing_pi_listing_keeps_the_claude_runtimes_rows() {
        let failing = || Listing {
            id: HarnessId::Pi,
            models: Err("model discovery timed out"),
            delay: std::time::Duration::ZERO,
        };
        let claude = |models| Listing {
            id: HarnessId::ClaudeCode,
            models: Ok(models),
            delay: std::time::Duration::ZERO,
        };
        let registry = listing_registry(
            failing(),
            claude(vec![row("claude-haiku-5-5", "Claude Haiku 5.5")]),
        );
        let ids: Vec<String> = registry
            .list_models(HarnessId::Pi)
            .await
            .expect("the Claude rows")
            .into_iter()
            .map(|model| model.id)
            .collect();
        assert_eq!(ids, ["claude-bridge/claude-haiku-5-5"]);

        let registry = listing_registry(failing(), claude(Vec::new()));
        let err = registry
            .list_models(HarnessId::Pi)
            .await
            .expect_err("nothing listed at all");
        assert!(
            err.to_string().contains("model discovery timed out"),
            "{err}"
        );
    }

    /// The two runtimes list side by side: the Claude rows don't wait behind
    /// Pi's probe.
    #[tokio::test]
    async fn pi_and_the_claude_runtime_list_concurrently() {
        let delay = std::time::Duration::from_millis(400);
        let registry = listing_registry(
            Listing {
                delay,
                ..Listing::pi(vec![row("openai-codex/gpt-5.5", "GPT-5.5")])
            },
            Listing {
                id: HarnessId::ClaudeCode,
                models: Ok(vec![row("claude-haiku-5-5", "Claude Haiku 5.5")]),
                delay,
            },
        );
        let started = std::time::Instant::now();
        let models = registry.list_models(HarnessId::Pi).await.expect("both");
        assert_eq!(models.len(), 2, "{models:?}");
        assert!(
            started.elapsed() < delay * 2 - std::time::Duration::from_millis(100),
            "{:?}",
            started.elapsed()
        );
    }

    /// A missing CLI can't be enabled (the settings gate).
    #[test]
    fn enabling_a_missing_cli_is_refused() {
        let registry = HarnessRegistry::new();
        test_slot(&registry, HarnessId::Mock, false);
        test_slot(&registry, HarnessId::Pi, true);
        assert!(registry.set_enabled(HarnessId::Mock, true).is_err());
        assert_eq!(registry.enabled_set(), vec![HarnessId::Pi]);
    }
}

#[cfg(test)]
mod agy_tests {
    use super::*;

    fn agy_rig(dir: &Path, with_driver: bool) -> Arc<cypher_harness::agy::AgyHarness> {
        let runtime = dir.join("rt");
        std::fs::create_dir_all(runtime.join("agy-driver")).unwrap();
        if with_driver {
            std::fs::write(runtime.join("agy-driver/main.mjs"), "").unwrap();
        }
        let agy = dir.join("agy");
        std::fs::write(&agy, "").unwrap();
        Arc::new(
            cypher_harness::agy::AgyHarness::new(dir.join("state"))
                .with_runtime(runtime, dir.join("agent"))
                .with_agy(Some(agy)),
        )
    }

    #[test]
    fn antigravity_is_hidden_off_by_default_and_persists_when_turned_on() {
        let dir = tempfile::tempdir().unwrap();
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        registry.register_agy(agy_rig(dir.path(), true));
        // Never listed (shipped clients decode ListHarnesses strictly) nor
        // in the enabled set.
        assert!(
            registry
                .descriptors()
                .iter()
                .all(|d| d.id != HarnessId::Antigravity)
        );
        assert!(!registry.enabled_set().contains(&HarnessId::Antigravity));
        assert!(registry.set_enabled(HarnessId::Antigravity, true).is_err());
        // Off: nothing resolves.
        assert!(!registry.agy_enabled());
        let Err(HarnessError::Unsupported(text)) = registry.resolve(HarnessId::Antigravity) else {
            panic!("resolved while off");
        };
        assert_eq!(text, AGY_OFF);
        registry.set_agy_enabled(true).unwrap();
        assert_eq!(
            registry.resolve(HarnessId::Antigravity).unwrap().id(),
            HarnessId::Antigravity
        );
        let reloaded = HarnessRegistry::new();
        reloaded.load_prefs(dir.path());
        assert!(reloaded.agy_enabled());
        reloaded.set_agy_enabled(false).unwrap();
        let again = HarnessRegistry::new();
        again.load_prefs(dir.path());
        assert!(!again.agy_enabled());
        assert!(again.agy_explicitly_disabled());
        assert!(!again.agy_auto_connect_allowed());
        // A prefs file of an older engine (no key) reads as off, and remains
        // eligible for auto-connect.
        std::fs::write(
            dir.path().join("harness-prefs.json"),
            r#"{"enabled":["pi"]}"#,
        )
        .unwrap();
        let old = HarnessRegistry::new();
        old.load_prefs(dir.path());
        assert!(!old.agy_enabled());
        assert!(!old.agy_explicitly_disabled());
        assert!(old.agy_auto_connect_allowed());
    }

    #[cfg(unix)]
    fn fake_agy_script(dir: &Path, version: &str, home: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("fake-agy.sh");
        let target = cypher_harness::agy::detect::installed_plugin_dir(home);
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo \"{version}\"; exit 0; fi\n\
             if [ \"$1\" = \"plugin\" ] && [ \"$2\" = \"install\" ]; then\n\
               mkdir -p \"{target}\"\n\
               cp \"$3/plugin.json\" \"{target}/plugin.json\"\n\
               exit 0\n\
             fi\n\
             exit 1\n",
            target = target.display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    fn fake_driver_script(dir: &Path, reply_json: &str, count_file: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("fake-driver.sh");
        let script = format!(
            "#!/bin/sh\n\
             echo x >> \"{count}\"\n\
             printf '{{\"type\":\"ready\",\"wire\":{{\"major\":1,\"minor\":1}},\"driver\":\"0.1.0-fake\",\"runtime\":\"agy\",\"agy\":\"1.5.25\",\"acp\":1}}\\n'\n\
             IFS= read -r _line\n\
             printf '%s\\n' '{reply}'\n\
             exit 0\n",
            count = count_file.display(),
            reply = reply_json
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    fn auto_connect_rig(
        dir: &Path,
        agy_version: &str,
        reply_json: &str,
        bundle_version: &str,
    ) -> (Arc<cypher_harness::agy::AgyHarness>, PathBuf, PathBuf) {
        let runtime = dir.join("rt");
        let home = dir.join("home");
        std::fs::create_dir_all(runtime.join("agy-driver")).unwrap();
        std::fs::create_dir_all(runtime.join("agy-plugin")).unwrap();
        std::fs::write(runtime.join("agy-driver/main.mjs"), "").unwrap();
        std::fs::write(
            runtime.join("agy-plugin/plugin.json"),
            format!(r#"{{"name":"cypher-antigravity","version":"{bundle_version}"}}"#),
        )
        .unwrap();
        let agy = fake_agy_script(dir, agy_version, &home);
        let count_file = dir.join("probe-count");
        let driver = fake_driver_script(dir, reply_json, &count_file);
        let harness = Arc::new(
            cypher_harness::agy::AgyHarness::new(dir.join("state"))
                .with_runtime(runtime, dir.join("agent"))
                .with_agy(Some(agy))
                .with_plugins_home(Some(home.clone()))
                .with_command(driver, Vec::new()),
        );
        (harness, home, count_file)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn signed_in_local_cli_auto_connects_and_caches_models() {
        let dir = tempfile::tempdir().unwrap();
        let reply = r#"{"type":"agyModels","models":[{"id":"gemini-4-neon","name":"Gemini 4 Neon","levels":["high"]}],"tier":{"name":"Google AI Ultra","id":"ultra"}}"#;
        let (harness, home, count_file) = auto_connect_rig(dir.path(), "1.5.25", reply, "1.0.2");
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        registry.register_agy(harness);

        assert!(!registry.agy_enabled());
        assert!(registry.agy_auto_connect_allowed());

        let models = registry
            .list_models(HarnessId::Antigravity)
            .await
            .expect("signed-in CLI auto-connects");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gemini-4-neon");
        assert!(registry.agy_enabled());
        assert_eq!(
            cypher_harness::agy::detect::plugin_status(
                &home,
                Some(&dir.path().join("rt/agy-plugin"))
            )
            .state,
            "connected"
        );
        // Probed once; a second list_models serves from cache without respawning.
        let again = registry.list_models(HarnessId::Antigravity).await.unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&count_file)
                .unwrap()
                .lines()
                .count(),
            1
        );
        // Persisted across restart.
        let reloaded = HarnessRegistry::new();
        reloaded.load_prefs(dir.path());
        assert!(reloaded.agy_enabled());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn signed_out_local_cli_stays_off_without_installing_plugin() {
        let dir = tempfile::tempdir().unwrap();
        let reply = r#"{"type":"auth","state":"signedOut","methods":["oauth-personal"]}"#;
        let (harness, home, count_file) = auto_connect_rig(dir.path(), "1.5.25", reply, "1.0.2");
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        registry.register_agy(harness);

        let Err(HarnessError::Unsupported(msg)) =
            registry.list_models(HarnessId::Antigravity).await
        else {
            panic!("signed-out CLI must not connect");
        };
        assert_eq!(msg, AGY_OFF);
        assert!(!registry.agy_enabled());
        // Still eligible for auto-connect once the user signs in later.
        assert!(registry.agy_auto_connect_allowed());
        assert_eq!(
            cypher_harness::agy::detect::plugin_status(
                &home,
                Some(&dir.path().join("rt/agy-plugin"))
            )
            .state,
            "missing"
        );
        // Second immediate list_models hits the signed-out cooldown (no spam).
        let _ = registry.list_models(HarnessId::Antigravity).await;
        assert_eq!(
            std::fs::read_to_string(&count_file)
                .unwrap()
                .lines()
                .count(),
            1
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn explicit_disconnect_suppresses_auto_connect() {
        let dir = tempfile::tempdir().unwrap();
        let reply = r#"{"type":"agyModels","models":[{"id":"gemini-4-neon","name":"Gemini 4 Neon","levels":["high"]}]}"#;
        let (harness, home, count_file) = auto_connect_rig(dir.path(), "1.5.25", reply, "1.0.2");
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        registry.register_agy(harness);

        registry.set_agy_enabled(false).unwrap();
        assert!(registry.agy_explicitly_disabled());
        let Err(HarnessError::Unsupported(msg)) =
            registry.list_models(HarnessId::Antigravity).await
        else {
            panic!("explicitly disconnected host must stay off");
        };
        assert_eq!(msg, AGY_OFF);
        assert!(
            !count_file.exists(),
            "must not spawn probe when disconnected"
        );
        assert_eq!(
            cypher_harness::agy::detect::plugin_status(
                &home,
                Some(&dir.path().join("rt/agy-plugin"))
            )
            .state,
            "missing"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stale_plugin_repairs_automatically_when_signed_in() {
        let dir = tempfile::tempdir().unwrap();
        let reply = r#"{"type":"agyModels","models":[{"id":"gemini-4-neon","name":"Gemini 4 Neon","levels":["high"]}]}"#;
        let (harness, home, _) = auto_connect_rig(dir.path(), "1.5.25", reply, "1.0.2");
        let installed = cypher_harness::agy::detect::installed_plugin_dir(&home);
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(
            installed.join("plugin.json"),
            r#"{"name":"cypher-antigravity","version":"1.0.1"}"#,
        )
        .unwrap();

        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        registry.register_agy(harness);
        registry.set_agy_enabled(true).unwrap();

        let models = registry.list_models(HarnessId::Antigravity).await.unwrap();
        assert_eq!(models.len(), 1);
        let status = cypher_harness::agy::detect::plugin_status(
            &home,
            Some(&dir.path().join("rt/agy-plugin")),
        );
        assert_eq!(status.state, "connected");
        assert_eq!(status.installed.as_deref(), Some("1.0.2"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unsupported_agy_version_does_not_auto_connect() {
        let dir = tempfile::tempdir().unwrap();
        let reply = r#"{"type":"agyModels","models":[{"id":"gemini-4-neon","name":"Gemini 4 Neon","levels":["high"]}]}"#;
        let (harness, _home, count_file) = auto_connect_rig(dir.path(), "1.4.0", reply, "1.0.2");
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        registry.register_agy(harness);

        let Err(HarnessError::Unsupported(msg)) =
            registry.list_models(HarnessId::Antigravity).await
        else {
            panic!("unsupported agy version must not auto-connect");
        };
        assert_eq!(msg, AGY_OFF);
        assert!(!count_file.exists());
    }

    #[test]
    fn antigravity_turns_on_only_with_the_driver_and_agy() {
        let dir = tempfile::tempdir().unwrap();
        let registry = HarnessRegistry::new();
        assert_eq!(
            registry.set_agy_enabled(true).unwrap_err(),
            cypher_harness::agy::NEEDS_RUNTIME_UPDATE
        );
        registry.register_agy(agy_rig(dir.path(), false));
        assert_eq!(
            registry.set_agy_enabled(true).unwrap_err(),
            cypher_harness::agy::NEEDS_RUNTIME_UPDATE
        );
        assert!(!registry.agy_enabled());
        // Turning it off always works.
        registry.set_agy_enabled(false).unwrap();
    }
}
