//! The Claude runtime (docs/design/runtimes.md §2, §3): a Claude-subscription
//! chat runs on the Claude Agent SDK through a Node driver, one per chat,
//! that ships in the Runtime bundle (`<runtime>/claude-driver/main.mjs`).
//!
//! This module is transport and process lifecycle only. The driver maps SDK
//! messages to `AgentEvent`s and prints them as `{"type":"event"}` lines
//! (`protocol/vectors/agent-events-v1.json`); Rust passes them through,
//! applying only the Pi harness's ToolResult output cap and ToolProgress
//! throttle. Owner dialogs arrive as `policyAsk` and go to
//! `RunControls::request_input`; the answer goes back as `answer`. The
//! steering mailbox becomes `send`, the interrupt token `interrupt`, a closed
//! mailbox while parked `close` (D9), and [`Harness::apply_level`] a `level`
//! frame. The driver runs in its own process group; its `bash` groups are
//! swept from the chat's pid file when it exits and at engine boot (§6.3,
//! [`reap`]).
//!
//! The chat's harness id is `claude-code` (D1): every shipped client decodes
//! it. Only chats the engine marked as native-runtime chats (and temporary
//! Side Chats on a Claude-subscription pick) are dispatched here; legacy
//! `claude-code` chats hand off first (crates/engine registry). Since phase
//! 4b it is the only runtime of Claude-subscription models.

pub mod models;
pub mod reap;
pub(crate) mod session;
mod spawn;
pub mod transcript;
pub mod wire;

pub use session::{AGY_NEEDS_SIGN_IN, AGY_RECONNECT};
pub use spawn::{
    DRIVER_ENTRY, ENV_LEVEL_FILE, ENV_PID_FILE, NEEDS_RUNTIME_UPDATE, cc_model, owner_mcp_servers,
    pid_file, safe_component as spawn_safe_component,
};
pub use wire::{WIRE_MAJOR, claude_typed_call};

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use tokio::sync::mpsc;

use cypher_proto::{
    AgentEvent, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel, SlashCommand,
    SteeringMode,
};

use crate::{Harness, HarnessError, RunControls};

/// The slash commands a native chat's host lists (`ListCommands` for
/// `claude-code`), each with its description and argument hint: Claude
/// Code's `/compact`, which the driver passes through as a prompt and CC runs
/// itself (docs/design/runtimes.md §15.12), and the subagents' commands, which
/// the driver answers itself through the shared module, with Pi's names,
/// descriptions (no hint, as Pi's `get_commands` gives none) and text
/// (`SUBAGENT_COMMANDS` in pi-runtime/tools/subagent.ts, §15.16). Both
/// clients' `/` menus show what the host lists, so this table is all that
/// offers them (`/fast` is each client's own action for a native chat, not
/// listed here). `protocol/vectors/chat-controls-v1.json` `nativeCommands`.
pub const NATIVE_COMMANDS: [(&str, &str, Option<&str>); 7] = [
    (
        "compact",
        "Compact the conversation context (Claude Code built-in)",
        Some("custom instructions"),
    ),
    // The driver runs these as Pi does (docs/design/commands.md §1.2):
    // `/explain` from the app's explain.ts, `/scripts` for Cypher's
    // `codemode` tool.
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

/// The Claude Code commands a native chat runs (class 2 in the command
/// table, docs/design/commands.md §2.2): the driver passes these to CC as a
/// prompt and refuses every other command CC lists (`/clear`, `/model`,
/// `/goal`, …, §2.3), which would change state behind Cypher's back. Sent
/// in the start config as `nativeCommands`.
pub const CC_COMMANDS: [&str; 1] = ["compact"];

/// The reasoning levels the driver maps onto CC's effort/thinking budget.
const LEVELS: [ReasoningLevel; 5] = [
    ReasoningLevel::Low,
    ReasoningLevel::Medium,
    ReasoningLevel::High,
    ReasoningLevel::XHigh,
    ReasoningLevel::Max,
];

pub struct ClaudeHarness {
    /// Test seam: a fixed program + args instead of `node <driver>`.
    command: Option<(PathBuf, Vec<String>)>,
    /// The Runtime root (`pi-runtime/current`): `bin/node` and the driver.
    runtime_dir: Option<PathBuf>,
    /// Dev override for the driver entry point (`CYPHER_CLAUDE_DRIVER`).
    driver_override: Option<PathBuf>,
    /// The Runtime's agent dir (policy state, level files, `mcp.json`).
    agent_dir: Option<PathBuf>,
    /// Where per-chat runtime state lives (`claude-runtime/<chat>/pids.jsonl`).
    state_dir: PathBuf,
    /// Where the app-shipped files the driver loads by path are kept
    /// (`crate::pi::support_dir`); `None`: a private temp folder.
    support_dir: Option<PathBuf>,
    engine_socket: Option<String>,
    interrupt_grace: Duration,
    kill_grace: Duration,
    close_grace: Duration,
    handshake_timeout: Duration,
    /// Each live run's control channel, by chat (for `level`).
    live: session::Live,
    /// `/` menu Fast mode toggles made while the chat had no live driver:
    /// the next start's `fastMode`.
    pending_fast: Arc<Mutex<HashMap<String, bool>>>,
    next_token: AtomicU64,
}

impl ClaudeHarness {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            command: None,
            runtime_dir: None,
            driver_override: None,
            agent_dir: None,
            state_dir,
            support_dir: None,
            engine_socket: None,
            // Above the driver's own 5 s interrupt fallback, so its Done
            // {interrupted} lands before Rust signals the group.
            interrupt_grace: Duration::from_secs(6),
            kill_grace: Duration::from_secs(3),
            close_grace: Duration::from_secs(3),
            handshake_timeout: Duration::from_secs(120),
            live: Arc::new(Mutex::new(HashMap::new())),
            pending_fast: Arc::default(),
            next_token: AtomicU64::new(1),
        }
    }

    /// The Runtime root holding `bin/node` and `claude-driver/main.mjs`,
    /// and the agent dir its policy shares with Pi.
    pub fn with_runtime(mut self, runtime_dir: PathBuf, agent_dir: PathBuf) -> Self {
        self.runtime_dir = Some(runtime_dir);
        self.agent_dir = Some(agent_dir);
        self
    }

    /// Keep the app-shipped files the driver loads by path in `dir`, as
    /// `PiHarness::with_support_dir`.
    pub fn with_support_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.support_dir = Some(dir.into());
        self
    }

    /// Use another driver entry point (dev: a driver checked out in a
    /// worktree instead of the installed Runtime's).
    pub fn with_driver(mut self, driver: Option<PathBuf>) -> Self {
        self.driver_override = driver;
        self
    }

    pub fn with_engine_bridge(mut self, socket: Option<String>) -> Self {
        self.engine_socket = socket;
        self
    }

    /// Test seam: spawn `program args…` instead of `node <driver>`.
    pub fn with_command(mut self, program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        self.command = Some((program.into(), args));
        self
    }

    /// Test seam: the agent dir alone (level files, `mcp.json`).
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

    /// Engine boot: kill the `bash` groups a driver of an earlier engine
    /// left behind (§6.3). Blocking.
    pub fn sweep_stale_groups(&self) -> Vec<reap::ReapedGroup> {
        reap::sweep_all(&self.state_dir, self.kill_grace)
    }

    /// Test seam: the `start` frame a run would write.
    #[doc(hidden)]
    pub fn start_frame(
        &self,
        request: &RunRequest,
        host: &crate::RunHostContext,
    ) -> Result<serde_json::Value, HarnessError> {
        Ok(self.start_config(request, host)?.frame())
    }
}

