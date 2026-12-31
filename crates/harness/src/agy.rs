//! The Antigravity runtime (docs/design/antigravity.md): an Antigravity chat
//! runs on the owner's own `agy acp` through a Node driver, one per chat,
//! that ships in the Runtime bundle (`<runtime>/agy-driver/main.mjs`).
//!
//! The driver speaks the Claude driver's wire (`agent-events-v1.json`) plus
//! the additions of the design's §4 (`ready {runtime: "agy"}`, `start.config`
//! agy keys, `listModels`/`agyModels`, `auth`, `plugin`, `signIn`/`signOut`),
//! so a run is the Claude runtime's session loop
//! ([`crate::claude::session`]) with its own names; this module is process
//! lifecycle, the start config, the short-lived probe driver ([`probe`]) and
//! detection of the owner's agy ([`detect`]).
//!
//! Terms of service (§0), held here: Cypher never bundles, patches or reads
//! the credentials of agy. It runs the owner's install found on `PATH`,
//! `/opt/homebrew/bin` or `~/.local/bin`; sign-in is agy's own
//! (`agy acp --login`, or ACP `authenticate` through the driver). A run that
//! answers another person (a peer question to the owner's workspace) never
//! starts here ([`is_peer_run`]); the engine routes those elsewhere first
//! (`route_peer_run`), and the driver refuses `peerRun: true` as well.

pub mod detect;
pub mod probe;
pub mod wire;

pub use crate::claude::session::{AGY_FORK_FALLBACK_PREFIX, AGY_NEEDS_SIGN_IN, AGY_RECONNECT};
pub use wire::{
    AGY_DEFAULT_MODELS, AGY_FREE_TIER_IDS, AGY_LEVELS, AgyTier, AgyTierClass, agy_level, agy_model,
    agy_tier, agy_typed_call, models_from_frame,
};

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use tokio::sync::mpsc;

use cypher_proto::{
    AgentEvent, BotOrigin, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SlashCommand, SteeringMode,
};

use crate::claude::session;
use crate::{Harness, HarnessError, RunControls, RunHostContext, RunProfile};

/// Where the Runtime bundle stages the driver, relative to its root.
pub const DRIVER_ENTRY: [&str; 2] = ["agy-driver", "main.mjs"];
/// Where the Runtime bundle stages Cypher's agy plugin (§Q2).
pub const PLUGIN_DIR: &str = "agy-plugin";
/// The per-chat pid file the driver may append process groups to.
pub const ENV_PID_FILE: &str = "CYPHER_AGY_PID_FILE";
/// The per-chat policy/mode sidecar JSONL (`agy-runtime/<chat>/sidecar.jsonl`).
pub const ENV_SIDECAR_FILE: &str = "CYPHER_AGY_SIDECAR_FILE";

/// What a run on a Runtime without the agy driver says.
pub const NEEDS_RUNTIME_UPDATE: &str = "Antigravity chats need a newer Pi Runtime on this device (one with the Antigravity driver). Cypher installs it automatically when it is available; Settings → Agents → Pi Runtime shows the update.";
/// What a run says when agy is not installed.
pub const AGY_NOT_INSTALLED: &str = "Antigravity (agy) is not installed on this computer. Install it from antigravity.google, then connect it in Settings → Providers → Antigravity.";
/// What a run answering another person says (§Q8): never on agy.
pub const PEER_REFUSED: &str =
    "This workspace's agent runs on Antigravity, which answers only its owner.";

/// The commands an Antigravity chat's host lists (`ListCommands` for
/// `antigravity`, docs/design/antigravity.md §Q6): agy's own `/compact` and
/// `/usage` (passed through as prompts; agy 1.5.31+ handles `/usage` locally
/// without a model call), plus `/explain`, `/scripts`, `/orchestrate`,
/// `/subagents`, `/subagent-retry`, `/subagent-status` answered directly by
/// the driver through the shared modules (mirroring `claude::NATIVE_COMMANDS`).
/// Every other agy command is refused by the driver (`nativeCommands`).
pub const NATIVE_COMMANDS: [(&str, &str, Option<&str>); 8] = [
    (
        "compact",
        "Compact the conversation context (Antigravity built-in)",
        Some("custom instructions"),
    ),
    ("usage", "Show session token usage and account quota", None),
    (
        "explain",
        "Explain this session's work in a page that keeps up with the chat",
        None,
    ),
    (
        "scripts",
        "Let the agent run several tools in one script. Faster, and uses less context.",
        None,
    ),
    (
        "orchestrate",
        "Enable/disable adaptive subagent delegation (on|off|status, default off)",
        None,
    ),
    ("subagents", "List available subagents", None),
    (
        "subagent-retry",
        "Retry an interrupted, failed, or cancelled background task",
        None,
    ),
    (
        "subagent-status",
        "Show live subagent tasks and current-branch task history",
        None,
    ),
];

