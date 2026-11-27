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
//! never in the enabled set, so no picker offers it as a harness. New chats
//! reach it only through [`HarnessRegistry::claude_native`] (Settings → Agents
//! → "Run Claude models natively", on by default since phase 4a, persisted
//! beside the enabled set, and only while the installed Runtime carries the
//! driver) and the host's routing ([`route_claude_native`]); a `claude-code`
//! chat without the native marker hands off on its next send
//! (`session::native::runtime_switch`).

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
        HarnessId::Pi | HarnessId::Mock => None,
    }
}

/// Settings → Agents → "Run Claude models natively" as the RPCs report it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeNativeSetting {
    /// The device's setting.
    pub enabled: bool,
    /// What new chats get: the setting, or the dev override; off while the
    /// runtime is not [`Self::available`].
    #[serde(default)]
    pub effective: bool,
    /// Whether this engine can run the native runtime: a Runtime bundle
    /// whose `claude-driver/main.mjs` (and Node) is there. A Runtime that
    /// predates the driver keeps every Claude chat on Pi.
    #[serde(default)]
    pub available: bool,
    /// `CYPHER_CLAUDE_NATIVE` decides instead of the setting.
    #[serde(default)]
    pub overridden: bool,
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
    enabled: Option<Vec<HarnessId>>,
    /// Settings → Agents → "Run Claude models natively". `None` = never
    /// touched = [`CLAUDE_NATIVE_DEFAULT`].
    #[serde(skip_serializing_if = "Option::is_none")]
    claude_native: Option<bool>,
}

/// The native-Claude flag on a device that never touched it: on since phase
/// 4a (docs/design/runtimes.md §13, §15.13). Settings → Agents keeps the
/// switch for one release as the way back to Pi.
pub const CLAUDE_NATIVE_DEFAULT: bool = true;

/// Dev override of the native-Claude flag: `CYPHER_CLAUDE_NATIVE=1` turns it
/// on, `=0` off, whatever the device's setting says.
const CLAUDE_NATIVE_ENV: &str = "CLAUDE_NATIVE";
/// Dev override of the driver entry point (a worktree's
/// `pi-runtime/claude-driver/main.mjs` instead of the installed Runtime's).
const CLAUDE_DRIVER_ENV: &str = "CLAUDE_DRIVER";

