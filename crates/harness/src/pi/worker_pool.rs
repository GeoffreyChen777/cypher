//! Shared multiplexed Pi worker pool (Layer 2b).
//!
//! Hosts up to [`WorkerPoolConfig::max_sessions_per_worker`] concurrent Pi
//! sessions inside a single Node worker (`<runtime>/pi-worker.mjs`), spilling
//! to additional workers only when the cap is exceeded.
//!
//! Lifecycle & safety invariants:
//! - **Lazy spawn with cold-start coalescing**: concurrent opens reserve slots
//!   on the first worker before awaiting its `ready` frame, preventing
//!   thundering-herd spawns.
//! - **Idle auto-stop**: once 0 sessions remain open for
//!   [`WorkerPoolConfig::idle_after`], the worker is shut down cleanly.
//! - **Recycling**: empty workers recycle after
//!   [`WorkerPoolConfig::max_completed_before_recycle`] completed sessions OR
//!   when reported RSS reaches [`WorkerPoolConfig::max_rss_bytes`]. Workers
//!   that cross either threshold while busy stop accepting new sessions
//!   (`draining`) and recycle as soon as their last session closes.
//! - **Crash containment**: if a worker process dies unexpectedly, ONLY its
//!   in-flight sessions receive `Incoming::Eof` (surfacing a clean
//!   `Done { Errored }`), their `background_activity` flags are cleared, and
//!   the next run spawns a fresh worker lazily.
//! - **Opt-out & fail-closed fallback**:
//!   - `CYPHER_PI_SHARED_WORKER=0` disables the pool (legacy 1-process-per-chat).
//!   - Absent `<runtime>/pi-worker.mjs` (older runtimes, fake-pi binaries) falls
//!     back transparently to standalone `pi --mode rpc`.
//!   - Unaudited third-party/project extensions in `<cwd>/.pi/extensions`,
//!     `<agentDir>/extensions`, or `settings.json` fail closed to standalone
//!     `pi --mode rpc` rather than risking cross-session global mutation.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use cypher_proto::SandboxLevel;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Notify, mpsc, oneshot};

use crate::HarnessError;
use crate::pi::client::{Incoming, PiClient};
use crate::process::StderrTail;

/// Entry point filename inside a Pi Runtime directory.
pub const WORKER_ENTRY: &str = "pi-worker.mjs";
/// Opt-out env var (`CYPHER_PI_SHARED_WORKER=0` disables shared workers).
pub const SHARED_WORKER_ENV: &str = "CYPHER_PI_SHARED_WORKER";

/// Default maximum concurrent Pi sessions hosted by one Node worker.
pub const DEFAULT_MAX_SESSIONS_PER_WORKER: usize = 8;
/// Default idle duration after the last session closes before stopping an empty worker.
pub const DEFAULT_IDLE_AFTER: Duration = Duration::from_secs(60);
/// Default number of completed sessions before recycling an empty worker.
pub const DEFAULT_MAX_COMPLETED_BEFORE_RECYCLE: u64 = 50;
/// Default worker RSS high watermark (512 MiB) that triggers empty-worker recycling.
pub const DEFAULT_MAX_RSS_BYTES: u64 = 512 * 1024 * 1024;
/// Default timeout waiting for the worker's initial `ready` frame.
pub const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(30);
/// Default timeout waiting for `open_result` from a worker.
pub const DEFAULT_OPEN_TIMEOUT: Duration = Duration::from_secs(120);
/// Default grace period waiting for `closed` before releasing a session slot.
pub const DEFAULT_CLOSE_GRACE: Duration = Duration::from_secs(5);

/// Runtime-bundled extensions audited for strict per-session isolation.
const AUDITED_RUNTIME_EXTENSIONS: &[&str] = &[
    "cypher-provider-auth.ts",
    "cypher-translation.ts",
    "cypher-fast-mode.ts",
    "cypher-codemode.ts",
    "cypher-permissions.ts",
    "cypher-file-references.ts",
    "cypher-subagents.ts",
    "cypher-goal.ts",
    "cypher-ask-user.ts",
];

/// Bundled third-party Pi packages audited for safe multiplexing inside `pi-worker`.
const AUDITED_BUNDLED_PACKAGES: &[&str] = &[
    "pi-codex-tools",
    "pi-web-search",
    "pi-provider-newapi",
    "@buyong/pi-devin",
    "@lll9p/pi-better-compaction",
    "@earendil-works/pi-codemode",
    "@earendil-works/pi-mcp",
];

/// Pool configuration (all knobs have production defaults and env/test overrides).
#[derive(Debug, Clone)]
pub struct WorkerPoolConfig {
    pub max_sessions_per_worker: usize,
    pub idle_after: Duration,
    pub max_completed_before_recycle: u64,
    pub max_rss_bytes: u64,
    pub ready_timeout: Duration,
    pub open_timeout: Duration,
    pub close_grace: Duration,
}

impl Default for WorkerPoolConfig {
    fn default() -> Self {
        let parse_u64 = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|&n| n > 0)
        };
        Self {
            max_sessions_per_worker: parse_u64("CYPHER_PI_WORKER_MAX_SESSIONS")
                .map(|n| n as usize)
                .unwrap_or(DEFAULT_MAX_SESSIONS_PER_WORKER),
            idle_after: parse_u64("CYPHER_PI_WORKER_IDLE_SECS")
                .map(Duration::from_secs)
                .unwrap_or(DEFAULT_IDLE_AFTER),
            max_completed_before_recycle: parse_u64("CYPHER_PI_WORKER_MAX_COMPLETED")
                .unwrap_or(DEFAULT_MAX_COMPLETED_BEFORE_RECYCLE),
            max_rss_bytes: parse_u64("CYPHER_PI_WORKER_MAX_RSS_MIB")
                .map(|mib| mib.saturating_mul(1024 * 1024))
                .unwrap_or(DEFAULT_MAX_RSS_BYTES),
            ready_timeout: DEFAULT_READY_TIMEOUT,
            open_timeout: DEFAULT_OPEN_TIMEOUT,
            close_grace: DEFAULT_CLOSE_GRACE,
        }
    }
}