#[async_trait]
impl Harness for ClaudeHarness {
    fn id(&self) -> HarnessId {
        HarnessId::ClaudeCode
    }
    fn display_name(&self) -> &str {
        "Claude"
    }
    fn supports_steering(&self) -> bool {
        true
    }
    /// CC folds a steer at its next model call, after the running tool.
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::StepBoundary
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &LEVELS
    }
    fn installed(&self) -> bool {
        self.program().is_ok()
    }
    /// The Runtime's list beside the driver ([`models`]), under the Claude
    /// Code ids a native chat's row names. The host also lists it in Pi's
    /// catalogue under the Claude subscription's wire name.
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(self
            .models_file()
            .map(|file| models::native_models(&file))
            .unwrap_or_default())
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
    /// The policy re-reads the level file before each decision; the `level`
    /// frame makes the change immediate in a live driver.
    fn apply_level(&self, chat_id: &str, level: SandboxLevel) -> bool {
        if let Some(agent_dir) = &self.agent_dir
            && let Err(err) = crate::pi::write_level_file(agent_dir, chat_id, level)
        {
            tracing::warn!(chat = %chat_id, error = %err, "could not write the live level file");
        }
        if let Some(entry) = crate::lock(&self.live).get(chat_id) {
            let _ = entry.control.send(wire::level_frame(level));
        }
        true
    }
    /// `level {fastMode}` to a live driver (§7.1); with none, the next
    /// start's `fastMode` (the driver records it in the sidecar then).
    fn set_fast_mode(&self, chat_id: &str, enabled: bool) -> bool {
        let live = crate::lock(&self.live)
            .get(chat_id)
            .map(|entry| entry.control.send(wire::fast_mode_frame(enabled)).is_ok())
            .unwrap_or(false);
        if !live {
            crate::lock(&self.pending_fast).insert(chat_id.to_owned(), enabled);
        }
        true
    }
    fn pending_fast_mode(&self, chat_id: &str) -> Option<bool> {
        crate::lock(&self.pending_fast).get(chat_id).copied()
    }
    fn has_background_activity(&self, chat_id: &str) -> bool {
        session::live_has_background_activity(&self.live, chat_id)
            || reap::has_live_groups(&pid_file(&self.state_dir, Some(chat_id)))
    }

    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let start = self.start_config(&request, &controls.host)?;
        let pid_file = pid_file(&self.state_dir, controls.host.chat_id.as_deref());
        if let Some(dir) = pid_file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // A pid file a crashed engine left: its groups go before a new
        // driver appends to it.
        {
            let path = pid_file.clone();
            let grace = self.kill_grace;
            let _ = tokio::task::spawn_blocking(move || reap::sweep_file(&path, grace)).await;
        }
        let (child, tail, stderr_reader) = self.spawn_driver(&request, &controls.host)?;
        let (event_tx, event_rx) = mpsc::channel::<Result<AgentEvent, HarnessError>>(256);
        tokio::spawn(session::run_session(session::Session {
            flavor: &session::CLAUDE,
            child,
            tail,
            stderr_reader,
            event_tx,
            controls,
            resume: start.resume.clone(),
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

#[cfg(test)]
mod tests;
