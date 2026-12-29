//! Core Computer Use v1 engine controller ([`DesktopController`]) and active-call
//! RAII guard ([`DesktopGuard`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use cypher_desktop_control::{
    AccessPolicy, ActionOutcome, AppTargetQuery, AxInspectOptions, BatchOutcome, BlockedReason,
    CancellationToken, DeliveryRoute, DesktopAction, DesktopBackend, DesktopError, DesktopTarget,
    EscMonitorGuard, FocusMode, FrameSignature, HitTestResult, HudState, ImageFormat,
    MAX_SCREENSHOT_DIMENSION, OpenAppOutcome, Point, ResolvedAppInfo, ScreenshotCoordinateSpace,
    ScreenshotMarker, ScreenshotOutput, ScreenshotRequest, ScreenshotTarget, SystemSettingsPane,
    TccPermission, TccStatus, UiRefTable, WindowInfo, normalize_app_name, validate_batch,
};
use cypher_proto::{
    ComputerUseLockHolder, ComputerUsePermissionState, ComputerUseSettings, ComputerUseStatus,
    ComputerUseSystemSettingsPane, DesktopToolImage, DesktopToolReply, SandboxLevel,
    StopDesktopControlReply, UserInputAnswer, UserInputQuestion,
};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{Notify, oneshot};

use crate::EngineError;
use crate::host::workspace_host::WorkspaceHost;
use crate::session::engine::SessionsEngine;
use crate::util::{lock, now_ms};

use super::runner::{
    CapturedScreenshot, DEFAULT_WARM_SUBRUN_IDLE_TIMEOUT, SubRunTracker, WarmSubRunner,
    format_subrun_step_progress, summarize_desktop_tool_action,
};
use super::settings::ComputerUseSettingsStore;
use super::tools::{
    COMPUTER_USE_APPROVE_ALL_APPS_OPTION, COMPUTER_USE_APPROVE_OPTION, CoordinateSpaceMode,
    DEFAULT_BACKGROUND_SETTLE_CAP_MS, DEFAULT_BACKGROUND_SETTLE_MS, DEFAULT_FALLBACK_SETTLE_MS,
    DEFAULT_SMART_SETTLE_MAX_MS, MAX_POST_ACTION_SETTLE_MS, OPEN_APP_POLL_INTERVAL_MS,
    POST_ACTION_JPEG_QUALITY, SMART_SETTLE_INITIAL_WAIT_MS, SMART_SETTLE_POLL_INTERVAL_MS,
    SMART_SETTLE_STABLE_WINDOW_MS, SettleMode, WindowsAction, app_approval_question,
    batch_has_mutating_action, display_capture_approval_question, parse_act_args,
    parse_inspect_ui_args, parse_run_args, parse_screenshot_args, parse_windows_args,
};

/// Default inactivity window before an idle desktop control lock is released.
pub const DEFAULT_DESKTOP_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// Bridge used by [`DesktopController`] to emit `InputRequested` approval prompts
/// and await the user's answer.
pub type ApprovalBridge = Arc<
    dyn Fn(
            &str,
            Vec<UserInputQuestion>,
        ) -> Result<oneshot::Receiver<Vec<UserInputAnswer>>, EngineError>
        + Send
        + Sync,
>;

/// Errors produced while gating or executing a Computer Use tool call.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum DesktopToolError {
    /// Hard eligibility refusal: headless mode, macOS < 14 unsupported, or feature disabled.
    #[error("{0}")]
    Ineligible(String),
    /// Runtime tool refusal or execution error returned to the model with `isError: true`.
    #[error("{0}")]
    ToolFailed(String),
}

/// Why a desktop control lock was released.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseReason {
    TurnCompleted,
    TurnErrored,
    TurnInterrupted,
    PhysicalEscape,
    StopRequested,
    IdleTimeout,
    SettingsDisabled,
    Shutdown,
}

impl ReleaseReason {
    fn message(self) -> &'static str {
        match self {
            Self::TurnCompleted => "turn completed",
            Self::TurnErrored => "turn ended in error",
            Self::TurnInterrupted => "turn interrupted",
            Self::PhysicalEscape => "physical Esc pressed",
            Self::StopRequested => "desktop control stopped by user",
            Self::IdleTimeout => "desktop control idle timeout expired",
            Self::SettingsDisabled => "Computer Use disabled in Settings",
            Self::Shutdown => "engine shutting down",
        }
    }
}

/// Host-injected desktop control configuration (local desktop mode, backend, host PID, idle timeout).
#[derive(Clone)]
pub struct DesktopHostConfig {
    /// True ONLY when running inside a headed local desktop host (`Cypher.app`).
    /// Defaults to `false` so headless daemons stay strictly ineligible.
    pub local_desktop_mode: bool,
    /// Platform desktop backend (`NativeDesktopBackend` in production, `MockDesktopBackend` in tests).
    pub backend: Arc<dyn DesktopBackend>,
    /// Current Cypher process PID excluded by the hard self-block (defaults to `std::process::id()`).
    pub host_pid: u32,
    /// Idle lock expiry duration (default 60 seconds).
    pub idle_timeout: Duration,
    /// Idle TTL for a parked warm `desktop_run` sub-runner process (default 60 seconds).
    pub warm_subrun_idle_timeout: Duration,
}

impl std::fmt::Debug for DesktopHostConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopHostConfig")
            .field("local_desktop_mode", &self.local_desktop_mode)
            .field("host_pid", &self.host_pid)
            .field("idle_timeout", &self.idle_timeout)
            .field("warm_subrun_idle_timeout", &self.warm_subrun_idle_timeout)
            .finish_non_exhaustive()
    }
}

impl Default for DesktopHostConfig {
    fn default() -> Self {
        Self::headless()
    }
}

impl DesktopHostConfig {
    /// Headless / non-desktop host configuration (default; Computer Use ineligible).
    pub fn headless() -> Self {
        Self {
            local_desktop_mode: false,
            backend: Arc::new(cypher_desktop_control::native_backend()),
            host_pid: std::process::id(),
            idle_timeout: DEFAULT_DESKTOP_IDLE_TIMEOUT,
            warm_subrun_idle_timeout: DEFAULT_WARM_SUBRUN_IDLE_TIMEOUT,
        }
    }

    /// Headed local macOS desktop host configuration with the native platform backend.
    pub fn local_desktop() -> Self {
        Self {
            local_desktop_mode: true,
            ..Self::headless()
        }
    }

    pub fn with_local_desktop_mode(mut self, local_desktop_mode: bool) -> Self {
        self.local_desktop_mode = local_desktop_mode;
        self
    }

    pub fn with_backend(mut self, backend: Arc<dyn DesktopBackend>) -> Self {
        self.backend = backend;
        self
    }

    pub fn with_host_pid(mut self, host_pid: u32) -> Self {
        self.host_pid = host_pid;
        self
    }

    pub fn with_idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    pub fn with_warm_subrun_idle_timeout(mut self, timeout: Duration) -> Self {
        self.warm_subrun_idle_timeout = timeout;
        self
    }
}

/// Active screenshot coordinate metadata cached per session while its lock is held.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionScreenshotSpace {
    pub coordinate_space: ScreenshotCoordinateSpace,
    pub window_id: Option<u32>,
    pub display_id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ApprovalKey {
    BundleId(String),
    Process { pid: u32, app_name_lower: String },
    DisplayCapture,
}

impl ApprovalKey {
    fn for_window(pid: u32, app_name: &str, bundle_id: Option<&str>) -> Self {
        if let Some(bid) = bundle_id.map(str::trim).filter(|s| !s.is_empty()) {
            Self::BundleId(bid.to_ascii_lowercase())
        } else {
            Self::Process {
                pid,
                app_name_lower: app_name.trim().to_ascii_lowercase(),
            }
        }
    }
}

#[derive(Debug, Default)]
struct SessionApprovals {
    approved: HashSet<ApprovalKey>,
    allow_all_non_sensitive_apps: bool,
}

#[derive(Default)]
struct WindowObservation {
    generation: Option<u64>,
    outline: Option<String>,
    node_count: Option<usize>,
    ref_count: Option<usize>,
    truncated: Option<bool>,
    ax_ms: Option<u64>,
    screenshot: Option<Value>,
    image: Option<DesktopToolImage>,
    capture_ms: Option<u64>,
}

struct ActiveDesktopLock {
    lock_id: u64,
    chat_id: String,
    session_label: String,
    acquired_at_ms: i64,
    last_activity_at_ms: i64,
    last_activity: tokio::time::Instant,
    idle_timeout: Duration,
    in_flight_calls: usize,
    idle_reset: Arc<Notify>,
    idle_task: Option<tokio::task::JoinHandle<()>>,
    backend: Arc<dyn DesktopBackend>,
    cancel: CancellationToken,
    async_cancel: tokio_util::sync::CancellationToken,
    esc_guard: Option<EscMonitorGuard>,
    stream_active: bool,
    ui_refs: UiRefTable,
    active_window_id: Option<u32>,
    active_window_pid: Option<u32>,
    last_screenshot: Option<SessionScreenshotSpace>,
    scratch_dir: PathBuf,
    next_screenshot_seq: u64,
    rt_handle: Option<tokio::runtime::Handle>,
}

impl Drop for ActiveDesktopLock {
    fn drop(&mut self) {
        if let Some(task) = self.idle_task.take() {
            task.abort();
        }
        self.cancel.cancel("desktop controller dropped");
        self.async_cancel.cancel();
    }
}

pub(super) struct RuntimeLinks {
    pub(super) sessions: SessionsEngine,
    pub(super) workspace: WorkspaceHost,
}

pub(super) struct DesktopInner {
    settings: ComputerUseSettingsStore,
    scratch_root: PathBuf,
    pub(super) host: Mutex<DesktopHostConfig>,
    runtime: Mutex<Option<RuntimeLinks>>,
    approval_override: Mutex<Option<ApprovalBridge>>,
    lock_state: Mutex<Option<ActiveDesktopLock>>,
    next_lock_id: Mutex<u64>,
    approvals: Mutex<HashMap<String, SessionApprovals>>,
    pub(super) active_subruns: Mutex<HashMap<String, Arc<Mutex<SubRunTracker>>>>,
    pub(super) warm_subruns: Mutex<HashMap<String, WarmSubRunner>>,
    pub(super) next_warm_subrun_id: Mutex<u64>,
}

/// Engine-owned controller for Computer Use v1: eligibility gating, settings,
/// single-session lock with 60s idle expiry, per-session ephemeral AX refs and
/// screenshot coordinate space, app approval bridge, HUD & `Esc` wiring, and
/// local-only scratch screenshot storage.
#[derive(Clone)]
pub struct DesktopController {
    pub(super) inner: Arc<DesktopInner>,
}

/// Active-call RAII guard obtained while a session executes a Computer Use tool.
///
/// Holding a [`DesktopGuard`] keeps `in_flight_calls > 0` so the 60s idle expiry
/// timer does not fire mid-call or while waiting for user approval. Dropping the
/// guard decrements `in_flight_calls`, refreshes `last_activity`, and arms the
/// idle countdown.
pub struct DesktopGuard {
    inner: Arc<DesktopInner>,
    lock_id: u64,
    chat_id: String,
    session_label: String,
    backend: Arc<dyn DesktopBackend>,
    policy: AccessPolicy,
    cancel: CancellationToken,
    async_cancel: tokio_util::sync::CancellationToken,
}

impl std::fmt::Debug for DesktopGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopGuard")
            .field("lock_id", &self.lock_id)
            .field("chat_id", &self.chat_id)
            .field("session_label", &self.session_label)
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl DesktopGuard {
    pub fn lock_id(&self) -> u64 {
        self.lock_id
    }

    pub fn chat_id(&self) -> &str {
        &self.chat_id
    }

    pub fn session_label(&self) -> &str {
        &self.session_label
    }

    pub fn backend(&self) -> &Arc<dyn DesktopBackend> {
        &self.backend
    }

    pub fn policy(&self) -> &AccessPolicy {
        &self.policy
    }

    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel
    }

    pub fn async_cancel_token(&self) -> &tokio_util::sync::CancellationToken {
        &self.async_cancel
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled() || self.async_cancel.is_cancelled()
    }

    /// Update the floating click-through HUD while this lock is still active.
    pub fn update_hud(&self, status: impl Into<String>, detail: Option<String>) {
        if self.is_cancelled() {
            return;
        }
        let still_owner = lock(&self.inner.lock_state)
            .as_ref()
            .is_some_and(|active| active.lock_id == self.lock_id);
        if !still_owner {
            return;
        }
        let mut hud = HudState::new(self.session_label.clone(), status);
        if let Some(detail) = detail {
            hud = hud.with_detail(detail);
        }
        if let Err(err) = self.backend.show_hud(&hud) {
            tracing::debug!(error = %err, "desktop HUD update failed");
        }
    }

    fn ensure_not_cancelled(&self) -> Result<(), DesktopToolError> {
        if self.cancel.is_cancelled() {
            let reason = self
                .cancel
                .reason()
                .unwrap_or_else(|| "desktop control cancelled".into());
            return Err(DesktopToolError::ToolFailed(format!(
                "Desktop control aborted: {reason}"
            )));
        }
        if self.async_cancel.is_cancelled() {
            return Err(DesktopToolError::ToolFailed(
                "Desktop control aborted".into(),
            ));
        }
        Ok(())
    }
}

impl Drop for DesktopGuard {
    fn drop(&mut self) {
        let mut slot = lock(&self.inner.lock_state);
        if let Some(active) = slot.as_mut()
            && active.lock_id == self.lock_id
        {
            active.in_flight_calls = active.in_flight_calls.saturating_sub(1);
            active.last_activity = tokio::time::Instant::now();
            active.last_activity_at_ms = now_ms();
            active.idle_reset.notify_one();
        }
    }
}

impl DesktopController {
    /// Construct a new controller rooted at `data_dir` and sweep any leftover
    /// crash scratch directories under `<data_dir>/desktop-scratch`.
    pub fn new(data_dir: &Path, host: DesktopHostConfig) -> Self {
        let scratch_root = data_dir.join("desktop-scratch");
        sweep_stale_scratch(&scratch_root);
        Self {
            inner: Arc::new(DesktopInner {
                settings: ComputerUseSettingsStore::new(data_dir),
                scratch_root,
                host: Mutex::new(host),
                runtime: Mutex::new(None),
                approval_override: Mutex::new(None),
                lock_state: Mutex::new(None),
                next_lock_id: Mutex::new(1),
                approvals: Mutex::new(HashMap::new()),
                active_subruns: Mutex::new(HashMap::new()),
                warm_subruns: Mutex::new(HashMap::new()),
                next_warm_subrun_id: Mutex::new(1),
            }),
        }
    }

    /// Replace host desktop configuration (e.g., headed desktop startup or test injection).
    /// Switching off `local_desktop_mode` immediately releases any active lock.
    pub fn configure(&self, host: DesktopHostConfig) {
        let local_desktop_mode = host.local_desktop_mode;
        *lock(&self.inner.host) = host;
        if !local_desktop_mode {
            self.inner
                .release_lock(None, ReleaseReason::SettingsDisabled, false);
        }
    }

    /// Attach `SessionsEngine` and `WorkspaceHost` so the controller can query
    /// `SandboxLevel`, emit `InputRequested` approvals, interrupt on physical `Esc`,
    /// auto-release on turn completion/error/interrupt, and report active status for
    /// per-run desktop tool injection.
    pub fn attach_runtime(&self, sessions: SessionsEngine, workspace: WorkspaceHost) {
        let weak_release = Arc::downgrade(&self.inner);
        sessions.set_desktop_release_hook(Arc::new(move |chat_id, reason| {
            if let Some(inner) = weak_release.upgrade() {
                inner.release_lock(Some(chat_id), reason, false);
            }
        }));
        let weak_active = Arc::downgrade(&self.inner);
        sessions.set_desktop_active_hook(Arc::new(move || {
            weak_active
                .upgrade()
                .is_some_and(|inner| inner.resolve_eligible_context().is_ok())
        }));
        let weak_config_changed = Arc::downgrade(&self.inner);
        sessions.set_desktop_config_changed_hook(Arc::new(move |chat_id| {
            if let Some(inner) = weak_config_changed.upgrade() {
                inner.evict_warm_subruns(Some(chat_id));
            }
        }));
        *lock(&self.inner.runtime) = Some(RuntimeLinks {
            sessions,
            workspace,
        });
    }