/// Parse a `CYPHER_PI_SHARED_WORKER` value (`None` defaults to enabled;
/// `0`, `false`, `no`, `off` opt out to legacy 1-process-per-chat mode).
pub fn shared_worker_enabled_from(raw: Option<&str>) -> bool {
    match raw {
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        None => true,
    }
}

/// Check whether shared Pi workers are enabled by environment (`CYPHER_PI_SHARED_WORKER`).
/// Defaults to `true`; `0`, `false`, `no`, `off` opt out to legacy 1-process-per-chat mode.
pub fn shared_worker_enabled() -> bool {
    shared_worker_enabled_from(std::env::var(SHARED_WORKER_ENV).ok().as_deref())
}

/// Resolve `<runtime>/bin/node` and `<runtime>/pi-worker.mjs` from `package_dir`
/// (`<runtime>/pi`) or an executable (`<runtime>/bin/pi`).
pub fn resolve_worker_paths(
    package_dir: Option<&Path>,
    executable: Option<&Path>,
) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let mut candidates = Vec::new();
    if let Some(pkg) = package_dir
        && let Some(runtime) = pkg.parent()
    {
        candidates.push(runtime.to_path_buf());
    }
    if let Some(exe) = executable
        && let Some(bin) = exe.parent()
        && bin.file_name().and_then(|n| n.to_str()) == Some("bin")
        && let Some(runtime) = bin.parent()
    {
        candidates.push(runtime.to_path_buf());
    }
    for runtime in candidates {
        let entry = runtime.join(WORKER_ENTRY);
        let node = runtime.join("bin").join("node");
        if entry.is_file() && node.is_file() {
            return Some((node, entry, runtime));
        }
    }
    None
}

/// Fail-closed check: returns `true` only when every project/agent extension and
/// package that Pi would load for `(cwd, agent_dir)` is in our audited allowlist.
/// Any user-installed third-party plugin or project-local `.pi/extensions/`
/// entry routes that session to standalone `pi --mode rpc`.
pub fn extensions_safe_for_shared_worker(
    cwd: &Path,
    agent_dir: Option<&Path>,
    runtime_dir: Option<&Path>,
) -> bool {
    // 1. Project-local `.pi/extensions/` — never audited ahead of time.
    let project_ext_dir = cwd.join(".pi").join("extensions");
    if has_non_hidden_entries(&project_ext_dir) {
        tracing::debug!(cwd = %cwd.display(), "project-local .pi/extensions present; using standalone pi");
        return false;
    }
    // 2. Project-local `.pi/settings.json` with packages or extensions.
    let project_settings = cwd.join(".pi").join("settings.json");
    if settings_has_unaudited_entries(&project_settings, runtime_dir) {
        tracing::debug!(path = %project_settings.display(), "project settings declare unaudited packages/extensions; using standalone pi");
        return false;
    }
    // 3. Agent-dir `extensions/` and `settings.json`.
    if let Some(agent_dir) = agent_dir {
        let agent_ext_dir = agent_dir.join("extensions");
        if has_unaudited_dir_entries(&agent_ext_dir) {
            tracing::debug!(path = %agent_ext_dir.display(), "agent extensions dir has unaudited entries; using standalone pi");
            return false;
        }
        let agent_settings = agent_dir.join("settings.json");
        if settings_has_unaudited_entries(&agent_settings, runtime_dir) {
            tracing::debug!(path = %agent_settings.display(), "agent settings.json has unaudited packages/extensions; using standalone pi");
            return false;
        }
    }
    true
}

fn has_non_hidden_entries(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|e| !e.file_name().to_string_lossy().starts_with('.'))
}

fn has_unaudited_dir_entries(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if !AUDITED_RUNTIME_EXTENSIONS.contains(&name.as_str()) {
            return true;
        }
    }
    false
}

fn is_audited_source(source: &str, runtime_dir: Option<&Path>) -> bool {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return true;
    }
    // Built-in `builtin:*` specifiers are part of Pi itself.
    if trimmed.starts_with("builtin:") {
        return true;
    }
    // Direct npm package specifier matching an audited bundled package.
    let pkg_id = trimmed.strip_prefix("npm:").unwrap_or(trimmed);
    for audited in AUDITED_BUNDLED_PACKAGES {
        if pkg_id == *audited
            || pkg_id
                .strip_prefix(audited)
                .is_some_and(|rest| rest.starts_with('@'))
        {
            return true;
        }
    }
    let normalized = trimmed.replace('\\', "/");
    // Check whether it points inside `<runtime>/extensions/` or `<runtime>/npm/node_modules/<audited>`.
    if let Some(runtime) = runtime_dir {
        let runtime_canonical =
            std::fs::canonicalize(runtime).unwrap_or_else(|_| runtime.to_path_buf());
        let candidate = Path::new(trimmed);
        let candidate_canonical =
            std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
        if let Ok(rel) = candidate_canonical.strip_prefix(&runtime_canonical) {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if let Some(ext_name) = rel_str.strip_prefix("extensions/") {
                return AUDITED_RUNTIME_EXTENSIONS.contains(&ext_name);
            }
            if let Some(pkg_rest) = rel_str.strip_prefix("npm/node_modules/") {
                return AUDITED_BUNDLED_PACKAGES
                    .iter()
                    .any(|pkg| pkg_rest == *pkg || pkg_rest.starts_with(&format!("{pkg}/")));
            }
        }
    }
    // Also match symlink-relative paths containing `/pi-runtime/current/extensions/<audited>`
    // or `/npm/node_modules/<audited>` (e.g. when `settings.json` stores the stable `current/` link).
    if let Some(ext_name) = normalized.rsplit("/extensions/").next()
        && normalized.contains("/extensions/")
        && !ext_name.contains('/')
        && AUDITED_RUNTIME_EXTENSIONS.contains(&ext_name)
    {
        return true;
    }
    if let Some(pkg_rest) = normalized.rsplit("/npm/node_modules/").next()
        && normalized.contains("/npm/node_modules/")
    {
        return AUDITED_BUNDLED_PACKAGES
            .iter()
            .any(|pkg| pkg_rest == *pkg || pkg_rest.starts_with(&format!("{pkg}/")));
    }
    false
}