/// The agy commands the driver passes through (start config
/// `nativeCommands`).
pub const AGY_COMMANDS: [&str; 2] = ["compact", "usage"];

/// Whether a run answers someone other than the owner: a peer's question
/// into one of the owner's workspaces (§Q8). The owner's own workspace
/// chats, topics and routines are the owner's.
pub fn is_peer_run(host: &RunHostContext) -> bool {
    matches!(&host.profile, RunProfile::Bot(bot) if bot.origin == BotOrigin::Peer)
}

pub struct AgyHarness {
    /// Test seam: a fixed program + args instead of `node <driver>`.
    command: Option<(PathBuf, Vec<String>)>,
    /// The Runtime root (`pi-runtime/current`): `bin/node` and the driver.
    runtime_dir: Option<PathBuf>,
    /// Dev override for the driver entry point (`CYPHER_AGY_DRIVER`).
    driver_override: Option<PathBuf>,
    /// The Runtime's agent dir (policy state, level files, `mcp.json`).
    agent_dir: Option<PathBuf>,
    /// Per-chat runtime state (`agy-runtime/<chat>/pids.jsonl`).
    state_dir: PathBuf,
    support_dir: Option<PathBuf>,
    engine_socket: Option<String>,
    /// Test seam / override: the agy binary (else [`detect::find_agy`]).
    agy_override: Option<PathBuf>,
    /// Test seam / override: home dir whose `.gemini/config/plugins/` holds
    /// Cypher's Antigravity plugin (else `$HOME`).
    plugins_home: Option<PathBuf>,
    interrupt_grace: Duration,
    kill_grace: Duration,
    close_grace: Duration,
    handshake_timeout: Duration,
    live: session::Live,
    /// The last `listModels` answer (models, until invalidated).
    catalogue: Arc<Mutex<Option<Vec<Model>>>>,
    next_token: AtomicU64,
}