    /// Override the approval bridge (for standalone unit tests without a live run).
    pub fn set_approval_bridge(&self, bridge: Option<ApprovalBridge>) {
        *lock(&self.inner.approval_override) = bridge;
    }

    /// Read device-local Computer Use settings.
    pub fn settings(&self) -> Result<ComputerUseSettings, EngineError> {
        self.inner.settings.load()
    }

    /// Persist device-local Computer Use settings. Disabling Computer Use
    /// immediately aborts and releases any active desktop lock.
    pub fn set_settings(
        &self,
        settings: &ComputerUseSettings,
    ) -> Result<ComputerUseSettings, EngineError> {
        let saved = self.inner.settings.save(settings)?;
        if !saved.enabled {
            self.inner
                .release_lock(None, ReleaseReason::SettingsDisabled, false);
        }
        Ok(saved)
    }

    /// Query platform eligibility, macOS TCC permission states, and active lock holder.
    pub fn status(&self) -> ComputerUseStatus {
        let host = lock(&self.inner.host).clone();
        let (enabled, settings_error) = match self.inner.settings.load() {
            Ok(s) => (s.enabled, None),
            Err(err) => (
                false,
                Some(format!("Failed to load Computer Use settings: {err}")),
            ),
        };
        let (platform_supported, screen_recording, accessibility, tcc_error) =
            match host.backend.tcc_status() {
                Ok(TccStatus {
                    macos_supported,
                    screen_recording,
                    accessibility,
                }) => {
                    if !macos_supported {
                        (
                            false,
                            ComputerUsePermissionState::Unsupported,
                            ComputerUsePermissionState::Unsupported,
                            None,
                        )
                    } else {
                        (
                            true,
                            if screen_recording {
                                ComputerUsePermissionState::Granted
                            } else {
                                ComputerUsePermissionState::Denied
                            },
                            if accessibility {
                                ComputerUsePermissionState::Granted
                            } else {
                                ComputerUsePermissionState::Denied
                            },
                            None,
                        )
                    }
                }
                Err(DesktopError::Unsupported { .. }) => (
                    false,
                    ComputerUsePermissionState::Unsupported,
                    ComputerUsePermissionState::Unsupported,
                    None,
                ),
                Err(err) => (
                    false,
                    ComputerUsePermissionState::Unsupported,
                    ComputerUsePermissionState::Unsupported,
                    Some(err.to_string()),
                ),
            };

        let desktop_host_active = host.local_desktop_mode;
        let eligible = desktop_host_active && platform_supported && enabled;
        let ready = eligible
            && screen_recording == ComputerUsePermissionState::Granted
            && accessibility == ComputerUsePermissionState::Granted;

        let reason = settings_error
            .or(tcc_error)
            .or_else(|| {
                if !desktop_host_active {
                    Some(
                        "Computer Use is unavailable in headless mode (requires local macOS desktop app)."
                            .into(),
                    )
                } else if !platform_supported {
                    Some("Computer Use requires macOS 14.0 (Sonoma) or newer.".into())
                } else if !enabled {
                    Some("Computer Use is turned off in Settings.".into())
                } else if screen_recording != ComputerUsePermissionState::Granted
                    && accessibility != ComputerUsePermissionState::Granted
                {
                    Some(
                        "Grant Screen Recording and Accessibility permissions in macOS System Settings."
                            .into(),
                    )
                } else if screen_recording != ComputerUsePermissionState::Granted {
                    Some("Grant Screen Recording permission in macOS System Settings.".into())
                } else if accessibility != ComputerUsePermissionState::Granted {
                    Some("Grant Accessibility permission in macOS System Settings.".into())
                } else {
                    None
                }
            });

        let active_lock = self.active_lock_holder();

        ComputerUseStatus {
            platform_supported,
            desktop_host_active,
            enabled,
            eligible,
            screen_recording,
            accessibility,
            ready,
            reason,
            active_lock,
        }
    }

    /// Current lock holder summary, if any session actively holds desktop control.
    pub fn active_lock_holder(&self) -> Option<ComputerUseLockHolder> {
        lock(&self.inner.lock_state)
            .as_ref()
            .map(|active| ComputerUseLockHolder {
                chat_id: active.chat_id.clone(),
                session_label: Some(active.session_label.clone()),
                acquired_at_ms: active.acquired_at_ms,
                last_activity_at_ms: active.last_activity_at_ms,
            })
    }

    /// Snapshot of `chat_id`'s cached screenshot coordinate space, if it holds the lock.
    pub fn active_coordinate_space(&self, chat_id: &str) -> Option<SessionScreenshotSpace> {
        lock(&self.inner.lock_state)
            .as_ref()
            .filter(|active| active.chat_id == chat_id)
            .and_then(|active| active.last_screenshot)
    }

    /// Active AX ref table generation for `chat_id`, if it holds the lock.
    pub fn active_ref_generation(&self, chat_id: &str) -> Option<u64> {
        lock(&self.inner.lock_state)
            .as_ref()
            .filter(|active| active.chat_id == chat_id)
            .map(|active| active.ui_refs.generation())
    }

    /// Scratch directory root used for local-only screenshots (`<data_dir>/desktop-scratch`).
    pub fn scratch_root(&self) -> &Path {
        &self.inner.scratch_root
    }

    /// Strict availability gate: succeeds ONLY when local desktop mode is active,
    /// macOS 14+ is supported, and `settings.enabled` is `true`.
    pub fn ensure_eligible(&self) -> Result<(), DesktopToolError> {
        self.inner.resolve_eligible_context().map(|_| ())
    }

    /// True ONLY when local desktop control is active on this host (headed local
    /// desktop mode, macOS 14+ supported, and `ComputerUseSettings::enabled` is true).
    pub fn is_active(&self) -> bool {
        self.ensure_eligible().is_ok()
    }

    /// Open a macOS System Settings privacy pane on the local desktop host.
    pub fn open_system_settings(
        &self,
        pane: ComputerUseSystemSettingsPane,
    ) -> Result<(), EngineError> {
        let host = lock(&self.inner.host).clone();
        if !host.local_desktop_mode {
            return Err(EngineError::Other(
                "Computer Use System Settings can only be opened on a local desktop host.".into(),
            ));
        }
        let tcc = host
            .backend
            .tcc_status()
            .map_err(|err| EngineError::Other(err.to_string()))?;
        if !tcc.macos_supported {
            return Err(EngineError::Other(
                "Computer Use requires macOS 14.0 (Sonoma) or newer.".into(),
            ));
        }
        let native_pane = match pane {
            ComputerUseSystemSettingsPane::Accessibility => SystemSettingsPane::Accessibility,
            ComputerUseSystemSettingsPane::ScreenRecording => SystemSettingsPane::ScreenRecording,
        };
        host.backend
            .open_system_settings(native_pane)
            .map_err(|err| EngineError::Other(err.to_string()))
    }

    /// Immediately stop and release desktop control (`StopDesktopControl` RPC).
    pub fn stop_desktop_control(&self, chat_id: Option<&str>) -> StopDesktopControlReply {
        let released = self
            .inner
            .release_lock(chat_id, ReleaseReason::StopRequested, false);
        StopDesktopControlReply {
            stopped: released.is_some(),
            released_chat_id: released,
        }
    }

    /// Tear down any parked warm `desktop_run` sub-runner for `chat_id` (e.g., on `SetChatConfig`).
    pub fn evict_warm_subrun(&self, chat_id: &str) {
        self.inner.evict_warm_subruns(Some(chat_id));
    }

    /// Whether a parked warm `desktop_run` sub-runner is currently held for `chat_id`.
    pub fn has_warm_subrun(&self, chat_id: &str) -> bool {
        lock(&self.inner.warm_subruns).contains_key(chat_id)
    }

    /// Release desktop control if currently held by `chat_id` (turn completion/error/interrupt).
    pub fn release_for_chat(&self, chat_id: &str, reason: ReleaseReason) -> bool {
        self.inner
            .release_lock(Some(chat_id), reason, false)
            .is_some()
    }

    /// Lazily acquire (or refresh) the single-session lock for `chat_id` and return
    /// an active-call [`DesktopGuard`].
    pub fn acquire_guard(&self, chat_id: &str) -> Result<DesktopGuard, DesktopToolError> {
        let (backend, policy, idle_timeout) = self.inner.resolve_eligible_context()?;
        let session_label = self.inner.session_label(chat_id);

        // If another session holds an already idle-expired lock, reap it first outside the mutex.
        let expired_lock_id = {
            let slot = lock(&self.inner.lock_state);
            slot.as_ref().and_then(|active| {
                if active.chat_id != chat_id
                    && active.in_flight_calls == 0
                    && tokio::time::Instant::now() >= active.last_activity + active.idle_timeout
                {
                    Some(active.lock_id)
                } else {
                    None
                }
            })
        };
        if let Some(lock_id) = expired_lock_id {
            self.inner
                .release_lock_by_id(lock_id, ReleaseReason::IdleTimeout, false);
        }

        let now_instant = tokio::time::Instant::now();
        let now = now_ms();

        let (lock_id, cancel, async_cancel, newly_acquired, guard_label) = {
            let mut slot = lock(&self.inner.lock_state);
            if let Some(active) = slot.as_mut() {
                if active.chat_id != chat_id {
                    return Err(DesktopToolError::ToolFailed(format!(
                        "Desktop control is currently held by session '{}' ({}). Wait for its turn to finish or stop desktop control first.",
                        active.session_label, active.chat_id
                    )));
                }
                active.in_flight_calls += 1;
                active.last_activity = now_instant;
                active.last_activity_at_ms = now;
                active.idle_reset.notify_one();
                (
                    active.lock_id,
                    active.cancel.clone(),
                    active.async_cancel.clone(),
                    false,
                    active.session_label.clone(),
                )
            } else {
                let lock_id = {
                    let mut seq = lock(&self.inner.next_lock_id);
                    let id = *seq;
                    *seq = seq.saturating_add(1);
                    id
                };
                let cancel = CancellationToken::new();
                let async_cancel = tokio_util::sync::CancellationToken::new();
                let idle_reset = Arc::new(Notify::new());
                let scratch_dir = self
                    .inner
                    .scratch_root
                    .join(format!("{}-{lock_id}", sanitize_chat_id(chat_id)));

                *slot = Some(ActiveDesktopLock {
                    lock_id,
                    chat_id: chat_id.to_string(),
                    session_label: session_label.clone(),
                    acquired_at_ms: now,
                    last_activity_at_ms: now,
                    last_activity: now_instant,
                    idle_timeout,
                    in_flight_calls: 1,
                    idle_reset,
                    idle_task: None,
                    backend: Arc::clone(&backend),
                    cancel: cancel.clone(),
                    async_cancel: async_cancel.clone(),
                    esc_guard: None,
                    stream_active: false,
                    ui_refs: UiRefTable::new(),
                    active_window_id: None,
                    active_window_pid: None,
                    last_screenshot: None,
                    scratch_dir,
                    next_screenshot_seq: 1,
                    rt_handle: tokio::runtime::Handle::try_current().ok(),
                });
                (lock_id, cancel, async_cancel, true, session_label)
            }
        };

        if newly_acquired {
            // Show the floating click-through HUD.
            let hud = HudState::new(guard_label.clone(), "Desktop control active");
            if let Err(err) = backend.show_hud(&hud) {
                tracing::debug!(chat = %chat_id, error = %err, "initial desktop HUD show failed");
            }

            // Start physical Esc monitor if Accessibility is granted.
            self.inner
                .try_attach_esc_monitor(lock_id, chat_id, &backend, &cancel, &async_cancel);

            // Start lightweight persistent SCStream frame cache (and native macOS Screen
            // Recording menu-bar indicator) if Screen Recording is granted.
            self.inner
                .try_start_capture_stream(lock_id, chat_id, &backend, &policy);

            // Spawn the 60s idle expiry watchdog on the active Tokio runtime.
            self.inner.spawn_idle_watchdog(lock_id);
        }

        Ok(DesktopGuard {
            inner: Arc::clone(&self.inner),
            lock_id,
            chat_id: chat_id.to_string(),
            session_label: guard_label,
            backend,
            policy,
            cancel,
            async_cancel,
        })
    }

    /// Execute one of the Computer Use tools (`desktop_windows`,
    /// `desktop_inspect_ui`, `desktop_screenshot`, `desktop_act`, or Mode B's
    /// delegated `desktop_run`) for `chat_id`.
    pub async fn execute_tool(
        &self,
        chat_id: &str,
        tool: &str,
        args: Value,
        tool_call_id: Option<String>,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        // Hard eligibility gate first (headless / unsupported OS / disabled in Settings).
        self.ensure_eligible()?;
        // Per-session `ChatConfig.computer_use.enabled == false` refusal.
        self.inner.ensure_session_computer_use_enabled(chat_id)?;

        let args = if args.is_null() {
            serde_json::json!({})
        } else {
            args
        };
        if tool == cypher_proto::DESKTOP_RUN_TOOL {
            let parsed = parse_run_args(args)
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
            return self.run_delegated(chat_id, parsed, tool_call_id).await;
        }

        // If this call originates from an active `desktop_run` sub-runner, enforce its
        // step cap (`maxSteps`) and append a privacy-safe action summary.
        let subrun_step = if cypher_proto::COMPUTER_USE_TOOLS.contains(&tool) {
            self.inner.begin_subrun_step(chat_id, tool, &args)?
        } else {
            None
        };
        let is_read_only = self.inner.is_read_only_session(chat_id);

        match tool {
            "desktop_windows" => {
                let action = parse_windows_args(args)
                    .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                if matches!(
                    action,
                    WindowsAction::Focus { .. } | WindowsAction::OpenApp { .. }
                ) && is_read_only
                {
                    let op = match action {
                        WindowsAction::Focus { .. } => "focus",
                        WindowsAction::OpenApp { .. } => "open_app",
                        WindowsAction::List => unreachable!(),
                    };
                    return Err(DesktopToolError::ToolFailed(format!(
                        "desktop_windows {op} is blocked in read-only mode. Switch the session permission level to Edit project (workspace-write) or Full access (danger-full-access) to interact with desktop windows."
                    )));
                }
                let guard = self.acquire_guard(chat_id)?;
                if let Some((step, max_steps)) = subrun_step {
                    guard.update_hud(format!("Desktop run (step {step}/{max_steps})"), None);
                }
                self.run_windows(&guard, action, tool_call_id).await
            }
            "desktop_inspect_ui" => {
                let parsed = parse_inspect_ui_args(args)
                    .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                let guard = self.acquire_guard(chat_id)?;
                if let Some((step, max_steps)) = subrun_step {
                    guard.update_hud(format!("Desktop run (step {step}/{max_steps})"), None);
                }
                self.run_inspect_ui(
                    &guard,
                    parsed.window_id,
                    parsed.options,
                    parsed.verbose,
                    tool_call_id,
                )
                .await
            }
            "desktop_screenshot" => {
                let request = parse_screenshot_args(args)
                    .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                let guard = self.acquire_guard(chat_id)?;
                if let Some((step, max_steps)) = subrun_step {
                    guard.update_hud(format!("Desktop run (step {step}/{max_steps})"), None);
                }
                self.run_screenshot(&guard, request, tool_call_id).await
            }
            "desktop_act" => {
                if is_read_only {
                    return Err(DesktopToolError::ToolFailed(
                        "desktop_act is blocked in read-only mode. Switch the session permission level to Edit project (workspace-write) or Full access (danger-full-access) to perform desktop actions.".into(),
                    ));
                }
                let parsed = parse_act_args(args)
                    .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                let guard = self.acquire_guard(chat_id)?;
                if let Some((step, max_steps)) = subrun_step {
                    guard.update_hud(format!("Desktop run (step {step}/{max_steps})"), None);
                }
                self.run_act(&guard, parsed, tool_call_id).await
            }
            other => Err(DesktopToolError::ToolFailed(format!(
                "unknown desktop tool '{other}'"
            ))),
        }
    }