fn settings_has_unaudited_entries(path: &Path, runtime_dir: Option<&Path>) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        // Corrupt settings.json: let standalone Pi handle/diagnose it.
        return true;
    };
    for key in ["packages", "extensions"] {
        if let Some(list) = parsed.get(key).and_then(Value::as_array) {
            for item in list {
                let source = match item {
                    Value::String(s) => Some(s.as_str()),
                    Value::Object(obj) => obj.get("source").and_then(Value::as_str),
                    _ => None,
                };
                match source {
                    Some(s) if !is_audited_source(s, runtime_dir) => return true,
                    None => return true,
                    _ => {}
                }
            }
        }
    }
    false
}

/// Per-session launch specification sent inside the worker's `open` frame.
#[derive(Debug, Clone)]
pub struct WorkerOpenSpec {
    pub desktop_grant: Option<crate::DesktopGrant>,
    pub cwd: String,
    pub session_dir: String,
    pub agent_dir: Option<String>,
    pub package_dir: Option<String>,
    pub extensions: Vec<String>,
    pub tools: Option<Vec<String>>,
    pub no_mcp: bool,
    pub append_system_prompt: Option<Vec<String>>,
    pub append_system_prompt_text: Option<String>,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub permission_level_file: Option<String>,
    pub env: HashMap<String, String>,
}

/// Observable pool counters (diagnostics & tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerPoolStats {
    pub live_workers: usize,
    pub active_sessions: usize,
    pub total_spawns: u64,
    pub total_recycles: u64,
    pub total_crashes: u64,
    pub worker_pids: Vec<u32>,
}

/// Custom worker launcher seam (used both by production runtime launcher and unit tests).
pub type WorkerLauncher = Arc<dyn Fn() -> Option<Command> + Send + Sync>;

enum ReadyState {
    Waiting,
    Ready,
    Failed(String),
}

struct SessionSlot {
    inbound_tx: mpsc::UnboundedSender<Value>,
    background_activity: Arc<AtomicBool>,
}

struct ClosedMeta {
    rss_bytes: u64,
    completed_sessions: u64,
}

#[derive(Default)]
struct WorkerSlots {
    reserved: usize,
    sessions: HashMap<String, SessionSlot>,
    pending_opens: HashMap<String, oneshot::Sender<Result<u64, String>>>,
    pending_closes: HashMap<String, oneshot::Sender<ClosedMeta>>,
    completed_sessions: u64,
    last_rss_bytes: u64,
    idle_generation: u64,
}

impl WorkerSlots {
    fn active_count(&self) -> usize {
        self.reserved + self.sessions.len()
    }
}

struct WorkerProcess {
    id: u64,
    pid: Option<u32>,
    child: Mutex<Option<Child>>,
    stdin_tx: mpsc::UnboundedSender<String>,
    ready_notify: Arc<Notify>,
    ready_state: Mutex<ReadyState>,
    dead: AtomicBool,
    draining: AtomicBool,
    expected_exit: AtomicBool,
    exit_status: Mutex<Option<ExitStatus>>,
    stderr_tail: StderrTail,
    slots: Mutex<WorkerSlots>,
}

impl WorkerProcess {
    fn is_alive(&self) -> bool {
        !self.dead.load(Ordering::SeqCst)
    }

    fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    fn try_exit_status(&self) -> Option<ExitStatus> {
        if let Some(status) = *crate::lock(&self.exit_status) {
            return Some(status);
        }
        let status = crate::lock(&self.child)
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten());
        if let Some(s) = status {
            *crate::lock(&self.exit_status) = Some(s);
        }
        status
    }

    fn send_line(&self, line: String) -> bool {
        self.stdin_tx.send(line).is_ok()
    }

    fn send_shutdown(&self) {
        self.expected_exit.store(true, Ordering::SeqCst);
        let _ = self.stdin_tx.send("{\"type\":\"shutdown\"}\n".to_string());
    }

    async fn wait_ready(&self, timeout: Duration) -> Result<(), HarnessError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.ready_notify.notified();
            {
                let state = crate::lock(&self.ready_state);
                match &*state {
                    ReadyState::Ready => return Ok(()),
                    ReadyState::Failed(msg) => return Err(HarnessError::Protocol(msg.clone())),
                    ReadyState::Waiting => {}
                }
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return Err(HarnessError::Protocol(format!(
                    "pi worker did not become ready within {}s",
                    timeout.as_secs()
                )));
            }
        }
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        if let Some(mut child) = crate::lock(&self.child).take() {
            #[cfg(unix)]
            if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
                // SAFETY: killpg signals only the worker's own process group (process_group(0)).
                unsafe {
                    libc::killpg(pid, libc::SIGKILL);
                }
            }
            let _ = child.start_kill();
        }
    }
}

struct PoolInner {
    config: WorkerPoolConfig,
    launcher: Mutex<Option<WorkerLauncher>>,
    workers: tokio::sync::Mutex<Vec<Arc<WorkerProcess>>>,
    next_worker_id: AtomicU64,
    next_session_id: AtomicU64,
    next_req_id: AtomicU64,
    total_spawns: AtomicU64,
    total_recycles: AtomicU64,
    total_crashes: AtomicU64,
    state_changed: Notify,
}

/// Cloneable lightweight handle for interrupt escalation & live level updates
/// without transferring ownership of [`WorkerSessionHandle`].
#[derive(Clone)]
pub struct WorkerSessionControl {
    pool: Arc<PoolInner>,
    worker: Arc<WorkerProcess>,
    session_key: String,
    background_activity: Arc<AtomicBool>,
}