fn env_flag(value: Option<String>) -> Option<bool> {
    match value?.to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// The error a legacy (unmarked) `claude-code` chat's send gets: what every
/// retired harness answers.
pub fn legacy_claude_error() -> HarnessError {
    HarnessError::Unsupported(format!(
        "{} chats are no longer supported; start a new Pi chat",
        retired_harness_name(HarnessId::ClaudeCode).unwrap_or("Claude Code")
    ))
}

/// The picker's provider for Claude-subscription models.
pub(crate) const CLAUDE_SUBSCRIPTION_PREFIX: &str = "claude-bridge/";

/// The CC model a native Claude chat runs: the pick with `claude-bridge/`
/// stripped, a bare CC id as is, else (a pick of another provider, or
/// none) the chat's own model, stripped the same way.
pub fn native_claude_model(picked: Option<&str>, chat_model: Option<&str>) -> Option<String> {
    let cc = |model: &str| -> Option<String> {
        let model = model
            .strip_prefix(CLAUDE_SUBSCRIPTION_PREFIX)
            .unwrap_or(model);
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

/// Phase 2a's routing rule for a run the host is about to dispatch
/// (docs/design/runtimes.md §13; the picker group of its own is phase 2b):
///
/// - a chat marked native ([`cypher_proto::Chat::is_claude_native`]) runs on
///   `claude-code` whatever the request says, its model the CC id (a
///   `claude-bridge/` pick is stripped; a pick of another provider keeps the
///   chat's own model — switching class is phase 3's handoff);
/// - with the flag on, a chat's FIRST run (`fresh`: no harness session yet)
///   on Pi with a `claude-bridge/<model>` pick becomes a native chat:
///   `claude-code`, model `<model>`, and the caller stamps the marker;
/// - anything else is unchanged (flag off = today's behaviour; a legacy
///   `claude-code` chat stays retired).
///
/// Returns the harness to dispatch on and whether to stamp the marker.
pub fn route_claude_native(
    native_chat: bool,
    chat_model: Option<&str>,
    fresh: bool,
    flag: bool,
    harness: HarnessId,
    request: &mut cypher_proto::RunRequest,
) -> (HarnessId, bool) {
    let picked = request.model.as_deref().unwrap_or("");
    if native_chat {
        request.model = native_claude_model(request.model.as_deref(), chat_model);
        request.harness = Some(HarnessId::ClaudeCode);
        return (HarnessId::ClaudeCode, false);
    }
    if flag
        && fresh
        && harness == HarnessId::Pi
        && let Some(model) = picked
            .strip_prefix(CLAUDE_SUBSCRIPTION_PREFIX)
            .filter(|model| !model.is_empty())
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
}

/// Ids whose slot is never listed nor offered (see the module docs).
fn hidden(id: HarnessId) -> bool {
    id == HarnessId::ClaudeCode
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
        }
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

    /// Whether Claude-subscription chats run on the native Claude runtime:
    /// the dev override, else this device's setting
    /// ([`CLAUDE_NATIVE_DEFAULT`] until touched). Only while the runtime's
    /// slot is there and its probe passes (the installed Runtime has the
    /// driver): with the default on, a Runtime that predates the driver must
    /// keep Claude chats on Pi rather than fail every send.
    pub fn claude_native(&self) -> bool {
        if !self.installed_for(HarnessId::ClaudeCode) {
            return false;
        }
        env_flag(cypher_env::var(CLAUDE_NATIVE_ENV))
            .unwrap_or_else(|| self.prefs().claude_native.unwrap_or(CLAUDE_NATIVE_DEFAULT))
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

    /// The device's setting itself (what Settings shows), and whether a dev
    /// override is in force.
    pub fn claude_native_setting(&self) -> ClaudeNativeSetting {
        // One lock at a time: a guard held across `claude_native` deadlocks.
        let enabled = self.prefs().claude_native.unwrap_or(CLAUDE_NATIVE_DEFAULT);
        let available = self.installed_for(HarnessId::ClaudeCode);
        ClaudeNativeSetting {
            enabled,
            effective: self.claude_native(),
            available,
            overridden: env_flag(cypher_env::var(CLAUDE_NATIVE_ENV)).is_some(),
        }
    }

    /// Flip the setting and persist it. Existing chats keep their runtime.
    pub fn set_claude_native(&self, on: bool) -> ClaudeNativeSetting {
        self.prefs().claude_native = Some(on);
        self.persist_prefs();
        self.claude_native_setting()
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

    /// The models `ListModels` answers for `id`. Pi's catalogue also lists
    /// the Claude runtime's own models under the Claude subscription's wire
    /// name (`claude-bridge/<cc id>`, [`cypher_proto::CLAUDE_SUBSCRIPTION_PROVIDER`],
    /// docs/design/runtimes.md §15.14), the rows every shipped client lists,
    /// picks and names Claude models by, while the Runtime carries the
    /// driver (with none, there is nothing to run them on). Pi's own rows of
    /// that provider never show: an older Runtime's pi-claude-bridge still
    /// lists them, but this host runs every such pick on the Claude runtime.
    pub async fn list_models(
        &self,
        id: HarnessId,
    ) -> Result<Vec<cypher_proto::Model>, HarnessError> {
        let mut models = self.resolve(id)?.models().await?;
        if id != HarnessId::Pi {
            return Ok(models);
        }
        models.retain(|model| cypher_proto::claude_subscription_model(&model.id).is_none());
        if self.installed_for(HarnessId::ClaudeCode) {
            // The Claude list never fails Pi's: no rows are no Claude models.
            let claude = match self.resolve(HarnessId::ClaudeCode) {
                Ok(harness) => harness.models().await.unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            models.extend(claude.into_iter().map(|model| cypher_proto::Model {
                id: format!(
                    "{}/{}",
                    cypher_proto::CLAUDE_SUBSCRIPTION_PROVIDER,
                    model.id
                ),
                ..model
            }));
        }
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
                        );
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
                    );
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
                    );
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

    /// Phase 2a's routing table: (native chat, chat model, fresh, flag,
    /// harness, picked model) -> (harness, stamp, model).
    #[test]
    fn claude_native_routing() {
        use HarnessId::{ClaudeCode, Pi};
        let bridge = "claude-bridge/claude-opus-5-5";
        type Case<'a> = (
            bool,
            Option<&'a str>,
            bool,
            bool,
            HarnessId,
            &'a str,
            HarnessId,
            bool,
            &'a str,
        );
        let cases: [Case; 9] = [
            // Flag off: nothing changes, fresh or not.
            (false, None, true, false, Pi, bridge, Pi, false, bridge),
            // Flag on, a new chat's first run of a Claude pick: native.
            (
                false,
                None,
                true,
                true,
                Pi,
                bridge,
                ClaudeCode,
                true,
                "claude-opus-5-5",
            ),
            // Flag on but the chat already ran on Pi: stays.
            (
                false,
                Some(bridge),
                false,
                true,
                Pi,
                bridge,
                Pi,
                false,
                bridge,
            ),
            // Flag on, a Pi model: stays.
            (
                false,
                None,
                true,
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
                true,
                ClaudeCode,
                "claude-opus-4-6",
                ClaudeCode,
                false,
                "claude-opus-4-6",
            ),
            // A native chat, flag on or off, whatever the client sends.
            (
                true,
                Some("claude-opus-5-5"),
                false,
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
                true,
                ClaudeCode,
                "claude-haiku-5-5",
                ClaudeCode,
                false,
                "claude-haiku-5-5",
            ),
            // ...a pick of another provider keeps the chat's model (handoff
            // is phase 3).
            (
                true,
                Some("claude-opus-5-5"),
                false,
                true,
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
                true,
                Pi,
                "",
                ClaudeCode,
                false,
                "claude-opus-5-5",
            ),
        ];
        for (i, (native, chat_model, fresh, flag, harness, picked, want, stamp, model)) in
            cases.into_iter().enumerate()
        {
            let mut request = native_request(picked);
            if picked.is_empty() {
                request.model = None;
            }
            let got = route_claude_native(native, chat_model, fresh, flag, harness, &mut request);
            assert_eq!(got, (want, stamp), "case {i}");
            assert_eq!(request.model.as_deref(), Some(model), "case {i}");
        }
    }

    /// The `claude-code` slot is hidden: never listed, never enabled, never
    /// toggled; the flag persists beside the enabled set and needs the slot.
    /// Untouched, it is on (phase 4a); the owner's off persists.
    #[test]
    fn the_claude_slot_is_hidden_and_the_flag_persists() {
        let dir = tempfile::tempdir().unwrap();
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        test_slot(&registry, HarnessId::Pi, true);
        assert!(!registry.claude_native(), "no slot, no native runtime");
        assert!(!registry.claude_native_setting().available);
        registry.register_hidden_lazy(
            HarnessId::ClaudeCode,
            Box::new(|| true),
            Box::new(|| Err(HarnessError::NotInstalled("test".into()))),
        );
        let ids: Vec<HarnessId> = registry.descriptors().iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![HarnessId::Pi]);
        assert!(registry.set_enabled(HarnessId::ClaudeCode, true).is_err());
        assert_eq!(registry.enabled_set(), vec![HarnessId::Pi]);
        let setting = registry.claude_native_setting();
        assert!(setting.enabled && setting.available, "on by default");
        if !setting.overridden {
            assert!(setting.effective && registry.claude_native());
        }
        let setting = registry.set_claude_native(false);
        assert!(!setting.enabled);
        if !setting.overridden {
            assert!(!setting.effective && !registry.claude_native());
        }
        let text = std::fs::read_to_string(dir.path().join("harness-prefs.json")).unwrap();
        assert!(text.contains("\"claudeNative\": false"), "{text}");
        let reloaded = HarnessRegistry::new();
        reloaded.load_prefs(dir.path());
        assert!(
            !reloaded.claude_native_setting().enabled,
            "the off persists"
        );
        let setting = registry.set_claude_native(true);
        assert!(setting.enabled);
        let reloaded = HarnessRegistry::new();
        reloaded.load_prefs(dir.path());
        assert!(reloaded.claude_native_setting().enabled);
        let text = std::fs::read_to_string(dir.path().join("harness-prefs.json")).unwrap();
        assert!(text.contains("\"claudeNative\": true"), "{text}");
        assert_eq!(env_flag(Some("1".into())), Some(true));
        assert_eq!(env_flag(Some("off".into())), Some(false));
        assert_eq!(env_flag(Some("maybe".into())), None);
        assert_eq!(env_flag(None), None);
    }

    /// A prefs file written before the flag existed (or by a device that
    /// only ever edited the enabled set) reads as the default: on.
    #[test]
    fn an_older_prefs_file_reads_as_the_default() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("harness-prefs.json"),
            r#"{ "enabled": ["pi"] }"#,
        )
        .unwrap();
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        assert_eq!(
            registry.claude_native_setting().enabled,
            CLAUDE_NATIVE_DEFAULT
        );
        const { assert!(CLAUDE_NATIVE_DEFAULT, "phase 4a: native by default") };
    }

    /// With the default on, a Runtime without the driver (every Runtime up
    /// to 1.5.2.6) must keep Claude chats on Pi: the slot's probe is the
    /// driver's presence, and the flag is effective only while it passes.
    #[test]
    fn the_flag_is_off_while_the_runtime_has_no_driver() {
        let dir = tempfile::tempdir().unwrap();
        let installed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        test_slot(&registry, HarnessId::Pi, true);
        let probe = installed.clone();
        registry.register_hidden_lazy(
            HarnessId::ClaudeCode,
            Box::new(move || probe.load(std::sync::atomic::Ordering::SeqCst)),
            Box::new(|| Err(HarnessError::NotInstalled("test".into()))),
        );
        let setting = registry.claude_native_setting();
        assert!(setting.enabled, "the owner's setting is untouched");
        assert!(!setting.available && !setting.effective);
        assert!(!registry.claude_native());
        // A Runtime update that brings the driver turns it on, no restart.
        installed.store(true, std::sync::atomic::Ordering::SeqCst);
        let setting = registry.claude_native_setting();
        assert!(setting.available);
        if !setting.overridden {
            assert!(setting.effective && registry.claude_native());
        }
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
        // No driver in this (empty) Runtime: the flag is not effective.
        assert!(!claude.installed());
        assert!(!registry.claude_native_setting().available);
        assert!(!registry.claude_native());
        let bare = default_registry(dir.path().join("s2"));
        assert!(bare.resolve(HarnessId::ClaudeCode).is_err());
    }

    /// A harness that only lists models (the Pi slot of the test below).
    struct Listing(Vec<cypher_proto::Model>);

    #[async_trait::async_trait]
    impl Harness for Listing {
        fn id(&self) -> HarnessId {
            HarnessId::Pi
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
            Ok(self.0.clone())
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

    fn row(id: &str, label: &str) -> cypher_proto::Model {
        cypher_proto::Model {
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
        registry.register(Arc::new(Listing(vec![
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