    /// Graceful engine shutdown: release any active lock, hide HUD, clean scratch files,
    /// clear session approvals, and sever runtime handles.
    pub fn shutdown(&self) {
        for tracker in lock(&self.inner.active_subruns).values() {
            let mut st = lock(tracker);
            if st.abort_reason.is_none() {
                st.abort_reason = Some("engine shutting down".into());
            }
            st.force_stop.cancel();
        }
        self.inner
            .release_lock(None, ReleaseReason::Shutdown, false);
        lock(&self.inner.approvals).clear();
        if let Some(links) = lock(&self.inner.runtime).take() {
            links.sessions.clear_desktop_release_hook();
            links.sessions.clear_desktop_active_hook();
            links.sessions.clear_desktop_config_changed_hook();
        }
        sweep_stale_scratch(&self.inner.scratch_root);
    }

    async fn run_windows(
        &self,
        guard: &DesktopGuard,
        action: WindowsAction,
        tool_call_id: Option<String>,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        let call_start = std::time::Instant::now();
        guard.ensure_not_cancelled()?;
        match action {
            WindowsAction::List => {
                guard.update_hud("Listing windows", None);
                let windows = self.list_windows_filtered(guard).await?;
                let total_ms = elapsed_ms(call_start);
                tracing::debug!(
                    chat = %guard.chat_id(),
                    tool = "desktop_windows",
                    action = "list",
                    count = windows.len(),
                    total_ms,
                    "desktop_windows completed"
                );
                let payload = serde_json::json!({
                    "count": windows.len(),
                    "windows": windows,
                    "timing": {
                        "totalMs": total_ms,
                    },
                });
                Ok(DesktopToolReply::ok(payload.to_string()))
            }
            WindowsAction::Focus { window_id, observe } => {
                guard.update_hud("Focusing window", Some(format!("window #{window_id}")));
                self.inner.ensure_esc_monitor_for_accessibility(guard)?;
                let maybe_win = self.find_listed_window(guard, window_id).await?;
                if let Some(win) = &maybe_win {
                    guard
                        .policy()
                        .check_window(win)
                        .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                    self.ensure_app_approved(
                        guard,
                        win.pid,
                        &win.app_name,
                        win.bundle_id.as_deref(),
                        "focus window",
                        "desktop_windows",
                        tool_call_id,
                    )
                    .await?;
                }
                guard.ensure_not_cancelled()?;
                let act_start = std::time::Instant::now();
                let backend = Arc::clone(guard.backend());
                let policy = guard.policy().clone();
                let focused =
                    tokio::task::spawn_blocking(move || backend.focus_window(window_id, &policy))
                        .await
                        .map_err(|err| {
                            DesktopToolError::ToolFailed(format!(
                                "desktop focus task failed: {err}"
                            ))
                        })?
                        .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                let act_ms = elapsed_ms(act_start);

                // Defense-in-depth verification on returned window.
                guard
                    .policy()
                    .check_window(&focused)
                    .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;

                self.inner.on_window_focused(
                    guard.lock_id(),
                    focused.window_id,
                    Some(focused.pid),
                    guard.backend(),
                );
                guard.update_hud("Focused window", Some(focused.app_name.clone()));

                let should_observe =
                    observe.unwrap_or_else(|| self.inner.has_active_subrun(guard.chat_id()));
                let obs = if should_observe {
                    self.observe_window(guard, &focused).await
                } else {
                    WindowObservation::default()
                };

                let total_ms = elapsed_ms(call_start);
                tracing::debug!(
                    chat = %guard.chat_id(),
                    tool = "desktop_windows",
                    action = "focus",
                    window_id = focused.window_id,
                    app_name = %focused.app_name,
                    observed = should_observe,
                    act_ms,
                    ax_ms = ?obs.ax_ms,
                    capture_ms = ?obs.capture_ms,
                    total_ms,
                    "desktop_windows completed"
                );
                let mut timing = serde_json::Map::new();
                timing.insert("actMs".into(), serde_json::json!(act_ms));
                if let Some(ax_ms) = obs.ax_ms {
                    timing.insert("axMs".into(), serde_json::json!(ax_ms));
                }
                if let Some(cap_ms) = obs.capture_ms {
                    timing.insert("captureMs".into(), serde_json::json!(cap_ms));
                }
                timing.insert("totalMs".into(), serde_json::json!(total_ms));

                let mut payload = serde_json::Map::new();
                payload.insert("focused".into(), serde_json::json!(focused));
                let image = attach_window_observation(&mut payload, obs);
                payload.insert("timing".into(), Value::Object(timing));
                let text = Value::Object(payload).to_string();
                if let Some(img) = image {
                    Ok(DesktopToolReply::with_image(text, img.data, img.mime_type))
                } else {
                    Ok(DesktopToolReply::ok(text))
                }
            }
            WindowsAction::OpenApp {
                app_name,
                bundle_id,
                activate,
                wait_ms,
                observe,
            } => {
                self.run_open_app(
                    guard,
                    app_name,
                    bundle_id,
                    activate,
                    wait_ms,
                    observe,
                    tool_call_id,
                    call_start,
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_open_app(
        &self,
        guard: &DesktopGuard,
        app_name: Option<String>,
        bundle_id: Option<String>,
        activate: bool,
        wait_ms: u64,
        observe: Option<bool>,
        tool_call_id: Option<String>,
        call_start: std::time::Instant,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        guard.ensure_not_cancelled()?;

        // Discover own process bundle/name so Cypher can never launch/activate itself.
        let backend_id = Arc::clone(guard.backend());
        let exclude_pid = guard.policy().exclude_pid();
        let self_identity =
            tokio::task::spawn_blocking(move || backend_id.app_identity_for_pid(exclude_pid))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten();

        // Gate 2a & 3a: check REQUESTED bundleId / appName before resolution or launch.
        check_open_app_policy(
            guard.policy(),
            self_identity.as_ref(),
            None,
            app_name.as_deref(),
            bundle_id.as_deref(),
        )?;

        // Pre-launch resolution (metadata lookup only — does not launch or activate).
        let query = AppTargetQuery {
            app_name: app_name.clone(),
            bundle_id: bundle_id.clone(),
        };
        let backend_resolve = Arc::clone(guard.backend());
        let query_for_resolve = query.clone();
        let resolved =
            tokio::task::spawn_blocking(move || backend_resolve.resolve_app(&query_for_resolve))
                .await
                .map_err(|err| {
                    DesktopToolError::ToolFailed(format!("desktop resolve_app task failed: {err}"))
                })?
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;

        // Gate 2b & 3b: check RESOLVED pid, bundleId, and appName BEFORE approval or launch.
        check_open_app_policy(
            guard.policy(),
            self_identity.as_ref(),
            resolved.pid,
            Some(&resolved.app_name),
            resolved.bundle_id.as_deref(),
        )?;

        // Gate 4: per-session app approval BEFORE launching or activating.
        self.ensure_app_approved(
            guard,
            resolved.pid.unwrap_or(0),
            &resolved.app_name,
            resolved.bundle_id.as_deref(),
            "open application",
            "desktop_windows",
            tool_call_id,
        )
        .await?;
        guard.ensure_not_cancelled()?;

        guard.update_hud("Opening application", Some(resolved.app_name.clone()));

        let effective_query = AppTargetQuery {
            app_name: Some(resolved.app_name.clone()),
            bundle_id: resolved.bundle_id.clone().or(bundle_id),
        };
        let act_start = std::time::Instant::now();
        let backend = Arc::clone(guard.backend());
        let policy = guard.policy().clone();
        let outcome = tokio::task::spawn_blocking(move || {
            backend.open_app_with_options(&effective_query, activate, &policy)
        })
        .await
        .map_err(|err| {
            DesktopToolError::ToolFailed(format!("desktop open_app task failed: {err}"))
        })?
        .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        let act_ms = elapsed_ms(act_start);

        // Defense-in-depth policy check on launched/activated outcome.
        check_open_app_policy(
            guard.policy(),
            self_identity.as_ref(),
            outcome.pid,
            Some(&outcome.app_name),
            outcome.bundle_id.as_deref(),
        )?;

        // If the app had no bundle ID and just got a fresh PID on cold launch, carry the
        // session approval over to its newly assigned process key so follow-up calls don't re-ask.
        if outcome.bundle_id.is_none()
            && let Some(new_pid) = outcome.pid
        {
            let key = ApprovalKey::for_window(new_pid, &outcome.app_name, None);
            self.inner.record_approval(guard.chat_id(), key);
        }

        // Wait briefly (bounded, immediately cancellable by Esc) for a visible window to appear.
        let settle_start = std::time::Instant::now();
        let deadline = settle_start + Duration::from_millis(wait_ms);
        let mut matched_window: Option<WindowInfo> = None;
        loop {
            guard.ensure_not_cancelled()?;
            let windows = self.list_windows_filtered(guard).await?;
            if let Some(win) = find_window_for_opened_app(&windows, &outcome) {
                matched_window = Some(win);
                break;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            let sleep_dur = Duration::from_millis(OPEN_APP_POLL_INTERVAL_MS)
                .min(deadline.saturating_duration_since(now));
            tokio::select! {
                biased;
                _ = guard.async_cancel_token().cancelled() => {
                    return Err(DesktopToolError::ToolFailed(
                        "Desktop control aborted while waiting for application window.".into(),
                    ));
                }
                _ = tokio::time::sleep(sleep_dur) => {}
            }
        }
        let settle_ms = elapsed_ms(settle_start);
        guard.ensure_not_cancelled()?;

        if let Some(ref win) = matched_window {
            guard
                .policy()
                .check_window(win)
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
            self.inner.on_window_focused(
                guard.lock_id(),
                win.window_id,
                Some(win.pid),
                guard.backend(),
            );
            guard.update_hud("Opened application", Some(win.app_name.clone()));
        }

        let should_observe =
            observe.unwrap_or_else(|| self.inner.has_active_subrun(guard.chat_id()));
        let obs = if should_observe && let Some(ref win) = matched_window {
            self.observe_window(guard, win).await
        } else {
            WindowObservation::default()
        };

        let total_ms = elapsed_ms(call_start);
        tracing::debug!(
            chat = %guard.chat_id(),
            tool = "desktop_windows",
            action = "open_app",
            app_name = %outcome.app_name,
            bundle_id = ?outcome.bundle_id,
            pid = ?outcome.pid,
            launched = outcome.launched,
            activated = outcome.activated,
            observed = should_observe,
            window_id = ?matched_window.as_ref().map(|w| w.window_id),
            act_ms,
            settle_ms,
            ax_ms = ?obs.ax_ms,
            capture_ms = ?obs.capture_ms,
            total_ms,
            "desktop_windows completed"
        );
        let mut timing = serde_json::Map::new();
        timing.insert("actMs".into(), serde_json::json!(act_ms));
        timing.insert("settleMs".into(), serde_json::json!(settle_ms));
        if let Some(ax_ms) = obs.ax_ms {
            timing.insert("axMs".into(), serde_json::json!(ax_ms));
        }
        if let Some(cap_ms) = obs.capture_ms {
            timing.insert("captureMs".into(), serde_json::json!(cap_ms));
        }
        timing.insert("totalMs".into(), serde_json::json!(total_ms));

        let mut payload = serde_json::Map::new();
        payload.insert("appName".into(), serde_json::json!(outcome.app_name));
        payload.insert("bundleId".into(), serde_json::json!(outcome.bundle_id));
        payload.insert("pid".into(), serde_json::json!(outcome.pid));
        payload.insert("launched".into(), serde_json::json!(outcome.launched));
        payload.insert("activated".into(), serde_json::json!(outcome.activated));
        payload.insert("window".into(), serde_json::json!(matched_window));
        let image = attach_window_observation(&mut payload, obs);
        payload.insert("timing".into(), Value::Object(timing));
        let text = Value::Object(payload).to_string();
        if let Some(img) = image {
            Ok(DesktopToolReply::with_image(text, img.data, img.mime_type))
        } else {
            Ok(DesktopToolReply::ok(text))
        }
    }

    /// Best-effort initial window observation (compact AX outline + window JPEG screenshot)
    /// used after `desktop_windows` `open_app` / `focus`. Never fails the parent action.
    async fn observe_window(&self, guard: &DesktopGuard, win: &WindowInfo) -> WindowObservation {
        let mut obs = WindowObservation::default();
        if guard.is_cancelled() || guard.policy().check_window(win).is_err() {
            return obs;
        }

        self.inner.ensure_capture_stream_started(guard);
        let window_id = win.window_id;

        let ax_backend = Arc::clone(guard.backend());
        let ax_policy = guard.policy().clone();
        let ax_fut = async move {
            let start = std::time::Instant::now();
            let options = AxInspectOptions::default().clamped();
            let res = tokio::task::spawn_blocking(move || {
                ax_backend.inspect_ui(window_id, &options, &ax_policy)
            })
            .await;
            (res, elapsed_ms(start))
        };

        let cap_backend = Arc::clone(guard.backend());
        let cap_policy = guard.policy().clone();
        let cap_fut = async move {
            let start = std::time::Instant::now();
            let req = ScreenshotRequest {
                target: ScreenshotTarget::Window { window_id },
                region: None,
                max_dimension: MAX_SCREENSHOT_DIMENSION,
                format: ImageFormat::Jpeg {
                    quality: POST_ACTION_JPEG_QUALITY,
                },
                include_cursor: false,
            };
            let res = tokio::task::spawn_blocking(move || {
                cap_backend.capture_screenshot(&req, &cap_policy)
            })
            .await;
            (res, elapsed_ms(start))
        };

        let ((ax_res, ax_ms), (cap_res, capture_ms)) = tokio::join!(ax_fut, cap_fut);

        if !guard.is_cancelled() {
            match ax_res {
                Ok(Ok((snapshot, ref_table)))
                    if guard
                        .policy()
                        .check_target(snapshot.pid, snapshot.bundle_id.as_deref())
                        .is_ok() =>
                {
                    {
                        let mut slot = lock(&self.inner.lock_state);
                        if let Some(active) = slot.as_mut()
                            && active.lock_id == guard.lock_id()
                        {
                            let entries: Vec<_> = ref_table.entries().cloned().collect();
                            active.ui_refs.replace(
                                snapshot.generation,
                                snapshot.pid,
                                snapshot.window_id,
                                entries,
                            );
                            active.active_window_id = Some(window_id);
                            active.active_window_pid = Some(snapshot.pid);
                        }
                    }
                    obs.generation = Some(snapshot.generation);
                    obs.outline = Some(snapshot.format_compact());
                    obs.node_count = Some(snapshot.node_count);
                    obs.ref_count = Some(snapshot.ref_count);
                    obs.truncated = Some(snapshot.truncated);
                    obs.ax_ms = Some(ax_ms);
                }
                Ok(Ok(_)) => {
                    tracing::debug!(
                        chat = %guard.chat_id(),
                        window_id,
                        "observe_window AX snapshot rejected by policy; omitting"
                    );
                }
                Ok(Err(err)) => {
                    tracing::debug!(
                        chat = %guard.chat_id(),
                        window_id,
                        error = %err,
                        "observe_window AX inspect skipped"
                    );
                }
                Err(err) => {
                    tracing::debug!(
                        chat = %guard.chat_id(),
                        window_id,
                        error = %err,
                        "observe_window AX task failed"
                    );
                }
            }

            match cap_res {
                Ok(Ok(output)) => match self.persist_screenshot_output(guard, &output) {
                    Ok((shot_meta, encoded, mime_type)) => {
                        obs.screenshot = Some(shot_meta);
                        obs.image = Some(DesktopToolImage {
                            data: encoded,
                            mime_type,
                        });
                        obs.capture_ms = Some(capture_ms);
                    }
                    Err(err) => {
                        tracing::debug!(
                            chat = %guard.chat_id(),
                            window_id,
                            error = %err,
                            "observe_window screenshot persist skipped"
                        );
                    }
                },
                Ok(Err(err)) => {
                    tracing::debug!(
                        chat = %guard.chat_id(),
                        window_id,
                        error = %err,
                        "observe_window screenshot capture skipped"
                    );
                }
                Err(err) => {
                    tracing::debug!(
                        chat = %guard.chat_id(),
                        window_id,
                        error = %err,
                        "observe_window screenshot task failed"
                    );
                }
            }
        }

        obs
    }

    async fn run_inspect_ui(
        &self,
        guard: &DesktopGuard,
        requested_window_id: Option<u32>,
        options: cypher_desktop_control::AxInspectOptions,
        verbose: bool,
        tool_call_id: Option<String>,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        let call_start = std::time::Instant::now();
        guard.ensure_not_cancelled()?;
        self.inner.ensure_esc_monitor_for_accessibility(guard)?;

        let listed = self.list_windows_filtered(guard).await?;
        let bound_window_id = {
            let slot = lock(&self.inner.lock_state);
            slot.as_ref()
                .filter(|a| a.lock_id == guard.lock_id())
                .and_then(|active| active.active_window_id)
        };
        let window_id = match requested_window_id {
            Some(id) => id,
            None => bound_window_id
                .filter(|id| listed.iter().any(|w| w.window_id == *id))
                .or_else(|| listed.iter().find(|w| w.is_focused).map(|w| w.window_id))
                .or_else(|| listed.first().map(|w| w.window_id))
                .ok_or_else(|| {
                    DesktopToolError::ToolFailed(
                        "no eligible visible window found to inspect; pass windowId explicitly"
                            .into(),
                    )
                })?,
        };

        let listed_win = listed.iter().find(|w| w.window_id == window_id).cloned();
        if let Some(win) = &listed_win {
            guard
                .policy()
                .check_window(win)
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
            self.ensure_app_approved(
                guard,
                win.pid,
                &win.app_name,
                win.bundle_id.as_deref(),
                "inspect UI tree",
                "desktop_inspect_ui",
                tool_call_id.clone(),
            )
            .await?;
        }
        guard.ensure_not_cancelled()?;
        guard.update_hud("Inspecting UI", Some(format!("window #{window_id}")));

        let ax_start = std::time::Instant::now();
        let backend = Arc::clone(guard.backend());
        let policy = guard.policy().clone();
        let (snapshot, ref_table) =
            tokio::task::spawn_blocking(move || backend.inspect_ui(window_id, &options, &policy))
                .await
                .map_err(|err| {
                    DesktopToolError::ToolFailed(format!("desktop inspect_ui task failed: {err}"))
                })?
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        let ax_ms = elapsed_ms(ax_start);

        // Defense-in-depth policy & approval checks on the snapshot target.
        guard
            .policy()
            .check_target(snapshot.pid, snapshot.bundle_id.as_deref())
            .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        if listed_win.is_none() {
            self.ensure_app_approved(
                guard,
                snapshot.pid,
                &snapshot.app_name,
                snapshot.bundle_id.as_deref(),
                "inspect UI tree",
                "desktop_inspect_ui",
                tool_call_id,
            )
            .await?;
        }

        // Update session ephemeral UiRefTable and invalidate screenshot space if window changed.
        {
            let mut slot = lock(&self.inner.lock_state);
            if let Some(active) = slot.as_mut()
                && active.lock_id == guard.lock_id()
            {
                let entries: Vec<_> = ref_table.entries().cloned().collect();
                active.ui_refs.replace(
                    snapshot.generation,
                    snapshot.pid,
                    snapshot.window_id,
                    entries,
                );
                if active.active_window_id != Some(window_id) {
                    active.last_screenshot = None;
                    active.active_window_id = Some(window_id);
                }
                active.active_window_pid = Some(snapshot.pid);
            }
        }

        let total_ms = elapsed_ms(call_start);
        tracing::debug!(
            chat = %guard.chat_id(),
            tool = "desktop_inspect_ui",
            window_id,
            node_count = snapshot.node_count,
            ref_count = snapshot.ref_count,
            ax_ms,
            total_ms,
            "desktop_inspect_ui completed"
        );
        let timing = serde_json::json!({
            "axMs": ax_ms,
            "totalMs": total_ms,
        });
        let payload = if verbose {
            serde_json::json!({
                "generation": snapshot.generation,
                "pid": snapshot.pid,
                "windowId": snapshot.window_id,
                "bundleId": snapshot.bundle_id,
                "appName": snapshot.app_name,
                "nodeCount": snapshot.node_count,
                "refCount": snapshot.ref_count,
                "truncated": snapshot.truncated,
                "outline": snapshot.format_compact(),
                "tree": snapshot.root,
                "timing": timing,
            })
        } else {
            serde_json::json!({
                "generation": snapshot.generation,
                "windowId": snapshot.window_id,
                "bundleId": snapshot.bundle_id,
                "appName": snapshot.app_name,
                "nodeCount": snapshot.node_count,
                "refCount": snapshot.ref_count,
                "truncated": snapshot.truncated,
                "outline": snapshot.format_compact(),
                "timing": timing,
            })
        };
        Ok(DesktopToolReply::ok(payload.to_string()))
    }

    async fn run_screenshot(
        &self,
        guard: &DesktopGuard,
        request: ScreenshotRequest,
        tool_call_id: Option<String>,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        let call_start = std::time::Instant::now();
        guard.ensure_not_cancelled()?;
        match request.target {
            ScreenshotTarget::Window { window_id } => {
                if let Some(win) = self.find_listed_window(guard, window_id).await? {
                    guard
                        .policy()
                        .check_window(&win)
                        .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                    self.ensure_app_approved(
                        guard,
                        win.pid,
                        &win.app_name,
                        win.bundle_id.as_deref(),
                        "capture window screenshot",
                        "desktop_screenshot",
                        tool_call_id,
                    )
                    .await?;
                }
                guard.update_hud("Capturing screenshot", Some(format!("window #{window_id}")));
            }
            ScreenshotTarget::Display { display_id } => {
                self.ensure_display_capture_approved(guard, display_id, tool_call_id)
                    .await?;
                guard.update_hud("Capturing screenshot", Some("display".into()));
            }
        }
        guard.ensure_not_cancelled()?;

        // Lazily start persistent SCStream if Screen Recording was granted after lock acquire.
        self.inner.ensure_capture_stream_started(guard);

        let capture_start = std::time::Instant::now();
        let backend = Arc::clone(guard.backend());
        let policy = guard.policy().clone();
        let req_clone = request.clone();
        let output =
            tokio::task::spawn_blocking(move || backend.capture_screenshot(&req_clone, &policy))
                .await
                .map_err(|err| {
                    DesktopToolError::ToolFailed(format!("desktop screenshot task failed: {err}"))
                })?
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        let capture_ms = elapsed_ms(capture_start);

        let (mut metadata, encoded, mime_type) = self.persist_screenshot_output(guard, &output)?;
        let total_ms = elapsed_ms(call_start);
        if let Some(obj) = metadata.as_object_mut() {
            obj.insert(
                "timing".into(),
                serde_json::json!({
                    "captureMs": capture_ms,
                    "totalMs": total_ms,
                }),
            );
        }
        tracing::debug!(
            chat = %guard.chat_id(),
            tool = "desktop_screenshot",
            display_id = output.display_id,
            window_id = ?output.window_id,
            bytes_len = output.bytes.len(),
            capture_ms,
            total_ms,
            "desktop_screenshot completed"
        );
        Ok(DesktopToolReply::with_image(
            metadata.to_string(),
            encoded,
            mime_type,
        ))
    }

    fn persist_screenshot_output(
        &self,
        guard: &DesktopGuard,
        output: &ScreenshotOutput,
    ) -> Result<(Value, String, String), DesktopToolError> {
        let (scratch_dir, file_name) = {
            let mut slot = lock(&self.inner.lock_state);
            let Some(active) = slot.as_mut().filter(|a| a.lock_id == guard.lock_id()) else {
                return Err(DesktopToolError::ToolFailed(
                    "Desktop control lock was released before screenshot could be saved.".into(),
                ));
            };
            if let Some(win_id) = output.window_id
                && active.active_window_id.is_some_and(|prev| prev != win_id)
            {
                active.ui_refs.invalidate();
                guard.backend().invalidate_refs();
                active.active_window_id = Some(win_id);
            } else if active.active_window_id.is_none() {
                active.active_window_id = output.window_id;
            }
            active.last_screenshot = Some(SessionScreenshotSpace {
                coordinate_space: output.coordinate_space,
                window_id: output.window_id,
                display_id: output.display_id,
            });
            let seq = active.next_screenshot_seq;
            active.next_screenshot_seq = active.next_screenshot_seq.saturating_add(1);
            (
                active.scratch_dir.clone(),
                format!("screenshot-{seq:04}.{}", output.format.extension()),
            )
        };

        let screenshot_path = save_scratch_screenshot(&scratch_dir, &file_name, &output.bytes)
            .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        let mime_type = output.format.mime_type().to_string();
        let encoded = BASE64_STANDARD.encode(&output.bytes);
        self.inner.record_subrun_screenshot(
            guard.chat_id(),
            screenshot_path.to_string_lossy().into_owned(),
            encoded.clone(),
            mime_type.clone(),
        );

        let metadata = serde_json::json!({
            "screenshotPath": screenshot_path.to_string_lossy(),
            "mimeType": mime_type,
            "bytesLen": output.bytes.len(),
            "displayId": output.display_id,
            "windowId": output.window_id,
            "excludedWindowCount": output.excluded_window_count,
            "coordinateSpace": output.coordinate_space,
        });
        Ok((metadata, encoded, mime_type))
    }

    async fn run_act(
        &self,
        guard: &DesktopGuard,
        parsed: super::tools::ActArgs,
        tool_call_id: Option<String>,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        let call_start = std::time::Instant::now();
        guard.ensure_not_cancelled()?;
        self.inner.ensure_esc_monitor_for_accessibility(guard)?;

        // Resolve image-space coordinates via session ScreenshotCoordinateSpace if requested.
        let actions =
            self.resolve_action_coordinates(guard, parsed.actions, parsed.coordinate_space)?;

        // Validate the entire batch upfront before running any action.
        validate_batch(&actions).map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        let should_screenshot_after = parsed
            .screenshot_after
            .unwrap_or_else(|| batch_has_mutating_action(&actions));
        let requested_settle_ms = parsed.settle_ms;

        // Snapshot the session's bound target window upfront so background-mode preflight
        // and PID-targeted execution can operate directly on an occluded window without
        // rejecting clicks covered by the user's foreground app or stealing focus.
        let focus_mode = parsed.focus_mode;
        let expected_window_id = {
            let slot = lock(&self.inner.lock_state);
            slot.as_ref()
                .filter(|a| a.lock_id == guard.lock_id())
                .and_then(|active| {
                    active
                        .active_window_id
                        .or_else(|| active.last_screenshot.and_then(|s| s.window_id))
                })
        };
        let bound_window = if let Some(exp_id) = expected_window_id {
            self.find_listed_window(guard, exp_id).await?
        } else {
            None
        };

        // Pre-flight defense-in-depth policy & per-session app approval checks for all actions.
        let preflight_focused_window = self
            .preflight_actions(
                guard,
                &actions,
                focus_mode,
                bound_window.as_ref(),
                parsed.expected_generation,
                tool_call_id.clone(),
            )
            .await?;
        guard.ensure_not_cancelled()?;

        let expected_window = bound_window.clone();

        // Sample pre-action baseline frame signature for Smart Settle when SCStream is active.
        let baseline_frame = if should_screenshot_after && requested_settle_ms != Some(0) {
            self.inner.ensure_capture_stream_started(guard);
            self.probe_frame_signature(guard).await
        } else {
            None
        };

        let last_marker = last_pointer_marker(&actions);
        let trailing_wait_ms = match actions.last() {
            Some(DesktopAction::Wait { duration_ms }) => *duration_ms,
            _ => 0,
        };

        guard.update_hud(
            "Executing desktop actions",
            Some(format!("{} action(s)", actions.len())),
        );

        let act_start = std::time::Instant::now();
        let backend = Arc::clone(guard.backend());
        let policy = guard.policy().clone();
        let cancel = guard.cancel_token().clone();
        let chat_id = guard.chat_id().to_string();
        let lock_id = guard.lock_id();
        let inner = Arc::clone(&self.inner);
        let actions_for_exec = actions;
        let bound_window_for_exec = bound_window;

        let (outcome, ax_ms_opt): (BatchOutcome, Option<u64>) = tokio::task::spawn_blocking(move || {
            let mut completed = Vec::with_capacity(actions_for_exec.len());
            let mut ax_dur = Duration::ZERO;
            let mut ran_ax = false;
            let mut live_bound_window = bound_window_for_exec;
            for (index, action) in actions_for_exec.iter().enumerate() {
                if cancel.is_cancelled() {
                    return Err(DesktopError::Aborted {
                        completed_actions: completed.len(),
                        reason: cancel
                            .reason()
                            .unwrap_or_else(|| "cancelled before action".into()),
                    });
                }

                // Resolve PID-targeted background context when in background mode and the
                // action targets our bound window (pointer coordinates inside its live frame,
                // or keyboard / menu / AX actions).
                let step_target: Option<DesktopTarget> = if focus_mode == FocusMode::Background {
                    match (action, live_bound_window.as_ref()) {
                        (
                            DesktopAction::Click { x, y, .. }
                            | DesktopAction::MoveMouse { x, y }
                            | DesktopAction::Scroll { x, y, .. },
                            Some(tw),
                        ) if tw.bounds.contains_point(Point::new(*x, *y)) => {
                            Some(DesktopTarget::from_window(tw, FocusMode::Background))
                        }
                        (
                            DesktopAction::Drag {
                                from_x,
                                from_y,
                                to_x,
                                to_y,
                                ..
                            },
                            Some(tw),
                        ) if tw.bounds.contains_point(Point::new(*from_x, *from_y))
                            && tw.bounds.contains_point(Point::new(*to_x, *to_y)) =>
                        {
                            Some(DesktopTarget::from_window(tw, FocusMode::Background))
                        }
                        (
                            DesktopAction::TypeText { .. }
                            | DesktopAction::Hotkey { .. }
                            | DesktopAction::AxMenu { .. }
                            | DesktopAction::AxPress { .. }
                            | DesktopAction::AxSetValue { .. },
                            Some(tw),
                        ) => Some(DesktopTarget::from_window(tw, FocusMode::Background)),
                        _ => None,
                    }
                } else {
                    None
                };

                // Re-verify target policy & approval before keyboard or menu bar input.
                if matches!(
                    action,
                    DesktopAction::TypeText { .. }
                        | DesktopAction::Hotkey { .. }
                        | DesktopAction::AxMenu { .. }
                ) {
                    if let Some(ref bg_target) = step_target {
                        // Background PID-targeted delivery: enforce hard policy + approval
                        // strictly on the bound background target WITHOUT touching or
                        // requiring frontmost focus.
                        policy.check_target(bg_target.pid, bg_target.bundle_id.as_deref())?;
                        let key = ApprovalKey::for_window(
                            bg_target.pid,
                            bg_target.app_name.as_deref().unwrap_or(""),
                            bg_target.bundle_id.as_deref(),
                        );
                        if !inner.is_approved(&chat_id, &key) {
                            return Err(DesktopError::InvalidArgument {
                                detail: format!(
                                    "target application '{}' is not approved for this session; open or approve it before sending input",
                                    bg_target.app_name.as_deref().unwrap_or("Application")
                                ),
                            });
                        }
                    } else {
                        // Foreground / unbound path: if Cypher itself is frontmost (e.g. right
                        // after the user clicked Allow on an approval card), cooperatively
                        // refocus this lock's previously approved, policy-allowed target window
                        // when still on-screen; otherwise fail closed with SelfBlocked.
                        if backend
                            .frontmost_pid()?
                            .is_some_and(|pid| policy.is_self_pid(pid))
                        {
                            let candidate_ids = {
                                let slot = lock(&inner.lock_state);
                                let (active_wid, shot_wid) = slot
                                    .as_ref()
                                    .filter(|a| a.lock_id == lock_id)
                                    .map(|active| {
                                        (
                                            active.active_window_id,
                                            active.last_screenshot.and_then(|s| s.window_id),
                                        )
                                    })
                                    .unwrap_or((None, None));
                                [active_wid, preflight_focused_window, shot_wid]
                            };
                            let listed = backend.list_windows(&policy)?;
                            let refocus_target =
                                candidate_ids.into_iter().flatten().find_map(|wid| {
                                    listed.iter().find(|w| {
                                        w.window_id == wid
                                            && policy.check_window(w).is_ok()
                                            && inner.is_approved(
                                                &chat_id,
                                                &ApprovalKey::for_window(
                                                    w.pid,
                                                    &w.app_name,
                                                    w.bundle_id.as_deref(),
                                                ),
                                            )
                                    })
                                });
                            if let Some(target) = refocus_target {
                                tracing::debug!(
                                    chat = %chat_id,
                                    window_id = target.window_id,
                                    app = %target.app_name,
                                    "Cypher is frontmost before foreground keyboard action; auto-refocusing approved target window"
                                );
                                if backend.focus_window(target.window_id, &policy).is_ok() {
                                    let mut slot = lock(&inner.lock_state);
                                    if let Some(active) =
                                        slot.as_mut().filter(|a| a.lock_id == lock_id)
                                        && active.active_window_id.is_none()
                                    {
                                        active.active_window_id = Some(target.window_id);
                                        active.active_window_pid = Some(target.pid);
                                    }
                                }
                            }
                        }

                        if let Some(front_pid) = backend.frontmost_pid()?
                            && policy.is_self_pid(front_pid)
                        {
                            return Err(DesktopError::SelfBlocked { pid: front_pid });
                        }

                        let listed = backend.list_windows(&policy)?;
                        if let Some(focused) = listed.iter().find(|w| w.is_focused) {
                            policy.check_window(focused)?;
                            let key = ApprovalKey::for_window(
                                focused.pid,
                                &focused.app_name,
                                focused.bundle_id.as_deref(),
                            );
                            if !inner.is_approved(&chat_id, &key) {
                                return Err(DesktopError::InvalidArgument {
                                    detail: format!(
                                        "focused application '{}' is not approved for this session; focus or approve it before sending keyboard input",
                                        focused.app_name
                                    ),
                                });
                            }
                        }
                    }
                }

                let is_ax = matches!(
                    action,
                    DesktopAction::AxPress { .. }
                        | DesktopAction::AxSetValue { .. }
                        | DesktopAction::AxMenu { .. }
                );
                let step_start = is_ax.then(std::time::Instant::now);
                let step_outcome = match action {
                    DesktopAction::Wait { duration_ms } => {
                        if cancel.wait_timeout(Duration::from_millis(*duration_ms)) {
                            return Err(DesktopError::Aborted {
                                completed_actions: completed.len(),
                                reason: cancel
                                    .reason()
                                    .unwrap_or_else(|| "cancelled during wait".into()),
                            });
                        }
                        ActionOutcome {
                            index,
                            action_kind: action.kind_name().to_string(),
                            hit_test: None,
                            end_hit_test: None,
                            delivery_route: None,
                        }
                    }
                    _ => {
                        let mut out = match backend.perform_action_targeted(
                            action,
                            step_target.as_ref(),
                            &policy,
                            &cancel,
                        ) {
                            Ok(out) => out,
                            Err(DesktopError::Aborted { reason, .. }) => {
                                return Err(DesktopError::Aborted {
                                    completed_actions: completed.len(),
                                    reason,
                                });
                            }
                            Err(other) => return Err(other),
                        };
                        out.index = index;
                        // If a foreground click/drag landed on a different window than our
                        // bound target, switch subsequent actions in this batch to foreground
                        // so follow-up TypeText/Hotkey hits the newly clicked window.
                        if step_target.is_none()
                            && matches!(
                                action,
                                DesktopAction::Click { .. } | DesktopAction::Drag { .. }
                            )
                            && let Some(hit_wid) = out.hit_test.as_ref().and_then(|h| h.window_id)
                            && live_bound_window
                                .as_ref()
                                .is_some_and(|tw| tw.window_id != hit_wid)
                        {
                            live_bound_window = None;
                        }
                        out
                    }
                };
                if let Some(started) = step_start {
                    ran_ax = true;
                    ax_dur += started.elapsed();
                }
                completed.push(step_outcome);
            }
            Ok((
                BatchOutcome { completed },
                ran_ax.then_some(ax_dur.as_millis() as u64),
            ))
        })
        .await
        .map_err(|err| DesktopToolError::ToolFailed(format!("desktop_act task failed: {err}")))?
        .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        let act_ms = elapsed_ms(act_start);

        // Check cancellation right after the batch finishes so physical Esc / StopDesktopControl
        // fired as the last action completed aborts cleanly instead of skipping post-action settle.
        guard.ensure_not_cancelled()?;

        let delivery_route = summarize_delivery_route(&outcome.completed);

        // Check landed click/drag hit-tests against desktop, Dock, or expected target window.
        let hit_mismatch = detect_hit_mismatch(
            &outcome.completed,
            expected_window_id,
            expected_window.as_ref(),
        );

        // If a focus-changing pointer action targeted a different normal app window than the
        // currently tracked active window, invalidate cached AX refs and screenshot
        // coordinate space so subsequent calls re-acquire fresh state. Never switch active
        // target window to Dock or Window Server.
        let clicked_window = outcome.completed.iter().rev().find_map(|step| {
            if matches!(step.action_kind.as_str(), "click" | "drag") {
                step.hit_test
                    .as_ref()
                    .filter(|hit| {
                        !is_dock_hit(hit)
                            && !is_window_server_hit(hit)
                            && !is_finder_desktop_hit(hit, expected_window.as_ref())
                    })
                    .and_then(|hit| hit.window_id.map(|wid| (wid, hit.pid)))
            } else {
                None
            }
        });
        let last_pointer_window = outcome.completed.iter().rev().find_map(|step| {
            step.hit_test
                .as_ref()
                .filter(|hit| {
                    !is_dock_hit(hit)
                        && !is_window_server_hit(hit)
                        && !is_finder_desktop_hit(hit, expected_window.as_ref())
                })
                .and_then(|hit| hit.window_id)
        });
        if let Some((target_window_id, target_pid)) = clicked_window {
            self.inner.on_window_targeted_by_act(
                guard.lock_id(),
                target_window_id,
                target_pid,
                guard.backend(),
            );
        }

        if should_screenshot_after
            && let Some((target, target_display_id, is_background_window)) = self
                .resolve_post_action_screenshot_target(guard, last_pointer_window)
                .await?
        {
            let (settle_ms, settle_mode) = self
                .wait_for_post_action_settle(
                    guard,
                    baseline_frame,
                    target_display_id,
                    is_background_window,
                    requested_settle_ms,
                    trailing_wait_ms,
                )
                .await?;
            guard.ensure_not_cancelled()?;

            self.inner.ensure_capture_stream_started(guard);
            let req = ScreenshotRequest {
                target,
                region: None,
                max_dimension: MAX_SCREENSHOT_DIMENSION,
                format: ImageFormat::Jpeg {
                    quality: POST_ACTION_JPEG_QUALITY,
                },
                include_cursor: false,
            };
            let capture_start = std::time::Instant::now();
            let backend = Arc::clone(guard.backend());
            let policy = guard.policy().clone();
            let capture_res =
                tokio::task::spawn_blocking(move || backend.capture_screenshot(&req, &policy))
                    .await
                    .map_err(|err| {
                        DesktopToolError::ToolFailed(format!(
                            "post-action screenshot task failed: {err}"
                        ))
                    })?;

            // If the targeted window closed during the action and display capture is already
            // approved for this session, fall back once to the main display.
            let capture_res = match capture_res {
                Err(DesktopError::NotFound { .. })
                    if matches!(target, ScreenshotTarget::Window { .. })
                        && self
                            .inner
                            .is_approved(guard.chat_id(), &ApprovalKey::DisplayCapture) =>
                {
                    let fallback_req = ScreenshotRequest {
                        target: ScreenshotTarget::Display { display_id: None },
                        region: None,
                        max_dimension: MAX_SCREENSHOT_DIMENSION,
                        format: ImageFormat::Jpeg {
                            quality: POST_ACTION_JPEG_QUALITY,
                        },
                        include_cursor: false,
                    };
                    let backend = Arc::clone(guard.backend());
                    let policy = guard.policy().clone();
                    tokio::task::spawn_blocking(move || {
                        backend.capture_screenshot(&fallback_req, &policy)
                    })
                    .await
                    .map_err(|err| {
                        DesktopToolError::ToolFailed(format!(
                            "post-action fallback screenshot task failed: {err}"
                        ))
                    })?
                }
                other => other,
            };
            let capture_ms = elapsed_ms(capture_start);

            guard.ensure_not_cancelled()?;
            match capture_res {
                Ok(mut output) => {
                    let mut marker_applied = false;
                    if let Some(marker) = last_marker {
                        match output.apply_marker(marker) {
                            Ok(applied) => marker_applied = applied,
                            Err(err) => {
                                tracing::debug!(
                                    chat = %guard.chat_id(),
                                    error = %err,
                                    "post-action click marker skipped"
                                );
                            }
                        }
                    }
                    let (mut shot_meta, encoded, mime_type) =
                        self.persist_screenshot_output(guard, &output)?;
                    if marker_applied && let Some(obj) = shot_meta.as_object_mut() {
                        obj.insert("clickMarker".into(), serde_json::json!(true));
                    }
                    let total_ms = elapsed_ms(call_start);
                    let timing = build_act_timing(
                        act_ms,
                        ax_ms_opt,
                        settle_ms,
                        settle_mode,
                        Some(capture_ms),
                        total_ms,
                    );
                    tracing::debug!(
                        chat = %guard.chat_id(),
                        tool = "desktop_act",
                        completed = outcome.completed.len(),
                        act_ms,
                        ax_ms = ?ax_ms_opt,
                        settle_ms,
                        settle_mode = settle_mode.as_str(),
                        capture_ms,
                        total_ms,
                        marker_applied,
                        has_warning = hit_mismatch.is_some(),
                        "desktop_act completed"
                    );
                    let mut payload = serde_json::json!({
                        "completed": outcome.completed,
                        "screenshot": shot_meta,
                        "timing": timing,
                    });
                    if let Some(route) = delivery_route
                        && let Some(obj) = payload.as_object_mut()
                    {
                        obj.insert("deliveryRoute".into(), serde_json::json!(route));
                    }
                    attach_hit_mismatch(&mut payload, hit_mismatch.as_ref());
                    return Ok(DesktopToolReply::with_image(
                        payload.to_string(),
                        encoded,
                        mime_type,
                    ));
                }
                Err(DesktopError::Aborted { reason, .. }) => {
                    return Err(DesktopToolError::ToolFailed(format!(
                        "Desktop control aborted: {reason}"
                    )));
                }
                Err(err) => {
                    tracing::debug!(
                        chat = %guard.chat_id(),
                        error = %err,
                        "post-action screenshot skipped"
                    );
                }
            }
        }

        let total_ms = elapsed_ms(call_start);
        let timing = build_act_timing(act_ms, ax_ms_opt, 0, SettleMode::Skipped, None, total_ms);
        tracing::debug!(
            chat = %guard.chat_id(),
            tool = "desktop_act",
            completed = outcome.completed.len(),
            act_ms,
            ax_ms = ?ax_ms_opt,
            settle_ms = 0u64,
            settle_mode = SettleMode::Skipped.as_str(),
            total_ms,
            has_warning = hit_mismatch.is_some(),
            "desktop_act completed"
        );
        let mut payload = serde_json::json!({
            "completed": outcome.completed,
            "timing": timing,
        });
        if let Some(route) = delivery_route
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("deliveryRoute".into(), serde_json::json!(route));
        }
        attach_hit_mismatch(&mut payload, hit_mismatch.as_ref());
        Ok(DesktopToolReply::ok(payload.to_string()))
    }

    async fn probe_frame_signature(&self, guard: &DesktopGuard) -> Option<FrameSignature> {
        let backend = Arc::clone(guard.backend());
        tokio::task::spawn_blocking(move || backend.latest_frame_signature())
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    }

    async fn wait_for_post_action_settle(
        &self,
        guard: &DesktopGuard,
        baseline: Option<FrameSignature>,
        target_display_id: Option<u32>,
        is_background_window: bool,
        requested_settle_ms: Option<u64>,
        trailing_wait_ms: u64,
    ) -> Result<(u64, SettleMode), DesktopToolError> {
        if requested_settle_ms == Some(0) {
            return Ok((0, SettleMode::Skipped));
        }

        let start = std::time::Instant::now();

        // Full-display SCStream observes the user's frontmost occluding window rather than
        // pixel updates inside a background window. Use a short bounded settle so occluded
        // background windows never stall for `SmartTimeout` (1200ms) or a large `maxSettleMs`.
        if is_background_window {
            let target_ms = match requested_settle_ms {
                Some(ms) => ms
                    .min(DEFAULT_BACKGROUND_SETTLE_CAP_MS)
                    .saturating_sub(trailing_wait_ms),
                None => DEFAULT_BACKGROUND_SETTLE_MS.saturating_sub(trailing_wait_ms),
            };
            if target_ms > 0 {
                cancellable_sleep(guard, Duration::from_millis(target_ms)).await?;
            }
            guard.ensure_not_cancelled()?;
            return Ok((elapsed_ms(start), SettleMode::BackgroundSettled));
        }

        let skip_initial_wait = trailing_wait_ms >= SMART_SETTLE_INITIAL_WAIT_MS;
        let baseline_usable = baseline.as_ref().is_some_and(|base| {
            target_display_id.is_none_or(|tid| base.display_id.is_none_or(|bid| bid == tid))
        });

        let Some(base) = baseline.filter(|_| baseline_usable) else {
            let sleep_ms = requested_settle_ms
                .unwrap_or_else(|| DEFAULT_FALLBACK_SETTLE_MS.saturating_sub(trailing_wait_ms))
                .min(MAX_POST_ACTION_SETTLE_MS);
            if sleep_ms > 0 {
                cancellable_sleep(guard, Duration::from_millis(sleep_ms)).await?;
            }
            guard.ensure_not_cancelled()?;
            return Ok((elapsed_ms(start), SettleMode::FallbackSleep));
        };

        let max_wait = Duration::from_millis(
            requested_settle_ms
                .unwrap_or(DEFAULT_SMART_SETTLE_MAX_MS)
                .min(MAX_POST_ACTION_SETTLE_MS),
        );
        let deadline = start + max_wait;

        // Initial wait so fast UI responses start rendering before first diff check.
        // Skip when the batch already ended with an explicit Wait >= SMART_SETTLE_INITIAL_WAIT_MS
        // so batches that still include a wait never double-wait.
        if !skip_initial_wait {
            let initial_wait = Duration::from_millis(SMART_SETTLE_INITIAL_WAIT_MS).min(max_wait);
            if !initial_wait.is_zero() {
                cancellable_sleep(guard, initial_wait).await?;
            }
            guard.ensure_not_cancelled()?;
        }

        let stable_window = Duration::from_millis(SMART_SETTLE_STABLE_WINDOW_MS);
        let poll_interval = Duration::from_millis(SMART_SETTLE_POLL_INTERVAL_MS);
        let mut saw_change = false;
        let mut stable_anchor = base.clone();
        let mut stable_since: Option<std::time::Instant> = None;

        loop {
            guard.ensure_not_cancelled()?;
            let probed = self.probe_frame_signature(guard).await;
            let now = std::time::Instant::now();

            match probed {
                Some(sig) => {
                    if !saw_change {
                        if sig.has_meaningful_change(&base) {
                            saw_change = true;
                            stable_anchor = sig;
                            stable_since = Some(now);
                        }
                    } else if sig.sequence != stable_anchor.sequence
                        && !sig.is_stable_relative_to(&stable_anchor)
                    {
                        // Still animating / repainting — reset stability anchor.
                        stable_anchor = sig;
                        stable_since = Some(now);
                    } else if let Some(since) = stable_since
                        && now.saturating_duration_since(since) >= stable_window
                    {
                        return Ok((elapsed_ms(start), SettleMode::SmartSettled));
                    }
                }
                None => {
                    // Persistent stream became unavailable mid-settle: finish a bounded fallback.
                    let target_fallback = Duration::from_millis(
                        requested_settle_ms
                            .unwrap_or(DEFAULT_FALLBACK_SETTLE_MS)
                            .min(MAX_POST_ACTION_SETTLE_MS),
                    );
                    let remaining = target_fallback.saturating_sub(start.elapsed());
                    if !remaining.is_zero() {
                        cancellable_sleep(guard, remaining).await?;
                    }
                    guard.ensure_not_cancelled()?;
                    return Ok((elapsed_ms(start), SettleMode::FallbackSleep));
                }
            }

            if now >= deadline {
                return Ok((elapsed_ms(start), SettleMode::SmartTimeout));
            }

            let step = poll_interval.min(deadline.saturating_duration_since(now));
            if !step.is_zero() {
                cancellable_sleep(guard, step).await?;
            }
        }
    }

    async fn resolve_post_action_screenshot_target(
        &self,
        guard: &DesktopGuard,
        last_pointer_window: Option<u32>,
    ) -> Result<Option<(ScreenshotTarget, Option<u32>, bool)>, DesktopToolError> {
        let (active_window_id, last_screenshot) = {
            let slot = lock(&self.inner.lock_state);
            match slot.as_ref().filter(|a| a.lock_id == guard.lock_id()) {
                Some(active) => (active.active_window_id, active.last_screenshot),
                None => return Ok(None),
            }
        };

        let listed = self.list_windows_filtered(guard).await?;
        let is_window_approved = |win: &WindowInfo| -> bool {
            guard.policy().check_window(win).is_ok()
                && self.inner.is_approved(
                    guard.chat_id(),
                    &ApprovalKey::for_window(win.pid, &win.app_name, win.bundle_id.as_deref()),
                )
        };

        // Prefer the window touched by this batch, then the tracked active window, then
        // the last screenshot's window — only when still eligible and already approved.
        for candidate_id in [
            last_pointer_window,
            active_window_id,
            last_screenshot.and_then(|s| s.window_id),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(win) = listed.iter().find(|w| w.window_id == candidate_id)
                && is_window_approved(win)
            {
                return Ok(Some((
                    ScreenshotTarget::Window {
                        window_id: candidate_id,
                    },
                    Some(win.display_id),
                    !win.is_focused,
                )));
            }
        }

        // Fall back to the last display screenshot target if display capture is approved.
        let display_approved = self
            .inner
            .is_approved(guard.chat_id(), &ApprovalKey::DisplayCapture);
        if let Some(last) = last_screenshot
            && last.window_id.is_none()
            && display_approved
        {
            return Ok(Some((
                ScreenshotTarget::Display {
                    display_id: Some(last.display_id),
                },
                Some(last.display_id),
                false,
            )));
        }

        // Otherwise, if the frontmost focused window is already approved, capture it.
        if let Some(focused) = listed
            .iter()
            .find(|w| w.is_focused && is_window_approved(w))
        {
            return Ok(Some((
                ScreenshotTarget::Window {
                    window_id: focused.window_id,
                },
                Some(focused.display_id),
                false,
            )));
        }

        if display_approved {
            return Ok(Some((
                ScreenshotTarget::Display { display_id: None },
                None,
                false,
            )));
        }

        Ok(None)
    }

    fn resolve_action_coordinates(
        &self,
        guard: &DesktopGuard,
        actions: Vec<DesktopAction>,
        mode: CoordinateSpaceMode,
    ) -> Result<Vec<DesktopAction>, DesktopToolError> {
        let space = match mode {
            CoordinateSpaceMode::Screen => return Ok(actions),
            CoordinateSpaceMode::Image => {
                self.active_coordinate_space(guard.chat_id())
                    .ok_or_else(|| {
                        DesktopToolError::ToolFailed(
                            "no active screenshot coordinate space for this session (capture a fresh desktop_screenshot first)".into(),
                        )
                    })?
                    .coordinate_space
            }
            CoordinateSpaceMode::Auto => {
                let Some(active) = self.active_coordinate_space(guard.chat_id()) else {
                    return Ok(actions);
                };
                active.coordinate_space
            }
        };

        let map_pt = |x: f64, y: f64| -> Result<Point, DesktopToolError> {
            if !x.is_finite() || !y.is_finite() {
                return Err(DesktopToolError::ToolFailed(format!(
                    "image coordinates must be finite: ({x}, {y})"
                )));
            }
            Ok(space.image_to_screen(x, y))
        };

        let mut out = Vec::with_capacity(actions.len());
        for action in actions {
            let mapped = match action {
                DesktopAction::Click {
                    x,
                    y,
                    button,
                    clicks,
                } => {
                    let pt = map_pt(x, y)?;
                    DesktopAction::Click {
                        x: pt.x,
                        y: pt.y,
                        button,
                        clicks,
                    }
                }
                DesktopAction::MoveMouse { x, y } => {
                    let pt = map_pt(x, y)?;
                    DesktopAction::MoveMouse { x: pt.x, y: pt.y }
                }
                DesktopAction::Drag {
                    from_x,
                    from_y,
                    to_x,
                    to_y,
                    button,
                    duration_ms,
                } => {
                    let from = map_pt(from_x, from_y)?;
                    let to = map_pt(to_x, to_y)?;
                    DesktopAction::Drag {
                        from_x: from.x,
                        from_y: from.y,
                        to_x: to.x,
                        to_y: to.y,
                        button,
                        duration_ms,
                    }
                }
                DesktopAction::Scroll {
                    x,
                    y,
                    delta_x,
                    delta_y,
                } => {
                    let pt = map_pt(x, y)?;
                    DesktopAction::Scroll {
                        x: pt.x,
                        y: pt.y,
                        delta_x,
                        delta_y,
                    }
                }
                other => other,
            };
            out.push(mapped);
        }
        Ok(out)
    }

    async fn preflight_actions(
        &self,
        guard: &DesktopGuard,
        actions: &[DesktopAction],
        focus_mode: FocusMode,
        bound_window: Option<&WindowInfo>,
        expected_generation: Option<u64>,
        tool_call_id: Option<String>,
    ) -> Result<Option<u32>, DesktopToolError> {
        let mut keyboard_seen_without_prior_focus_target = false;
        let mut saw_pointer_or_ax = false;

        for action in actions {
            guard.ensure_not_cancelled()?;
            match action {
                DesktopAction::AxPress { ref_id } | DesktopAction::AxSetValue { ref_id, .. } => {
                    saw_pointer_or_ax = true;
                    let entry = {
                        let slot = lock(&self.inner.lock_state);
                        let active = slot
                            .as_ref()
                            .filter(|a| a.lock_id == guard.lock_id())
                            .ok_or_else(|| {
                                DesktopToolError::ToolFailed(
                                    "desktop lock is no longer active".into(),
                                )
                            })?;
                        active
                            .ui_refs
                            .resolve_with_generation(ref_id, expected_generation)
                            .cloned()
                            .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?
                    };
                    // Defense-in-depth PID & blocklist check before touching backend.
                    guard
                        .policy()
                        .check_target(entry.pid, entry.bundle_id.as_deref())
                        .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                    let app_name = entry
                        .bundle_id
                        .clone()
                        .unwrap_or_else(|| format!("PID {}", entry.pid));
                    self.ensure_app_approved(
                        guard,
                        entry.pid,
                        &app_name,
                        entry.bundle_id.as_deref(),
                        "interact with UI element",
                        "desktop_act",
                        tool_call_id.clone(),
                    )
                    .await?;
                }
                DesktopAction::Click { x, y, .. }
                | DesktopAction::MoveMouse { x, y }
                | DesktopAction::Scroll { x, y, .. } => {
                    saw_pointer_or_ax = true;
                    if focus_mode == FocusMode::Background
                        && let Some(tw) = bound_window
                        && tw.bounds.contains_point(Point::new(*x, *y))
                    {
                        guard
                            .policy()
                            .check_window(tw)
                            .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                        self.ensure_app_approved(
                            guard,
                            tw.pid,
                            &tw.app_name,
                            tw.bundle_id.as_deref(),
                            "send pointer input",
                            "desktop_act",
                            tool_call_id.clone(),
                        )
                        .await?;
                    } else {
                        self.preflight_point(guard, *x, *y, tool_call_id.clone())
                            .await?;
                    }
                }
                DesktopAction::Drag {
                    from_x,
                    from_y,
                    to_x,
                    to_y,
                    ..
                } => {
                    saw_pointer_or_ax = true;
                    if focus_mode == FocusMode::Background
                        && let Some(tw) = bound_window
                        && tw.bounds.contains_point(Point::new(*from_x, *from_y))
                        && tw.bounds.contains_point(Point::new(*to_x, *to_y))
                    {
                        guard
                            .policy()
                            .check_window(tw)
                            .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                        self.ensure_app_approved(
                            guard,
                            tw.pid,
                            &tw.app_name,
                            tw.bundle_id.as_deref(),
                            "send pointer input",
                            "desktop_act",
                            tool_call_id.clone(),
                        )
                        .await?;
                    } else {
                        self.preflight_point(guard, *from_x, *from_y, tool_call_id.clone())
                            .await?;
                        self.preflight_point(guard, *to_x, *to_y, tool_call_id.clone())
                            .await?;
                    }
                }
                DesktopAction::TypeText { .. }
                | DesktopAction::Hotkey { .. }
                | DesktopAction::AxMenu { .. } => {
                    if focus_mode == FocusMode::Background
                        && let Some(tw) = bound_window
                    {
                        guard
                            .policy()
                            .check_window(tw)
                            .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                        self.ensure_app_approved(
                            guard,
                            tw.pid,
                            &tw.app_name,
                            tw.bundle_id.as_deref(),
                            "send keyboard input",
                            "desktop_act",
                            tool_call_id.clone(),
                        )
                        .await?;
                    } else if !saw_pointer_or_ax {
                        keyboard_seen_without_prior_focus_target = true;
                    }
                }
                DesktopAction::Wait { .. } => {}
            }
        }

        let mut preflight_focused_window = None;
        if keyboard_seen_without_prior_focus_target {
            let backend = Arc::clone(guard.backend());
            let policy = guard.policy().clone();
            let raw_windows = tokio::task::spawn_blocking(move || backend.list_windows(&policy))
                .await
                .map_err(|err| {
                    DesktopToolError::ToolFailed(format!("desktop list_windows task failed: {err}"))
                })?
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
            if let Some(focused) = raw_windows.iter().find(|w| w.is_focused) {
                guard
                    .policy()
                    .check_window(focused)
                    .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                self.ensure_app_approved(
                    guard,
                    focused.pid,
                    &focused.app_name,
                    focused.bundle_id.as_deref(),
                    "send keyboard input",
                    "desktop_act",
                    tool_call_id,
                )
                .await?;
                preflight_focused_window = Some(focused.window_id);
            }
        }
        Ok(preflight_focused_window)
    }

    async fn preflight_point(
        &self,
        guard: &DesktopGuard,
        x: f64,
        y: f64,
        tool_call_id: Option<String>,
    ) -> Result<(), DesktopToolError> {
        let backend = Arc::clone(guard.backend());
        let policy = guard.policy().clone();
        let hit: HitTestResult =
            tokio::task::spawn_blocking(move || backend.hit_test(x, y, &policy))
                .await
                .map_err(|err| {
                    DesktopToolError::ToolFailed(format!("hit_test task failed: {err}"))
                })?
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;

        // Enforce hit_test result + defense-in-depth policy check.
        if !hit.allowed {
            let err = match hit.blocked_reason {
                Some(BlockedReason::SelfPid { pid }) => DesktopError::SelfBlocked { pid },
                Some(BlockedReason::BlockedApp { bundle_id }) => {
                    DesktopError::AppBlocked { bundle_id }
                }
                None => DesktopError::Platform {
                    detail: "hit-test rejected target".into(),
                },
            };
            return Err(DesktopToolError::ToolFailed(err.to_string()));
        }
        if let Some(pid) = hit.pid {
            guard
                .policy()
                .check_target(pid, hit.bundle_id.as_deref())
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
            let app_name = hit
                .app_name
                .as_deref()
                .unwrap_or_else(|| hit.bundle_id.as_deref().unwrap_or("Application"));
            self.ensure_app_approved(
                guard,
                pid,
                app_name,
                hit.bundle_id.as_deref(),
                "send pointer input",
                "desktop_act",
                tool_call_id,
            )
            .await?;
        }
        Ok(())
    }

    async fn list_windows_filtered(
        &self,
        guard: &DesktopGuard,
    ) -> Result<Vec<WindowInfo>, DesktopToolError> {
        let backend = Arc::clone(guard.backend());
        let policy = guard.policy().clone();
        let windows = tokio::task::spawn_blocking(move || backend.list_windows(&policy))
            .await
            .map_err(|err| {
                DesktopToolError::ToolFailed(format!("desktop list_windows task failed: {err}"))
            })?
            .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        // Defense-in-depth filter even if a backend returned self-PID or blocked windows.
        Ok(guard.policy().filter_windows(windows))
    }

    async fn find_listed_window(
        &self,
        guard: &DesktopGuard,
        window_id: u32,
    ) -> Result<Option<WindowInfo>, DesktopToolError> {
        let backend = Arc::clone(guard.backend());
        let policy = guard.policy().clone();
        let windows = tokio::task::spawn_blocking(move || backend.list_windows(&policy))
            .await
            .map_err(|err| {
                DesktopToolError::ToolFailed(format!("desktop list_windows task failed: {err}"))
            })?
            .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        if let Some(win) = windows.into_iter().find(|w| w.window_id == window_id) {
            // Defense-in-depth: reject self-PID or blocked bundle IDs even if the
            // backend failed to strip them from `list_windows`.
            guard
                .policy()
                .check_window(&win)
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
            Ok(Some(win))
        } else {
            Ok(None)
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn ensure_app_approved(
        &self,
        guard: &DesktopGuard,
        pid: u32,
        app_name: &str,
        bundle_id: Option<&str>,
        capability: &str,
        tool_name: &str,
        tool_call_id: Option<String>,
    ) -> Result<(), DesktopToolError> {
        // Defense-in-depth: never ask to approve a self-PID or blocked app.
        if pid != 0 {
            guard
                .policy()
                .check_target(pid, bundle_id)
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        } else {
            guard
                .policy()
                .check_app_target(None, Some(app_name), bundle_id)
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        }

        let key = ApprovalKey::for_window(pid, app_name, bundle_id);
        if self.inner.is_approved(guard.chat_id(), &key) {
            return Ok(());
        }

        let question_id = format!("computer-use-app-{}", uuid::Uuid::new_v4());
        let question = app_approval_question(
            question_id.clone(),
            app_name,
            bundle_id,
            capability,
            tool_name,
            tool_call_id,
        );
        let label = bundle_id.unwrap_or(app_name);
        self.request_approval(guard, key, question_id, question, label)
            .await
    }

    async fn ensure_display_capture_approved(
        &self,
        guard: &DesktopGuard,
        display_id: Option<u32>,
        tool_call_id: Option<String>,
    ) -> Result<(), DesktopToolError> {
        if self
            .inner
            .is_approved(guard.chat_id(), &ApprovalKey::DisplayCapture)
        {
            return Ok(());
        }
        let question_id = format!("computer-use-display-{}", uuid::Uuid::new_v4());
        let question =
            display_capture_approval_question(question_id.clone(), display_id, tool_call_id);
        self.request_approval(
            guard,
            ApprovalKey::DisplayCapture,
            question_id,
            question,
            "display capture",
        )
        .await
    }

    async fn request_approval(
        &self,
        guard: &DesktopGuard,
        key: ApprovalKey,
        question_id: String,
        question: UserInputQuestion,
        target_label: &str,
    ) -> Result<(), DesktopToolError> {
        guard.ensure_not_cancelled()?;
        guard.update_hud("Awaiting approval", Some(target_label.to_string()));

        let rx = self
            .inner
            .dispatch_approval(guard.chat_id(), vec![question])
            .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;

        let answers = tokio::select! {
            biased;
            _ = guard.async_cancel_token().cancelled() => {
                // Dropping `rx` automatically withdraws the pending prompt in `SessionsEngine`.
                return Err(DesktopToolError::ToolFailed(
                    "Desktop control approval cancelled.".into(),
                ));
            }
            res = rx => {
                res.unwrap_or_default()
            }
        };

        let approved_all_apps = !matches!(key, ApprovalKey::DisplayCapture)
            && answers.iter().any(|ans| {
                (ans.question_id == question_id || ans.question_id.is_empty())
                    && ans
                        .labels
                        .iter()
                        .any(|label| label.trim() == COMPUTER_USE_APPROVE_ALL_APPS_OPTION)
            });
        let approved_single = answers.iter().any(|ans| {
            (ans.question_id == question_id || ans.question_id.is_empty())
                && ans
                    .labels
                    .iter()
                    .any(|label| label.trim() == COMPUTER_USE_APPROVE_OPTION)
        });

        if approved_all_apps {
            self.inner
                .record_allow_all_non_sensitive_apps(guard.chat_id());
            self.inner.record_approval(guard.chat_id(), key);
            Ok(())
        } else if approved_single {
            self.inner.record_approval(guard.chat_id(), key);
            Ok(())
        } else {
            Err(DesktopToolError::ToolFailed(format!(
                "User denied Computer Use access to {target_label} for this session."
            )))
        }
    }
}

impl DesktopInner {
    pub(super) fn resolve_eligible_context(
        &self,
    ) -> Result<(Arc<dyn DesktopBackend>, AccessPolicy, Duration), DesktopToolError> {
        let host = lock(&self.host).clone();
        if !host.local_desktop_mode {
            return Err(DesktopToolError::Ineligible(
                "Computer Use is unavailable in headless mode (requires local macOS desktop app)."
                    .into(),
            ));
        }
        let tcc = host
            .backend
            .tcc_status()
            .map_err(|err| DesktopToolError::Ineligible(err.to_string()))?;
        if !tcc.macos_supported {
            return Err(DesktopToolError::Ineligible(
                "Computer Use requires macOS 14.0 (Sonoma) or newer.".into(),
            ));
        }
        let settings = self
            .settings
            .load()
            .map_err(|err| DesktopToolError::Ineligible(err.to_string()))?;
        if !settings.enabled {
            return Err(DesktopToolError::Ineligible(
                "Computer Use is disabled in Settings.".into(),
            ));
        }
        let policy = AccessPolicy::with_exclude_pid(host.host_pid)
            .with_extra_blocked_bundle_ids(&settings.blocked_bundle_ids);
        Ok((host.backend, policy, host.idle_timeout))
    }

    fn session_label(&self, chat_id: &str) -> String {
        if let Some(links) = lock(&self.runtime).as_ref()
            && let Ok(Some(chat)) = links.workspace.chat(chat_id)
            && let Some(title) = chat
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return title.to_string();
        }
        chat_id.to_string()
    }

    fn is_read_only_session(&self, chat_id: &str) -> bool {
        let runtime = lock(&self.runtime);
        let Some(links) = runtime.as_ref() else {
            return false;
        };
        if let Some(level) = links.sessions.live_level(chat_id) {
            if level == SandboxLevel::ReadOnly {
                return true;
            }
            return links
                .workspace
                .chat(chat_id)
                .ok()
                .flatten()
                .and_then(|chat| chat.child)
                .is_some_and(|child| child.profile.read_only);
        }
        // No live run active: fall back to persisted chat sandbox config and child profile.
        links
            .workspace
            .chat(chat_id)
            .ok()
            .flatten()
            .is_some_and(|chat| {
                chat.child
                    .as_ref()
                    .is_some_and(|child| child.profile.read_only)
                    || chat
                        .config
                        .as_ref()
                        .is_some_and(|cfg| cfg.sandbox == SandboxLevel::ReadOnly)
            })
    }

    fn is_approved(&self, chat_id: &str, key: &ApprovalKey) -> bool {
        lock(&self.approvals).get(chat_id).is_some_and(|set| {
            set.approved.contains(key)
                || (set.allow_all_non_sensitive_apps && !matches!(key, ApprovalKey::DisplayCapture))
        })
    }

    fn record_approval(&self, chat_id: &str, key: ApprovalKey) {
        lock(&self.approvals)
            .entry(chat_id.to_string())
            .or_default()
            .approved
            .insert(key);
    }

    fn record_allow_all_non_sensitive_apps(&self, chat_id: &str) {
        lock(&self.approvals)
            .entry(chat_id.to_string())
            .or_default()
            .allow_all_non_sensitive_apps = true;
    }

    fn has_active_subrun(&self, chat_id: &str) -> bool {
        lock(&self.active_subruns).contains_key(chat_id)
    }

    pub(super) fn runtime_links(&self) -> Option<(SessionsEngine, WorkspaceHost)> {
        lock(&self.runtime)
            .as_ref()
            .map(|r| (r.sessions.clone(), r.workspace.clone()))
    }

    pub(super) fn ensure_session_computer_use_enabled(
        &self,
        chat_id: &str,
    ) -> Result<(), DesktopToolError> {
        let Some((_, workspace)) = self.runtime_links() else {
            return Ok(());
        };
        if let Some(cfg) = workspace.launch_config(chat_id)
            && cfg.computer_use.as_ref().is_some_and(|cu| !cu.enabled)
        {
            return Err(DesktopToolError::ToolFailed(
                "Computer Use is disabled for this chat.".into(),
            ));
        }
        Ok(())
    }

    fn begin_subrun_step(
        &self,
        chat_id: &str,
        tool: &str,
        args: &Value,
    ) -> Result<Option<(u32, u32)>, DesktopToolError> {
        let Some(tracker) = lock(&self.active_subruns).get(chat_id).cloned() else {
            return Ok(None);
        };
        let (step, max_steps, parent_tool_call_id, progress_line) = {
            let mut st = lock(&tracker);
            if st.steps_executed >= st.max_steps {
                st.limit_reached = true;
                st.overflow_attempts = st.overflow_attempts.saturating_add(1);
                if st.overflow_attempts >= 2 {
                    st.force_stop.cancel();
                }
                return Err(DesktopToolError::ToolFailed(format!(
                    "desktop_run step limit ({}) reached. Do not call any more desktop tools; summarize what you completed and observed so far.",
                    st.max_steps
                )));
            }
            st.steps_executed = st.steps_executed.saturating_add(1);
            let summary = summarize_desktop_tool_action(tool, args);
            let progress_line =
                format_subrun_step_progress(st.steps_executed, st.max_steps, &summary);
            st.actions.push(summary);
            (
                st.steps_executed,
                st.max_steps,
                st.parent_tool_call_id.clone(),
                progress_line,
            )
        };
        if let Some(call_id) = parent_tool_call_id.as_deref()
            && let Some((sessions, _)) = self.runtime_links()
        {
            sessions.emit_tool_progress(chat_id, call_id, progress_line);
        }
        Ok(Some((step, max_steps)))
    }

    fn record_subrun_screenshot(
        &self,
        chat_id: &str,
        path: String,
        data_base64: String,
        mime_type: String,
    ) {
        if let Some(tracker) = lock(&self.active_subruns).get(chat_id).cloned() {
            lock(&tracker).last_screenshot = Some(CapturedScreenshot {
                path,
                data_base64,
                mime_type,
            });
        }
    }

    pub(super) fn dispatch_approval(
        &self,
        chat_id: &str,
        questions: Vec<UserInputQuestion>,
    ) -> Result<oneshot::Receiver<Vec<UserInputAnswer>>, EngineError> {
        if let Some(override_bridge) = lock(&self.approval_override).clone() {
            return override_bridge(chat_id, questions);
        }
        let sessions = lock(&self.runtime)
            .as_ref()
            .map(|r| r.sessions.clone())
            .ok_or_else(|| {
                EngineError::Other(
                    "Computer Use approval unavailable: engine sessions runtime not attached."
                        .into(),
                )
            })?;
        sessions.request_input(chat_id, questions)
    }

    fn try_attach_esc_monitor(
        self: &Arc<Self>,
        lock_id: u64,
        chat_id: &str,
        backend: &Arc<dyn DesktopBackend>,
        cancel: &CancellationToken,
        async_cancel: &tokio_util::sync::CancellationToken,
    ) {
        let rt_handle = tokio::runtime::Handle::try_current().ok();
        let weak = Arc::downgrade(self);
        let chat_owned = chat_id.to_string();
        let async_cancel_for_cb = async_cancel.clone();
        let on_escape: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            async_cancel_for_cb.cancel();
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let released_chat =
                inner.release_lock_by_id(lock_id, ReleaseReason::PhysicalEscape, true);
            if released_chat.is_some()
                && let Some(sessions) = lock(&inner.runtime).as_ref().map(|r| r.sessions.clone())
                && let Some(handle) = rt_handle.as_ref()
            {
                let chat = chat_owned.clone();
                handle.spawn(async move {
                    if let Err(err) = sessions.interrupt(&chat).await {
                        tracing::warn!(chat = %chat, error = %err, "Esc interrupt failed");
                    }
                });
            }
        });

        match backend.start_esc_monitor(cancel.clone(), on_escape) {
            Ok(esc_guard) => {
                let mut slot = lock(&self.lock_state);
                if let Some(active) = slot.as_mut()
                    && active.lock_id == lock_id
                {
                    active.esc_guard = Some(esc_guard);
                } else {
                    drop(slot);
                    drop(esc_guard);
                }
            }
            Err(DesktopError::PermissionDenied {
                permission: TccPermission::Accessibility,
                ..
            })
            | Err(DesktopError::Unsupported { .. }) => {
                // Observation-only calls (e.g. list_windows / Screen Recording screenshot)
                // can still proceed; Accessibility-requiring operations re-check below.
            }
            Err(err) => {
                tracing::warn!(chat = %chat_id, error = %err, "failed to start Esc monitor");
            }
        }
    }

    fn try_start_capture_stream(
        &self,
        lock_id: u64,
        chat_id: &str,
        backend: &Arc<dyn DesktopBackend>,
        policy: &AccessPolicy,
    ) {
        match backend.start_capture_stream(policy) {
            Ok(()) => {
                let mut slot = lock(&self.lock_state);
                if let Some(active) = slot.as_mut()
                    && active.lock_id == lock_id
                {
                    active.stream_active = true;
                } else {
                    drop(slot);
                    let _ = backend.stop_capture_stream();
                }
            }
            Err(DesktopError::PermissionDenied {
                permission: TccPermission::ScreenRecording,
                ..
            })
            | Err(DesktopError::Unsupported { .. }) => {
                // Non-fatal: callers cleanly fall back to one-shot SCScreenshotManager.
            }
            Err(err) => {
                tracing::debug!(
                    chat = %chat_id,
                    error = %err,
                    "persistent SCStream failed to start; falling back to SCScreenshotManager"
                );
            }
        }
    }

    fn ensure_capture_stream_started(&self, guard: &DesktopGuard) {
        let already_active = lock(&self.lock_state)
            .as_ref()
            .filter(|a| a.lock_id == guard.lock_id())
            .is_some_and(|a| a.stream_active);
        if already_active {
            return;
        }
        self.try_start_capture_stream(
            guard.lock_id(),
            guard.chat_id(),
            guard.backend(),
            guard.policy(),
        );
    }

    fn ensure_esc_monitor_for_accessibility(
        self: &Arc<Self>,
        guard: &DesktopGuard,
    ) -> Result<(), DesktopToolError> {
        let already_active = lock(&self.lock_state)
            .as_ref()
            .filter(|a| a.lock_id == guard.lock_id())
            .is_some_and(|a| a.esc_guard.is_some());
        if already_active {
            return Ok(());
        }
        let tcc = guard
            .backend()
            .tcc_status()
            .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        if !tcc.accessibility {
            return Err(DesktopToolError::ToolFailed(
                DesktopError::PermissionDenied {
                    permission: TccPermission::Accessibility,
                    detail: "Accessibility permission not granted".into(),
                }
                .to_string(),
            ));
        }
        self.try_attach_esc_monitor(
            guard.lock_id(),
            guard.chat_id(),
            guard.backend(),
            guard.cancel_token(),
            guard.async_cancel_token(),
        );
        Ok(())
    }

    fn spawn_idle_watchdog(self: &Arc<Self>, lock_id: u64) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let idle_reset = {
            let slot = lock(&self.lock_state);
            let Some(active) = slot.as_ref().filter(|a| a.lock_id == lock_id) else {
                return;
            };
            Arc::clone(&active.idle_reset)
        };
        let weak = Arc::downgrade(self);
        let task = handle.spawn(async move {
            loop {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let wait_until = {
                    let slot = lock(&inner.lock_state);
                    let Some(active) = slot.as_ref().filter(|a| a.lock_id == lock_id) else {
                        return;
                    };
                    if active.in_flight_calls > 0 {
                        None
                    } else {
                        let deadline = active.last_activity + active.idle_timeout;
                        if tokio::time::Instant::now() >= deadline {
                            drop(slot);
                            inner.release_lock_by_id(lock_id, ReleaseReason::IdleTimeout, false);
                            return;
                        }
                        Some(deadline)
                    }
                };
                // Drop the strong Arc before awaiting so the idle watchdog never keeps
                // `DesktopInner` alive after the last `DesktopController` is dropped.
                drop(inner);
                match wait_until {
                    None => idle_reset.notified().await,
                    Some(deadline) => {
                        tokio::select! {
                            _ = tokio::time::sleep_until(deadline) => {}
                            _ = idle_reset.notified() => {}
                        }
                    }
                }
            }
        });
        let mut slot = lock(&self.lock_state);
        if let Some(active) = slot.as_mut()
            && active.lock_id == lock_id
        {
            active.idle_task = Some(task);
        } else {
            task.abort();
        }
    }

    fn on_window_focused(
        &self,
        lock_id: u64,
        focused_window_id: u32,
        focused_pid: Option<u32>,
        backend: &Arc<dyn DesktopBackend>,
    ) {
        let mut invalidate_backend = false;
        let mut release_bg_focus = false;
        {
            let mut slot = lock(&self.lock_state);
            if let Some(active) = slot.as_mut()
                && active.lock_id == lock_id
            {
                if active.active_window_id != Some(focused_window_id) {
                    if active.active_window_id.is_some() {
                        release_bg_focus = true;
                    }
                    active.ui_refs.invalidate();
                    active.last_screenshot = None;
                    active.active_window_id = Some(focused_window_id);
                    invalidate_backend = true;
                }
                if focused_pid.is_some() {
                    active.active_window_pid = focused_pid;
                }
            }
        }
        if release_bg_focus {
            let _ = backend.release_background_focus();
        }
        if invalidate_backend {
            backend.invalidate_refs();
        }
    }

    fn on_window_targeted_by_act(
        &self,
        lock_id: u64,
        target_window_id: u32,
        target_pid: Option<u32>,
        backend: &Arc<dyn DesktopBackend>,
    ) {
        let mut invalidate_backend = false;
        let mut release_bg_focus = false;
        {
            let mut slot = lock(&self.lock_state);
            if let Some(active) = slot.as_mut()
                && active.lock_id == lock_id
            {
                match active.active_window_id {
                    Some(prev) if prev != target_window_id => {
                        active.ui_refs.invalidate();
                        active.last_screenshot = None;
                        active.active_window_id = Some(target_window_id);
                        invalidate_backend = true;
                        release_bg_focus = true;
                    }
                    None => {
                        active.active_window_id = Some(target_window_id);
                    }
                    Some(_) => {}
                }
                if target_pid.is_some() {
                    active.active_window_pid = target_pid;
                }
            }
        }
        if release_bg_focus {
            let _ = backend.release_background_focus();
        }
        if invalidate_backend {
            backend.invalidate_refs();
        }
    }

    pub(super) fn evict_warm_subruns(&self, only_chat_id: Option<&str>) {
        let removed: Vec<WarmSubRunner> = {
            let mut map = lock(&self.warm_subruns);
            match only_chat_id {
                Some(chat_id) => map.remove(chat_id).into_iter().collect(),
                None => map.drain().map(|(_, runner)| runner).collect(),
            }
        };
        drop(removed);
    }

    fn release_lock(
        &self,
        only_chat_id: Option<&str>,
        reason: ReleaseReason,
        from_escape_callback: bool,
    ) -> Option<String> {
        let should_evict_warm = !matches!(
            reason,
            ReleaseReason::TurnCompleted | ReleaseReason::IdleTimeout
        );
        if should_evict_warm {
            self.evict_warm_subruns(only_chat_id);
        }
        let removed = {
            let mut slot = lock(&self.lock_state);
            let matches = match (slot.as_ref(), only_chat_id) {
                (Some(_), None) => true,
                (Some(active), Some(target)) => active.chat_id == target,
                (None, _) => false,
            };
            if matches { slot.take() } else { None }
        }?;
        let chat_id = removed.chat_id.clone();
        if should_evict_warm && only_chat_id.is_none() {
            self.evict_warm_subruns(Some(&chat_id));
        }
        teardown_lock(removed, reason, from_escape_callback);
        Some(chat_id)
    }

    fn release_lock_by_id(
        &self,
        lock_id: u64,
        reason: ReleaseReason,
        from_escape_callback: bool,
    ) -> Option<String> {
        let removed = {
            let mut slot = lock(&self.lock_state);
            if slot.as_ref().is_some_and(|a| a.lock_id == lock_id) {
                slot.take()
            } else {
                None
            }
        }?;
        let chat_id = removed.chat_id.clone();
        if !matches!(
            reason,
            ReleaseReason::TurnCompleted | ReleaseReason::IdleTimeout
        ) {
            self.evict_warm_subruns(Some(&chat_id));
        }
        teardown_lock(removed, reason, from_escape_callback);
        Some(chat_id)
    }
}

fn teardown_lock(mut active: ActiveDesktopLock, reason: ReleaseReason, from_escape_callback: bool) {
    tracing::info!(
        chat = %active.chat_id,
        lock_id = active.lock_id,
        reason = ?reason,
        "releasing desktop control lock"
    );
    active.cancel.cancel(reason.message());
    active.async_cancel.cancel();
    if let Some(task) = active.idle_task.take() {
        task.abort();
    }
    active.ui_refs.invalidate();
    active.last_screenshot = None;
    active.backend.invalidate_refs();
    if let Err(err) = active.backend.release_background_focus() {
        tracing::debug!(error = %err, "background focus release failed on lock release");
    }
    if let Err(err) = active.backend.stop_capture_stream() {
        tracing::debug!(error = %err, "persistent SCStream stop failed on lock release");
    }
    if let Err(err) = active.backend.hide_overlay() {
        tracing::debug!(error = %err, "desktop virtual cursor overlay hide failed on lock release");
    }
    if let Err(err) = active.backend.hide_hud() {
        tracing::debug!(error = %err, "desktop HUD hide failed on lock release");
    }
    if active.scratch_dir.exists()
        && let Err(err) = std::fs::remove_dir_all(&active.scratch_dir)
    {
        tracing::warn!(
            path = %active.scratch_dir.display(),
            error = %err,
            "failed to remove desktop scratch directory"
        );
    }
    if let Some(esc_guard) = active.esc_guard.take() {
        if from_escape_callback {
            // Avoid joining the native CFRunLoop monitor thread from inside its own callback.
            let handle = active
                .rt_handle
                .clone()
                .or_else(|| tokio::runtime::Handle::try_current().ok());
            if let Some(handle) = handle {
                handle.spawn_blocking(move || drop(esc_guard));
            } else {
                let _ = std::thread::Builder::new()
                    .name("desktop-esc-teardown".into())
                    .spawn(move || drop(esc_guard));
            }
        } else {
            drop(esc_guard);
        }
    }
}

fn sanitize_chat_id(chat_id: &str) -> String {
    let cleaned: String = chat_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "session".to_string()
    } else {
        cleaned
    }
}

fn save_scratch_screenshot(
    scratch_dir: &Path,
    file_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, EngineError> {
    std::fs::create_dir_all(scratch_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = scratch_dir.parent() {
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::set_permissions(scratch_dir, std::fs::Permissions::from_mode(0o700));
    }
    let path = scratch_dir.join(file_name);
    std::fs::write(&path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

fn sweep_stale_scratch(scratch_root: &Path) {
    let Ok(entries) = std::fs::read_dir(scratch_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let res = if meta.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(err) = res {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to sweep stale desktop scratch entry"
            );
        }
    }
}

fn elapsed_ms(start: std::time::Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

async fn cancellable_sleep(
    guard: &DesktopGuard,
    duration: Duration,
) -> Result<(), DesktopToolError> {
    if duration.is_zero() {
        return guard.ensure_not_cancelled();
    }
    tokio::select! {
        biased;
        _ = guard.async_cancel_token().cancelled() => {
            Err(DesktopToolError::ToolFailed(
                "Desktop control aborted before post-action screenshot.".into(),
            ))
        }
        _ = tokio::time::sleep(duration) => {
            guard.ensure_not_cancelled()
        }
    }
}

fn build_act_timing(
    act_ms: u64,
    ax_ms: Option<u64>,
    settle_ms: u64,
    settle_mode: SettleMode,
    capture_ms: Option<u64>,
    total_ms: u64,
) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("actMs".into(), serde_json::json!(act_ms));
    if let Some(ax) = ax_ms {
        map.insert("axMs".into(), serde_json::json!(ax));
    }
    map.insert("settleMs".into(), serde_json::json!(settle_ms));
    map.insert("settleMode".into(), serde_json::json!(settle_mode.as_str()));
    if let Some(cap) = capture_ms {
        map.insert("captureMs".into(), serde_json::json!(cap));
    }
    map.insert("totalMs".into(), serde_json::json!(total_ms));
    Value::Object(map)
}

/// Built-in Cypher macOS bundle IDs & app names blocked from `open_app` self-targeting.
const CYPHER_SELF_BUNDLE_IDS: &[&str] = &["ai.mvp-lab.cypher", "ai.mvp-lab.cypher.dev"];
const CYPHER_SELF_APP_NAMES: &[&str] = &["Cypher", "Cypher Dev"];

fn check_open_app_policy(
    policy: &AccessPolicy,
    self_identity: Option<&ResolvedAppInfo>,
    pid: Option<u32>,
    app_name: Option<&str>,
    bundle_id: Option<&str>,
) -> Result<(), DesktopToolError> {
    if let Some(p) = pid
        && policy.is_self_pid(p)
    {
        return Err(DesktopToolError::ToolFailed(
            DesktopError::SelfBlocked { pid: p }.to_string(),
        ));
    }

    if let Some(raw_bid) = bundle_id.map(str::trim).filter(|s| !s.is_empty()) {
        let matches_own_bundle = self_identity
            .and_then(|id| id.bundle_id.as_deref())
            .is_some_and(|own| own.eq_ignore_ascii_case(raw_bid))
            || CYPHER_SELF_BUNDLE_IDS
                .iter()
                .any(|own| own.eq_ignore_ascii_case(raw_bid));
        if matches_own_bundle {
            return Err(DesktopToolError::ToolFailed(format!(
                "target application '{raw_bid}' is blocked (current Cypher process PID {})",
                policy.exclude_pid()
            )));
        }
    }

    if let Some(raw_name) = app_name {
        let norm = normalize_app_name(raw_name);
        if !norm.is_empty() {
            let matches_own_name = self_identity
                .map(|id| normalize_app_name(&id.app_name))
                .filter(|s| !s.is_empty())
                .is_some_and(|own| own.eq_ignore_ascii_case(norm))
                || CYPHER_SELF_APP_NAMES
                    .iter()
                    .any(|own| own.eq_ignore_ascii_case(norm))
                || CYPHER_SELF_BUNDLE_IDS
                    .iter()
                    .any(|own| own.eq_ignore_ascii_case(norm));
            if matches_own_name {
                return Err(DesktopToolError::ToolFailed(format!(
                    "target application '{norm}' is blocked (current Cypher process PID {})",
                    policy.exclude_pid()
                )));
            }
        }
    }

    policy
        .check_app_target(pid, app_name, bundle_id)
        .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))
}

fn find_window_for_opened_app(
    windows: &[WindowInfo],
    outcome: &OpenAppOutcome,
) -> Option<WindowInfo> {
    let matches_app = |w: &WindowInfo| -> bool {
        if let Some(pid) = outcome.pid
            && w.pid == pid
        {
            return true;
        }
        if let Some(bid) = outcome.bundle_id.as_deref()
            && w.bundle_id
                .as_deref()
                .is_some_and(|wb| wb.eq_ignore_ascii_case(bid))
        {
            return true;
        }
        let target_name = normalize_app_name(&outcome.app_name);
        !target_name.is_empty() && normalize_app_name(&w.app_name).eq_ignore_ascii_case(target_name)
    };
    windows
        .iter()
        .find(|w| w.is_focused && matches_app(w))
        .or_else(|| windows.iter().find(|w| matches_app(w)))
        .cloned()
}

fn last_pointer_marker(actions: &[DesktopAction]) -> Option<ScreenshotMarker> {
    actions.iter().rev().find_map(|action| match action {
        DesktopAction::Click { x, y, .. } => Some(ScreenshotMarker::Click {
            point: Point::new(*x, *y),
        }),
        DesktopAction::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            ..
        } => Some(ScreenshotMarker::Drag {
            from: Point::new(*from_x, *from_y),
            to: Point::new(*to_x, *to_y),
        }),
        _ => None,
    })
}

fn is_dock_hit(hit: &HitTestResult) -> bool {
    hit.bundle_id
        .as_deref()
        .is_some_and(|b| b.eq_ignore_ascii_case("com.apple.dock"))
        || hit
            .app_name
            .as_deref()
            .is_some_and(|a| a.eq_ignore_ascii_case("Dock"))
}

fn is_window_server_hit(hit: &HitTestResult) -> bool {
    hit.bundle_id
        .as_deref()
        .is_some_and(|b| b.eq_ignore_ascii_case("com.apple.WindowServer"))
        || hit.app_name.as_deref().is_some_and(|a| {
            a.eq_ignore_ascii_case("Window Server") || a.eq_ignore_ascii_case("WindowServer")
        })
}

fn is_finder_desktop_hit(hit: &HitTestResult, expected: Option<&WindowInfo>) -> bool {
    let is_finder = hit
        .bundle_id
        .as_deref()
        .is_some_and(|b| b.eq_ignore_ascii_case("com.apple.finder"))
        || hit
            .app_name
            .as_deref()
            .is_some_and(|a| a.eq_ignore_ascii_case("Finder"));
    if !is_finder {
        return false;
    }
    // If the active target window is this exact Finder window, it is NOT a desktop miss.
    if let Some(exp) = expected
        && hit.window_id == Some(exp.window_id)
    {
        return false;
    }
    // Finder desktop backdrop typically has no window_id or empty/"Desktop" title.
    hit.window_id.is_none()
        || hit
            .window_title
            .as_deref()
            .map(str::trim)
            .is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("Desktop"))
}