impl WorkerSessionControl {
    /// Push a live permission level update directly to this session inside the worker.
    pub fn send_level(&self, level: SandboxLevel) -> bool {
        if !self.worker.is_alive() {
            return false;
        }
        let frame = json!({
            "type": "level",
            "sessionKey": self.session_key,
            "level": level.wire(),
        });
        self.worker.send_line(format!("{frame}\n"))
    }

    /// Force-close ONLY this session inside the worker (never kills the shared worker).
    pub fn force_close(&self) {
        self.background_activity.store(false, Ordering::SeqCst);
        let req_id = format!(
            "close-{}",
            self.pool.next_req_id.fetch_add(1, Ordering::Relaxed) + 1
        );
        let frame = json!({
            "type": "close",
            "requestId": req_id,
            "sessionKey": self.session_key,
        });
        let _ = self.worker.send_line(format!("{frame}\n"));
        release_session_slot(&self.pool, &self.worker, &self.session_key, None);
    }
}

/// Handle to one open session inside a shared worker process.
pub struct WorkerSessionHandle {
    pool: Arc<PoolInner>,
    worker: Arc<WorkerProcess>,
    session_key: String,
    background_activity: Arc<AtomicBool>,
    closed: AtomicBool,
}

impl WorkerSessionHandle {
    /// Cloneable control handle for live level updates and interrupt escalation.
    pub fn control(&self) -> WorkerSessionControl {
        WorkerSessionControl {
            pool: Arc::clone(&self.pool),
            worker: Arc::clone(&self.worker),
            session_key: self.session_key.clone(),
            background_activity: Arc::clone(&self.background_activity),
        }
    }

    /// Push a live permission level update directly to this session inside the worker.
    pub fn send_level(&self, level: SandboxLevel) -> bool {
        if self.closed.load(Ordering::SeqCst) || !self.worker.is_alive() {
            return false;
        }
        let frame = json!({
            "type": "level",
            "sessionKey": self.session_key,
            "level": level.wire(),
        });
        self.worker.send_line(format!("{frame}\n"))
    }

    /// The worker's stderr tail (for crash diagnostics if the worker died).
    pub fn stderr_tail(&self) -> &StderrTail {
        &self.worker.stderr_tail
    }

    /// Exit status of the worker process if it has exited.
    pub fn exit_status(&self) -> Option<ExitStatus> {
        self.worker.try_exit_status()
    }

    /// Worker PID hosting this session (diagnostics / tests).
    pub fn worker_pid(&self) -> Option<u32> {
        self.worker.pid
    }

    /// Session key inside the worker.
    pub fn session_key(&self) -> &str {
        &self.session_key
    }

    /// Force-close ONLY this session (used on interrupt escalation; never kills the worker).
    pub fn force_close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.background_activity.store(false, Ordering::SeqCst);
        let req_id = format!(
            "close-{}",
            self.pool.next_req_id.fetch_add(1, Ordering::Relaxed) + 1
        );
        let frame = json!({
            "type": "close",
            "requestId": req_id,
            "sessionKey": self.session_key,
        });
        let _ = self.worker.send_line(format!("{frame}\n"));
        // Remove the slot immediately so the session's PiClient sees EOF right away.
        release_session_slot(&self.pool, &self.worker, &self.session_key, None);
    }

    /// Gracefully close this session inside the worker, releasing its JS heap/state
    /// and updating pool idle/recycle state.
    pub async fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.background_activity.store(false, Ordering::SeqCst);
        if !self.worker.is_alive() {
            release_session_slot(&self.pool, &self.worker, &self.session_key, None);
            return;
        }
        let req_id = format!(
            "close-{}",
            self.pool.next_req_id.fetch_add(1, Ordering::Relaxed) + 1
        );
        let (tx, rx) = oneshot::channel();
        {
            let mut slots = crate::lock(&self.worker.slots);
            slots.pending_closes.insert(req_id.clone(), tx);
        }
        let frame = json!({
            "type": "close",
            "requestId": req_id,
            "sessionKey": self.session_key,
        });
        if !self.worker.send_line(format!("{frame}\n")) {
            let mut slots = crate::lock(&self.worker.slots);
            slots.pending_closes.remove(&req_id);
            drop(slots);
            release_session_slot(&self.pool, &self.worker, &self.session_key, None);
            return;
        }
        let meta = match tokio::time::timeout(self.pool.config.close_grace, rx).await {
            Ok(Ok(meta)) => Some(meta),
            _ => {
                crate::lock(&self.worker.slots)
                    .pending_closes
                    .remove(&req_id);
                None
            }
        };
        release_session_slot(&self.pool, &self.worker, &self.session_key, meta);
    }
}

impl Drop for WorkerSessionHandle {
    fn drop(&mut self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.background_activity.store(false, Ordering::SeqCst);
        if self.worker.is_alive() {
            let frame = json!({
                "type": "close",
                "sessionKey": self.session_key,
            });
            let _ = self.worker.send_line(format!("{frame}\n"));
        }
        release_session_slot(&self.pool, &self.worker, &self.session_key, None);
    }
}

/// Pool of shared multiplexed Pi worker processes.
#[derive(Clone)]
pub struct PiWorkerPool {
    inner: Arc<PoolInner>,
}

impl PiWorkerPool {
    pub fn new(config: WorkerPoolConfig, launcher: Option<WorkerLauncher>) -> Self {
        Self {
            inner: Arc::new(PoolInner {
                config,
                launcher: Mutex::new(launcher),
                workers: tokio::sync::Mutex::new(Vec::new()),
                next_worker_id: AtomicU64::new(0),
                next_session_id: AtomicU64::new(0),
                next_req_id: AtomicU64::new(0),
                total_spawns: AtomicU64::new(0),
                total_recycles: AtomicU64::new(0),
                total_crashes: AtomicU64::new(0),
                state_changed: Notify::new(),
            }),
        }
    }

