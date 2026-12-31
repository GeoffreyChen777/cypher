//! Core Computer Use v1 engine controller ([`DesktopController`]) and active-call
//! RAII guard ([`DesktopGuard`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use cypher_desktop_control::{
    AccessPolicy, ActionOutcome, AppTargetQuery, AxInspectOptions, CancellationToken,
    DeliveryRoute, DesktopAction, DesktopBackend, DesktopError, DesktopTarget, EscMonitorGuard,
    FocusMode, FrameSignature, HitTestResult, HudMode, HudState, INSPECT_UI_OUTLINE_MAX_BYTES,
    ImageFormat, MAX_SCREENSHOT_DIMENSION, OpenAppOutcome, POST_ACTION_OUTLINE_MAX_BYTES, Point,
    ResolvedAppInfo, ScreenshotCoordinateSpace, ScreenshotMarker, ScreenshotOutput,
    ScreenshotRequest, ScreenshotTarget, SystemSettingsPane, TccPermission,
    TccPermissionRequestOutcome, TccStatus, UiRefTable, WindowInfo, approved_operation,
    normalize_app_name, system::is_eligible_system_action, validate_batch,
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
    DEFAULT_BACKGROUND_SETTLE_CAP_MS, DEFAULT_BACKGROUND_SETTLE_MS, DEFAULT_FALLBACK_SETTLE_CAP_MS,
    DEFAULT_FALLBACK_SETTLE_MS, DEFAULT_SMART_SETTLE_MAX_MS, LEGACY_APPROVE_ALL_APPS_OPTION,
    MAX_POST_ACTION_SETTLE_MS, OPEN_APP_POLL_INTERVAL_MS, POST_ACTION_AX_SOFT_TIMEOUT_MS,
    POST_ACTION_JPEG_QUALITY, SMART_SETTLE_INITIAL_WAIT_MS, SMART_SETTLE_POLL_INTERVAL_MS,
    SMART_SETTLE_STABLE_WINDOW_MS, SettleMode, WindowsAction, app_approval_question,
    batch_has_mutating_action, display_capture_approval_question, parse_act_args,
    parse_inspect_ui_args, parse_run_args, parse_screenshot_args, parse_windows_args,
};

#[cfg(target_os = "macos")]
mod browser;
pub(super) mod surface;
mod visual;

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
    DecisionTimeout,
    DecisionBlocked,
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
            Self::DecisionTimeout => "timed out waiting for user to handle permission prompt",
            Self::DecisionBlocked => "permission prompt remained unresolved",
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
    /// Idle TTL for a parked warm `desktop_run` sub-runner process (default 300 seconds).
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
    BundleId(String, u32),
    Process { pid: u32, app_name_lower: String },
    DisplayCapture(Option<u32>),
}