#[derive(Debug, Clone)]
struct HitMismatchWarning {
    message: String,
    details: Value,
}

fn classify_hit_mismatch(
    action_index: usize,
    action_kind: &str,
    hit: &HitTestResult,
    expected_window_id: Option<u32>,
    expected_window: Option<&WindowInfo>,
) -> Option<HitMismatchWarning> {
    let reason = if hit.window_id.is_none()
        || is_window_server_hit(hit)
        || is_finder_desktop_hit(hit, expected_window)
    {
        Some("landed_on_desktop")
    } else if is_dock_hit(hit) {
        Some("landed_on_dock")
    } else if let Some(exp_id) = expected_window_id
        && hit.window_id != Some(exp_id)
    {
        let same_app = expected_window.is_some_and(|exp| {
            match (exp.bundle_id.as_deref(), hit.bundle_id.as_deref()) {
                (Some(eb), Some(hb)) => eb.eq_ignore_ascii_case(hb),
                _ => hit
                    .app_name
                    .as_deref()
                    .is_some_and(|ha| ha.eq_ignore_ascii_case(&exp.app_name)),
            }
        });
        if same_app {
            Some("different_window")
        } else {
            Some("different_app")
        }
    } else {
        None
    }?;

    let landed_desc = match reason {
        "landed_on_desktop" => {
            if let Some(app) = hit.app_name.as_deref() {
                format!("desktop ({app})")
            } else {
                "desktop (no app window)".to_string()
            }
        }
        "landed_on_dock" => "Dock (com.apple.dock)".to_string(),
        _ => {
            let app = hit.app_name.as_deref().unwrap_or("unknown app");
            match (hit.bundle_id.as_deref(), hit.window_id) {
                (Some(bid), Some(wid)) => format!("{app} ({bid}, window #{wid})"),
                (None, Some(wid)) => format!("{app} (window #{wid})"),
                (Some(bid), None) => format!("{app} ({bid})"),
                (None, None) => app.to_string(),
            }
        }
    };

    let expected_desc = match (expected_window, expected_window_id) {
        (Some(exp), _) => match exp.bundle_id.as_deref() {
            Some(bid) => format!("{} ({bid}, window #{})", exp.app_name, exp.window_id),
            None => format!("{} (window #{})", exp.app_name, exp.window_id),
        },
        (None, Some(exp_id)) => format!("window #{exp_id}"),
        (None, None) => String::new(),
    };

    let message = if expected_desc.is_empty() {
        format!(
            "{action_kind} at screen ({:.0}, {:.0}) landed on {landed_desc}.",
            hit.point.x, hit.point.y
        )
    } else {
        format!(
            "{action_kind} at screen ({:.0}, {:.0}) landed on {landed_desc} instead of expected target {expected_desc}.",
            hit.point.x, hit.point.y
        )
    };

    let expected_json = match (expected_window, expected_window_id) {
        (Some(exp), _) => serde_json::json!({
            "windowId": exp.window_id,
            "appName": exp.app_name,
            "bundleId": exp.bundle_id,
            "title": exp.title,
        }),
        (None, Some(exp_id)) => serde_json::json!({
            "windowId": exp_id,
        }),
        (None, None) => Value::Null,
    };

    let mut details = serde_json::json!({
        "actionIndex": action_index,
        "actionKind": action_kind,
        "reason": reason,
        "point": hit.point,
        "landed": {
            "windowId": hit.window_id,
            "appName": hit.app_name,
            "bundleId": hit.bundle_id,
            "pid": hit.pid,
        },
        "message": message,
    });
    if !expected_json.is_null()
        && let Some(obj) = details.as_object_mut()
    {
        obj.insert("expected".into(), expected_json);
    }

    Some(HitMismatchWarning { message, details })
}