    /// Replace the launcher (used when `PiHarness` configures runtime paths or test seams).
    pub fn set_launcher(&self, launcher: Option<WorkerLauncher>) {
        *crate::lock(&self.inner.launcher) = launcher;
    }

    /// Whether a launcher is configured and ready to spawn workers.
    pub fn has_launcher(&self) -> bool {
        crate::lock(&self.inner.launcher).is_some()
    }

    /// Current pool statistics (diagnostics & tests).
    pub async fn stats(&self) -> WorkerPoolStats {
        let workers = self.inner.workers.lock().await;
        let mut live_workers = 0;
        let mut active_sessions = 0;
        let mut worker_pids = Vec::new();
        for w in workers.iter() {
            if w.is_alive() {
                live_workers += 1;
                active_sessions += crate::lock(&w.slots).active_count();
                if let Some(pid) = w.pid {
                    worker_pids.push(pid);
                }
            }
        }
        WorkerPoolStats {
            live_workers,
            active_sessions,
            total_spawns: self.inner.total_spawns.load(Ordering::SeqCst),
            total_recycles: self.inner.total_recycles.load(Ordering::SeqCst),
            total_crashes: self.inner.total_crashes.load(Ordering::SeqCst),
            worker_pids,
        }
    }

    /// Wait until [`Self::stats`] satisfies `pred` or `budget` elapses, waking
    /// directly on pool state transitions (spawns, recycles, crashes, idle stops).
    pub async fn wait_for_stats(
        &self,
        budget: Duration,
        mut pred: impl FnMut(&WorkerPoolStats) -> bool,
    ) -> Result<WorkerPoolStats, WorkerPoolStats> {
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            let notified = self.inner.state_changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let stats = self.stats().await;
            if pred(&stats) {
                return Ok(stats);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                let stats = self.stats().await;
                return if pred(&stats) { Ok(stats) } else { Err(stats) };
            }
        }
    }

    /// Mark all live workers draining and stop any that are currently idle
    /// (called on `invalidate_discovery` so provider/extension updates take effect).
    pub fn recycle_idle(&self) {
        let pool = Arc::clone(&self.inner);
        tokio::spawn(async move {
            let mut to_stop = Vec::new();
            {
                let mut workers = pool.workers.lock().await;
                workers.retain(|w| {
                    if !w.is_alive() {
                        return false;
                    }
                    w.draining.store(true, Ordering::SeqCst);
                    if crate::lock(&w.slots).active_count() == 0 {
                        to_stop.push(Arc::clone(w));
                        return false;
                    }
                    true
                });
            }
            for w in to_stop {
                pool.total_recycles.fetch_add(1, Ordering::SeqCst);
                pool.state_changed.notify_waiters();
                w.send_shutdown();
                drop(w);
            }
        });
    }

    /// Open a new isolated session on an available worker (spawning one lazily
    /// or spilling to a new worker if all live workers are at capacity).
    pub async fn open_session(
        &self,
        spec: WorkerOpenSpec,
        background_activity: Arc<AtomicBool>,
    ) -> Result<(WorkerSessionHandle, PiClient, mpsc::Receiver<Incoming>), HarnessError> {
        let worker = self.acquire_worker_slot().await?;
        let session_key = format!(
            "s-{}",
            self.inner.next_session_id.fetch_add(1, Ordering::Relaxed) + 1
        );

        // Wait for the worker's initial ready handshake outside the pool lock.
        if let Err(err) = worker.wait_ready(self.inner.config.ready_timeout).await {
            release_reservation(&self.inner, &worker);
            return Err(err);
        }

        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel::<Value>();
        let req_id = format!(
            "open-{}",
            self.inner.next_req_id.fetch_add(1, Ordering::Relaxed) + 1
        );
        let (open_tx, open_rx) = oneshot::channel();

        // Register the session slot BEFORE sending `open` so early `session_start`
        // notifications/events emitted during open are captured in order.
        {
            let mut slots = crate::lock(&worker.slots);
            if !worker.is_alive() {
                slots.reserved = slots.reserved.saturating_sub(1);
                drop(slots);
                maybe_schedule_idle_or_recycle(&self.inner, &worker);
                return Err(HarnessError::Protocol(
                    "pi worker exited before opening session".into(),
                ));
            }
            slots.reserved = slots.reserved.saturating_sub(1);
            slots.sessions.insert(
                session_key.clone(),
                SessionSlot {
                    inbound_tx,
                    background_activity: Arc::clone(&background_activity),
                },
            );
            slots.pending_opens.insert(req_id.clone(), open_tx);
            slots.idle_generation = slots.idle_generation.wrapping_add(1);
        }

        let open_frame = json!({
            "type": "open",
            "requestId": req_id,
            "sessionKey": session_key,
            "cwd": spec.cwd,
            "sessionDir": spec.session_dir,
            "agentDir": spec.agent_dir,
            "packageDir": spec.package_dir,
            "extensions": spec.extensions,
            "tools": spec.tools,
            "noMcp": spec.no_mcp,
            "appendSystemPrompt": spec.append_system_prompt,
            "appendSystemPromptText": spec.append_system_prompt_text,
            "model": spec.model,
            "thinking": spec.thinking,
            "permissionLevelFile": spec.permission_level_file,
            "desktopGrant": spec.desktop_grant.as_ref().map(crate::DesktopGrant::expose_to_driver),
            "env": spec.env,
        });

        if !worker.send_line(format!("{open_frame}\n")) {
            crate::lock(&worker.slots).pending_opens.remove(&req_id);
            release_session_slot(&self.inner, &worker, &session_key, None);
            return Err(HarnessError::Protocol(
                "pi worker stdin closed while opening session".into(),
            ));
        }

        let open_res = tokio::time::timeout(self.inner.config.open_timeout, open_rx).await;
        match open_res {
            Ok(Ok(Ok(rss_bytes))) => {
                if rss_bytes > 0 {
                    let mut slots = crate::lock(&worker.slots);
                    slots.last_rss_bytes = rss_bytes;
                    if self.inner.config.max_rss_bytes > 0
                        && rss_bytes >= self.inner.config.max_rss_bytes
                    {
                        worker.draining.store(true, Ordering::SeqCst);
                    }
                }
            }
            Ok(Ok(Err(message))) => {
                release_session_slot(&self.inner, &worker, &session_key, None);
                return Err(HarnessError::Protocol(format!(
                    "pi worker failed to open session: {message}"
                )));
            }
            Ok(Err(_)) => {
                release_session_slot(&self.inner, &worker, &session_key, None);
                return Err(HarnessError::Protocol(
                    "pi worker exited while opening session".into(),
                ));
            }
            Err(_) => {
                crate::lock(&worker.slots).pending_opens.remove(&req_id);
                let frame = json!({ "type": "close", "sessionKey": session_key });
                let _ = worker.send_line(format!("{frame}\n"));
                release_session_slot(&self.inner, &worker, &session_key, None);
                return Err(HarnessError::Protocol(format!(
                    "pi worker did not open session within {}s",
                    self.inner.config.open_timeout.as_secs()
                )));
            }
        }

        // Wire PiClient outbound writes through a lightweight framing forwarder into worker stdin.
        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<String>();
        let worker_for_tx = Arc::clone(&worker);
        let key_json = serde_json::to_string(&session_key).expect("serializable");
        tokio::spawn(async move {
            while let Some(raw_payload) = outbound_rx.recv().await {
                let line =
                    format!(r#"{{"type":"rpc","sessionKey":{key_json},"payload":{raw_payload}}}"#)
                        + "\n";
                if !worker_for_tx.send_line(line) {
                    break;
                }
            }
        });

        let (client, incoming) = PiClient::from_channels(outbound_tx, inbound_rx);
        let handle = WorkerSessionHandle {
            pool: Arc::clone(&self.inner),
            worker,
            session_key,
            background_activity,
            closed: AtomicBool::new(false),
        };
        Ok((handle, client, incoming))
    }

    async fn acquire_worker_slot(&self) -> Result<Arc<WorkerProcess>, HarnessError> {
        let mut workers = self.inner.workers.lock().await;
        workers.retain(|w| w.is_alive());
        let cap = self.inner.config.max_sessions_per_worker.max(1);
        for w in workers.iter() {
            if w.is_draining() {
                continue;
            }
            let mut slots = crate::lock(&w.slots);
            if slots.active_count() < cap {
                slots.reserved += 1;
                slots.idle_generation = slots.idle_generation.wrapping_add(1);
                return Ok(Arc::clone(w));
            }
        }
        let worker = self.spawn_worker_locked()?;
        {
            let mut slots = crate::lock(&worker.slots);
            slots.reserved = 1;
            slots.idle_generation = slots.idle_generation.wrapping_add(1);
        }
        workers.push(Arc::clone(&worker));
        self.inner.state_changed.notify_waiters();
        Ok(worker)
    }

    fn spawn_worker_locked(&self) -> Result<Arc<WorkerProcess>, HarnessError> {
        let launcher = crate::lock(&self.inner.launcher)
            .clone()
            .ok_or_else(|| HarnessError::Protocol("pi worker launcher is not configured".into()))?;
        let mut cmd = launcher()
            .ok_or_else(|| HarnessError::NotInstalled("pi worker runtime not available".into()))?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd.spawn().map_err(HarnessError::Io)?;
        let pid = child.id();
        let worker_id = self.inner.next_worker_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.inner.total_spawns.fetch_add(1, Ordering::SeqCst);
        tracing::info!(worker_id, pid = ?pid, "pi shared worker started");

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HarnessError::Protocol("pi worker has no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HarnessError::Protocol("pi worker has no stdout".into()))?;
        let stderr_tail = StderrTail::default();
        if let Some(stderr) = child.stderr.take() {
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(worker_id, %line, "pi worker stderr");
                    tail.push(&line);
                }
            });
        }

        let (stdin_tx, stdin_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(worker_write_loop(stdin, stdin_rx));

        let worker = Arc::new(WorkerProcess {
            id: worker_id,
            pid,
            child: Mutex::new(Some(child)),
            stdin_tx,
            ready_notify: Arc::new(Notify::new()),
            ready_state: Mutex::new(ReadyState::Waiting),
            dead: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            expected_exit: AtomicBool::new(false),
            exit_status: Mutex::new(None),
            stderr_tail,
            slots: Mutex::new(WorkerSlots::default()),
        });

        let pool_weak = Arc::downgrade(&self.inner);
        let worker_weak = Arc::downgrade(&worker);
        tokio::spawn(worker_read_loop(stdout, worker_weak, pool_weak));
        Ok(worker)
    }
}