impl AgyHarness {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            command: None,
            runtime_dir: None,
            driver_override: None,
            agent_dir: None,
            state_dir,
            support_dir: None,
            engine_socket: None,
            agy_override: None,
            plugins_home: None,
            interrupt_grace: Duration::from_secs(6),
            kill_grace: Duration::from_secs(3),
            close_grace: Duration::from_secs(3),
            handshake_timeout: Duration::from_secs(120),
            live: Arc::default(),
            catalogue: Arc::default(),
            next_token: AtomicU64::new(1),
        }
    }

    pub fn with_runtime(mut self, runtime_dir: PathBuf, agent_dir: PathBuf) -> Self {
        self.runtime_dir = Some(runtime_dir);
        self.agent_dir = Some(agent_dir);
        self
    }

    pub fn with_support_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.support_dir = Some(dir.into());
        self
    }

    pub fn with_driver(mut self, driver: Option<PathBuf>) -> Self {
        self.driver_override = driver;
        self
    }

    pub fn with_engine_bridge(mut self, socket: Option<String>) -> Self {
        self.engine_socket = socket;
        self
    }

    /// Use this agy binary instead of the detected one.
    pub fn with_agy(mut self, agy: Option<PathBuf>) -> Self {
        self.agy_override = agy;
        self
    }

    /// Use this home directory for plugin detection instead of `$HOME`.
    pub fn with_plugins_home(mut self, home: Option<PathBuf>) -> Self {
        self.plugins_home = home;
        self
    }

    /// The home directory whose `.gemini/config/plugins/` holds Cypher's
    /// Antigravity plugin (override in tests, else `$HOME`).
    pub fn plugins_home(&self) -> Option<PathBuf> {
        self.plugins_home.clone().or_else(detect::home_dir)
    }

    /// Test seam: spawn `program args…` instead of `node <driver>`.
    pub fn with_command(mut self, program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        self.command = Some((program.into(), args));
        self
    }

    pub fn with_agent_dir(mut self, agent_dir: PathBuf) -> Self {
        self.agent_dir = Some(agent_dir);
        self
    }

    pub fn with_graces(mut self, interrupt: Duration, kill: Duration, close: Duration) -> Self {
        self.interrupt_grace = interrupt;
        self.kill_grace = kill;
        self.close_grace = close;
        self
    }

    pub fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout;
        self
    }

    /// The agy binary runs use: the override, else the owner's install.
    /// A path that is no longer a file (agy uninstalled since it was found)
    /// is none, so a run says agy is not installed instead of failing to
    /// spawn it.
    pub fn agy_path(&self) -> Option<PathBuf> {
        match &self.agy_override {
            Some(path) => Some(path.clone()),
            None => detect::find_agy(),
        }
        .filter(|path| path.is_file())
    }

    /// The Runtime's plugin bundle (`<runtime>/agy-plugin`), beside the
    /// driver.
    pub fn plugin_bundle(&self) -> Option<PathBuf> {
        Some(self.driver_path()?.parent()?.parent()?.join(PLUGIN_DIR))
    }

    /// The driver entry point: the dev override, else the Runtime's.
    pub fn driver_path(&self) -> Option<PathBuf> {
        if let Some(path) = &self.driver_override {
            return Some(path.clone());
        }
        let dir = self.runtime_dir.as_ref()?;
        Some(dir.join(DRIVER_ENTRY[0]).join(DRIVER_ENTRY[1]))
    }

    /// Whether the Runtime carries the driver (a stat; never spawns).
    pub fn driver_present(&self) -> bool {
        self.command.is_some() || self.driver_path().is_some_and(|path| path.is_file())
    }

    /// Engine boot: kill the process groups a driver of an earlier engine
    /// left behind. Blocking.
    pub fn sweep_stale_groups(&self) -> Vec<crate::claude::reap::ReapedGroup> {
        let Ok(chats) = std::fs::read_dir(self.state_dir.join("agy-runtime")) else {
            return Vec::new();
        };
        chats
            .flatten()
            .map(|entry| entry.path().join("pids.jsonl"))
            .filter(|path| path.is_file())
            .flat_map(|path| crate::claude::reap::sweep_file(&path, self.kill_grace))
            .collect()
    }

    /// Drop the cached model list (sign-in, sign-out, enablement).
    pub fn forget_models(&self) {
        *crate::lock(&self.catalogue) = None;
    }

    /// Cache models parsed from a `listModels` probe frame so an immediately
    /// following `Harness::models()` call reuses them without a second spawn.
    pub fn cache_models_from_frame(&self, frame: &serde_json::Value) -> Vec<Model> {
        let models = models_from_frame(frame);
        *crate::lock(&self.catalogue) = Some(models.clone());
        models
    }

    /// Test seam: the `start` frame a run would write.
    #[doc(hidden)]
    pub fn start_frame(
        &self,
        request: &RunRequest,
        host: &RunHostContext,
    ) -> Result<serde_json::Value, HarnessError> {
        Ok(self.start_config(request, host)?.frame())
    }

    pub(crate) fn program(&self) -> Result<(PathBuf, Vec<String>), HarnessError> {
        if let Some((program, args)) = &self.command {
            return Ok((program.clone(), args.clone()));
        }
        let driver = self
            .driver_path()
            .ok_or_else(|| HarnessError::Unsupported(NEEDS_RUNTIME_UPDATE.into()))?;
        if !driver.is_file() {
            return Err(if self.driver_override.is_some() {
                HarnessError::NotInstalled(format!(
                    "the Antigravity driver is missing ({})",
                    driver.display()
                ))
            } else {
                HarnessError::Unsupported(NEEDS_RUNTIME_UPDATE.into())
            });
        }
        let node = self
            .runtime_dir
            .as_ref()
            .map(|dir| dir.join("bin").join("node"))
            .filter(|node| node.is_file())
            .or_else(|| crate::resolve_cli("node"))
            .ok_or_else(|| HarnessError::NotInstalled("node (for Antigravity)".into()))?;
        Ok((node, vec![driver.display().to_string()]))
    }

    pub(crate) fn pid_file(&self, chat_id: Option<&str>) -> PathBuf {
        self.state_dir
            .join("agy-runtime")
            .join(crate::claude::spawn_safe_component(chat_id.unwrap_or("_")))
            .join("pids.jsonl")
    }

    /// Per-chat sidecar JSONL (`agy-runtime/<chat>/sidecar.jsonl`), storing
    /// `/orchestrate`, `/explain`, `/scripts` modes, `codemode` store entries,
    /// background subagent outbox, and permission records across restarts.
    pub fn sidecar_file(&self, chat_id: &str) -> PathBuf {
        self.state_dir
            .join("agy-runtime")
            .join(crate::claude::spawn_safe_component(chat_id))
            .join("sidecar.jsonl")
    }

    /// The driver's command, with the per-chat env a Pi child of the same
    /// chat gets (`crate::pi::spawn`); `host: None` for a probe driver.
    #[doc(hidden)]
    pub fn spawn_command(
        &self,
        cwd: &str,
        sandbox: SandboxLevel,
        host: Option<&RunHostContext>,
    ) -> Result<tokio::process::Command, HarnessError> {
        let (program, args) = self.program()?;
        let mut cmd = tokio::process::Command::new(&program);
        cmd.args(args);
        crate::compose_child_path(&mut cmd, &program);
        if !cwd.is_empty() && Path::new(cwd).is_dir() {
            cmd.current_dir(cwd);
        }
        for key in [
            "CYPHER_CHAT_ID",
            "CYPHER_TASK_ID",
            "CYPHER_OWNER_WORDS",
            "CYPHER_PERMISSION_LEVEL",
            "CYPHER_ENGINE_SOCKET",
            crate::claude::ENV_LEVEL_FILE,
            crate::claude::ENV_PID_FILE,
            ENV_PID_FILE,
            ENV_SIDECAR_FILE,
            "CYPHER_ENGINE_WS_URL",
            // The hook's env is the driver's to set per chat (§2); never an
            // inherited one.
            "CYPHER_AGY_SOCKET",
            "CYPHER_AGY_HOOK",
            "CYPHER_AGY_NODE",
        ] {
            cmd.env_remove(key);
        }
        crate::pi::clear_profile_env(&mut cmd);
        cmd.env("CYPHER_PERMISSION_LEVEL", sandbox.wire());
        if let Some(socket) = self.engine_socket.as_deref().filter(|s| !s.is_empty()) {
            cmd.env("CYPHER_ENGINE_SOCKET", socket);
        }
        let chat = host
            .and_then(|host| host.chat_id.as_deref())
            .filter(|id| !id.is_empty());
        let live_chat = host.and_then(RunHostContext::live_registry_chat_id);
        let pid_chat = host.and_then(RunHostContext::pid_file_chat_id);
        if let Some(agent_dir) = &self.agent_dir {
            cmd.env("PI_CODING_AGENT_DIR", agent_dir);
            if let Some(chat) = live_chat {
                cmd.env(
                    crate::claude::ENV_LEVEL_FILE,
                    crate::pi::level_file(agent_dir, chat),
                );
            }
        }
        if let Some(host) = host {
            if let Some(chat) = chat {
                cmd.env("CYPHER_CHAT_ID", chat);
            }
            if let Some(task) = host.task_id.as_deref().filter(|id| !id.is_empty()) {
                cmd.env("CYPHER_TASK_ID", task);
            }
            if let Some(words) = host.owner_words.as_deref().filter(|w| !w.is_empty()) {
                cmd.env("CYPHER_OWNER_WORDS", words);
            }
            cmd.env(ENV_PID_FILE, self.pid_file(pid_chat));
            if !host.one_shot
                && !host.is_ephemeral_sub_runner()
                && let Some(chat) = chat
            {
                cmd.env(ENV_SIDECAR_FILE, self.sidecar_file(chat));
            }
            let support = crate::pi::support_dir(self.support_dir.as_deref())?;
            crate::pi::apply_profile_env(&mut cmd, host, &support);
        }
        Ok(cmd)
    }

    pub(crate) fn start_config(
        &self,
        request: &RunRequest,
        host: &RunHostContext,
    ) -> Result<wire::StartConfig, HarnessError> {
        let agy = self
            .agy_path()
            .ok_or_else(|| HarnessError::NotInstalled(AGY_NOT_INSTALLED.into()))?;
        let support = crate::pi::support_dir(self.support_dir.as_deref())?;
        let resume = request.resume.clone().filter(|id| !id.is_empty());
        // A fork (§9, design §3): agy's `session/fork` of the parent, whole
        // session or truncated at `fork_at` (agy 1.5.28+ `messageId`).
        let fork_from = host.native_fork.as_ref().and(resume.clone());
        let fork_at = fork_from.as_ref().and_then(|_| {
            host.native_fork
                .as_ref()
                .and_then(|fork| fork.resume_session_at.clone())
                .filter(|id| !id.is_empty())
        });
        let locked = crate::pi::locked_tools(&host.profile);
        Ok(wire::StartConfig {
            cwd: request.cwd.clone(),
            model: agy_model(request.model.as_deref()),
            reasoning: request.reasoning.map(agy_level),
            sandbox: request.sandbox,
            resume: if fork_from.is_some() { None } else { resume },
            fork_from,
            fork_at,
            // The run's tool list in Pi's names (a bot thread's, a pass's or a
            // child's profile): the driver holds agy to it (policy-host.ts
            // `AGY_POLICY_TOOLS` `pi` names), as Pi's `--tools` does.
            // A one-shot run (a helper's title or progress reading, agy round
            // 8) is text only: held to no tools, so the hook denies every
            // call (policy-host.ts `agyProfileAllows`), and no MCP servers.
            tools: if host.one_shot {
                Some(Vec::new())
            } else {
                crate::pi::run_tools(host)
            },
            persist_session: !host.one_shot && !host.is_ephemeral_sub_runner(),
            append_system_prompt: host
                .appended_prompt_with_owner(
                    self.agent_dir
                        .as_deref()
                        .and_then(crate::owner_system_prompt)
                        .as_deref(),
                )
                .map(|(_, prompt)| prompt),
            mcp_servers: if host.one_shot || locked.as_ref().is_some_and(|locked| !locked.mcp) {
                serde_json::Map::new()
            } else {
                crate::claude::owner_mcp_servers(self.agent_dir.as_deref())
            },
            bot_tools_module: matches!(host.profile, RunProfile::Bot(_))
                .then(|| crate::pi::bot_tools_module(&support).display().to_string()),
            memory_tools_module: host.memory_prompt.as_ref().map(|_| {
                crate::pi::memory_tools_module(&support)
                    .display()
                    .to_string()
            }),
            desktop_tools_module: host.desktop_control_enabled().then(|| {
                crate::pi::desktop_tools_module(&support)
                    .display()
                    .to_string()
            }),
            desktop_mode: match host.effective_desktop_mode() {
                crate::DesktopControlMode::Off => None,
                crate::DesktopControlMode::Direct | crate::DesktopControlMode::SubRunner => {
                    Some("direct")
                }
                crate::DesktopControlMode::DelegatedRun => Some("run"),
            },
            desktop_image_window: host.desktop_image_window(),
            chat_rendering_module: (!host.is_ephemeral_sub_runner()).then(|| {
                crate::pi::chat_rendering_module(&support)
                    .display()
                    .to_string()
            }),
            explain_module: (!host.is_ephemeral_sub_runner())
                .then(|| crate::pi::explain_module(&support).display().to_string()),
            agy_path: agy.display().to_string(),
            peer_run: is_peer_run(host),
        })
    }

    fn spawn_driver(
        &self,
        request: &RunRequest,
        host: &RunHostContext,
    ) -> Result<
        (
            tokio::process::Child,
            crate::process::StderrTail,
            Option<tokio::task::JoinHandle<()>>,
        ),
        HarnessError,
    > {
        let cmd = self.spawn_command(&request.cwd, request.sandbox, Some(host))?;
        if let (Some(agent_dir), Some(chat)) =
            (self.agent_dir.as_deref(), host.live_registry_chat_id())
            && let Err(err) = crate::pi::write_level_file(agent_dir, chat, request.sandbox)
        {
            tracing::warn!(chat = %chat, error = %err, "could not write the live level file");
        }
        probe::spawn(cmd, host.chat_id.as_deref())
    }
}