impl ApprovalKey {
    fn for_window(pid: u32, app_name: &str, bundle_id: Option<&str>) -> Self {
        if let Some(bid) = bundle_id.map(str::trim).filter(|s| !s.is_empty()) {
            Self::BundleId(bid.to_ascii_lowercase(), pid)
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
    run: Option<String>,
    epochs: HashMap<ApprovalKey, u64>,
    approved: HashMap<ApprovalKey, AppScope>,
    background_requested: HashSet<ApprovalKey>,
    isolated_page: bool,
    allow_all_non_sensitive_apps: bool,
    /// True only when the local user explicitly confirmed `Allow all non-sensitive apps`
    /// with local confirmation ack (enabling background-first + auto system fallback for
    /// non-sensitive apps). Legacy raw labels keep this `false` (targeted only).
    allow_all_system: bool,
}

/// Active permission-prompt pause target for the local `Show <App>` button.
#[derive(Debug, Clone)]
pub(super) struct ActivePauseTarget {
    pub(super) request_id: String,
    pub(super) pid: u32,
    pub(super) window_id: u32,
    pub(super) root_id: u32,
    pub(super) app_name: String,
    pub(super) bundle_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppScope {
    Background,
    Targeted,
    // None is a one-shot launch approval, never stored in the session cache.
    System(Option<u64>),
}

impl ApprovalKey {
    fn window(win: &WindowInfo) -> Self {
        Self::for_window(win.pid, &win.app_name, win.bundle_id.as_deref())
    }
}

#[derive(Default)]
struct WindowObservation {
    generation: Option<u64>,
    outline: Option<String>,
    node_count: Option<usize>,
    ref_count: Option<usize>,
    truncated: Option<bool>,
    outline_truncated: bool,
    ax_ms: Option<u64>,
    screenshot: Option<Value>,
    image: Option<DesktopToolImage>,
    capture_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AwaitingObservation {
    pub(super) pid: u32,
    pub(super) window_id: u32,
    pub(super) root_id: Option<u32>,
}

impl AwaitingObservation {
    fn for_window(win: &WindowInfo) -> Self {
        Self {
            pid: win.pid,
            window_id: win.window_id,
            root_id: win
                .surface
                .as_ref()
                .map(|s| s.root_id)
                .filter(|&id| id != 0),
        }
    }

    fn satisfied_by(&self, win: &WindowInfo) -> bool {
        if win.pid != self.pid {
            return false;
        }
        if win.window_id == self.window_id {
            return true;
        }
        let win_root = win
            .surface
            .as_ref()
            .map(|s| s.root_id)
            .filter(|&id| id != 0);
        // Surface transitions on the same host window (dismissing a sheet/dialog
        // back to its root window, opening a sheet/popover from a root window, or
        // replacing one attached sheet with another on the same host) satisfy the
        // pending observation once the resulting surface is observed.
        self.root_id == Some(win.window_id)
            || win_root == Some(self.window_id)
            || (self.root_id.is_some() && self.root_id == win_root)
    }

    fn is_still_open(&self, listed: &[WindowInfo]) -> bool {
        listed.iter().any(|w| {
            w.pid == self.pid
                && (w.window_id == self.window_id || self.root_id == Some(w.window_id))
        })
    }
}

struct ActiveDesktopLock {
    lock_id: u64,
    run: Option<String>,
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
    bound: Option<WindowInfo>,
    decision: Option<WindowInfo>,
    active_pause: Option<ActivePauseTarget>,
    image_generation: Option<u64>,
    #[cfg(target_os = "macos")]
    browser: Option<browser::Browser>,
    // A dispatch without editor proof or a one-shot press needs a new
    // observation, not another input. Rebinding alone cannot satisfy it.
    awaiting_observation: Option<AwaitingObservation>,
    serial: Arc<tokio::sync::Mutex<()>>,
    last_screenshot: Option<SessionScreenshotSpace>,
    visual: Option<cypher_desktop_control::system::VisualFrame>,
    system_target: Option<(WindowInfo, u64)>,
    yielded: bool,
    scratch_dir: PathBuf,
    next_screenshot_seq: u64,
    rt_handle: Option<tokio::runtime::Handle>,
}

impl ActiveDesktopLock {
    fn observed(&mut self, win: &WindowInfo) {
        if self
            .awaiting_observation
            .is_some_and(|pending| pending.satisfied_by(win))
        {
            self.awaiting_observation = None;
        }
        if self.awaiting_observation.is_none() {
            self.yielded = false;
        }
    }

    fn clear_awaiting_if_closed(&mut self, listed: &[WindowInfo]) {
        if self
            .awaiting_observation
            .is_some_and(|pending| !pending.is_still_open(listed))
        {
            self.awaiting_observation = None;
        }
    }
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
    // Not tied to an actor, approval or 60s idle lock. Cleared on user turn end.
    // Maps chat_id -> (run_id, refusal_code) so retries in the same turn preserve exact attribution.
    turn_stops: Mutex<HashMap<String, (Option<String>, &'static str)>>,
    pub(super) stalls: Mutex<HashMap<String, Vec<super::runner::TurnStall>>>,
    pub(super) task_keys: std::hash::RandomState,
    settings: ComputerUseSettingsStore,
    scratch_root: PathBuf,
    pub(super) host: Mutex<DesktopHostConfig>,
    runtime: Mutex<Option<RuntimeLinks>>,
    approval_override: Mutex<Option<ApprovalBridge>>,
    lock_state: Mutex<Option<ActiveDesktopLock>>,
    retiring: std::sync::atomic::AtomicBool,
    // Outlives an abandoned RPC until its blocking worker has released any
    // held input. A new lock must not race the previous owner's cleanup.
    input_worker: Arc<tokio::sync::Mutex<()>>,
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
    call_deadline: tokio::time::Instant,
    // Per primitive, not per lock. Set at the backend boundary; a failure
    // afterwards can be partial even if the batch returned no outcomes.
    input_attempted: Arc<std::sync::atomic::AtomicBool>,
    inner: Arc<DesktopInner>,
    lock_id: u64,
    chat_id: String,
    session_label: String,
    backend: Arc<dyn DesktopBackend>,
    policy: AccessPolicy,
    cancel: CancellationToken,
    async_cancel: tokio_util::sync::CancellationToken,
}

/// Dropping an RPC must also revoke the token held by any detached blocking job.
pub(super) struct PendingCall<'a>(pub(super) Option<&'a DesktopGuard>);

impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        if let Some(guard) = self.0 {
            guard
                .inner
                .release_lock_by_id(guard.lock_id, ReleaseReason::TurnInterrupted, false);
        }
    }
}

fn stale_window() -> DesktopError {
    DesktopError::InvalidArgument {
        detail: "No verified window binding, or target changed. Call desktop_windows(action=\"open_app\") or desktop_inspect_ui to re-bind and observe the stabilized window, or switch interaction path (ax_press / hotkey).".into(),
    }
}

/// Poll interval (ms) when retrying transient surface readiness errors during cold-start `open_app`.
const OPEN_APP_SURFACE_RETRY_INTERVAL_MS: u64 = 150;

fn is_transient_open_app_surface_error(err: &DesktopToolError) -> bool {
    let msg = err.to_string();
    let code = super::runner::refusal_code(&msg);
    if code.starts_with("decision.") || code == "access.denied" {
        return false;
    }
    code == "surface.unverified"
        || code == "window.unbound"
        || msg.to_ascii_lowercase().contains("not found")
}

fn unauthorized() -> DesktopToolError {
    DesktopToolError::ToolFailed(
        "Desktop tools require a live, authorized local interactive run in the correct mode."
            .into(),
    )
}

fn failed(err: DesktopError) -> DesktopToolError {
    DesktopToolError::ToolFailed(err.to_string())
}

fn same_window(a: &WindowInfo, b: &WindowInfo) -> bool {
    a.pid != 0
        && a.pid == b.pid
        && a.window_id != 0
        && a.window_id == b.window_id
        && a.bundle_id.as_deref().is_some_and(|id| {
            !id.is_empty()
                && b.bundle_id
                    .as_deref()
                    .is_some_and(|other| other.eq_ignore_ascii_case(id))
        })
        && cypher_desktop_control::system::bounds_consistent(a.bounds, b.bounds)
        && (0..=10).contains(&a.layer)
        && a.layer == b.layer
        && a.is_on_screen == b.is_on_screen
        && a.display_id == b.display_id
        && a.backing_scale == b.backing_scale
}

fn verify_window(
    backend: &dyn DesktopBackend,
    policy: &AccessPolicy,
    expected: &WindowInfo,
) -> Result<WindowInfo, DesktopError> {
    let live = backend.resolve_window(expected.window_id, policy)?;
    policy.check_window(&live)?;
    if !same_window(expected, &live)
        || expected
            .surface
            .as_ref()
            .is_some_and(|s| backend.process_epoch(expected.pid) != Some(s.epoch))
    {
        return Err(stale_window());
    }
    Ok(live)
}

fn verify_step(
    backend: &dyn DesktopBackend,
    policy: &AccessPolicy,
    win: &WindowInfo,
    mode: FocusMode,
    action: &DesktopAction,
    cancel: &CancellationToken,
) -> Result<(), DesktopError> {
    let mut live = verify_window(backend, policy, win)?;
    if win.surface.is_some() {
        live.surface = backend.resolve_surface(&live, policy, cancel)?;
        if !surface::same_surface(win, &live) {
            return Err(stale_window());
        }
    }
    if !live.is_on_screen {
        return Err(stale_window());
    }
    if mode == FocusMode::Foreground {
        let pid = backend.frontmost_pid()?.ok_or_else(stale_window)?;
        let app = backend.app_identity_for_pid(pid)?;
        policy.check_target(pid, app.as_ref().and_then(|a| a.bundle_id.as_deref()))?;
        if pid != win.pid
            || match live.surface {
                Some(s) => s.focused_id != win.window_id,
                None => !backend
                    .list_windows(policy)?
                    .iter()
                    .any(|w| same_window(win, w) && w.is_focused),
            }
        {
            return Err(DesktopError::InvalidArgument {
                detail: "Foreground target is not focused; explicitly focus it first".into(),
            });
        }
    }
    let point = |x, y| {
        if !win.bounds.contains_point(Point::new(x, y)) {
            return Err(DesktopError::InvalidArgument {
                detail: "Pointer outside bound window; refresh the window observation".into(),
            });
        }
        if mode == FocusMode::Foreground {
            let hit = backend.hit_test(x, y, policy)?;
            if let Some(pid) = hit.pid {
                policy.check_target(pid, hit.bundle_id.as_deref())?;
            }
            if !hit.allowed
                || hit.window_id != Some(win.window_id)
                || hit.pid != Some(win.pid)
                || hit.bundle_id != win.bundle_id
            {
                return Err(DesktopError::InvalidArgument {
                    detail: "Foreground hit is obscured or changed; no input sent".into(),
                });
            }
        }
        Ok(())
    };
    match action {
        DesktopAction::Click { x, y, .. }
        | DesktopAction::MoveMouse { x, y }
        | DesktopAction::Scroll { x, y, .. } => point(*x, *y)?,
        DesktopAction::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            ..
        } => {
            point(*from_x, *from_y)?;
            point(*to_x, *to_y)?;
        }
        _ => {}
    }
    if mode == FocusMode::Background
        && matches!(
            action,
            DesktopAction::Click { .. } | DesktopAction::Drag { .. }
        )
        && cypher_desktop_control::is_chromium_family_bundle_id(win.bundle_id.as_deref())
    {
        return Err(DesktopError::InvalidArgument { detail: "Unreliable background first-mouse; use AX or explicitly focus and request foreground mode".into() });
    }
    Ok(())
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
    pub(super) fn awaiting_observation(&self) -> Option<AwaitingObservation> {
        lock(&self.inner.lock_state)
            .as_ref()
            .filter(|a| a.lock_id == self.lock_id)
            .and_then(|a| a.awaiting_observation)
    }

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
    pub fn update_hud(&self, action: impl Into<String>, target_app: Option<String>) {
        self.update_hud_mode(HudMode::Background, action, target_app);
    }

    /// Update the floating click-through HUD with an explicit semantic [`HudMode`]
    /// (`Background`, `SystemInput`, or `Waiting`) and optional target app name.
    pub fn update_hud_mode(
        &self,
        mode: HudMode,
        action: impl Into<String>,
        target_app: Option<String>,
    ) {
        if self.is_cancelled() {
            return;
        }
        let still_owner = lock(&self.inner.lock_state)
            .as_ref()
            .is_some_and(|active| active.lock_id == self.lock_id);
        if !still_owner {
            return;
        }
        let hud = HudState::action(self.session_label.clone(), mode, action, target_app);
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
                turn_stops: Mutex::new(HashMap::new()),
                stalls: Mutex::new(HashMap::new()),
                task_keys: std::hash::RandomState::new(),
                settings: ComputerUseSettingsStore::new(data_dir),
                scratch_root,
                host: Mutex::new(host),
                runtime: Mutex::new(None),
                approval_override: Mutex::new(None),
                lock_state: Mutex::new(None),
                retiring: std::sync::atomic::AtomicBool::new(false),
                input_worker: Arc::new(tokio::sync::Mutex::new(())),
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
        let changed = {
            let previous = lock(&self.inner.host);
            previous.host_pid != host.host_pid
                || !Arc::ptr_eq(&previous.backend, &host.backend)
                || !host.local_desktop_mode
        };
        *lock(&self.inner.host) = host;
        if changed {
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
        let weak_default_model = Arc::downgrade(&self.inner);
        sessions.set_desktop_default_model_hook(Arc::new(move || {
            weak_default_model
                .upgrade()
                .and_then(|inner| inner.settings.load().ok())
                .and_then(|s| s.default_model)
                .and_then(|m| m.normalized())
        }));
        let weak_config_changed = Arc::downgrade(&self.inner);
        sessions.set_desktop_config_changed_hook(Arc::new(move |chat_id| {
            if let Some(inner) = weak_config_changed.upgrade() {
                inner.release_lock(Some(chat_id), ReleaseReason::SettingsDisabled, false);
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

    /// Persist device-local Computer Use settings. Disabling Computer Use or changing
    /// blocked apps / default execution model immediately aborts and releases any active
    /// desktop lock. Toggling `background_only` or `show_cursor` alone takes effect on
    /// the next desktop tool call without unnecessarily killing active runs.
    pub fn set_settings(
        &self,
        settings: &ComputerUseSettings,
    ) -> Result<ComputerUseSettings, EngineError> {
        let previous = self.inner.settings.load()?;
        let saved = self.inner.settings.save(settings)?;
        let structural_change = !saved.enabled
            || previous.enabled != saved.enabled
            || previous.blocked_bundle_ids != saved.blocked_bundle_ids
            || previous.default_model != saved.default_model;
        if structural_change {
            self.inner
                .release_lock(None, ReleaseReason::SettingsDisabled, false);
        } else if saved.show_cursor == Some(false)
            && let Some(active) = lock(&self.inner.lock_state).as_ref()
        {
            let _ = active.backend.hide_overlay();
        }
        Ok(saved)
    }

    /// Query platform eligibility, macOS TCC permission states, and active lock holder.
    pub fn status(&self) -> ComputerUseStatus {
        let host = lock(&self.inner.host).clone();
        let (enabled, default_model, background_only, show_cursor, settings_error) =
            match self.inner.settings.load() {
                Ok(s) => (
                    s.enabled,
                    s.default_model,
                    s.background_only,
                    s.show_cursor,
                    None,
                ),
                Err(err) => (
                    false,
                    None,
                    None,
                    None,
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
            default_model,
            background_only,
            show_cursor,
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

    /// Trigger the native macOS TCC authorization prompt for `pane` on the local desktop host
    /// without directly launching System Settings, reporting whether a native prompt appeared
    /// or System Settings confirmation is needed.
    pub fn request_tcc_permission(
        &self,
        pane: ComputerUseSystemSettingsPane,
    ) -> Result<TccPermissionRequestOutcome, EngineError> {
        let host = lock(&self.inner.host).clone();
        if !host.local_desktop_mode {
            return Err(EngineError::Other(
                "Computer Use permissions can only be requested on a local desktop host.".into(),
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
            .request_tcc_permission(native_pane)
            .map_err(|err| EngineError::Other(err.to_string()))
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

    /// Bring the target application window of an active permission-prompt pause to the front
    /// for the local user (`Show <App>` button) WITHOUT dismissing or resolving the pause wait.
    pub fn present_paused_window(
        &self,
        chat_id: &str,
        request_id: &str,
    ) -> Result<bool, EngineError> {
        let (backend, policy, _) = self
            .inner
            .resolve_eligible_context()
            .map_err(|err| EngineError::Other(err.to_string()))?;
        if !request_id.starts_with(cypher_proto::CU_RESUME_PREFIX) {
            return Ok(false);
        }
        let pause = {
            let slot = lock(&self.inner.lock_state);
            slot.as_ref()
                .filter(|active| active.chat_id == chat_id && !active.cancel.is_cancelled())
                .and_then(|active| active.active_pause.clone())
                .filter(|pause| pause.request_id == request_id)
        };
        let Some(pause) = pause else {
            return Ok(false);
        };
        let key = ApprovalKey::for_window(pause.pid, &pause.app_name, pause.bundle_id.as_deref());
        if !self.inner.is_approved(chat_id, &key) {
            return Ok(false);
        }
        policy
            .check_target(pause.pid, pause.bundle_id.as_deref())
            .map_err(|err| EngineError::Other(err.to_string()))?;
        let window_id = if pause.window_id != 0 {
            Some(pause.window_id)
        } else if pause.root_id != 0 {
            Some(pause.root_id)
        } else {
            None
        };
        backend
            .present_window_for_user(pause.pid, window_id, &policy)
            .map_err(|err| EngineError::Other(err.to_string()))?;
        Ok(true)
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

    /// Hide the virtual cursor / click-ripple overlay if `chat_id` currently holds the desktop lock
    /// (never hides the safety HUD).
    pub fn hide_overlay_for_chat(&self, chat_id: &str) {
        if let Some(active) = lock(&self.inner.lock_state)
            .as_ref()
            .filter(|a| a.chat_id == chat_id)
        {
            let _ = active.backend.hide_overlay();
        }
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
            if self.inner.input_worker.try_lock().is_err()
                || self
                    .inner
                    .retiring
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(DesktopToolError::ToolFailed(
                    "Desktop control is stopping".into(),
                ));
            }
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
                    run: None,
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
                    bound: None,
                    decision: None,
                    active_pause: None,
                    image_generation: None,
                    #[cfg(target_os = "macos")]
                    browser: None,
                    awaiting_observation: None,
                    serial: Arc::new(tokio::sync::Mutex::new(())),
                    last_screenshot: None,
                    visual: None,
                    system_target: None,
                    yielded: false,
                    scratch_dir,
                    next_screenshot_seq: 1,
                    rt_handle: tokio::runtime::Handle::try_current().ok(),
                });
                (lock_id, cancel, async_cancel, true, session_label)
            }
        };

        if newly_acquired {
            // Show the floating click-through HUD.
            let hud = HudState::action(
                guard_label.clone(),
                HudMode::Background,
                "Controlling desktop (background)",
                None,
            );
            if let Err(err) = backend.show_hud(&hud) {
                tracing::debug!(chat = %chat_id, error = %err, "initial desktop HUD show failed");
            }

            // Start physical Esc monitor if Accessibility is granted.
            self.inner
                .try_attach_esc_monitor(lock_id, chat_id, &backend, &cancel, &async_cancel);

            // Spawn the 60s idle expiry watchdog on the active Tokio runtime.
            self.inner.spawn_idle_watchdog(lock_id);
        }

        Ok(DesktopGuard {
            call_deadline: tokio::time::Instant::now() + surface::CALL_BUDGET,
            input_attempted: Arc::default(),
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
        self.dispatch_tool(chat_id, tool, args, tool_call_id, None)
            .await
    }

    pub(crate) async fn execute_rpc_tool(
        &self,
        chat_id: &str,
        tool: &str,
        args: Value,
        call_id: Option<String>,
        grant: Option<&str>,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        self.inner.ensure_session_computer_use_enabled(chat_id)?;
        let grant = grant.filter(|g| !g.is_empty()).ok_or_else(unauthorized)?;
        self.verify_rpc(chat_id, tool, grant)?;
        self.dispatch_tool(chat_id, tool, args, call_id, Some(grant))
            .await
    }

    fn verify_rpc(
        &self,
        chat_id: &str,
        tool: &str,
        grant: &str,
    ) -> Result<String, DesktopToolError> {
        use cypher_harness::DesktopControlMode as Mode;
        let (sessions, _) = self.inner.runtime_links().ok_or_else(unauthorized)?;
        let (run, mode, root) = sessions
            .desktop_principal(chat_id)
            .ok_or_else(unauthorized)?;
        let primitive = cypher_proto::COMPUTER_USE_TOOLS.contains(&tool);
        let allowed = match mode {
            Mode::Direct => primitive && root.expose_to_driver() == grant,
            Mode::DelegatedRun if tool == cypher_proto::DESKTOP_RUN_TOOL => {
                root.expose_to_driver() == grant
            }
            Mode::DelegatedRun if primitive => {
                let tracker = lock(&self.inner.active_subruns)
                    .get(chat_id)
                    .cloned()
                    .ok_or_else(unauthorized)?;
                let active = lock(&tracker);
                active.grant.expose_to_driver() == grant
                    && !active.force_stop.is_cancelled()
                    && !active.lock_cancel.is_cancelled()
                    && active.parent_run.as_deref() == Some(&run)
            }
            _ => false,
        };
        allowed.then_some(run).ok_or_else(unauthorized)
    }

    pub(super) fn bind_principal(
        &self,
        guard: &DesktopGuard,
        tool: &str,
        grant: Option<&str>,
    ) -> Result<Option<String>, DesktopToolError> {
        let Some(grant) = grant else {
            return Ok(None);
        };
        let run = self.verify_rpc(guard.chat_id(), tool, grant)?;
        let mut slot = lock(&self.inner.lock_state);
        let active = slot
            .as_mut()
            .filter(|a| a.lock_id == guard.lock_id)
            .ok_or_else(unauthorized)?;
        if active.run.as_ref().is_some_and(|id| id != &run) {
            return Err(unauthorized());
        }
        active.run = Some(run.clone());
        let mut approvals = lock(&self.inner.approvals);
        let set = approvals.entry(guard.chat_id.clone()).or_default();
        if set.run.as_ref() != Some(&run) {
            // Persist session-scoped app/display approvals across user turns within
            // this chat_id; only clear per-run non-activating open hints.
            set.run = Some(run.clone());
            set.background_requested.clear();
        }
        Ok(Some(run))
    }

    async fn dispatch_tool(
        &self,
        chat_id: &str,
        tool: &str,
        args: Value,
        tool_call_id: Option<String>,
        grant: Option<&str>,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        let started = tokio::time::Instant::now();
        // Hard eligibility gate first (headless / unsupported OS / disabled in Settings).
        self.ensure_eligible()?;
        // Per-session `ChatConfig.computer_use.enabled == false` refusal.
        self.inner.ensure_session_computer_use_enabled(chat_id)?;

        // Even a new actor, target, tool mode or idle lock must not re-arm
        // a stopped user decision. Avoid allocating a fresh HUD/Esc monitor.
        let run = grant
            .map(|token| self.verify_rpc(chat_id, tool, token))
            .transpose()?;
        if let Some((stopped_run, code)) = lock(&self.inner.turn_stops).get(chat_id).cloned()
            && stopped_run == run
        {
            return Ok(super::runner::blocked_reply(code));
        }
        let args = if args.is_null() {
            serde_json::json!({})
        } else {
            args
        };
        if tool == cypher_proto::DESKTOP_RUN_TOOL {
            let parsed = parse_run_args(args)
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
            if parsed.browser_url.is_some() && self.inner.is_read_only_session(chat_id) {
                return Err(DesktopToolError::ToolFailed(
                    "Isolated Chrome blocked in read-only mode.".into(),
                ));
            }
            return self
                .run_delegated(chat_id, parsed, tool_call_id, grant)
                .await;
        }

        // A browser request must never fall through to a real window,
        // display capture or native input, even after teardown.
        let browser_request = args.get("target").is_some()
            || args.get("url").is_some()
            || args.get("browserUrl").is_some()
            || ["expectedGeneration", "expected_generation"]
                .iter()
                .any(|k| args[*k].as_u64().is_some_and(|n| n >= (1 << 52)))
            || args["action"]
                .as_str()
                .is_some_and(|s| s.ends_with("_browser"));
        // Reject write requests before allocating the lock, HUD or Esc listener.
        if self.inner.is_read_only_session(chat_id)
            && (browser_request
                || tool == "desktop_act"
                || (tool == "desktop_windows"
                    && !matches!(parse_windows_args(args.clone()), Ok(WindowsAction::List))))
        {
            return Err(DesktopToolError::ToolFailed(
                "Desktop interaction blocked in read-only mode.".into(),
            ));
        }
        // Invalid direct requests never allocate a lock. A delegated run
        // already owns one: charge even a malformed action against its step
        // budget and track the refusal after verifying the run principal.
        let act = (tool == "desktop_act").then(|| {
            parse_act_args(args.clone()).and_then(|parsed| {
                validate_batch(&parsed.actions)?;
                Ok(parsed)
            })
        });
        if let Some(Err(err)) = &act
            && !self.inner.has_active_subrun(chat_id)
        {
            return Err(DesktopToolError::ToolFailed(err.to_string()));
        }
        let actionable = (browser_request
            && args["action"] != "observe_browser"
            && args["action"] != "close_browser")
            || act.as_ref().is_some_and(|parsed| match parsed {
                Err(_) => true,
                Ok(p) => p.actions.iter().any(|action| {
                    !matches!(
                        action,
                        DesktopAction::Wait { .. } | DesktopAction::MoveMouse { .. }
                    )
                }),
            });
        // Serialize only primitives: delegated runs call these re-entrantly.
        let mut guard = self.acquire_guard(chat_id)?;
        let outer = lock(&self.inner.active_subruns).get(chat_id).cloned();
        guard.call_deadline = outer
            .as_ref()
            .and_then(|t| lock(t).deadline)
            .map_or(started + surface::CALL_BUDGET, |d| {
                d.min(started + surface::CALL_BUDGET)
            });
        let serial = lock(&self.inner.lock_state)
            .as_ref()
            .filter(|a| a.lock_id == guard.lock_id)
            .map(|a| a.serial.clone())
            .ok_or_else(|| failed(stale_window()))?;
        let _owner = serial.try_lock().map_err(|_| DesktopToolError::ToolFailed(
            "Another observation or action is in progress; wait for its result and use fresh refs.".into()))?;
        guard.ensure_not_cancelled()?;
        let mut pending = PendingCall(Some(&guard));
        self.bind_principal(&guard, tool, grant)?;
        if let Err(e) = self.check_turn_stop(&guard) {
            pending.0 = None;
            return Err(e);
        }
        // Keep the exact tracker across the await: a late result cannot affect
        // a newer run on this chat. Inspections and waits are not progress.
        let tracker = lock(&self.inner.active_subruns).get(chat_id).cloned();
        let window = tracker.as_ref().and_then(|_| {
            lock(&self.inner.lock_state)
                .as_ref()?
                .bound
                .as_ref()
                .map(|w| (w.pid, w.window_id))
        });
        let (session_background_only, session_show_cursor) =
            self.inner.effective_session_options(chat_id);
        let background_only =
            session_background_only || tracker.as_ref().is_some_and(|t| lock(t).background_only);
        if !session_show_cursor {
            let _ = guard.backend.hide_overlay();
        }
        let deadline = guard.call_deadline;
        let previous = self.bound(&guard);
        let mut entered = false;
        let mut result = async {
        // If this call originates from an active `desktop_run` sub-runner, enforce its
        // step cap (`maxSteps`) and append a privacy-safe action summary.
        if cypher_proto::COMPUTER_USE_TOOLS.contains(&tool) {
            let _ = self.inner.begin_subrun_step(chat_id, tool, &args)?;
        }
        // Check the existing document before *any* switch (including a
        // browser request). A permission prompt outranks automatic handoff
        // detection; no action from this primitive will survive the pause.
        if let Some(old) = &previous
            && let Some(reply) = self.reconcile(&guard,old,"not_sent").await? {
            return Ok(reply);
        }
        // A failed switch (including a rejected mode or invalid argument)
        // must never leave the old document armed for the next desktop_act.
        let switching = tool == "desktop_windows" &&
            !matches!(parse_windows_args(args.clone()), Ok(WindowsAction::List));
        if switching && !browser_request {
            self.inner.bind(&guard,None,true)?;
        }
        let is_read_only = self.inner.is_read_only_session(chat_id);
        if tool == "desktop_act" {
            self.check_handoff(&guard).await?;
        }

        if let Some(tracker) = &tracker {
            let st = lock(tracker);
            if st.browser_url.is_some() != browser_request
                || (args["action"] == "open_browser" && args["url"].as_str() != st.browser_url.as_deref())
            {
                return Err(DesktopToolError::ToolFailed(
                    "Desktop run target mismatch. Only the selected browserUrl or native mode is authorized.".into()));
            }
        }
        if browser_request {
            #[cfg(target_os = "macos")]
            return self.run_browser(&guard, tool, args, tool_call_id, grant).await;
            #[cfg(not(target_os = "macos"))]
            return Err(DesktopToolError::Ineligible("Isolated Chrome requires macOS.".into()));
        }
        entered = true;
        #[cfg(target_os = "macos")]
        if lock(&self.inner.lock_state).as_ref().is_some_and(|s| s.browser.is_some()) {
            return Err(DesktopToolError::ToolFailed("Isolated Chrome is active. Use target=isolated_browser or observe_browser; no native access until close_browser.".into()));
        }

        match tool {
            "desktop_windows" => {
                let action = parse_windows_args(args)
                    .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                if background_only && matches!(action, WindowsAction::Focus { .. } | WindowsAction::OpenApp {activate:true,..}) {
                    return Err(DesktopToolError::ToolFailed("This run forbids activation.".into()));
                }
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
                self.run_windows(&guard, action, tool_call_id).await
            }
            "desktop_inspect_ui" => {
                let parsed = parse_inspect_ui_args(args)
                    .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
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
                self.run_screenshot(&guard, request, tool_call_id).await
            }
            "desktop_act" => {
                if is_read_only {
                    return Err(DesktopToolError::ToolFailed(
                        "desktop_act is blocked in read-only mode. Switch the session permission level to Edit project (workspace-write) or Full access (danger-full-access) to perform desktop actions.".into(),
                    ));
                }
                let mut parsed = act.expect("desktop_act parsed before locking").map_err(failed)?;
                if background_only {
                    if parsed.focus_mode == FocusMode::Foreground {
                        return Err(DesktopToolError::ToolFailed("Background-only run; no input sent.".into()));
                    }
                    parsed.automatic = false;
                }
                self.run_act(&guard, parsed, tool_call_id, grant).await
            }
            other => Err(DesktopToolError::ToolFailed(format!(
                "unknown desktop tool '{other}'"
            ))),
        }
        }.await;
        let dispatch = if !guard
            .input_attempted
            .load(std::sync::atomic::Ordering::Acquire)
        {
            "not_sent"
        } else if result.as_ref().is_ok_and(|r| !r.is_error) {
            "dispatched_unverified"
        } else {
            "possibly_partial"
        };
        if entered && !browser_request && !guard.is_cancelled() {
            let preserve_recoverable = result.as_ref().is_ok_and(|r| {
                !r.is_error
                    && serde_json::from_str::<Value>(&r.text).is_ok_and(|v| {
                        matches!(
                            v["status"].as_str(),
                            Some("not_sent_reobserve" | "user_active")
                        )
                    })
            });
            let current = self.bound(&guard).or_else(|| {
                if tool == "desktop_act" {
                    previous.clone()
                } else {
                    None
                }
            });
            if let Some(win) = current
                && win.surface.is_some()
            {
                match self.reconcile(&guard, &win, dispatch).await {
                    Ok(Some(reply)) if !preserve_recoverable => result = Ok(reply),
                    Err(err) => result = Err(err),
                    Ok(_) => {}
                }
            }
        }
        let decision = lock(&self.inner.lock_state)
            .as_mut()
            .filter(|s| s.lock_id == guard.lock_id)
            .and_then(|s| s.decision.take());
        if let Some(blocked) = decision {
            result = self
                .handoff(&guard, tool, grant, blocked, deadline, dispatch)
                .await;
            if let Err(err) = &result {
                let code = super::runner::refusal_code(&err.to_string());
                let release_reason = match code {
                    "decision.stopped" => ReleaseReason::StopRequested,
                    "decision.timeout" => ReleaseReason::DecisionTimeout,
                    "decision.escape" => ReleaseReason::PhysicalEscape,
                    "decision.cancelled"
                        if surface::is_physical_escape_reason(
                            guard.cancel_token().reason().as_deref(),
                        ) =>
                    {
                        ReleaseReason::PhysicalEscape
                    }
                    "decision.cancelled" => ReleaseReason::TurnInterrupted,
                    _ => ReleaseReason::DecisionBlocked,
                };
                if let Some(tracker) = &tracker {
                    let mut st = lock(tracker);
                    st.checkpoint_stop = Some((code, dispatch));
                    st.abort_reason = Some(format!(
                        "[{code}] {}",
                        surface::checkpoint_stop_detail(code)
                    ));
                    st.force_stop.cancel();
                }
                self.inner
                    .release_lock_by_id(guard.lock_id, release_reason, false);
                result = Err(DesktopToolError::ToolFailed(format!(
                    "{err} Prior dispatch: {dispatch}."
                )));
            }
        }
        pending.0 = None;
        if result.is_ok() {
            guard.ensure_not_cancelled()?;
        }
        if let Some(tracker) = tracker {
            lock(&tracker).record_result(actionable, window, &result);
        }
        result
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
        lock(&self.inner.turn_stops).clear();
        lock(&self.inner.stalls).clear();
        if let Some(links) = lock(&self.inner.runtime).take() {
            links.sessions.clear_desktop_release_hook();
            links.sessions.clear_desktop_active_hook();
            links.sessions.clear_desktop_default_model_hook();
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
                guard.update_hud("Checking open windows", None);
                let mut windows = self.list_windows_filtered(guard).await?;
                if let Some(active) = lock(&self.inner.lock_state)
                    .as_mut()
                    .filter(|a| a.lock_id == guard.lock_id())
                {
                    active.clear_awaiting_if_closed(&windows);
                }
                // Never AX-probe apps merely because they are visible.
                for win in &mut windows {
                    if lock(&self.inner.approvals)
                        .get(guard.chat_id())
                        .is_some_and(|s| {
                            s.approved.contains_key(&ApprovalKey::window(win))
                                || s.epochs.contains_key(&ApprovalKey::window(win))
                        })
                    {
                        if let Ok(actual) = self.probe_surface(guard, win).await {
                            win.surface = actual.surface;
                            if win.surface.is_some() {
                                win.is_focused =
                                    actual.window_id == win.window_id && actual.is_focused;
                            }
                        } else {
                            win.is_focused = false;
                        }
                    }
                }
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
                self.inner.ensure_esc_monitor_for_accessibility(guard)?;
                let win = self.require_window(guard, window_id).await?;
                guard.update_hud(
                    format!("Switching to {}", win.app_name),
                    Some(win.app_name.clone()),
                );
                let scope = self
                    .ensure_app_approved(
                        guard,
                        win.pid,
                        &win.app_name,
                        win.bundle_id.as_deref(),
                        "focus window",
                        "desktop_windows",
                        tool_call_id,
                    )
                    .await?;
                guard.ensure_not_cancelled()?;
                let win = self.select_surface(guard, &win).await?;
                if scope == AppScope::Background {
                    return Err(DesktopToolError::ToolFailed(
                        "Background-only approval forbids activation.".into(),
                    ));
                }
                let window_id = win.window_id;
                let act_start = std::time::Instant::now();
                let backend = Arc::clone(guard.backend());
                let policy = guard.policy().clone();
                let expected = win.clone();
                let cancel = guard.cancel.clone();
                let focused = tokio::task::spawn_blocking(move || {
                    verify_window(backend.as_ref(), &policy, &expected)?;
                    approved_operation(&cancel, Some(&expected), None, || {
                        backend.focus_window(window_id, &policy)
                    })
                })
                .await
                .map_err(|err| {
                    DesktopToolError::ToolFailed(format!("desktop focus task failed: {err}"))
                })?
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
                let act_ms = elapsed_ms(act_start);

                // Defense-in-depth verification on returned window.
                guard
                    .policy()
                    .check_window(&focused)
                    .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;

                if !same_window(&win, &focused) || !focused.is_focused {
                    return Err(failed(stale_window()));
                }
                let mut focused = self.select_surface(guard, &focused).await?;
                if !surface::same_surface(&win, &focused)
                    || focused
                        .surface
                        .as_ref()
                        .is_some_and(|s| s.focused_id != window_id)
                {
                    return Err(failed(stale_window()));
                }
                focused.is_focused = true;
                self.inner.bind(guard, Some(&focused), true)?;
                self.inner.clear_system_target(guard);
                guard.update_hud(
                    format!("Controlling {}", focused.app_name),
                    Some(focused.app_name.clone()),
                );

                let should_observe = observe.unwrap_or_else(|| {
                    self.inner.has_active_subrun(guard.chat_id())
                        || focused
                            .surface
                            .as_ref()
                            .is_some_and(|s| s.kind != cypher_desktop_control::SurfaceKind::Window)
                });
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
                prohibit_activation,
                wait_ms,
                observe,
            } => {
                self.run_open_app(
                    guard,
                    app_name,
                    bundle_id,
                    activate,
                    prohibit_activation,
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
        prohibit_activation: bool,
        wait_ms: u64,
        observe: Option<bool>,
        tool_call_id: Option<String>,
        call_start: std::time::Instant,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        guard.ensure_not_cancelled()?;

        self.inner.ensure_esc_monitor_for_accessibility(guard)?;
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

        if resolved.bundle_id.as_deref().is_none_or(str::is_empty)
            || bundle_id.as_deref().is_some_and(|id| {
                !resolved
                    .bundle_id
                    .as_deref()
                    .is_some_and(|b| b.eq_ignore_ascii_case(id))
            })
        {
            return Err(failed(stale_window()));
        }
        // Gate 4: per-session app approval BEFORE launching or activating.
        let scope = self
            .ensure_app_approved(
                guard,
                resolved.pid.unwrap_or(0),
                &resolved.app_name,
                resolved.bundle_id.as_deref(),
                "open application",
                "desktop_windows",
                tool_call_id,
            )
            .await?;
        if activate && scope == AppScope::Background {
            return Err(DesktopToolError::ToolFailed(
                "Background-only approval forbids activation.".into(),
            ));
        }
        guard.ensure_not_cancelled()?;

        guard.update_hud(
            format!("Opening {}", resolved.app_name),
            Some(resolved.app_name.clone()),
        );
        if activate && let Some(pid) = resolved.pid {
            for win in self
                .list_windows_filtered(guard)
                .await?
                .iter()
                .filter(|w| w.pid == pid && w.bundle_id == resolved.bundle_id)
            {
                self.select_surface(guard, win).await?;
            }
        }

        let effective_query = AppTargetQuery {
            app_name: Some(resolved.app_name.clone()),
            bundle_id: resolved.bundle_id.clone().or(bundle_id),
        };
        let act_start = std::time::Instant::now();
        let backend = Arc::clone(guard.backend());
        let policy = guard.policy().clone();
        let mut launch = resolved.clone();
        let cancel = guard.cancel.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let current = backend.resolve_app(&effective_query)?;
            let adopted_during_approval = launch.pid.is_none()
                && current.pid.is_some_and(|pid| pid != 0)
                && current.bundle_id == launch.bundle_id
                && current.bundle_path == launch.bundle_path;
            if adopted_during_approval {
                if let Some(pid) = current.pid {
                    policy.check_target(pid, current.bundle_id.as_deref())?;
                }
                launch = current;
            } else if current.pid != launch.pid
                || current.bundle_id != launch.bundle_id
                || current.bundle_path != launch.bundle_path
            {
                return Err(stale_window());
            }
            approved_operation(&cancel, None, Some(&launch), || {
                backend.open_app_with_options(&effective_query, activate, &policy)
            })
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

        if outcome.pid.is_none_or(|pid| pid == 0)
            || resolved.pid.is_some_and(|pid| Some(pid) != outcome.pid)
            || outcome.bundle_id != resolved.bundle_id
            || (activate && !outcome.activated)
        {
            return Err(failed(stale_window()));
        }
        // A cold-launch approval covers only the process that actually started,
        // not every process with that bundle ID for the rest of the session.
        let pid = outcome.pid.unwrap();
        let key = ApprovalKey::for_window(pid, &outcome.app_name, outcome.bundle_id.as_deref());
        let scope = if scope == AppScope::System(None) {
            let app = guard
                .backend
                .app_identity_for_pid(pid)
                .map_err(failed)?
                .ok_or_else(|| failed(stale_window()))?;
            if app.pid != Some(pid)
                || app.bundle_id != resolved.bundle_id
                || resolved.bundle_path.is_none()
                || app.bundle_path != resolved.bundle_path
            {
                return Err(failed(stale_window()));
            }
            AppScope::System(Some(
                guard
                    .backend
                    .process_epoch(pid)
                    .ok_or_else(|| failed(stale_window()))?,
            ))
        } else {
            scope
        };
        guard.ensure_not_cancelled()?;
        {
            let slot = lock(&self.inner.lock_state);
            if !slot
                .as_ref()
                .is_some_and(|a| a.lock_id == guard.lock_id && !a.cancel.is_cancelled())
            {
                drop(slot);
                guard.ensure_not_cancelled()?;
                return Err(failed(stale_window()));
            }
            let mut approvals = lock(&self.inner.approvals);
            let set = approvals.entry(guard.chat_id().into()).or_default();
            if resolved.pid.is_none() {
                set.approved.insert(key.clone(), scope);
            }
            if prohibit_activation {
                set.background_requested.insert(key);
            }
        }

        // Wait briefly (bounded, immediately cancellable by Esc) for a visible window to appear.
        let settle_start = std::time::Instant::now();
        let deadline = settle_start + Duration::from_millis(wait_ms);
        let (matched_window, all_app_windows, window_status, effective_activated) = loop {
            guard.ensure_not_cancelled()?;
            let windows = self.list_windows_filtered(guard).await?;
            let candidates = windows
                .into_iter()
                .filter(|w| matches_opened_app(w, &outcome))
                .collect::<Vec<_>>();
            if !candidates.is_empty() {
                // Report honest activation state (cold launch or reopen may naturally
                // activate on macOS; bind normally instead of erroring out).
                let activated_now = outcome.activated
                    || candidates.iter().any(|w| w.is_focused)
                    || guard.backend.frontmost_pid().ok().flatten() == Some(pid);
                // Resolve surfaces in Z-order; collapse verified same-root sheets/dialogs
                // and skip non-blocking popovers attached to a listed root window.
                let mut surfaces: Vec<WindowInfo> = Vec::new();
                let mut transient_surface_err = false;
                for candidate in &candidates {
                    let win = match self.select_surface(guard, candidate).await {
                        Ok(win) => win,
                        Err(err) => {
                            if outcome.launched
                                && std::time::Instant::now() < deadline
                                && is_transient_open_app_surface_error(&err)
                            {
                                transient_surface_err = true;
                                break;
                            }
                            return Err(err);
                        }
                    };
                    if win.surface.as_ref().is_some_and(|s| {
                        s.kind == cypher_desktop_control::SurfaceKind::Popover
                            && !s.blocking
                            && candidates.iter().any(|w| w.window_id == s.root_id)
                    }) {
                        continue;
                    }
                    if !surfaces
                        .iter()
                        .any(|existing| existing.window_id == win.window_id)
                    {
                        surfaces.push(win);
                    }
                }
                if transient_surface_err {
                    let now = std::time::Instant::now();
                    let sleep_dur = Duration::from_millis(OPEN_APP_SURFACE_RETRY_INTERVAL_MS)
                        .min(deadline.saturating_duration_since(now));
                    if !sleep_dur.is_zero() {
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
                    continue;
                }
                if surfaces.is_empty() {
                    break (None, candidates, "no_visible_window", activated_now);
                }
                // Pick preferred window automatically even when the app has multiple windows:
                // 1) backend-reported preferred_window_id (matching window_id or root_id)
                // 2) focused window
                // 3) first window listed in backend visible_window_ids
                // 4) frontmost candidate in Z-order
                let preferred = outcome
                    .preferred_window_id
                    .and_then(|pref| {
                        surfaces.iter().position(|w| {
                            w.window_id == pref
                                || w.surface.as_ref().is_some_and(|s| s.root_id == pref)
                        })
                    })
                    .or_else(|| surfaces.iter().position(|w| w.is_focused))
                    .or_else(|| {
                        outcome.visible_window_ids.iter().find_map(|vid| {
                            surfaces.iter().position(|w| {
                                w.window_id == *vid
                                    || w.surface.as_ref().is_some_and(|s| s.root_id == *vid)
                            })
                        })
                    })
                    .unwrap_or(0);
                let chosen = surfaces.remove(preferred);
                break (Some(chosen), candidates, "bound", activated_now);
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                break (None, Vec::new(), "no_visible_window", outcome.activated);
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
        };
        let settle_ms = elapsed_ms(settle_start);
        guard.ensure_not_cancelled()?;

        if let Some(ref win) = matched_window {
            guard
                .policy()
                .check_window(win)
                .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
            self.inner.bind(guard, Some(win), true)?;
            self.inner.clear_system_target(guard);
            guard.update_hud(
                if effective_activated {
                    format!("Opened {}", win.app_name)
                } else {
                    format!("Controlling {} (background)", win.app_name)
                },
                Some(win.app_name.clone()),
            );
        } else {
            self.inner.clear_system_target(guard);
        }

        let should_observe = observe.unwrap_or_else(|| {
            self.inner.has_active_subrun(guard.chat_id())
                || matches!(scope, AppScope::System(_)) && !prohibit_activation
                || matched_window
                    .as_ref()
                    .and_then(|w| w.surface.as_ref())
                    .is_some_and(|s| s.kind != cypher_desktop_control::SurfaceKind::Window)
        });
        let obs = if should_observe && let Some(ref win) = matched_window {
            let remaining = wait_ms.saturating_sub(elapsed_ms(settle_start));
            if remaining > 0 {
                let backend = guard.backend.clone();
                let expected = win.clone();
                let cancel = guard.cancel.clone();
                let policy = guard.policy.clone();
                tokio::task::spawn_blocking(move || {
                    verify_window(backend.as_ref(), &policy, &expected)?;
                    approved_operation(&cancel, Some(&expected), None, || {
                        backend.await_window_content(remaining, &policy);
                        Ok(())
                    })
                })
                .await
                .map_err(|_| failed(stale_window()))?
                .map_err(failed)?;
                guard.ensure_not_cancelled()?;
            }
            self.observe_window(guard, win).await
        } else {
            WindowObservation::default()
        };

        let mut visible_window_ids: Vec<u32> = Vec::new();
        for id in &outcome.visible_window_ids {
            if !visible_window_ids.contains(id) {
                visible_window_ids.push(*id);
            }
        }
        for w in &all_app_windows {
            if !visible_window_ids.contains(&w.window_id) {
                visible_window_ids.push(w.window_id);
            }
        }
        let total_ms = elapsed_ms(call_start);
        tracing::debug!(
            chat = %guard.chat_id(),
            tool = "desktop_windows",
            action = "open_app",
            app_name = %outcome.app_name,
            bundle_id = ?outcome.bundle_id,
            pid = ?outcome.pid,
            launched = outcome.launched,
            activated = effective_activated,
            window_status,
            visible_window_count = visible_window_ids.len(),
            observed = should_observe && matched_window.is_some(),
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
        payload.insert("requestedActivation".into(), serde_json::json!(activate));
        payload.insert("activated".into(), serde_json::json!(effective_activated));
        payload.insert("windowStatus".into(), serde_json::json!(window_status));
        if !visible_window_ids.is_empty() {
            payload.insert(
                "visibleWindowIds".into(),
                serde_json::json!(visible_window_ids),
            );
        }
        if all_app_windows.len() > 1 {
            let summaries: Vec<Value> = all_app_windows
                .iter()
                .map(|w| {
                    serde_json::json!({
                        "windowId": w.window_id,
                        "title": w.title,
                        "isFocused": w.is_focused,
                        "bounds": w.bounds,
                    })
                })
                .collect();
            payload.insert("windows".into(), Value::Array(summaries));
        }
        if matched_window.is_none() {
            payload.insert(
                "hint".into(),
                serde_json::json!("No visible window to bind. Ask the user to show or restore a window; do not retry via global input."),
            );
        }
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

        let window_id = win.window_id;
        if self.inner.bind(guard, Some(win), true).is_err() {
            return obs;
        }
        let ax_target = win.clone();
        let ax_cancel = guard.cancel.clone();
        let cap_target = win.clone();
        let cap_cancel = guard.cancel.clone();

        let ax_backend = Arc::clone(guard.backend());
        let ax_policy = guard.policy().clone();
        let ax_fut = async move {
            let start = std::time::Instant::now();
            let options = AxInspectOptions::default().clamped();
            let res = tokio::task::spawn_blocking(move || {
                verify_window(ax_backend.as_ref(), &ax_policy, &ax_target)?;
                approved_operation(&ax_cancel, Some(&ax_target), None, || {
                    ax_backend.inspect_ui(window_id, &options, &ax_policy)
                })
            })
            .await;
            (res, elapsed_ms(start))
        };

        let cap_backend = Arc::clone(guard.backend());
        let cap_policy = guard.policy().clone();
        let epoch = self
            .inner
            .resolve_system_epoch(guard.chat_id(), win, guard.backend().as_ref());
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
                include_child_windows: true,
            };
            let res = tokio::task::spawn_blocking(move || {
                verify_window(cap_backend.as_ref(), &cap_policy, &cap_target)?;
                visual::capture(
                    cap_backend.as_ref(),
                    &cap_policy,
                    &cap_cancel,
                    Some(&cap_target),
                    req,
                    epoch,
                )
            })
            .await;
            (res, elapsed_ms(start))
        };

        let ((ax_res, ax_ms), (cap_res, capture_ms)) = tokio::join!(ax_fut, cap_fut);

        if !guard.is_cancelled()
            && self
                .require_window(guard, window_id)
                .await
                .is_ok_and(|w| same_window(win, &w))
        {
            let mut cap_space: Option<ScreenshotCoordinateSpace> = None;
            match cap_res {
                Ok(Ok((output, frame))) => {
                    let space = output.coordinate_space;
                    match self.persist_screenshot_output(guard, &output, Some(win), frame) {
                        Ok((shot_meta, encoded, mime_type)) => {
                            cap_space = Some(space);
                            obs.screenshot = Some(shot_meta);
                            obs.image = Some(DesktopToolImage {
                                data: encoded,
                                mime_type,
                            });
                            obs.capture_ms = Some(capture_ms);
                        }
                        Err(_) => {
                            tracing::debug!(window_id, "observe_window screenshot persist skipped");
                        }
                    }
                }
                Ok(Err(_)) => {
                    tracing::debug!(window_id, "observe_window screenshot capture skipped");
                }
                Err(_) => {
                    tracing::debug!(window_id, "observe_window screenshot task failed");
                }
            }

            match ax_res {
                Ok(Ok((snapshot, ref_table)))
                    if snapshot.window_id == Some(win.window_id)
                        && snapshot.pid == win.pid
                        && snapshot.bundle_id == win.bundle_id
                        && guard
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
                            active.observed(win);
                            active.ui_refs.replace(
                                snapshot.generation,
                                snapshot.pid,
                                snapshot.window_id,
                                entries,
                            );
                        }
                    }
                    let (outline, outline_truncated) = snapshot.format_compact_for_model(
                        cap_space.as_ref(),
                        POST_ACTION_OUTLINE_MAX_BYTES,
                    );
                    obs.generation = Some(snapshot.generation);
                    obs.outline = Some(outline);
                    obs.node_count = Some(snapshot.node_count);
                    obs.ref_count = Some(snapshot.ref_count);
                    obs.truncated = Some(snapshot.truncated || outline_truncated);
                    obs.outline_truncated = outline_truncated;
                    obs.ax_ms = Some(ax_ms);
                }
                Ok(Ok(_)) => {
                    tracing::debug!(
                        chat = %guard.chat_id(),
                        window_id,
                        "observe_window AX snapshot rejected by policy; omitting"
                    );
                }
                Ok(Err(_)) => {
                    tracing::debug!(window_id, "observe_window AX inspect skipped");
                }
                Err(_) => {
                    tracing::debug!(window_id, "observe_window AX task failed");
                }
            }
        }

        obs
    }

    fn matching_screenshot_space_for_window(
        &self,
        chat_id: &str,
        win: &WindowInfo,
    ) -> Option<ScreenshotCoordinateSpace> {
        let active = self.active_coordinate_space(chat_id)?;
        let matches_target = active.window_id == Some(win.window_id)
            || (active.window_id.is_none() && active.display_id == win.display_id);
        if matches_target
            && active
                .coordinate_space
                .logical_bounds()
                .intersect(win.bounds)
                .is_some()
        {
            Some(active.coordinate_space)
        } else {
            None
        }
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
        let listed = self.list_windows_filtered(guard).await?;
        let bound_window_id = {
            let slot = lock(&self.inner.lock_state);
            slot.as_ref()
                .filter(|a| a.lock_id == guard.lock_id())
                .and_then(|active| active.bound.as_ref().map(|w| w.window_id))
        };
        let window_id = match requested_window_id {
            Some(id) => id,
            None => guard
                .awaiting_observation()
                .and_then(|pending| {
                    if listed.iter().any(|w| w.window_id == pending.window_id) {
                        Some(pending.window_id)
                    } else {
                        pending
                            .root_id
                            .filter(|&root| listed.iter().any(|w| w.window_id == root))
                    }
                })
                .or(bound_window_id)
                .or_else(|| listed.iter().find(|w| w.is_focused).map(|w| w.window_id))
                .or_else(|| (listed.len() == 1).then(|| listed[0].window_id))
                .ok_or_else(|| {
                    DesktopToolError::ToolFailed(
                        "no eligible visible window found to inspect; pass windowId explicitly"
                            .into(),
                    )
                })?,
        };

        let listed_win = self.require_window(guard, window_id).await?;
        {
            let win = &listed_win;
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
        let listed_win = self.select_surface(guard, &listed_win).await?;
        let window_id = listed_win.window_id;
        guard.update_hud(
            format!("Reading {} (background)", listed_win.app_name),
            Some(listed_win.app_name.clone()),
        );

        let ax_start = std::time::Instant::now();
        let backend = Arc::clone(guard.backend());
        let policy = guard.policy().clone();
        let expected = listed_win.clone();
        let cancel = guard.cancel.clone();
        self.inner.bind(guard, Some(&listed_win), false)?;
        self.inner.clear_refs(guard);
        let (snapshot, ref_table) = tokio::task::spawn_blocking(move || {
            verify_window(backend.as_ref(), &policy, &expected)?;
            approved_operation(&cancel, Some(&expected), None, || {
                backend.inspect_ui(window_id, &options, &policy)
            })
        })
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
        guard.ensure_not_cancelled()?;
        if snapshot.window_id != Some(window_id)
            || snapshot.pid != listed_win.pid
            || snapshot.bundle_id != listed_win.bundle_id
            || !same_window(&listed_win, &self.require_window(guard, window_id).await?)
        {
            self.inner.bind(guard, None, true)?;
            return Err(failed(stale_window()));
        }

        // Update session ephemeral UiRefTable and invalidate screenshot space if window changed.
        {
            let mut slot = lock(&self.inner.lock_state);
            if let Some(active) = slot.as_mut()
                && active.lock_id == guard.lock_id()
            {
                let entries: Vec<_> = ref_table.entries().cloned().collect();
                active.observed(&listed_win);
                active.ui_refs.replace(
                    snapshot.generation,
                    snapshot.pid,
                    snapshot.window_id,
                    entries,
                );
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
        let space = self.matching_screenshot_space_for_window(guard.chat_id(), &listed_win);
        let (outline, outline_truncated) =
            snapshot.format_compact_for_model(space.as_ref(), INSPECT_UI_OUTLINE_MAX_BYTES);
        let effective_truncated = snapshot.truncated || outline_truncated;
        let timing = serde_json::json!({
            "axMs": ax_ms,
            "totalMs": total_ms,
        });
        let mut payload = if verbose {
            serde_json::json!({
                "generation": snapshot.generation,
                "pid": snapshot.pid,
                "windowId": snapshot.window_id,
                "bundleId": snapshot.bundle_id,
                "appName": snapshot.app_name,
                "nodeCount": snapshot.node_count,
                "refCount": snapshot.ref_count,
                "truncated": effective_truncated,
                "outline": outline,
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
                "truncated": effective_truncated,
                "outline": outline,
                "timing": timing,
            })
        };
        if outline_truncated {
            payload["outlineTruncated"] = serde_json::json!(true);
        }
        if let Some(surface) = listed_win.surface {
            payload["surface"] = serde_json::json!(surface);
        }
        Ok(DesktopToolReply::ok(payload.to_string()))
    }

    async fn run_screenshot(
        &self,
        guard: &DesktopGuard,
        mut request: ScreenshotRequest,
        tool_call_id: Option<String>,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        let call_start = std::time::Instant::now();
        guard.ensure_not_cancelled()?;
        let expected = match request.target {
            ScreenshotTarget::Window { window_id } => {
                let win = self.require_window(guard, window_id).await?;
                {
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
                let win = self.select_surface(guard, &win).await?;
                if win.window_id != window_id && request.region.is_some() {
                    self.inner.bind(guard, None, true)?;
                    return Err(DesktopToolError::ToolFailed("[surface.changed] Capture the effective window without a region before cropping.".into()));
                }
                request.target = ScreenshotTarget::Window {
                    window_id: win.window_id,
                };
                guard.update_hud(
                    format!("Viewing {} (background)", win.app_name),
                    Some(win.app_name.clone()),
                );
                Some(win)
            }
            ScreenshotTarget::Display { display_id } => {
                self.ensure_display_capture_approved(guard, display_id, tool_call_id)
                    .await?;
                guard.update_hud("Viewing screen (background)", None);
                // The persistent stream targets the main display only.
                if display_id.is_none() {
                    self.inner.ensure_capture_stream_started(guard);
                }
                None
            }
        };
        guard.ensure_not_cancelled()?;
        if !lock(&self.inner.lock_state).as_ref().is_some_and(|a| {
            a.lock_id == guard.lock_id
                && a.bound
                    .as_ref()
                    .zip(expected.as_ref())
                    .is_some_and(|(a, b)| same_window(a, b))
        }) {
            self.inner.bind(guard, None, true)?;
        }
        self.inner.clear_screenshot(guard);

        let capture_start = std::time::Instant::now();
        let backend = Arc::clone(guard.backend());
        let policy = guard.policy().clone();
        let req_clone = request.clone();
        let cancel = guard.cancel.clone();
        let capture_target = expected.clone();
        let epoch = expected.as_ref().and_then(|w| {
            self.inner
                .resolve_system_epoch(guard.chat_id(), w, guard.backend().as_ref())
        });
        let (output, frame) = tokio::task::spawn_blocking(move || {
            if let Some(win) = &capture_target {
                verify_window(backend.as_ref(), &policy, win)?;
            }
            visual::capture(
                backend.as_ref(),
                &policy,
                &cancel,
                capture_target.as_ref(),
                req_clone,
                epoch,
            )
        })
        .await
        .map_err(|err| {
            DesktopToolError::ToolFailed(format!("desktop screenshot task failed: {err}"))
        })?
        .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        let capture_ms = elapsed_ms(capture_start);

        if let Some(win) = &expected
            && !same_window(win, &self.require_window(guard, win.window_id).await?)
        {
            self.inner.bind(guard, None, true)?;
            return Err(failed(stale_window()));
        }
        let (mut metadata, encoded, mime_type) =
            self.persist_screenshot_output(guard, &output, expected.as_ref(), frame)?;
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
        expected: Option<&WindowInfo>,
        frame: Option<cypher_desktop_control::system::VisualFrame>,
    ) -> Result<(Value, String, String), DesktopToolError> {
        guard.ensure_not_cancelled()?;
        if output.window_id != expected.map(|w| w.window_id) {
            return Err(failed(stale_window()));
        }
        let (scratch_dir, file_name) = {
            let mut slot = lock(&self.inner.lock_state);
            let Some(active) = slot.as_mut().filter(|a| a.lock_id == guard.lock_id()) else {
                return Err(DesktopToolError::ToolFailed(
                    "Desktop control lock was released before screenshot could be saved.".into(),
                ));
            };
            let seq = active.next_screenshot_seq;
            active.next_screenshot_seq = active.next_screenshot_seq.saturating_add(1);
            (
                active.scratch_dir.clone(),
                format!("screenshot-{seq:04}.{}", output.format.extension()),
            )
        };

        let screenshot_path = save_scratch_screenshot(&scratch_dir, &file_name, &output.bytes)
            .map_err(|_| DesktopToolError::ToolFailed("Cannot save the local screenshot".into()))?;
        let generation = frame.as_ref().map(|f| f.generation);
        let image_generation = expected.and_then(|w| w.surface.as_ref()).map(|_| {
            generation.unwrap_or_else(|| {
                (1 << 50) | (uuid::Uuid::new_v4().as_u128() as u64 & ((1 << 50) - 1))
            })
        });
        let preview = {
            let mut slot = lock(&self.inner.lock_state);
            let Some(active) = slot
                .as_mut()
                .filter(|a| a.lock_id == guard.lock_id && !a.cancel.is_cancelled())
            else {
                let _ = std::fs::remove_file(&screenshot_path);
                return Err(failed(stale_window()));
            };
            active.bound = expected.cloned();
            active.image_generation = image_generation;
            active.visual = frame;
            if let Some(win) = expected {
                active.observed(win);
            }
            active.last_screenshot = Some(SessionScreenshotSpace {
                coordinate_space: output.coordinate_space,
                window_id: output.window_id,
                display_id: output.display_id,
            });
            super::preview::stage(
                guard.chat_id(),
                active.run.as_deref().unwrap_or_default(),
                &output.bytes,
            )
        };
        let mime_type = output.format.mime_type().to_string();
        let encoded = BASE64_STANDARD.encode(&output.bytes);
        self.inner.record_subrun_screenshot(
            guard.chat_id(),
            preview.clone(),
            encoded.clone(),
            mime_type.clone(),
        );

        let mut metadata = serde_json::json!({
            "screenshotPath": preview,
            "mimeType": mime_type,
            "bytesLen": output.bytes.len(),
            "displayId": output.display_id,
            "windowId": output.window_id,
            "excludedWindowCount": output.excluded_window_count,
            "coordinateSpace": output.coordinate_space,
        });
        if let Some(generation) = generation {
            metadata["visualGeneration"] = generation.into();
        }
        if let Some(surface) = expected.and_then(|w| w.surface.as_ref()) {
            metadata["surface"] = serde_json::json!(surface);
            metadata["imageGeneration"] = serde_json::json!(image_generation);
        }
        Ok((metadata, encoded, mime_type))
    }

    async fn run_act(
        &self,
        guard: &DesktopGuard,
        parsed: super::tools::ActArgs,
        tool_call_id: Option<String>,
        grant: Option<&str>,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        let call_start = std::time::Instant::now();
        guard.ensure_not_cancelled()?;
        self.inner.ensure_esc_monitor_for_accessibility(guard)?;

        // Resolve image-space coordinates via session ScreenshotCoordinateSpace if requested.
        let actions =
            self.resolve_action_coordinates(guard, parsed.actions, parsed.coordinate_space)?;

        // Validate the entire batch upfront before running any action.
        validate_batch(&actions).map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;
        let mutating = batch_has_mutating_action(&actions);
        let should_screenshot_after = parsed.screenshot_after.unwrap_or(mutating);
        let should_inspect_after = parsed
            .inspect_after
            .unwrap_or(mutating && should_screenshot_after);
        let should_observe_after = should_screenshot_after || should_inspect_after;
        let requested_settle_ms = parsed.settle_ms;

        let focus_mode = parsed.focus_mode;
        let mut bound_window = lock(&self.inner.lock_state)
            .as_ref()
            .filter(|a| a.lock_id == guard.lock_id)
            .and_then(|a| a.bound.clone());
        if mutating && let Some(pending) = guard.awaiting_observation() {
            return Err(DesktopToolError::ToolFailed(format!(
                "[effect.unobserved] No new input sent. Inspect windowId {} for the previous result and focused field. Never repeat uncertain input.",
                pending.window_id
            )));
        }
        let mut ax_identities = vec![None; actions.len()];
        let mut consume_refs = false;
        let mut system_epoch: Option<u64> = None;

        if mutating && bound_window.is_none() && focus_mode == FocusMode::Foreground {
            if let Some(pid) = guard.backend.frontmost_pid().map_err(failed)? {
                let app = guard.backend.app_identity_for_pid(pid).map_err(failed)?;
                guard
                    .policy
                    .check_target(pid, app.as_ref().and_then(|a| a.bundle_id.as_deref()))
                    .map_err(failed)?;
            }
            bound_window = self
                .list_windows_filtered(guard)
                .await?
                .into_iter()
                .find(|w| w.is_focused);
            if let Some(win) = bound_window.as_ref() {
                let scope = self
                    .ensure_app_approved(
                        guard,
                        win.pid,
                        &win.app_name,
                        win.bundle_id.as_deref(),
                        "send targeted input",
                        "desktop_act",
                        tool_call_id.clone(),
                    )
                    .await?;
                if scope == AppScope::Background {
                    return Err(DesktopToolError::ToolFailed(
                        "Background-only approval forbids foreground focus or activation.".into(),
                    ));
                }
                let selected = self.select_surface(guard, win).await?;
                if selected.surface.is_some() {
                    // A z-order hint is not a native input binding.
                    return Err(failed(stale_window()));
                }
            }
        }

        if mutating {
            let win = bound_window
                .as_ref()
                .ok_or_else(|| failed(stale_window()))?;
            let scope = self
                .ensure_app_approved(
                    guard,
                    win.pid,
                    &win.app_name,
                    win.bundle_id.as_deref(),
                    "send targeted input",
                    "desktop_act",
                    tool_call_id,
                )
                .await?;
            if scope == AppScope::Background && focus_mode == FocusMode::Foreground {
                return Err(DesktopToolError::ToolFailed(
                    "Background-only approval forbids foreground focus or activation.".into(),
                ));
            }
            // Validate expectedGeneration ONLY for AX ref-based actions (ax_press, ax_set_value).
            // Ordinary coordinate clicks, typing, scrolling, and hotkeys never require generation bitmasks.
            for (index, action) in actions.iter().enumerate() {
                if let DesktopAction::AxPress { ref_id }
                | DesktopAction::AxSetValue { ref_id, .. } = action
                {
                    let slot = lock(&self.inner.lock_state);
                    let active = slot
                        .as_ref()
                        .filter(|a| a.lock_id == guard.lock_id)
                        .ok_or_else(|| failed(stale_window()))?;
                    let entry = active
                        .ui_refs
                        .resolve_with_generation(ref_id, parsed.expected_generation)
                        .map_err(failed)?;
                    if entry.window_id != Some(win.window_id)
                        || entry.pid != win.pid
                        || entry.bundle_id != win.bundle_id
                    {
                        return Err(failed(stale_window()));
                    }
                    if let Some(expected_gen) = parsed.expected_generation {
                        if expected_gen != entry.generation {
                            return Err(failed(DesktopError::StaleRef {
                                ref_id: ref_id.clone(),
                                detail: format!(
                                    "ref belonged to snapshot generation {expected_gen}, current generation is {}",
                                    entry.generation
                                ),
                            }));
                        }
                    } else if entry.press_only || entry.generation != active.ui_refs.generation() {
                        return Err(DesktopToolError::ToolFailed(
                            "[ax.generation-required] No input sent. Pass expectedGeneration from the same observation as the ref.".into(),
                        ));
                    }
                    if entry.press_only {
                        let trailing_waits_only = index == 0
                            && actions[1..]
                                .iter()
                                .all(|a| matches!(a, DesktopAction::Wait { .. }));
                        if !matches!(action, DesktopAction::AxPress { .. })
                            || !trailing_waits_only
                            || entry.role != "AXButton"
                            || entry.actions != ["AXPress"]
                            || !entry.native_token.is_some_and(|t| t > 0)
                        {
                            return Err(DesktopToolError::ToolFailed(
                                "[ax.press-only] No input sent. Use one ax_press by itself with expectedGeneration; inspect the result before continuing.".into(),
                            ));
                        }
                        consume_refs = true;
                    }
                    ax_identities[index] = Some((entry.generation, entry.native_token));
                }
            }
            // Keep window binding alive (do not wipe reusable binding or screenshot space).
            self.inner.bind(guard, Some(win), false)?;
            if parsed.automatic && scope != AppScope::Background {
                system_epoch =
                    self.inner
                        .resolve_system_epoch(guard.chat_id(), win, guard.backend.as_ref());
            }
        }

        guard.ensure_not_cancelled()?;
        let expected_window = bound_window.clone();
        let expected_window_id = expected_window.as_ref().map(|w| w.window_id);
        let baseline_frame = if should_observe_after
            && requested_settle_ms != Some(0)
            && lock(&self.inner.lock_state)
                .as_ref()
                .is_some_and(|a| a.lock_id == guard.lock_id && a.stream_active)
        {
            self.probe_frame_signature(guard).await
        } else {
            None
        };
        let last_marker = last_pointer_marker(&actions);
        let trailing_wait_ms = actions
            .iter()
            .rev()
            .map_while(|a| match a {
                DesktopAction::Wait { duration_ms } => Some(*duration_ms),
                _ => None,
            })
            .sum();

        let mut cached_visual_frame = lock(&self.inner.lock_state)
            .as_ref()
            .filter(|a| a.lock_id == guard.lock_id)
            .and_then(|a| a.visual.as_ref().map(visual::clone_visual_frame));
        let has_matching_system_target = expected_window.as_ref().is_some_and(|win| {
            lock(&self.inner.lock_state)
                .as_ref()
                .filter(|a| a.lock_id == guard.lock_id)
                .and_then(|a| a.system_target.as_ref())
                .is_some_and(|(w, _)| same_window(w, win))
        });
        let continuing_system_target =
            if has_matching_system_target && let Some(win) = expected_window.as_ref() {
                let backend = Arc::clone(guard.backend());
                let win_clone = win.clone();
                let is_live_focused = tokio::task::spawn_blocking(move || {
                    if backend.frontmost_pid().ok().flatten() != Some(win_clone.pid) {
                        return false;
                    }
                    backend.system_environment(&win_clone).is_some_and(|env| {
                        env.front == win_clone.pid && env.focused_window == win_clone.window_id
                    })
                })
                .await
                .unwrap_or(false);
                if !is_live_focused {
                    // Target window is no longer the live frontmost focused window (e.g. user
                    // switched to Terminal); drop stale Tier 3 stickiness so TypeText/Hotkey
                    // tries Tier 2 background delivery first without stealing focus.
                    self.inner.clear_system_target(guard);
                }
                is_live_focused
            } else {
                false
            };
        if !continuing_system_target {
            if let Some(win) = expected_window.as_ref() {
                guard.update_hud(
                    format!("Acting in {} (background)", win.app_name),
                    Some(win.app_name.clone()),
                );
            } else {
                guard.update_hud("Controlling desktop (background)", None);
            }
        }

        let act_start = std::time::Instant::now();
        let mut completed: Vec<ActionOutcome> = Vec::with_capacity(actions.len());
        let mut ax_dur = Duration::ZERO;
        let mut ran_ax = false;
        let mut in_tier3 = false;

        let abort_with_completed = |completed_actions: usize, guard: &DesktopGuard| {
            let reason = guard
                .cancel_token()
                .reason()
                .unwrap_or_else(|| "cancelled".into());
            failed(DesktopError::Aborted {
                completed_actions,
                reason,
            })
        };

        for (index, action) in actions.iter().enumerate() {
            if guard.is_cancelled() {
                return Err(if completed.is_empty() {
                    guard.ensure_not_cancelled().unwrap_err()
                } else {
                    abort_with_completed(completed.len(), guard)
                });
            }

            if let DesktopAction::Wait { duration_ms } = action {
                if let Err(err) =
                    cancellable_sleep(guard, Duration::from_millis(*duration_ms)).await
                {
                    return Err(if completed.is_empty() {
                        err
                    } else {
                        abort_with_completed(completed.len(), guard)
                    });
                }
                completed.push(ActionOutcome {
                    index,
                    action_kind: action.kind_name().to_string(),
                    hit_test: None,
                    end_hit_test: None,
                    delivery_route: None,
                    requires_observation: false,
                    focus_confirmed: None,
                });
                continue;
            }

            let win = expected_window
                .as_ref()
                .ok_or_else(|| failed(stale_window()))?;

            // Mid-batch surface & permission-prompt boundary check.
            // Skip redundant full `select_surface` AX walks between adjacent pure keyboard
            // steps inside an active Tier 3 batch (native `cypher_dc_system_submit` still
            // runs `verified_input_window` + `window_matches` + `safe_system_keyboard` on
            // every keyDown), while always re-checking after pointer clicks or AX actions.
            let adjacent_tier3_keyboard = in_tier3
                && index > 0
                && matches!(
                    actions[index - 1],
                    DesktopAction::Hotkey { .. } | DesktopAction::TypeText { .. }
                )
                && matches!(
                    action,
                    DesktopAction::Hotkey { .. } | DesktopAction::TypeText { .. }
                );
            if index > 0 && win.surface.is_some() && !adjacent_tier3_keyboard {
                let probed = self.select_surface(guard, win).await?;
                if !surface::same_surface(win, &probed) {
                    // Stop the batch before dispatching dependent input to a changed surface;
                    // post-action `reconcile` in `dispatch_tool` will deliver the fresh surface.
                    break;
                }
            }

            let is_tier1_ax = matches!(
                action,
                DesktopAction::AxPress { .. }
                    | DesktopAction::AxSetValue { .. }
                    | DesktopAction::AxMenu { .. }
            );

            // Tier 1: Background AX actions & AX menu paths (never require system input).
            if is_tier1_ax {
                let step_start = std::time::Instant::now();
                let mut step_out = self
                    .execute_targeted_step(
                        guard,
                        win,
                        focus_mode,
                        action,
                        ax_identities[index],
                        index,
                    )
                    .await
                    .map_err(|err| {
                        self.handle_act_step_error(guard, win, &err);
                        failed(err)
                    })?;
                ran_ax = true;
                ax_dur += step_start.elapsed();
                if step_out.requires_observation || consume_refs {
                    step_out.requires_observation = true;
                    if let Some(active) = lock(&self.inner.lock_state)
                        .as_mut()
                        .filter(|a| a.lock_id == guard.lock_id)
                    {
                        active.awaiting_observation = Some(AwaitingObservation::for_window(win));
                    }
                    if batch_has_mutating_action(&actions[index + 1..]) {
                        return Err(DesktopToolError::ToolFailed(format!(
                            "[effect.unobserved] Step {} dispatched via {}; no dependent steps sent. Inspect windowId {} and confirm focus and result. Do not replay.",
                            index + 1,
                            step_out.delivery_route.map_or("unknown", |r| r.as_str()),
                            win.window_id
                        )));
                    }
                }
                completed.push(step_out);
                if consume_refs {
                    break;
                }
                continue;
            }

            // Tier 2 -> Tier 3 seamless escalation ladder for pointer & keyboard actions.
            let can_use_tier3 = system_epoch.is_some();
            let mut use_tier3 = false;

            if can_use_tier3 {
                let needs_probe = in_tier3
                    || (continuing_system_target
                        && matches!(
                            action,
                            DesktopAction::TypeText { .. } | DesktopAction::Hotkey { .. }
                        ))
                    || cypher_desktop_control::is_chromium_family_bundle_id(
                        win.bundle_id.as_deref(),
                    )
                    || matches!(action, DesktopAction::Drag { .. });
                let visual_target = if needs_probe {
                    true
                } else {
                    let backend = Arc::clone(guard.backend());
                    let policy = guard.policy().clone();
                    let cancel = guard.cancel_token().clone();
                    let win_clone = win.clone();
                    let action_clone = action.clone();
                    tokio::task::spawn_blocking(move || {
                        verify_window(backend.as_ref(), &policy, &win_clone)?;
                        backend.needs_system_input(&win_clone, &action_clone, &policy, &cancel)
                    })
                    .await
                    .map_err(|_| failed(stale_window()))?
                    .map_err(failed)?
                };
                if visual_target {
                    if !is_eligible_system_action(action) {
                        return Err(DesktopToolError::ToolFailed(
                            "[system.not-sent] Action or hotkey is not permitted for system mouse/keyboard input.".into(),
                        ));
                    }
                    use_tier3 = true;
                }
            }

            if !use_tier3 {
                // Tier 2: Sky-style background window events (or explicit foreground mode).
                match self
                    .execute_targeted_step(
                        guard,
                        win,
                        focus_mode,
                        action,
                        ax_identities[index],
                        index,
                    )
                    .await
                {
                    Ok(out) => {
                        if out.focus_confirmed == Some(false) {
                            if can_use_tier3 && is_eligible_system_action(action) {
                                // Tier 2 background click didn't confirm AX focus -> seamlessly escalate to Tier 3!
                                use_tier3 = true;
                            } else {
                                // Background-only (or non-system scope): never activate or move cursor.
                                completed.push(out);
                                if batch_has_mutating_action(&actions[index + 1..]) {
                                    break;
                                }
                            }
                        } else {
                            completed.push(out);
                        }
                    }
                    Err(err) => {
                        if can_use_tier3
                            && is_eligible_system_action(action)
                            && is_tier2_fallback_eligible_error(&err)
                        {
                            // Tier 2 background delivery failed -> seamlessly escalate to Tier 3!
                            use_tier3 = true;
                        } else {
                            self.handle_act_step_error(guard, win, &err);
                            return Err(failed(err));
                        }
                    }
                }
            }

            if use_tier3 {
                let epoch = system_epoch.ok_or_else(|| {
                    DesktopToolError::ToolFailed(
                        "[system.not-sent] System input is not authorized for this app.".into(),
                    )
                })?;
                match self
                    .execute_tier3_action(
                        guard,
                        win,
                        action,
                        epoch,
                        &mut cached_visual_frame,
                        grant,
                    )
                    .await?
                {
                    visual::Tier3Outcome::Dispatched => {
                        in_tier3 = true;
                        completed.push(ActionOutcome {
                            index,
                            action_kind: action.kind_name().to_string(),
                            hit_test: None,
                            end_hit_test: None,
                            delivery_route: Some(DeliveryRoute::GuardedForegroundFallback),
                            requires_observation: false,
                            focus_confirmed: Some(true),
                        });
                    }
                    visual::Tier3Outcome::Reobserve => {
                        // Window geometry changed on activation (ReadyGeometryChanged):
                        // re-observe cleanly with the new window geometry and NEVER mark is_error: true!
                        let refreshed = match self.require_window(guard, win.window_id).await {
                            Ok(live) => match self.select_surface(guard, &live).await {
                                Ok(selected) => selected,
                                Err(_) => live,
                            },
                            Err(_) => win.clone(),
                        };
                        let _ = self.inner.bind(guard, Some(&refreshed), false);
                        let obs = self.observe_window(guard, &refreshed).await;
                        let total_ms = elapsed_ms(call_start);
                        let mut payload = serde_json::Map::new();
                        let image = attach_window_observation(&mut payload, obs);
                        payload.insert("status".into(), "not_sent_reobserve".into());
                        payload.insert("effectVerified".into(), false.into());
                        payload.insert(
                            "completed".into(),
                            Value::Array(
                                completed.iter().map(serialize_completed_outcome).collect(),
                            ),
                        );
                        payload.insert("window".into(), serde_json::json!(refreshed));
                        payload.insert(
                            "guidance".into(),
                            "Window geometry changed on activation; no action events were sent for this step. Locate the target in the refreshed screenshot before acting."
                                .into(),
                        );
                        payload.insert("timing".into(), serde_json::json!({ "totalMs": total_ms }));
                        return Ok(DesktopToolReply {
                            text: Value::Object(payload).to_string(),
                            images: image.into_iter().collect(),
                            is_error: false,
                        });
                    }
                    visual::Tier3Outcome::UserActive => {
                        // User is currently moving mouse or typing: return recoverable status
                        // without poisoning session approvals, unbinding, or setting yielded!
                        let total_ms = elapsed_ms(call_start);
                        let mut payload = serde_json::Map::new();
                        payload.insert("status".into(), "user_active".into());
                        payload.insert("effectVerified".into(), false.into());
                        payload.insert(
                            "completed".into(),
                            Value::Array(
                                completed.iter().map(serialize_completed_outcome).collect(),
                            ),
                        );
                        payload.insert(
                            "guidance".into(),
                            "User is currently using mouse or keyboard. Pause briefly and retry without re-requesting approval."
                                .into(),
                        );
                        payload.insert("timing".into(), serde_json::json!({ "totalMs": total_ms }));
                        return Ok(DesktopToolReply {
                            text: Value::Object(payload).to_string(),
                            images: Vec::new(),
                            is_error: false,
                        });
                    }
                }
            }
        }

        let ax_ms_opt = ran_ax.then_some(ax_dur.as_millis() as u64);
        if mutating {
            // Mutating actions invalidate ephemeral AX refs, while keeping the window binding alive.
            self.inner.clear_refs(guard);
            // A pre-action screenshot is not an observation of this dispatch.
            // A successful post-action screenshot or later matching inspection clears this barrier.
            if self.inner.has_active_subrun(guard.chat_id())
                && let Some(win) = &expected_window
                && let Some(active) = lock(&self.inner.lock_state)
                    .as_mut()
                    .filter(|a| a.lock_id == guard.lock_id)
            {
                active.awaiting_observation = Some(AwaitingObservation::for_window(win));
            }
        }
        let act_ms = elapsed_ms(act_start);

        // Check cancellation right after the batch finishes so physical Esc / StopDesktopControl
        // fired as the last action completed aborts cleanly instead of skipping post-action settle.
        if guard.is_cancelled() {
            return Err(if completed.is_empty() {
                guard.ensure_not_cancelled().unwrap_err()
            } else {
                abort_with_completed(completed.len(), guard)
            });
        }

        let delivery_route = summarize_delivery_route_wire(&completed);
        let completed_json =
            Value::Array(completed.iter().map(serialize_completed_outcome).collect());

        // Check landed click/drag hit-tests against desktop, Dock, or expected target window.
        let hit_mismatch =
            detect_hit_mismatch(&completed, expected_window_id, expected_window.as_ref());

        struct PostActionAx {
            generation: u64,
            outline: String,
            node_count: usize,
            ref_count: usize,
            truncated: bool,
            outline_truncated: bool,
        }

        let mut attempted: Option<(u64, SettleMode, Option<u64>, Option<u64>)> = None;
        let mut post_ax: Option<PostActionAx> = None;
        let mut post_shot: Option<(Value, String, String, bool)> = None;

        if should_observe_after && let Some(win) = expected_window.as_ref() {
            let target_display_id = Some(win.display_id);
            let is_background_window = !in_tier3
                && !self
                    .list_windows_filtered(guard)
                    .await?
                    .iter()
                    .any(|w| same_window(win, w) && w.is_focused);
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

            let window_id = win.window_id;
            let post_observe_start = std::time::Instant::now();
            let ax_soft_timeout = Duration::from_millis(POST_ACTION_AX_SOFT_TIMEOUT_MS);

            // Launch post-action AX refresh on the blocking pool immediately in parallel
            // with the screenshot, guarded by a child cancellation token so a slow app
            // main thread exceeding `POST_ACTION_AX_SOFT_TIMEOUT_MS` never stalls the
            // step or mutates `active.ui_refs` / native ref store after timing out.
            let ax_soft_cancel = guard.cancel.child();
            let ax_task = if should_inspect_after
                && !guard.is_cancelled()
                && guard.policy().check_window(win).is_ok()
            {
                let ax_backend = Arc::clone(guard.backend());
                let ax_policy = guard.policy().clone();
                let ax_target = win.clone();
                let ax_cancel_worker = ax_soft_cancel.clone();
                let options = AxInspectOptions::default().clamped();
                Some(tokio::task::spawn_blocking(move || {
                    verify_window(ax_backend.as_ref(), &ax_policy, &ax_target)?;
                    let res =
                        approved_operation(&ax_cancel_worker, Some(&ax_target), None, || {
                            ax_backend.inspect_ui(window_id, &options, &ax_policy)
                        })?;
                    if ax_cancel_worker.is_cancelled() {
                        return Err(DesktopError::Aborted {
                            completed_actions: 0,
                            reason: "post-action AX soft timeout".into(),
                        });
                    }
                    Ok(res)
                }))
            } else {
                None
            };

            let cap_out = if should_screenshot_after {
                let req = ScreenshotRequest {
                    target: ScreenshotTarget::Window { window_id },
                    region: None,
                    max_dimension: MAX_SCREENSHOT_DIMENSION,
                    format: ImageFormat::Jpeg {
                        quality: POST_ACTION_JPEG_QUALITY,
                    },
                    include_cursor: false,
                    include_child_windows: true,
                };
                let capture_start = std::time::Instant::now();
                let backend = Arc::clone(guard.backend());
                let policy = guard.policy().clone();
                let expected = win.clone();
                let cancel = guard.cancel.clone();
                let epoch =
                    self.inner
                        .resolve_system_epoch(guard.chat_id(), win, guard.backend().as_ref());
                let res = tokio::task::spawn_blocking(move || {
                    verify_window(backend.as_ref(), &policy, &expected)?;
                    let result = visual::capture(
                        backend.as_ref(),
                        &policy,
                        &cancel,
                        Some(&expected),
                        req,
                        epoch,
                    )?;
                    verify_window(backend.as_ref(), &policy, &expected)?;
                    Ok(result)
                })
                .await;
                Some((res, elapsed_ms(capture_start)))
            } else {
                None
            };

            let ax_out = if let Some(handle) = ax_task {
                if handle.is_finished() {
                    Some((handle.await, elapsed_ms(post_observe_start)))
                } else {
                    let remaining = ax_soft_timeout.saturating_sub(post_observe_start.elapsed());
                    if remaining.is_zero() {
                        ax_soft_cancel.cancel("post-action AX soft timeout");
                        tracing::debug!(
                            chat = %guard.chat_id(),
                            window_id,
                            timeout_ms = POST_ACTION_AX_SOFT_TIMEOUT_MS,
                            "post-action AX exceeded soft timeout; omitting AX fields for this step"
                        );
                        None
                    } else {
                        match tokio::time::timeout(remaining, handle).await {
                            Ok(join_res) => Some((join_res, elapsed_ms(post_observe_start))),
                            Err(_) => {
                                ax_soft_cancel.cancel("post-action AX soft timeout");
                                tracing::debug!(
                                    chat = %guard.chat_id(),
                                    window_id,
                                    timeout_ms = POST_ACTION_AX_SOFT_TIMEOUT_MS,
                                    "post-action AX exceeded soft timeout; omitting AX fields for this step"
                                );
                                None
                            }
                        }
                    }
                }
            } else {
                None
            };
            guard.ensure_not_cancelled()?;

            let mut capture_ms_opt = None;
            let mut post_shot_space: Option<ScreenshotCoordinateSpace> = None;
            if let Some((cap_join, capture_ms)) = cap_out {
                capture_ms_opt = Some(capture_ms);
                let capture_res = cap_join.map_err(|_| failed(stale_window()))?;
                match capture_res {
                    Ok((mut output, frame)) => {
                        let space = output.coordinate_space;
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
                            self.persist_screenshot_output(guard, &output, Some(win), frame)?;
                        post_shot_space = Some(space);
                        if marker_applied && let Some(obj) = shot_meta.as_object_mut() {
                            obj.insert("clickMarker".into(), serde_json::json!(true));
                        }
                        post_shot = Some((shot_meta, encoded, mime_type, marker_applied));
                    }
                    Err(DesktopError::Aborted { reason, .. }) => {
                        return Err(DesktopToolError::ToolFailed(format!(
                            "Desktop control aborted: {reason}"
                        )));
                    }
                    Err(_) => {
                        tracing::debug!(
                            chat = %guard.chat_id(),
                            "post-action screenshot skipped"
                        );
                    }
                }
            }

            let mut post_ax_ms_opt = None;
            if let Some((ax_res, post_ax_ms)) = ax_out {
                let live_matches = !guard.is_cancelled()
                    && !ax_soft_cancel.is_cancelled()
                    && self
                        .require_window(guard, window_id)
                        .await
                        .is_ok_and(|live| same_window(win, &live));
                if live_matches {
                    match ax_res {
                        Ok(Ok((snapshot, ref_table)))
                            if snapshot.window_id == Some(win.window_id)
                                && snapshot.pid == win.pid
                                && snapshot.bundle_id == win.bundle_id
                                && guard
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
                                    active.observed(win);
                                    active.ui_refs.replace(
                                        snapshot.generation,
                                        snapshot.pid,
                                        snapshot.window_id,
                                        entries,
                                    );
                                }
                            }
                            let outline_space = post_shot_space.or_else(|| {
                                self.matching_screenshot_space_for_window(guard.chat_id(), win)
                            });
                            let (outline, outline_truncated) = snapshot.format_compact_for_model(
                                outline_space.as_ref(),
                                POST_ACTION_OUTLINE_MAX_BYTES,
                            );
                            post_ax = Some(PostActionAx {
                                generation: snapshot.generation,
                                outline,
                                node_count: snapshot.node_count,
                                ref_count: snapshot.ref_count,
                                truncated: snapshot.truncated || outline_truncated,
                                outline_truncated,
                            });
                            post_ax_ms_opt = Some(post_ax_ms);
                        }
                        Ok(Ok(_)) => {
                            self.inner.clear_refs(guard);
                            tracing::debug!(
                                chat = %guard.chat_id(),
                                window_id,
                                "post-action AX snapshot rejected by identity/policy; omitting"
                            );
                        }
                        Ok(Err(_)) => {
                            tracing::debug!(
                                chat = %guard.chat_id(),
                                window_id,
                                "post-action AX inspect skipped"
                            );
                        }
                        Err(_) => {
                            tracing::debug!(
                                chat = %guard.chat_id(),
                                window_id,
                                "post-action AX task failed"
                            );
                        }
                    }
                } else {
                    self.inner.clear_refs(guard);
                    tracing::debug!(
                        chat = %guard.chat_id(),
                        window_id,
                        "post-action AX snapshot discarded after window change or cancellation"
                    );
                }
            }

            attempted = Some((settle_ms, settle_mode, capture_ms_opt, post_ax_ms_opt));
        }

        let total_ms = elapsed_ms(call_start);
        let (settle, mode, capture, post_ax_ms) =
            attempted.unwrap_or((0, SettleMode::Skipped, None, None));
        let timing = build_act_timing(
            act_ms, ax_ms_opt, post_ax_ms, settle, mode, capture, total_ms,
        );
        let observation_skipped = should_observe_after && post_shot.is_none() && post_ax.is_none();
        let mut payload = serde_json::json!({
            "completed": completed_json,
            "status": if mutating { "dispatched_unverified" } else { "waited" },
            "guidance": if observation_skipped {
                OBSERVATION_SKIPPED_GUIDANCE
            } else {
                DISPATCH_GUIDANCE
            },
            "effectVerified": false,
            "timing": timing,
        });
        if let Some(obj) = payload.as_object_mut() {
            if observation_skipped {
                obj.insert("observationSkipped".into(), serde_json::json!(true));
            }
            if let Some(route) = delivery_route {
                obj.insert("deliveryRoute".into(), serde_json::json!(route));
            }
            if let Some(ax) = post_ax {
                obj.insert("generation".into(), serde_json::json!(ax.generation));
                obj.insert("outline".into(), Value::String(ax.outline));
                obj.insert("nodeCount".into(), serde_json::json!(ax.node_count));
                obj.insert("refCount".into(), serde_json::json!(ax.ref_count));
                obj.insert("truncated".into(), serde_json::json!(ax.truncated));
                if ax.outline_truncated {
                    obj.insert("outlineTruncated".into(), serde_json::json!(true));
                }
            }
        }
        attach_hit_mismatch(&mut payload, hit_mismatch.as_ref());
        if let Some((shot_meta, encoded, mime_type, marker_applied)) = post_shot {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("screenshot".into(), shot_meta);
            }
            tracing::debug!(
                chat = %guard.chat_id(),
                tool = "desktop_act",
                completed = completed.len(),
                act_ms,
                ax_ms = ?ax_ms_opt,
                post_ax_ms = ?post_ax_ms,
                settle_ms = settle,
                settle_mode = mode.as_str(),
                capture_ms = ?capture,
                total_ms,
                marker_applied,
                has_warning = hit_mismatch.is_some(),
                "desktop_act completed"
            );
            return Ok(DesktopToolReply::with_image(
                payload.to_string(),
                encoded,
                mime_type,
            ));
        }
        tracing::debug!(
            chat = %guard.chat_id(),
            tool = "desktop_act",
            completed = completed.len(),
            act_ms,
            ax_ms = ?ax_ms_opt,
            post_ax_ms = ?post_ax_ms,
            settle_ms = settle,
            settle_mode = mode.as_str(),
            total_ms,
            has_warning = hit_mismatch.is_some(),
            "desktop_act completed"
        );
        Ok(DesktopToolReply::ok(payload.to_string()))
    }

    /// Execute one Tier 1 (AX) or Tier 2 (background window events / explicit foreground)
    /// action with full policy, approval, lock, and Esc verification.
    async fn execute_targeted_step(
        &self,
        guard: &DesktopGuard,
        win: &WindowInfo,
        focus_mode: FocusMode,
        action: &DesktopAction,
        ax_identity: Option<(u64, Option<u64>)>,
        index: usize,
    ) -> Result<ActionOutcome, DesktopError> {
        let backend = Arc::clone(guard.backend());
        let policy = guard.policy().clone();
        let cancel = guard.cancel_token().clone();
        let chat_id = guard.chat_id().to_string();
        let lock_id = guard.lock_id();
        let inner = Arc::clone(&self.inner);
        let win = win.clone();
        let action = action.clone();
        let input_attempted = guard.input_attempted.clone();

        tokio::task::spawn_blocking(move || {
            if cancel.is_cancelled() {
                return Err(DesktopError::Aborted {
                    completed_actions: index,
                    reason: cancel
                        .reason()
                        .unwrap_or_else(|| "cancelled before action".into()),
                });
            }
            let (current_backend, current_policy, _) = inner
                .resolve_eligible_context()
                .map_err(|_| stale_window())?;
            if current_policy != policy
                || !Arc::ptr_eq(&current_backend, &backend)
                || inner.is_read_only_session(&chat_id)
                || inner.ensure_session_computer_use_enabled(&chat_id).is_err()
                || !inner.is_approved(
                    &chat_id,
                    &ApprovalKey::for_window(win.pid, &win.app_name, win.bundle_id.as_deref()),
                )
            {
                return Err(DesktopError::InvalidArgument {
                    detail: "Desktop permission changed or read-only".into(),
                });
            }
            verify_step(
                backend.as_ref(),
                &policy,
                &win,
                focus_mode,
                &action,
                &cancel,
            )?;
            if cancel.is_cancelled()
                || !lock(&inner.lock_state).as_ref().is_some_and(|a| {
                    a.lock_id == lock_id
                        && a.esc_guard.is_some()
                        && a.bound.as_ref().is_some_and(|b| same_window(b, &win))
                })
            {
                return Err(DesktopError::Aborted {
                    completed_actions: index,
                    reason: "desktop control stopped".into(),
                });
            }
            let (_, show_cursor) = inner.effective_session_options(&chat_id);
            if !show_cursor {
                let _ = backend.hide_overlay();
            }
            let mut target = DesktopTarget::from_window(&win, focus_mode);
            target.ax_identity = ax_identity;
            target.show_overlay = show_cursor;
            input_attempted.store(true, std::sync::atomic::Ordering::Release);
            let mut out =
                match backend.perform_action_targeted(&action, Some(&target), &policy, &cancel) {
                    Ok(out) => out,
                    Err(DesktopError::Aborted { reason, .. }) => {
                        return Err(DesktopError::Aborted {
                            completed_actions: index,
                            reason,
                        });
                    }
                    Err(other) => return Err(other),
                };
            out.index = index;
            Ok(out)
        })
        .await
        .map_err(|_| DesktopError::Platform {
            detail: "desktop_act step task failed".into(),
        })?
    }

    /// Only unbind the active window when it actually disappeared/changed; keep reusable
    /// window bindings intact across recoverable errors.
    fn handle_act_step_error(&self, guard: &DesktopGuard, win: &WindowInfo, err: &DesktopError) {
        let should_unbind = matches!(err, DesktopError::NotFound { .. })
            || verify_window(guard.backend.as_ref(), guard.policy(), win).is_err();
        if should_unbind {
            let _ = self.inner.bind(guard, None, true);
        }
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
            return Ok((elapsed_ms(start), SettleMode::BackgroundDelay));
        }

        let budget = |default| {
            requested_settle_ms
                .unwrap_or(default)
                .min(MAX_POST_ACTION_SETTLE_MS)
                .saturating_sub(trailing_wait_ms)
        };
        let skip_initial_wait = trailing_wait_ms >= SMART_SETTLE_INITIAL_WAIT_MS;
        let baseline_usable = baseline.as_ref().is_some_and(|base| {
            target_display_id.is_none_or(|tid| base.display_id.is_none_or(|bid| bid == tid))
        });

        let fallback_sleep_ms = || match requested_settle_ms {
            Some(ms) => ms
                .min(DEFAULT_FALLBACK_SETTLE_CAP_MS)
                .saturating_sub(trailing_wait_ms),
            None => DEFAULT_FALLBACK_SETTLE_MS.saturating_sub(trailing_wait_ms),
        };

        // Keeping SCStream off by default avoids persistent full-display Screen Recording
        // overhead and indicator churn. Without a live frame-diff stream, cap unconditional
        // fallback sleep tightly so passing a larger adaptive `maxSettleMs` never stalls.
        let Some(base) = baseline.filter(|_| baseline_usable) else {
            let sleep_ms = fallback_sleep_ms();
            if sleep_ms > 0 {
                cancellable_sleep(guard, Duration::from_millis(sleep_ms)).await?;
            }
            guard.ensure_not_cancelled()?;
            return Ok((elapsed_ms(start), SettleMode::FallbackSleep));
        };

        let max_wait = Duration::from_millis(budget(DEFAULT_SMART_SETTLE_MAX_MS));
        let deadline = start + max_wait;

        // Initial wait so fast UI responses start rendering before first diff check.
        // Skip when the batch already ended with an explicit Wait >= SMART_SETTLE_INITIAL_WAIT_MS
        // so batches that still include a wait never double-wait.
        if !skip_initial_wait {
            let initial_wait = Duration::from_millis(
                SMART_SETTLE_INITIAL_WAIT_MS.saturating_sub(trailing_wait_ms),
            )
            .min(max_wait);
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
            if std::time::Instant::now() >= deadline {
                return Ok((elapsed_ms(start), SettleMode::SmartTimeout));
            }
            let probed = tokio::time::timeout(
                deadline.saturating_duration_since(std::time::Instant::now()),
                self.probe_frame_signature(guard),
            )
            .await
            .unwrap_or_default()
            .filter(|sig| sig.display_id == base.display_id);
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
                    let target_fallback = Duration::from_millis(fallback_sleep_ms()).min(max_wait);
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
            if x < 0.
                || y < 0.
                || x >= f64::from(space.image_width)
                || y >= f64::from(space.image_height)
            {
                return Err(DesktopToolError::ToolFailed(
                    "Outside screenshot image".into(),
                ));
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

    pub(super) async fn require_window(
        &self,
        guard: &DesktopGuard,
        id: u32,
    ) -> Result<WindowInfo, DesktopToolError> {
        let backend = guard.backend.clone();
        let policy = guard.policy.clone();
        let result = tokio::task::spawn_blocking(move || backend.resolve_window(id, &policy))
            .await
            .map_err(|_| failed(stale_window()))?;
        guard.ensure_not_cancelled()?;
        let win = result.map_err(failed)?;
        guard.policy.check_window(&win).map_err(failed)?;
        if win.window_id != id || !same_window(&win, &win) {
            return Err(failed(stale_window()));
        }
        Ok(win)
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
    ) -> Result<AppScope, DesktopToolError> {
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
        if let Some(scope) = self.inner.scope(guard.chat_id(), &key) {
            if let Some(epoch) = lock(&self.inner.approvals)
                .get(guard.chat_id())
                .and_then(|s| s.epochs.get(&key))
                .copied()
                && pid != 0
            {
                match guard.backend.process_epoch(pid) {
                    Some(live) if live == epoch => {}
                    Some(_) => return Err(failed(stale_window())),
                    None => {
                        return Err(failed(DesktopError::NotFound {
                            detail: format!("target window/process (pid {pid}) not found"),
                        }));
                    }
                }
            }
            if let AppScope::System(epoch) = scope {
                if let Some(expected_epoch) = epoch {
                    if pid != 0 {
                        match guard.backend.process_epoch(pid) {
                            Some(live) if live == expected_epoch => {}
                            Some(_) => return Err(failed(stale_window())),
                            None => {
                                return Err(failed(DesktopError::NotFound {
                                    detail: format!("target window/process (pid {pid}) not found"),
                                }));
                            }
                        }
                    }
                } else if pid != 0 {
                    // `allow_all_system` dynamic grant: pin the live process epoch for this app.
                    if let Some(live_epoch) = guard.backend.process_epoch(pid) {
                        let mut approvals = lock(&self.inner.approvals);
                        if let Some(set) = approvals.get_mut(guard.chat_id()) {
                            set.epochs.insert(key.clone(), live_epoch);
                            set.approved
                                .insert(key.clone(), AppScope::System(Some(live_epoch)));
                        }
                    } else {
                        return Err(failed(DesktopError::NotFound {
                            detail: format!("target window/process (pid {pid}) not found"),
                        }));
                    }
                }
            }
            return Ok(
                if lock(&self.inner.approvals)
                    .get(guard.chat_id())
                    .is_some_and(|s| s.background_requested.contains(&key))
                {
                    AppScope::Background
                } else {
                    scope
                },
            );
        }

        let question_id = format!("computer-use-app-{}", uuid::Uuid::new_v4());
        let mut question = app_approval_question(
            question_id.clone(),
            pid,
            app_name,
            bundle_id,
            capability,
            tool_name,
            tool_call_id,
        );
        let system_input_offered = !self.inner.is_read_only_session(guard.chat_id())
            && matches!(key, ApprovalKey::BundleId(..))
            && !lock(&self.inner.approvals)
                .get(guard.chat_id())
                .is_some_and(|s| s.isolated_page);
        if !system_input_offered {
            let note = "This session: background or targeted access only, subject to current permissions (no system mouse/keyboard input).";
            question.question = format!("Allow access to {app_name}? {note}");
            if let Some(card) = question.permission.as_mut().and_then(|p| p.card.as_mut()) {
                card.text.en.why = vec![cypher_proto::CardSegment {
                    text: note.into(),
                    code: false,
                    label: false,
                    mark: None,
                }];
            }
        }
        let label = bundle_id.unwrap_or(app_name);
        self.request_approval(
            guard,
            key,
            question_id,
            question,
            label,
            system_input_offered,
        )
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
            .is_approved(guard.chat_id(), &ApprovalKey::DisplayCapture(display_id))
        {
            return Ok(());
        }
        let question_id = format!("computer-use-display-{}", uuid::Uuid::new_v4());
        let question =
            display_capture_approval_question(question_id.clone(), display_id, tool_call_id);
        self.request_approval(
            guard,
            ApprovalKey::DisplayCapture(display_id),
            question_id,
            question,
            "display capture",
            false,
        )
        .await
        .map(|_| ())
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_approval(
        &self,
        guard: &DesktopGuard,
        key: ApprovalKey,
        question_id: String,
        question: UserInputQuestion,
        target_label: &str,
        system_input_offered: bool,
    ) -> Result<AppScope, DesktopToolError> {
        guard.ensure_not_cancelled()?;
        let pid = match key {
            ApprovalKey::BundleId(_, pid) => pid,
            _ => 0,
        };
        let epoch = (pid != 0)
            .then(|| guard.backend.process_epoch(pid))
            .flatten();
        guard.update_hud_mode(
            HudMode::Waiting,
            format!("Waiting for approval · {target_label}"),
            Some(target_label.to_string()),
        );

        let rx = self
            .inner
            .dispatch_approval(guard.chat_id(), vec![question])
            .map_err(|err| DesktopToolError::ToolFailed(err.to_string()))?;

        let finished = lock(&self.inner.active_subruns)
            .get(guard.chat_id())
            .map(|t| lock(t).finished.clone())
            .unwrap_or_default();
        let answers = tokio::select! {
            biased;
            _ = finished.cancelled() => return Err(unauthorized()),
            _ = tokio::time::sleep_until(guard.call_deadline) => return Err(DesktopToolError::ToolFailed(
                "[access.timeout] No input sent. The local approval expired; stop.".into())),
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

        let choice = match answers.as_slice() {
            [a] if a.question_id == question_id && a.labels.len() == 1 => a.labels[0].as_str(),
            _ => "",
        };
        let app = !matches!(key, ApprovalKey::DisplayCapture(_));
        if epoch.is_some() && guard.backend.process_epoch(pid) != epoch {
            return Err(failed(stale_window()));
        }
        let system_eligible = system_input_offered
            && app
            && matches!(key, ApprovalKey::BundleId(..))
            && !self.inner.is_read_only_session(guard.chat_id())
            && !lock(&self.inner.approvals)
                .get(guard.chat_id())
                .is_some_and(|s| s.isolated_page);

        let (scope, grant_all_apps, grant_all_system) = match choice {
            cypher_proto::CU_ALLOW_SESSION_ACK | cypher_proto::CU_SYSTEM_ACK if app => {
                if system_eligible {
                    if pid != 0 && (epoch.is_none() || guard.backend.process_epoch(pid) != epoch) {
                        return Err(failed(stale_window()));
                    }
                    (AppScope::System(epoch), false, false)
                } else if choice == cypher_proto::CU_ALLOW_SESSION_ACK {
                    // User clicked "Allow for this session" in read-only or non-system context.
                    (AppScope::Targeted, false, false)
                } else {
                    return Err(DesktopToolError::ToolFailed(format!(
                        "User denied Computer Use access to {target_label} for this session."
                    )));
                }
            }
            cypher_proto::CU_ALLOW_ALL_ACK if app => {
                if system_eligible {
                    if pid != 0 && (epoch.is_none() || guard.backend.process_epoch(pid) != epoch) {
                        return Err(failed(stale_window()));
                    }
                    (AppScope::System(epoch), true, true)
                } else {
                    (AppScope::Targeted, true, false)
                }
            }
            cypher_proto::CU_BACKGROUND_OPTION if app => (AppScope::Background, false, false),
            // Legacy raw option strings (without local confirmation ack) NEVER silently upgrade
            // to system mouse/keyboard input — they stay strictly targeted.
            COMPUTER_USE_APPROVE_ALL_APPS_OPTION | LEGACY_APPROVE_ALL_APPS_OPTION if app => {
                (AppScope::Targeted, true, false)
            }
            COMPUTER_USE_APPROVE_OPTION => (AppScope::Targeted, false, false),
            _ => {
                return Err(DesktopToolError::ToolFailed(format!(
                    "User denied Computer Use access to {target_label} for this session."
                )));
            }
        };

        let slot = lock(&self.inner.lock_state);
        if !slot
            .as_ref()
            .is_some_and(|a| a.lock_id == guard.lock_id && !a.cancel.is_cancelled())
        {
            return Err(failed(stale_window()));
        }
        let mut approvals = lock(&self.inner.approvals);
        let set = approvals.entry(guard.chat_id().into()).or_default();
        if grant_all_apps {
            set.allow_all_non_sensitive_apps = true;
            if grant_all_system {
                set.allow_all_system = true;
            }
        }
        if !matches!(key, ApprovalKey::BundleId(_, 0)) {
            if let Some(epoch) = epoch {
                set.epochs.insert(key.clone(), epoch);
            }
            set.approved.insert(key, scope);
        }
        Ok(scope)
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
        if links.sessions.run_level(chat_id) == Some(SandboxLevel::ReadOnly) {
            return true;
        }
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
        self.scope(chat_id, key).is_some()
    }

    fn scope(&self, chat_id: &str, key: &ApprovalKey) -> Option<AppScope> {
        let approvals = lock(&self.approvals);
        let set = approvals.get(chat_id)?;
        set.approved.get(key).copied().or_else(|| {
            if !set.allow_all_non_sensitive_apps || matches!(key, ApprovalKey::DisplayCapture(_)) {
                return None;
            }
            if set.allow_all_system
                && !set.isolated_page
                && !set.background_requested.contains(key)
                && matches!(key, ApprovalKey::BundleId(..))
                && !self.is_read_only_session(chat_id)
            {
                Some(AppScope::System(set.epochs.get(key).copied()))
            } else {
                Some(AppScope::Targeted)
            }
        })
    }

    pub(super) fn resolve_system_epoch(
        &self,
        chat_id: &str,
        win: &WindowInfo,
        backend: &dyn DesktopBackend,
    ) -> Option<u64> {
        if self.is_read_only_session(chat_id) || self.effective_session_options(chat_id).0 {
            return None;
        }
        let key = ApprovalKey::window(win);
        if !matches!(key, ApprovalKey::BundleId(..)) {
            return None;
        }
        let mut approvals = lock(&self.approvals);
        let set = approvals.get_mut(chat_id)?;
        if set.isolated_page || set.background_requested.contains(&key) {
            return None;
        }
        match set.approved.get(&key).copied() {
            Some(AppScope::System(Some(epoch))) => Some(epoch),
            Some(AppScope::Background | AppScope::Targeted | AppScope::System(None)) => None,
            None if set.allow_all_non_sensitive_apps && set.allow_all_system => {
                let live_epoch = backend.process_epoch(win.pid)?;
                set.epochs.insert(key.clone(), live_epoch);
                set.approved.insert(key, AppScope::System(Some(live_epoch)));
                Some(live_epoch)
            }
            None => None,
        }
    }

    fn has_active_subrun(&self, chat_id: &str) -> bool {
        lock(&self.active_subruns).contains_key(chat_id)
    }

    pub(super) fn runtime_links(&self) -> Option<(SessionsEngine, WorkspaceHost)> {
        lock(&self.runtime)
            .as_ref()
            .map(|r| (r.sessions.clone(), r.workspace.clone()))
    }

    pub(super) fn effective_session_options(&self, chat_id: &str) -> (bool, bool) {
        let settings = self.settings.load().ok();
        let chat_cu = self
            .runtime_links()
            .and_then(|(_, workspace)| {
                workspace.launch_config(chat_id).or_else(|| {
                    workspace
                        .chat(chat_id)
                        .ok()
                        .flatten()
                        .and_then(|c| c.config)
                })
            })
            .and_then(|c| c.computer_use);
        let background_only = chat_cu
            .as_ref()
            .and_then(|c| c.background_only)
            .or_else(|| settings.as_ref().and_then(|s| s.background_only))
            .unwrap_or(false);
        let show_cursor = chat_cu
            .as_ref()
            .and_then(|c| c.show_cursor)
            .or_else(|| settings.as_ref().and_then(|s| s.show_cursor))
            .unwrap_or(true);
        (background_only, show_cursor)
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
            if st.force_stop.is_cancelled() {
                return Err(DesktopToolError::ToolFailed(
                    "Desktop run stopped; no further actions allowed.".into(),
                ));
            }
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
                    let old = active.esc_guard.replace(esc_guard);
                    drop(slot);
                    drop(old);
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
        if !lock(&self.lock_state)
            .as_ref()
            .is_some_and(|a| a.lock_id == guard.lock_id && a.esc_guard.is_some())
        {
            return Err(DesktopToolError::ToolFailed(
                "Cannot install physical Esc listener; no input sent".into(),
            ));
        }
        guard.ensure_not_cancelled()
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

    fn clear_refs(&self, guard: &DesktopGuard) {
        if let Some(active) = lock(&self.lock_state)
            .as_mut()
            .filter(|a| a.lock_id == guard.lock_id)
        {
            active.ui_refs.invalidate();
            active.backend.invalidate_refs();
        }
    }

    fn clear_screenshot(&self, guard: &DesktopGuard) {
        if let Some(active) = lock(&self.lock_state)
            .as_mut()
            .filter(|a| a.lock_id == guard.lock_id)
        {
            active.last_screenshot = None;
            active.image_generation = None;
            active.visual = None;
        }
    }

    pub(super) fn clear_system_target(&self, guard: &DesktopGuard) {
        if let Some(active) = lock(&self.lock_state)
            .as_mut()
            .filter(|a| a.lock_id == guard.lock_id)
        {
            active.system_target = None;
        }
    }

    pub(super) fn clear_system_target_for_chat(&self, chat_id: &str) {
        if let Some(active) = lock(&self.lock_state)
            .as_mut()
            .filter(|a| a.chat_id == chat_id)
        {
            active.system_target = None;
        }
    }

    fn bind(
        &self,
        guard: &DesktopGuard,
        win: Option<&WindowInfo>,
        reset: bool,
    ) -> Result<(), DesktopToolError> {
        guard.ensure_not_cancelled()?;
        let mut slot = lock(&self.lock_state);
        let active = slot
            .as_mut()
            .filter(|a| a.lock_id == guard.lock_id)
            .ok_or_else(|| failed(stale_window()))?;
        if reset
            || !active
                .bound
                .as_ref()
                .zip(win)
                .is_some_and(|(a, b)| surface::same_surface(a, b))
        {
            active.ui_refs.invalidate();
            active.last_screenshot = None;
            active.image_generation = None;
            active.visual = None;
            if let Some(next_win) = win
                && active
                    .system_target
                    .as_ref()
                    .is_some_and(|(prev, _)| !same_window(prev, next_win))
            {
                active.system_target = None;
            }
            active.backend.invalidate_refs();
            if active.bound.is_some() {
                let _ = active.backend.release_background_focus();
            }
        }
        active.bound = win.cloned();
        Ok(())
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
        if matches!(
            reason,
            ReleaseReason::TurnCompleted
                | ReleaseReason::TurnInterrupted
                | ReleaseReason::TurnErrored
                | ReleaseReason::Shutdown
        ) {
            lock(&self.stalls).retain(|key, _| only_chat_id.is_some_and(|chat| chat != key));
            lock(&self.turn_stops).retain(|key, _| only_chat_id.is_some_and(|chat| chat != key));
        }
        let should_evict_warm = !matches!(
            reason,
            ReleaseReason::TurnCompleted | ReleaseReason::IdleTimeout
        );
        // Session approvals persist across user turns, idle timeouts, transient errors,
        // and permission-prompt timeouts. Clear ONLY on explicit user Stop, physical Esc,
        // disabling Computer Use / config change / chat deletion, or engine shutdown.
        let should_clear_approvals = matches!(
            reason,
            ReleaseReason::StopRequested
                | ReleaseReason::PhysicalEscape
                | ReleaseReason::SettingsDisabled
                | ReleaseReason::Shutdown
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
            if should_clear_approvals {
                lock(&self.approvals).retain(|key, _| only_chat_id.is_some_and(|chat| chat != key));
            }
            if matches {
                self.retiring
                    .store(true, std::sync::atomic::Ordering::Release);
                if let Some(active) = slot.as_ref() {
                    active.cancel.cancel(reason.message());
                    active.async_cancel.cancel();
                }
                slot.take()
            } else {
                None
            }
        }?;
        let chat_id = removed.chat_id.clone();
        if should_evict_warm && only_chat_id.is_none() {
            self.evict_warm_subruns(Some(&chat_id));
        }
        teardown_lock(removed, reason, from_escape_callback);
        self.retiring
            .store(false, std::sync::atomic::Ordering::Release);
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
            if let Some(active) = slot.as_ref().filter(|a| a.lock_id == lock_id) {
                self.retiring
                    .store(true, std::sync::atomic::Ordering::Release);
                active.cancel.cancel(reason.message());
                active.async_cancel.cancel();
                if matches!(
                    reason,
                    ReleaseReason::StopRequested
                        | ReleaseReason::PhysicalEscape
                        | ReleaseReason::SettingsDisabled
                        | ReleaseReason::Shutdown
                ) {
                    lock(&self.approvals).remove(&active.chat_id);
                }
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
        self.retiring
            .store(false, std::sync::atomic::Ordering::Release);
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
    #[cfg(target_os = "macos")]
    drop(active.browser.take());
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
    if active.scratch_dir.exists() && std::fs::remove_dir_all(&active.scratch_dir).is_err() {
        tracing::warn!("failed to remove desktop scratch directory");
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
        if res.is_err() {
            tracing::warn!("failed to sweep stale desktop scratch entry");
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
    post_ax_ms: Option<u64>,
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
    if let Some(post_ax) = post_ax_ms {
        map.insert("postAxMs".into(), serde_json::json!(post_ax));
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

fn matches_opened_app(w: &WindowInfo, outcome: &OpenAppOutcome) -> bool {
    w.is_on_screen
        && w.layer == 0
        && w.pid != 0
        && Some(w.pid) == outcome.pid
        && w.bundle_id
            .as_deref()
            .zip(outcome.bundle_id.as_deref())
            .is_some_and(|(a, b)| !a.is_empty() && a.eq_ignore_ascii_case(b))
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
    if obs.outline_truncated {
        payload.insert("outlineTruncated".into(), serde_json::json!(true));
    }
    if let Some(screenshot) = obs.screenshot {
        payload.insert("screenshot".into(), screenshot);
    }
    obs.image
}

const DISPATCH_GUIDANCE: &str =
    "Check the post-action screenshot or outline to verify the intended effect before moving on.";
const OBSERVATION_SKIPPED_GUIDANCE: &str = "Post-action screenshot and UI outline were both unavailable. Call desktop_screenshot or desktop_inspect_ui before issuing the next desktop_act.";

fn is_tier2_fallback_eligible_error(err: &DesktopError) -> bool {
    let blocked_detail = |detail: &str| {
        let lower = detail.to_ascii_lowercase();
        detail.contains("[keyboard.protected-receiver]")
            || detail.contains("[pointer.protected-target]")
            || lower.contains("secure")
            || detail.contains("Pointer outside bound window")
            || detail.contains("target coordinates lie outside bound window")
            || detail.contains("paste:true")
            || detail.contains("unknown hotkey")
            || detail.contains("Desktop permission changed")
            || detail.contains("No verified window binding")
            || detail.contains("decision.")
            || lower.contains("forbids")
    };
    match err {
        DesktopError::SelfBlocked { .. }
        | DesktopError::AppBlocked { .. }
        | DesktopError::PermissionDenied { .. }
        | DesktopError::Aborted { .. }
        | DesktopError::NotFound { .. }
        | DesktopError::UnknownRef { .. }
        | DesktopError::StaleRef { .. } => false,
        DesktopError::InvalidArgument { detail }
        | DesktopError::Platform { detail }
        | DesktopError::Unsupported { reason: detail } => !blocked_detail(detail),
    }
}

fn route_wire_str(route: DeliveryRoute) -> &'static str {
    match route {
        DeliveryRoute::GuardedForegroundFallback => "system_input",
        other => other.as_str(),
    }
}

fn serialize_completed_outcome(out: &ActionOutcome) -> Value {
    let mut obj = serde_json::to_value(out)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if let Some(route) = out.delivery_route {
        obj.insert(
            "deliveryRoute".into(),
            Value::String(route_wire_str(route).to_string()),
        );
    }
    Value::Object(obj)
}

fn summarize_delivery_route_wire(completed: &[ActionOutcome]) -> Option<&'static str> {
    let mut routes = completed
        .iter()
        .filter_map(|s| s.delivery_route.map(route_wire_str));
    let first = routes.next()?;
    Some(if routes.any(|r| r != first) {
        "mixed"
    } else {
        first
    })
}

fn attach_hit_mismatch(payload: &mut Value, mismatch: Option<&HitMismatchWarning>) {
    if let Some(warn) = mismatch
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("clickWarning".into(), Value::String(warn.message.clone()));
        obj.insert("hitMismatch".into(), warn.details.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cypher_desktop_control::{Rect, TccPermission};

    fn sample_win(layer: i32, bounds: Rect) -> WindowInfo {
        WindowInfo {
            window_id: 42,
            pid: 1001,
            app_name: "Weather".into(),
            bundle_id: Some("com.apple.weather".into()),
            title: "London".into(),
            bounds,
            display_id: 1,
            backing_scale: 2.0,
            is_on_screen: true,
            is_focused: true,
            layer,
            surface: None,
        }
    }

    #[test]
    fn same_window_allows_layers_0_to_10_and_sub_point_bounds_tolerance() {
        let base = sample_win(3, Rect::new(100.0, 200.0, 400.0, 300.0));
        let sub_pt = sample_win(3, Rect::new(100.4, 199.6, 400.5, 299.5));
        assert!(same_window(&base, &sub_pt));

        // Upper boundary layer 10 is accepted when matched; layer 11 or mismatched layer is rejected.
        let layer10 = sample_win(10, Rect::new(100.0, 200.0, 400.0, 300.0));
        assert!(same_window(&layer10, &layer10));
        let layer11 = sample_win(11, Rect::new(100.0, 200.0, 400.0, 300.0));
        assert!(!same_window(&layer11, &layer11));
        let layer0 = sample_win(0, Rect::new(100.0, 200.0, 400.0, 300.0));
        assert!(!same_window(&base, &layer0));

        // Bounds shift >= 1.0pt is still rejected.
        let moved = sample_win(3, Rect::new(101.0, 200.0, 400.0, 300.0));
        assert!(!same_window(&base, &moved));

        // Empty or mismatched bundle_id is strictly rejected.
        let mut no_bundle = base.clone();
        no_bundle.bundle_id = Some(String::new());
        assert!(!same_window(&base, &no_bundle));
        let mut upper_bundle = base.clone();
        upper_bundle.bundle_id = Some("COM.APPLE.WEATHER".into());
        assert!(same_window(&base, &upper_bundle));
    }

    #[test]
    fn tier2_fallback_allows_general_delivery_errors_and_blocks_security_redlines() {
        // General Tier 2 delivery failures escalate cleanly to Tier 3.
        for eligible in [
            DesktopError::InvalidArgument {
                detail: "[surface.blocked] Target point is blocked by an active prompt or overlay"
                    .into(),
            },
            DesktopError::InvalidArgument {
                detail: "[pointer.unverified-target] Background scroll target window changed"
                    .into(),
            },
            DesktopError::InvalidArgument {
                detail: "[keyboard.surface-blocked] Background hotkey blocked".into(),
            },
            DesktopError::Platform {
                detail: "CGEventPostToPid failed transiently".into(),
            },
            DesktopError::Unsupported {
                reason: "CGEventSetWindowLocation SPI unavailable".into(),
            },
        ] {
            assert!(
                is_tier2_fallback_eligible_error(&eligible),
                "expected eligible: {eligible:?}"
            );
        }

        // Security red lines & non-escalatable errors are ALWAYS blocked.
        for blocked in [
            DesktopError::SelfBlocked { pid: 1 },
            DesktopError::AppBlocked {
                bundle_id: "com.1password.1password".into(),
            },
            DesktopError::PermissionDenied {
                permission: TccPermission::Accessibility,
                detail: "denied".into(),
            },
            DesktopError::Aborted {
                completed_actions: 0,
                reason: "esc".into(),
            },
            DesktopError::NotFound {
                detail: "window gone".into(),
            },
            DesktopError::UnknownRef {
                ref_id: "e1".into(),
            },
            DesktopError::StaleRef {
                ref_id: "e1".into(),
                detail: "stale".into(),
            },
            DesktopError::InvalidArgument {
                detail: "[keyboard.protected-receiver] secure field".into(),
            },
            DesktopError::InvalidArgument {
                detail: "[pointer.protected-target] AXSecureTextField".into(),
            },
            DesktopError::InvalidArgument {
                detail: "Target is a secure password control".into(),
            },
            DesktopError::InvalidArgument {
                detail: "Pointer outside bound window".into(),
            },
            DesktopError::InvalidArgument {
                detail: "paste:true is forbidden".into(),
            },
            DesktopError::InvalidArgument {
                detail: "unknown hotkey spec".into(),
            },
            DesktopError::InvalidArgument {
                detail: "Desktop permission changed".into(),
            },
            DesktopError::InvalidArgument {
                detail: "No verified window binding".into(),
            },
            DesktopError::InvalidArgument {
                detail: "[decision.required] permission dialog".into(),
            },
            DesktopError::InvalidArgument {
                detail: "Background-only approval forbids activation".into(),
            },
            DesktopError::Platform {
                detail: "Secure input active".into(),
            },
        ] {
            assert!(
                !is_tier2_fallback_eligible_error(&blocked),
                "must NOT escalate: {blocked:?}"
            );
        }
    }
}