/// Build the default runtime launcher for `<runtime>/bin/node <runtime>/pi-worker.mjs`.
pub fn runtime_worker_launcher(
    package_dir: Option<&Path>,
    executable: Option<&Path>,
    agent_dir: Option<&Path>,
) -> Option<WorkerLauncher> {
    let (node, entry, runtime) = resolve_worker_paths(package_dir, executable)?;
    let package_dir = package_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| runtime.join("pi"));
    let agent_dir = agent_dir.map(Path::to_path_buf);
    Some(Arc::new(move || {
        if !node.is_file() || !entry.is_file() {
            return None;
        }
        let mut cmd = Command::new(&node);
        cmd.arg(&entry)
            .env("PI_PACKAGE_DIR", &package_dir)
            .current_dir(&runtime);
        if let Some(agent_dir) = &agent_dir {
            cmd.env("PI_CODING_AGENT_DIR", agent_dir);
        }
        // Scrub any ambient per-session vars so the worker process itself stays clean.
        for key in [
            "CYPHER_CHAT_ID",
            "CYPHER_TASK_ID",
            "CYPHER_PERMISSION_LEVEL",
            "CYPHER_OWNER_WORDS",
            "CYPHER_PERMISSION_SEED",
            "CYPHER_FAST_MODE",
            "CYPHER_SUBAGENT_ACCESS",
            "CYPHER_SUBAGENT_BRIDGE",
            "CYPHER_ENGINE_SOCKET",
            "CYPHER_ENGINE_CLIENT_MODULE",
            "CYPHER_ENGINE_WS_URL",
            "CYPHER_BOT_ID",
            "CYPHER_BOT_NAME",
            "CYPHER_BOT_WORKSPACE_ROOTS",
            "CYPHER_MEMORY",
            "CYPHER_DESKTOP_CONTROL",
            "CYPHER_DESKTOP_GRANT",
            "CYPHER_DESKTOP_GRANT_FD",
            "CYPHER_DESKTOP_IMAGE_WINDOW",
            "PI_SUBAGENT_ROLE",
            "PI_SUBAGENT_CHANNEL_ROOT",
            "PI_SUBAGENT_RUN_ID",
            "PI_SUBAGENT_AGENT",
            "PI_SUBAGENT_CHILD_INDEX",
            "CYPHER_PI_RUNTIME_STAGE",
        ] {
            cmd.env_remove(key);
        }
        Some(cmd)
    }))
}