fn detect_hit_mismatch(
    completed: &[ActionOutcome],
    expected_window_id: Option<u32>,
    expected_window: Option<&WindowInfo>,
) -> Option<HitMismatchWarning> {
    for step in completed.iter().rev() {
        if !matches!(step.action_kind.as_str(), "click" | "drag") {
            continue;
        }
        // For drag, inspect end point first (where the drop landed), then start point.
        if let Some(end_hit) = step.end_hit_test.as_ref()
            && let Some(warn) = classify_hit_mismatch(
                step.index,
                &step.action_kind,
                end_hit,
                expected_window_id,
                expected_window,
            )
        {
            return Some(warn);
        }
        if let Some(hit) = step.hit_test.as_ref()
            && let Some(warn) = classify_hit_mismatch(
                step.index,
                &step.action_kind,
                hit,
                expected_window_id,
                expected_window,
            )
        {
            return Some(warn);
        }
    }
    None
}

fn attach_window_observation(
    payload: &mut serde_json::Map<String, Value>,
    obs: WindowObservation,
) -> Option<DesktopToolImage> {
    if let Some(gen_id) = obs.generation {
        payload.insert("generation".into(), serde_json::json!(gen_id));
    }
    if let Some(outline) = obs.outline {
        payload.insert("outline".into(), Value::String(outline));
    }
    if let Some(node_count) = obs.node_count {
        payload.insert("nodeCount".into(), serde_json::json!(node_count));
    }
    if let Some(ref_count) = obs.ref_count {
        payload.insert("refCount".into(), serde_json::json!(ref_count));
    }
    if let Some(truncated) = obs.truncated {
        payload.insert("truncated".into(), serde_json::json!(truncated));
    }
    if let Some(screenshot) = obs.screenshot {
        payload.insert("screenshot".into(), screenshot);
    }
    obs.image
}

fn summarize_delivery_route(completed: &[ActionOutcome]) -> Option<DeliveryRoute> {
    if completed
        .iter()
        .any(|step| step.delivery_route == Some(DeliveryRoute::GuardedForegroundFallback))
    {
        return Some(DeliveryRoute::GuardedForegroundFallback);
    }
    completed.iter().rev().find_map(|step| step.delivery_route)
}

fn attach_hit_mismatch(payload: &mut Value, mismatch: Option<&HitMismatchWarning>) {
    if let Some(warn) = mismatch
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("clickWarning".into(), Value::String(warn.message.clone()));
        obj.insert("hitMismatch".into(), warn.details.clone());
    }
}