#[async_trait]
impl Harness for AgyHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Antigravity
    }
    fn display_name(&self) -> &str {
        "Antigravity"
    }
    fn supports_steering(&self) -> bool {
        true
    }
    /// A second `session/prompt` mid-turn: agy ends the first prompt and
    /// takes the steer at its next model call (design §3, verified).
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::StepBoundary
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &AGY_LEVELS
    }
    /// The driver in the Runtime and the owner's agy (stats; never spawns).
    fn installed(&self) -> bool {
        self.driver_present() && self.agy_path().is_some()
    }
    /// The models agy's `session/new` offers (§Q5), from a short-lived
    /// driver (no prompt, no quota); cached until [`Self::forget_models`].
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        if let Some(models) = crate::lock(&self.catalogue).clone() {
            return Ok(models);
        }
        let cwd = std::env::temp_dir().display().to_string();
        match self.list_models(&cwd).await? {
            probe::ProbeReply::Models(frame) => {
                let models = models_from_frame(&frame);
                *crate::lock(&self.catalogue) = Some(models.clone());
                Ok(models)
            }
            probe::ProbeReply::Auth {
                signed_in: false, ..
            } => Err(HarnessError::Unsupported(session::AGY_NEEDS_SIGN_IN.into())),
            probe::ProbeReply::Plugin { .. } => {
                Err(HarnessError::Unsupported(session::AGY_RECONNECT.into()))
            }
            other => Err(HarnessError::Protocol(format!(
                "the Antigravity driver answered listModels with {other:?}"
            ))),
        }
    }
    fn invalidate_discovery(&self) {
        self.forget_models();
    }
    async fn commands(&self) -> Result<Vec<SlashCommand>, HarnessError> {
        Ok(NATIVE_COMMANDS
            .iter()
            .map(|(name, description, hint)| SlashCommand {
                name: (*name).to_owned(),
                description: (*description).to_owned(),
                input_hint: hint.map(str::to_owned),
                ..Default::default()
            })
            .collect())
    }
    /// The level file for the policy, and a `level` frame to a live driver
    /// (a sandbox change restarts agy and resumes, design §Q4).
    fn apply_level(&self, chat_id: &str, level: SandboxLevel) -> bool {
        if let Some(agent_dir) = &self.agent_dir
            && let Err(err) = crate::pi::write_level_file(agent_dir, chat_id, level)
        {
            tracing::warn!(chat = %chat_id, error = %err, "could not write the live level file");
        }
        if let Some(entry) = crate::lock(&self.live).get(chat_id) {
            let _ = entry.control.send(crate::claude::wire::level_frame(level));
        }
        true
    }
    fn has_background_activity(&self, chat_id: &str) -> bool {
        session::live_has_background_activity(&self.live, chat_id)
            || crate::claude::reap::has_live_groups(&self.pid_file(Some(chat_id)))
    }

    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        // §Q8: never spawn agy for someone other than the owner.
        if is_peer_run(&controls.host) {
            return Err(HarnessError::Unsupported(PEER_REFUSED.into()));
        }
        let start = self.start_config(&request, &controls.host)?;
        let pid_file = self.pid_file(controls.host.pid_file_chat_id());
        if let Some(dir) = pid_file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        {
            let path = pid_file.clone();
            let grace = self.kill_grace;
            let _ =
                tokio::task::spawn_blocking(move || crate::claude::reap::sweep_file(&path, grace))
                    .await;
        }
        let (child, tail, stderr_reader) = self.spawn_driver(&request, &controls.host)?;
        let (event_tx, event_rx) = mpsc::channel::<Result<AgentEvent, HarnessError>>(256);
        tokio::spawn(session::run_session(session::Session {
            flavor: &session::AGY,
            child,
            tail,
            stderr_reader,
            event_tx,
            controls,
            resume: start.resume.clone().or_else(|| start.fork_from.clone()),
            start_frame: start.frame(),
            request,
            interrupt_grace: self.interrupt_grace,
            kill_grace: self.kill_grace,
            close_grace: self.close_grace,
            handshake_timeout: self.handshake_timeout,
            pid_file,
            live: self.live.clone(),
            live_token: self.next_token.fetch_add(1, Ordering::Relaxed),
        }));
        Ok(futures::stream::unfold(event_rx, |mut rx| async move {
            rx.recv().await.map(|ev| (ev, rx))
        })
        .boxed())
    }
}