async fn worker_write_loop(mut stdin: ChildStdin, mut rx: mpsc::UnboundedReceiver<String>) {
    while let Some(line) = rx.recv().await {
        let write = async {
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await
        };
        if let Err(err) = write.await {
            tracing::debug!(error = %err, "pi worker stdin write failed");
            return;
        }
    }
}

async fn worker_read_loop(
    stdout: ChildStdout,
    worker_weak: Weak<WorkerProcess>,
    pool_weak: Weak<PoolInner>,
) {
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::with_capacity(4096);
    loop {
        buf.clear();
        let n = match reader.read_until(b'\n', &mut buf).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        let mut end = if buf[n - 1] == b'\n' { n - 1 } else { n };
        if end > 0 && buf[end - 1] == b'\r' {
            end -= 1;
        }
        let line = std::str::from_utf8(&buf[..end]).unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Ok(frame) = serde_json::from_str::<Value>(line) else {
            tracing::debug!("non-JSON pi worker stdout line (skipped)");
            continue;
        };
        let Some(worker) = worker_weak.upgrade() else {
            return;
        };
        handle_worker_frame(&worker, pool_weak.upgrade().as_ref(), frame);
    }

    // Worker stdout hit EOF: mark dead, capture exit status, fail ONLY this worker's sessions.
    let Some(worker) = worker_weak.upgrade() else {
        return;
    };
    worker.dead.store(true, Ordering::SeqCst);
    let _ = worker.try_exit_status();
    {
        let mut ready = crate::lock(&worker.ready_state);
        if matches!(*ready, ReadyState::Waiting) {
            let detail = worker
                .stderr_tail
                .snapshot()
                .map(|tail| format!("pi worker exited before ready: {tail}"))
                .unwrap_or_else(|| "pi worker exited before ready".into());
            *ready = ReadyState::Failed(detail);
        }
    }
    worker.ready_notify.notify_waiters();

    let had_active_or_unexpected = {
        let mut slots = crate::lock(&worker.slots);
        let had_sessions = !slots.sessions.is_empty() || !slots.pending_opens.is_empty();
        for (_, tx) in slots.pending_opens.drain() {
            let _ = tx.send(Err("pi worker exited unexpectedly".into()));
        }
        slots.pending_closes.clear();
        for (_, slot) in slots.sessions.drain() {
            slot.background_activity.store(false, Ordering::SeqCst);
            // Dropping `slot.inbound_tx` triggers `Incoming::Eof` on that session's PiClient.
            drop(slot.inbound_tx);
        }
        slots.reserved = 0;
        had_sessions
    };

    if let Some(pool) = pool_weak.upgrade() {
        if !worker.expected_exit.load(Ordering::SeqCst)
            && (had_active_or_unexpected || !worker.draining.load(Ordering::SeqCst))
        {
            pool.total_crashes.fetch_add(1, Ordering::SeqCst);
            tracing::warn!(
                worker_id = worker.id,
                pid = ?worker.pid,
                "pi shared worker exited unexpectedly"
            );
        }
        let worker_id = worker.id;
        let mut workers = pool.workers.lock().await;
        workers.retain(|w| w.id != worker_id);
        drop(workers);
        pool.state_changed.notify_waiters();
    }
}

fn handle_worker_frame(worker: &Arc<WorkerProcess>, pool: Option<&Arc<PoolInner>>, frame: Value) {
    match frame.get("type").and_then(Value::as_str) {
        Some("ready") => {
            if let Some(rss) = frame.get("rssBytes").and_then(Value::as_u64) {
                crate::lock(&worker.slots).last_rss_bytes = rss;
            }
            {
                let mut ready = crate::lock(&worker.ready_state);
                if matches!(*ready, ReadyState::Waiting) {
                    *ready = ReadyState::Ready;
                }
            }
            worker.ready_notify.notify_waiters();
        }
        Some("open_result") => {
            let Some(req_id) = frame.get("requestId").and_then(Value::as_str) else {
                return;
            };
            let waiter = crate::lock(&worker.slots).pending_opens.remove(req_id);
            if let Some(tx) = waiter {
                if frame.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                    let rss = frame.get("rssBytes").and_then(Value::as_u64).unwrap_or(0);
                    let _ = tx.send(Ok(rss));
                } else {
                    let err = frame
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("open failed")
                        .to_owned();
                    let _ = tx.send(Err(err));
                }
            }
        }
        Some("rpc") => {
            let Some(session_key) = frame.get("sessionKey").and_then(Value::as_str) else {
                return;
            };
            let Some(payload) = frame.get("payload").cloned() else {
                return;
            };
            let tx = crate::lock(&worker.slots)
                .sessions
                .get(session_key)
                .map(|slot| slot.inbound_tx.clone());
            if let Some(tx) = tx {
                let _ = tx.send(payload);
            }
        }
        Some("backgroundActivity") => {
            let Some(session_key) = frame.get("sessionKey").and_then(Value::as_str) else {
                return;
            };
            let active = frame
                .get("active")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(slot) = crate::lock(&worker.slots).sessions.get(session_key) {
                slot.background_activity.store(active, Ordering::SeqCst);
            }
        }
        Some("closed") => {
            let session_key = frame
                .get("sessionKey")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let rss_bytes = frame.get("rssBytes").and_then(Value::as_u64).unwrap_or(0);
            let completed_sessions = frame
                .get("completedSessions")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let req_id = frame.get("requestId").and_then(Value::as_str);
            let waiter = req_id.and_then(|id| crate::lock(&worker.slots).pending_closes.remove(id));
            if let Some(tx) = waiter {
                let _ = tx.send(ClosedMeta {
                    rss_bytes,
                    completed_sessions,
                });
            } else if let (Some(key), Some(pool)) = (session_key, pool) {
                // Unsolicited close (e.g. extension requested `ctx.shutdown()`).
                release_session_slot(
                    pool,
                    worker,
                    &key,
                    Some(ClosedMeta {
                        rss_bytes,
                        completed_sessions,
                    }),
                );
            }
        }
        Some("error") => {
            let msg = frame
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("worker protocol error");
            tracing::debug!(worker_id = worker.id, error = %msg, "pi worker error frame");
        }
        _ => {}
    }
}

fn release_reservation(pool: &Arc<PoolInner>, worker: &Arc<WorkerProcess>) {
    {
        let mut slots = crate::lock(&worker.slots);
        slots.reserved = slots.reserved.saturating_sub(1);
    }
    maybe_schedule_idle_or_recycle(pool, worker);
}

fn release_session_slot(
    pool: &Arc<PoolInner>,
    worker: &Arc<WorkerProcess>,
    session_key: &str,
    meta: Option<ClosedMeta>,
) {
    {
        let mut slots = crate::lock(&worker.slots);
        let removed = slots.sessions.remove(session_key);
        if let Some(slot) = &removed {
            slot.background_activity.store(false, Ordering::SeqCst);
        }
        let was_present = removed.is_some();
        drop(removed);
        if let Some(meta) = meta {
            if meta.rss_bytes > 0 {
                slots.last_rss_bytes = meta.rss_bytes;
            }
            if meta.completed_sessions > slots.completed_sessions {
                slots.completed_sessions = meta.completed_sessions;
            } else if was_present {
                slots.completed_sessions += 1;
            }
        } else if was_present {
            slots.completed_sessions += 1;
        }
        let hit_completed = slots.completed_sessions >= pool.config.max_completed_before_recycle;
        let hit_rss =
            pool.config.max_rss_bytes > 0 && slots.last_rss_bytes >= pool.config.max_rss_bytes;
        if hit_completed || hit_rss {
            worker.draining.store(true, Ordering::SeqCst);
        }
    }
    maybe_schedule_idle_or_recycle(pool, worker);
}

fn maybe_schedule_idle_or_recycle(pool: &Arc<PoolInner>, worker: &Arc<WorkerProcess>) {
    if !worker.is_alive() {
        return;
    }
    let (active, should_recycle, idle_gen) = {
        let mut slots = crate::lock(&worker.slots);
        let active = slots.active_count();
        if active > 0 {
            return;
        }
        let should_recycle = worker.is_draining()
            || slots.completed_sessions >= pool.config.max_completed_before_recycle
            || (pool.config.max_rss_bytes > 0 && slots.last_rss_bytes >= pool.config.max_rss_bytes);
        slots.idle_generation = slots.idle_generation.wrapping_add(1);
        (active, should_recycle, slots.idle_generation)
    };
    debug_assert_eq!(active, 0);

    let pool_clone = Arc::clone(pool);
    let worker_clone = Arc::clone(worker);
    if should_recycle {
        worker_clone.draining.store(true, Ordering::SeqCst);
        tokio::spawn(async move {
            retire_empty_worker(&pool_clone, &worker_clone, true).await;
        });
    } else {
        let idle_after = pool.config.idle_after;
        tokio::spawn(async move {
            tokio::time::sleep(idle_after).await;
            let still_idle = {
                let slots = crate::lock(&worker_clone.slots);
                slots.active_count() == 0 && slots.idle_generation == idle_gen
            };
            if still_idle && worker_clone.is_alive() {
                retire_empty_worker(&pool_clone, &worker_clone, false).await;
            }
        });
    }
}

async fn retire_empty_worker(
    pool: &Arc<PoolInner>,
    worker: &Arc<WorkerProcess>,
    counted_as_recycle: bool,
) {
    let removed = {
        let mut workers = pool.workers.lock().await;
        // Re-check under the pool mutex so a concurrent `acquire_worker_slot` cannot race us.
        if crate::lock(&worker.slots).active_count() > 0 {
            return;
        }
        worker.draining.store(true, Ordering::SeqCst);
        let before = workers.len();
        workers.retain(|w| w.id != worker.id);
        workers.len() < before
    };
    if removed {
        if counted_as_recycle {
            pool.total_recycles.fetch_add(1, Ordering::SeqCst);
            tracing::info!(worker_id = worker.id, pid = ?worker.pid, "recycling empty pi shared worker");
        } else {
            tracing::info!(worker_id = worker.id, pid = ?worker.pid, "stopping idle pi shared worker");
        }
        pool.state_changed.notify_waiters();
        worker.send_shutdown();
        // Give the worker a brief window to exit cleanly on its own before Drop's SIGKILL.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
        while worker.is_alive() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
