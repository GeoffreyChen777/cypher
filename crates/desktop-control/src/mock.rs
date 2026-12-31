//! Reusable in-memory [`DesktopBackend`] mock for M1 unit tests and M2a engine integration tests.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use image::{ExtendedColorType, Rgb, RgbImage};

use crate::action::{
    ActionOutcome, CancellationToken, DesktopAction, MouseButton, validate_action,
};
use crate::ax::{AxInspectOptions, UiNode, UiRefTable, UiTreeSnapshot, prune_and_cap_tree};
use crate::backend::DesktopBackend;
use crate::error::{DesktopError, DesktopResult, TccPermission};
use crate::esc::EscMonitorGuard;
use crate::policy::{AccessPolicy, normalize_app_name};
use crate::screenshot::{
    ImageFormat, ScreenshotCoordinateSpace, ScreenshotOutput, ScreenshotRequest, ScreenshotTarget,
};
use crate::system::{
    self, ActivateOutcome, Driver, Environment, Event, Kind, SystemInput, SystemResult,
};
use crate::types::{
    AppTargetQuery, BlockedReason, DeliveryRoute, DesktopTarget, FocusMode, FrameSignature,
    HitTestResult, HudState, OpenAppOutcome, OverlayEffect, Point, Rect, ResolvedAppInfo,
    SpiCapabilities, SystemSettingsPane, TccPermissionRequestOutcome, TccStatus, WindowInfo,
};

/// Minimal valid 1x1 PNG bytes used as default mock screenshot payload.
const MOCK_PNG_BYTES: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE,
    0x42, 0x60, 0x82,
];

/// Valid minimal 1x1 JPEG bytes generated once via `image::codecs::jpeg::JpegEncoder`.
fn default_mock_jpeg_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let img = RgbImage::from_pixel(1, 1, Rgb([128, 128, 128]));
        let mut buf = Vec::new();
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 75);
        let _ = enc.encode(img.as_raw(), 1, 1, ExtendedColorType::Rgb8);
        buf
    })
}

/// Callback invoked whenever [`MockDesktopBackend`] executes a `perform_action` step.
pub type ActionHook = Arc<dyn Fn(&DesktopAction) + Send + Sync>;

/// Dynamic frame signature generator invoked on each `latest_frame_signature` probe
/// (receives 0-based probe index).
pub type FrameSignatureHook = Arc<dyn Fn(usize) -> Option<FrameSignature> + Send + Sync>;

/// Installed macOS application entry for deterministic `resolve_app` / `open_app` testing.
#[derive(Debug, Clone, PartialEq)]
pub struct MockInstalledApp {
    pub app_name: String,
    pub bundle_id: Option<String>,
    pub bundle_path: Option<String>,
    pub launch_pid: u32,
    /// Optional window spawned when cold-launched via `open_app`.
    pub launch_window: Option<WindowInfo>,
    /// Number of `list_windows` polls before `launch_window` becomes visible (0 = immediate).
    pub window_appear_delay_polls: usize,
}

impl MockInstalledApp {
    pub fn new(app_name: impl Into<String>, bundle_id: Option<String>, launch_pid: u32) -> Self {
        let app_name = app_name.into();
        let bundle_path = Some(format!("/Applications/{app_name}.app"));
        Self {
            app_name,
            bundle_id,
            bundle_path,
            launch_pid,
            launch_window: None,
            window_appear_delay_polls: 0,
        }
    }

    pub fn with_launch_window(mut self, window: WindowInfo, delay_polls: usize) -> Self {
        self.launch_window = Some(window);
        self.window_appear_delay_polls = delay_polls;
        self
    }
}

struct PendingDelayedWindow {
    remaining_polls: usize,
    window: WindowInfo,
}

/// Mock display geometry for [`MockDesktopBackend`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MockDisplay {
    pub display_id: u32,
    pub bounds: Rect,
    pub backing_scale: f64,
}

impl Default for MockDisplay {
    fn default() -> Self {
        Self {
            display_id: 1,
            bounds: Rect::new(0.0, 0.0, 1_440.0, 900.0),
            backing_scale: 2.0,
        }
    }
}

struct ActiveEscMonitor {
    id: u64,
    cancel: CancellationToken,
    on_escape: Arc<dyn Fn() + Send + Sync>,
}

struct MockState {
    tcc_status: TccStatus,
    displays: Vec<MockDisplay>,
    /// Windows ordered front-to-back in Z-order.
    windows: Vec<WindowInfo>,
    installed_apps: Vec<MockInstalledApp>,
    pending_delayed_windows: Vec<PendingDelayedWindow>,
    self_app_identity: HashMap<u32, ResolvedAppInfo>,
    recorded_open_apps: Vec<AppTargetQuery>,
    recorded_open_app_activates: Vec<bool>,
    recorded_action_targets: Vec<Option<DesktopTarget>>,
    recorded_present_windows: Vec<(u32, Option<u32>)>,
    bg_click_focus_confirmed: Option<bool>,
    bg_focus_release_count: usize,
    ui_trees: HashMap<u32, UiNode>,
    ref_table: UiRefTable,
    next_generation: u64,
    screenshot_bytes: Option<Vec<u8>>,
    requested_permissions: Vec<SystemSettingsPane>,
    permission_request_outcomes: HashMap<SystemSettingsPane, TccPermissionRequestOutcome>,
    default_permission_request_outcome: TccPermissionRequestOutcome,
    opened_settings: Vec<SystemSettingsPane>,
    recorded_actions: Vec<DesktopAction>,
    recorded_screenshots: Vec<ScreenshotRequest>,
    hud_history: Vec<Option<HudState>>,
    current_hud: Option<HudState>,
    overlay_history: Vec<Option<OverlayEffect>>,
    overlay_visible: bool,
    stream_active: bool,
    stream_start_count: usize,
    stream_stop_count: usize,
    stream_start_error: Option<DesktopError>,
    current_frame_signature: Option<FrameSignature>,
    frame_signature_queue: VecDeque<FrameSignature>,
    frame_signature_hook: Option<FrameSignatureHook>,
    frame_signature_probe_count: usize,
    esc_monitor: Option<ActiveEscMonitor>,
    next_esc_id: u64,
    esc_unavailable: bool,
    injected_errors: VecDeque<DesktopError>,
    action_hook: Option<ActionHook>,
    ax_hit_pid: Option<u32>,
    focus_fails: bool,
}

impl Default for MockState {
    fn default() -> Self {
        Self {
            tcc_status: TccStatus {
                accessibility: true,
                screen_recording: true,
                macos_supported: true,
            },
            displays: vec![MockDisplay::default()],
            windows: Vec::new(),
            installed_apps: Vec::new(),
            pending_delayed_windows: Vec::new(),
            self_app_identity: HashMap::new(),
            recorded_open_apps: Vec::new(),
            recorded_open_app_activates: Vec::new(),
            recorded_action_targets: Vec::new(),
            recorded_present_windows: Vec::new(),
            bg_click_focus_confirmed: None,
            bg_focus_release_count: 0,
            ui_trees: HashMap::new(),
            ref_table: UiRefTable::new(),
            next_generation: 1,
            screenshot_bytes: None,
            requested_permissions: Vec::new(),
            permission_request_outcomes: HashMap::new(),
            default_permission_request_outcome: TccPermissionRequestOutcome::PromptShown,
            opened_settings: Vec::new(),
            recorded_actions: Vec::new(),
            recorded_screenshots: Vec::new(),
            hud_history: Vec::new(),
            current_hud: None,
            overlay_history: Vec::new(),
            overlay_visible: false,
            stream_active: false,
            stream_start_count: 0,
            stream_stop_count: 0,
            stream_start_error: None,
            current_frame_signature: None,
            frame_signature_queue: VecDeque::new(),
            frame_signature_hook: None,
            frame_signature_probe_count: 0,
            esc_monitor: None,
            next_esc_id: 1,
            esc_unavailable: false,
            injected_errors: VecDeque::new(),
            action_hook: None,
            ax_hit_pid: None,
            focus_fails: false,
        }
    }
}

/// Deterministic, thread-safe in-memory [`DesktopBackend`] implementation.
///
/// Enforces all policy checks (hard PID self-block, sensitive-app blocklist, TCC
/// gating, AX pruning/caps, ref invalidation, Retina/zoom math, pre-click hit-tests,
/// and physical `Esc` cancellation) without requiring macOS TCC grants or a GUI.
#[derive(Clone, Default)]
pub struct MockDesktopBackend {
    state: Arc<Mutex<MockState>>,
    pub sink: Arc<Mutex<SystemSink>>,
}

/// Stand-in for WindowServer. Only synthetic requests can populate this
/// sink; it never installs a tap or invokes any native delivery method.
#[derive(Default)]
pub struct SystemSink {
    pub visual: bool,
    pub busy: bool,
    /// Number of `quiet()` polls that report busy before becoming idle (simulates user pausing).
    pub busy_polls_before_idle: usize,
    /// Deterministic cancellation hook: after `N` busy `quiet()` polls, cancel the given token
    /// (simulates physical `Esc` arriving during pre-dispatch idle wait without spawning a thread).
    pub cancel_after_busy_polls: Option<(usize, CancellationToken)>,
    pub hide_notice: bool,
    pub activate_fails: bool,
    /// Simulate user mouse/keyboard activity arriving during activation (triggers `UserActive`).
    pub activate_bumps_activity: bool,
    /// Simulate the target window shifting position when activated (triggers `Reobserve`).
    pub activate_geometry_changes: bool,
    pub activity: u64,
    pub layout_change: u64,
    pub process_change: u64,
    pub editor: u64,
    pub warnings: usize,
    pub activations: usize,
    pub events: Vec<CapturedEvent>,
    pub intervene_after: Option<usize>,
}

pub struct CapturedEvent {
    pub kind: &'static str,
    pub point: Point,
    pub button: MouseButton,
    pub click_state: u32,
    pub flags: u64,
    pub code: u16,
    pub units: Vec<u16>,
    pub cleanup: bool,
}

impl Driver for MockDesktopBackend {
    fn check_point(&self, input: &SystemInput<'_>, point: Point) -> bool {
        let win = input.window;
        let is_front = self.frontmost_pid().ok().flatten() == Some(win.pid);
        !is_front
            || self
                .hit_test(point.x, point.y, input.policy)
                .is_ok_and(|h| {
                    h.allowed
                        && h.pid == Some(win.pid)
                        && h.window_id == Some(win.window_id)
                        && h.bundle_id == win.bundle_id
                })
    }

    fn warn(&self) -> bool {
        let mut s = self.sink.lock().unwrap();
        s.warnings += 1;
        !s.hide_notice
    }

    fn quiet(&self) -> bool {
        let mut s = self.sink.lock().unwrap();
        let is_quiet = if s.busy_polls_before_idle > 0 {
            s.busy_polls_before_idle -= 1;
            false
        } else {
            !s.busy
        };
        if !is_quiet {
            let cancel_token = if let Some((remaining, token)) = s.cancel_after_busy_polls.as_mut()
            {
                if *remaining <= 1 {
                    let token = token.clone();
                    s.cancel_after_busy_polls = None;
                    Some(token)
                } else {
                    *remaining -= 1;
                    None
                }
            } else {
                None
            };
            drop(s);
            if let Some(token) = cancel_token {
                token.cancel("physical Esc pressed");
            }
        }
        is_quiet
    }

    fn activate(&self, input: &SystemInput<'_>, env: Environment) -> ActivateOutcome {
        let mut outcome = ActivateOutcome::Failed;
        let delivered = input.cancel.deliver(|| {
            let (fails, geom_changed, activity_ok) = {
                let mut s = self.sink.lock().unwrap();
                s.activations += 1;
                if s.activate_bumps_activity {
                    s.activity = s.activity.saturating_add(1);
                }
                (
                    s.activate_fails,
                    s.activate_geometry_changes,
                    s.activity == env.activity,
                )
            };
            if fails || !activity_ok {
                return;
            }
            if self
                .focus_window(input.window.window_id, input.policy)
                .is_ok_and(|w| {
                    w.is_focused
                        && w.pid == input.window.pid
                        && w.window_id == input.window.window_id
                })
            {
                if geom_changed {
                    let mut guard = self.lock();
                    if let Some(w) = guard
                        .windows
                        .iter_mut()
                        .find(|w| w.window_id == input.window.window_id)
                    {
                        w.bounds.x += 20.0;
                    }
                    outcome = ActivateOutcome::ReadyGeometryChanged;
                } else {
                    outcome = ActivateOutcome::ReadyUnchanged;
                }
            }
        });
        if delivered {
            outcome
        } else {
            ActivateOutcome::Failed
        }
    }

    fn submit(
        &self,
        input: &SystemInput<'_>,
        env: Environment,
        event: Event<'_>,
        cleanup: bool,
    ) -> bool {
        let win = input.window;
        if cleanup && !matches!(event.kind, Kind::Up | Kind::KeyUp) {
            return false;
        }
        if !cleanup && self.sink.lock().unwrap().activity != env.activity {
            return false;
        }
        if !cleanup
            && !event.keyboard()
            && (!win.bounds.contains_point(event.point)
                || !self
                    .hit_test(event.point.x, event.point.y, input.policy)
                    .is_ok_and(|h| {
                        h.allowed
                            && h.pid == Some(win.pid)
                            && h.window_id == Some(win.window_id)
                            && h.bundle_id == win.bundle_id
                    }))
        {
            return false;
        }
        #[cfg(target_os = "macos")]
        if !crate::macos::check_constructed_event(event) {
            return false;
        }
        let record = || {
            let mut s = self.sink.lock().unwrap();
            s.events.push(CapturedEvent {
                kind: match event.kind {
                    Kind::Down => "down",
                    Kind::Drag => "drag",
                    Kind::Up => "up",
                    Kind::Move => "move",
                    Kind::Scroll => "scroll",
                    Kind::KeyDown => "keyDown",
                    Kind::KeyUp => "keyUp",
                },
                point: event.point,
                button: event.button,
                click_state: event.click_state,
                flags: event.flags,
                code: event.code,
                units: event.text.to_vec(),
                cleanup,
            });
            if s.intervene_after == Some(s.events.len()) {
                s.activity += 1;
            }
        };
        if cleanup {
            record();
            true
        } else {
            input.cancel.deliver(record)
        }
    }
}

impl std::fmt::Debug for MockDesktopBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockDesktopBackend").finish()
    }
}

impl MockDesktopBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_tcc_status(self, status: TccStatus) -> Self {
        self.set_tcc_status(status);
        self
    }

    pub fn set_tcc_status(&self, status: TccStatus) {
        self.lock().tcc_status = status;
    }

    pub fn with_displays(self, displays: Vec<MockDisplay>) -> Self {
        self.lock().displays = displays;
        self
    }

    pub fn with_windows(self, windows: Vec<WindowInfo>) -> Self {
        self.lock().windows = windows;
        self
    }

    pub fn set_windows(&self, windows: Vec<WindowInfo>) {
        self.lock().windows = windows;
    }

    pub fn with_ui_tree(self, window_id: u32, root: UiNode) -> Self {
        self.set_ui_tree(window_id, root);
        self
    }

    pub fn set_ui_tree(&self, window_id: u32, root: UiNode) {
        self.lock().ui_trees.insert(window_id, root);
    }

    pub fn set_screenshot_bytes(&self, bytes: Option<Vec<u8>>) {
        self.lock().screenshot_bytes = bytes;
    }

    /// Queue an error to be returned by the next [`DesktopBackend::perform_action`] call.
    pub fn push_action_error(&self, err: DesktopError) {
        self.lock().injected_errors.push_back(err);
    }

    /// Register a hook invoked during [`DesktopBackend::perform_action`] after validation
    /// (useful for simulating a mid-batch physical `Esc` keypress).
    pub fn set_action_hook(&self, hook: Option<ActionHook>) {
        self.lock().action_hook = hook;
    }

    /// Configure the simulated macOS Accessibility hit-test PID returned by
    /// `AXUIElementCopyElementAtPosition` during `hit_test`.
    pub fn set_ax_hit_pid(&self, pid: Option<u32>) {
        self.lock().ax_hit_pid = pid;
    }

    /// Simulate `focus_window` failing to move frontmost activation to the target window.
    pub fn set_esc_unavailable(&self, unavailable: bool) {
        self.lock().esc_unavailable = unavailable;
    }

    pub fn set_focus_fails(&self, fails: bool) {
        self.lock().focus_fails = fails;
    }

    /// Simulate a physical `Esc` keypress on the active monitor.
    ///
    /// Returns `true` if a monitor was active and notified.
    pub fn trigger_escape(&self) -> bool {
        let active = {
            let guard = self.lock();
            guard
                .esc_monitor
                .as_ref()
                .map(|m| (m.cancel.clone(), Arc::clone(&m.on_escape)))
        };
        if let Some((cancel, on_escape)) = active {
            cancel.cancel("physical Esc pressed");
            on_escape();
            true
        } else {
            false
        }
    }

    pub fn is_esc_monitor_active(&self) -> bool {
        self.lock().esc_monitor.is_some()
    }

    pub fn recorded_actions(&self) -> Vec<DesktopAction> {
        self.lock().recorded_actions.clone()
    }

    pub fn recorded_screenshots(&self) -> Vec<ScreenshotRequest> {
        self.lock().recorded_screenshots.clone()
    }

    pub fn requested_permissions(&self) -> Vec<SystemSettingsPane> {
        self.lock().requested_permissions.clone()
    }

    /// Configure the outcome returned by `request_tcc_permission` for a specific pane.
    pub fn set_permission_request_outcome(
        &self,
        pane: SystemSettingsPane,
        outcome: TccPermissionRequestOutcome,
    ) {
        self.lock()
            .permission_request_outcomes
            .insert(pane, outcome);
    }

    /// Configure the default outcome returned by `request_tcc_permission` when no
    /// per-pane override is set.
    pub fn set_default_permission_request_outcome(&self, outcome: TccPermissionRequestOutcome) {
        self.lock().default_permission_request_outcome = outcome;
    }

    pub fn opened_settings_panes(&self) -> Vec<SystemSettingsPane> {
        self.lock().opened_settings.clone()
    }

    pub fn current_hud(&self) -> Option<HudState> {
        self.lock().current_hud.clone()
    }

    pub fn hud_history(&self) -> Vec<Option<HudState>> {
        self.lock().hud_history.clone()
    }

    pub fn is_overlay_visible(&self) -> bool {
        self.lock().overlay_visible
    }

    pub fn overlay_history(&self) -> Vec<Option<OverlayEffect>> {
        self.lock().overlay_history.clone()
    }

    pub fn recorded_overlay_effects(&self) -> Vec<OverlayEffect> {
        self.lock()
            .overlay_history
            .iter()
            .filter_map(|item| item.clone())
            .collect()
    }

    pub fn is_capture_stream_active(&self) -> bool {
        self.lock().stream_active
    }

    pub fn capture_stream_start_count(&self) -> usize {
        self.lock().stream_start_count
    }

    pub fn capture_stream_stop_count(&self) -> usize {
        self.lock().stream_stop_count
    }

    pub fn set_stream_start_error(&self, err: Option<DesktopError>) {
        self.lock().stream_start_error = err;
    }

    /// Set the steady-state frame signature returned by `latest_frame_signature` once any
    /// queued signatures are consumed (while persistent stream is active).
    pub fn set_frame_signature(&self, sig: Option<FrameSignature>) {
        self.lock().current_frame_signature = sig;
    }

    /// Enqueue a deterministic sequence of frame signatures consumed one per
    /// `latest_frame_signature` call while the persistent stream is active.
    pub fn push_frame_signatures<I>(&self, sigs: I)
    where
        I: IntoIterator<Item = FrameSignature>,
    {
        self.lock().frame_signature_queue.extend(sigs);
    }

    /// Clear any queued or steady-state frame signatures and reset the probe counter.
    pub fn clear_frame_signatures(&self) {
        let mut guard = self.lock();
        guard.current_frame_signature = None;
        guard.frame_signature_queue.clear();
        guard.frame_signature_hook = None;
        guard.frame_signature_probe_count = 0;
    }

    /// Register a dynamic hook invoked on each `latest_frame_signature` probe (while stream active).
    pub fn set_frame_signature_hook(&self, hook: Option<FrameSignatureHook>) {
        self.lock().frame_signature_hook = hook;
    }

    pub fn frame_signature_probe_count(&self) -> usize {
        self.lock().frame_signature_probe_count
    }

    /// Register installed applications discoverable via `resolve_app` / `open_app`.
    pub fn with_installed_apps(self, apps: Vec<MockInstalledApp>) -> Self {
        self.lock().installed_apps = apps;
        self
    }

    pub fn register_installed_app(&self, app: MockInstalledApp) {
        self.lock().installed_apps.push(app);
    }

    /// Configure the process identity returned by `app_identity_for_pid(pid)`.
    pub fn set_app_identity_for_pid(&self, pid: u32, info: ResolvedAppInfo) {
        self.lock().self_app_identity.insert(pid, info);
    }

    pub fn recorded_open_apps(&self) -> Vec<AppTargetQuery> {
        self.lock().recorded_open_apps.clone()
    }

    pub fn recorded_open_app_activates(&self) -> Vec<bool> {
        self.lock().recorded_open_app_activates.clone()
    }

    pub fn recorded_action_targets(&self) -> Vec<Option<DesktopTarget>> {
        self.lock().recorded_action_targets.clone()
    }

    pub fn recorded_present_windows(&self) -> Vec<(u32, Option<u32>)> {
        self.lock().recorded_present_windows.clone()
    }

    pub fn set_bg_click_focus_confirmed(&self, confirmed: Option<bool>) {
        self.lock().bg_click_focus_confirmed = confirmed;
    }

    pub fn bg_focus_release_count(&self) -> usize {
        self.lock().bg_focus_release_count
    }

    pub fn ref_generation(&self) -> u64 {
        self.lock().ref_table.generation()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl DesktopBackend for MockDesktopBackend {
    fn system_environment(&self, window: &WindowInfo) -> Option<Environment> {
        let process = self.process_epoch(window.pid)?;
        let windows = self.lock();
        let front = windows.windows.iter().find(|win| win.is_focused)?;
        let sink = self.sink.lock().unwrap();
        Some(Environment {
            process,
            layout: 1 + sink.layout_change,
            activity: sink.activity,
            receiver: sink.editor,
            front: front.pid,
            focused_window: front.window_id,
        })
    }

    fn needs_system_input(
        &self,
        _: &WindowInfo,
        _: &DesktopAction,
        _: &AccessPolicy,
        _: &CancellationToken,
    ) -> DesktopResult<bool> {
        Ok(self.sink.lock().unwrap().visual)
    }

    fn perform_system_input(&self, input: &SystemInput<'_>) -> DesktopResult<SystemResult> {
        system::execute(self, input)
    }

    fn process_epoch(&self, pid: u32) -> Option<u64> {
        self.lock()
            .windows
            .iter()
            .any(|w| w.pid == pid)
            .then_some(u64::from(pid) + self.sink.lock().unwrap().process_change)
    }

    fn tcc_status(&self) -> DesktopResult<TccStatus> {
        Ok(self.lock().tcc_status)
    }

    fn request_tcc_permission(
        &self,
        pane: SystemSettingsPane,
    ) -> DesktopResult<TccPermissionRequestOutcome> {
        let mut guard = self.lock();
        guard.requested_permissions.push(pane);
        Ok(guard
            .permission_request_outcomes
            .get(&pane)
            .copied()
            .unwrap_or(guard.default_permission_request_outcome))
    }

    fn open_system_settings(&self, pane: SystemSettingsPane) -> DesktopResult<()> {
        self.lock().opened_settings.push(pane);
        Ok(())
    }

    fn list_windows(&self, policy: &AccessPolicy) -> DesktopResult<Vec<WindowInfo>> {
        let mut guard = self.lock();
        if !guard.pending_delayed_windows.is_empty() {
            let mut ready = Vec::new();
            let mut still_pending = Vec::new();
            for mut item in guard.pending_delayed_windows.drain(..) {
                if item.remaining_polls == 0 {
                    ready.push(item.window);
                } else {
                    item.remaining_polls -= 1;
                    still_pending.push(item);
                }
            }
            guard.pending_delayed_windows = still_pending;
            for win in ready {
                guard.windows.retain(|w| w.window_id != win.window_id);
                if win.is_focused {
                    for other in &mut guard.windows {
                        other.is_focused = false;
                    }
                    guard.windows.insert(0, win);
                } else {
                    guard.windows.push(win);
                }
            }
        }
        let windows = guard.windows.clone();
        Ok(policy.filter_windows(windows))
    }

    fn resolve_window(&self, id: u32, policy: &AccessPolicy) -> DesktopResult<WindowInfo> {
        let win = self
            .lock()
            .windows
            .iter()
            .find(|w| w.window_id == id)
            .cloned()
            .ok_or_else(|| DesktopError::NotFound {
                detail: "window not found".into(),
            })?;
        policy.check_window(&win)?;
        Ok(win)
    }

    fn focus_window(&self, window_id: u32, policy: &AccessPolicy) -> DesktopResult<WindowInfo> {
        let mut guard = self.lock();
        let pos = guard
            .windows
            .iter()
            .position(|w| w.window_id == window_id)
            .ok_or_else(|| DesktopError::NotFound {
                detail: format!("window {window_id} not found"),
            })?;
        policy.check_window(&guard.windows[pos])?;

        if guard.focus_fails {
            let mut win = guard.windows[pos].clone();
            win.is_focused = false;
            return Ok(win);
        }

        // Move window to front of Z-order and mark focused.
        let mut win = guard.windows.remove(pos);
        for other in &mut guard.windows {
            other.is_focused = false;
        }
        win.is_focused = true;
        guard.windows.insert(0, win.clone());

        // Switching focus invalidates refs bound to another window.
        if guard.ref_table.window_id() != Some(window_id) {
            guard.ref_table.invalidate();
        }
        Ok(win)
    }

    fn frontmost_pid(&self) -> DesktopResult<Option<u32>> {
        Ok(self
            .lock()
            .windows
            .iter()
            .find(|w| w.is_focused)
            .map(|w| w.pid))
    }

    fn inspect_ui(
        &self,
        window_id: u32,
        options: &AxInspectOptions,
        policy: &AccessPolicy,
    ) -> DesktopResult<(UiTreeSnapshot, UiRefTable)> {
        let mut guard = self.lock();
        if !guard.tcc_status.accessibility {
            return Err(DesktopError::PermissionDenied {
                permission: TccPermission::Accessibility,
                detail: "Accessibility permission not granted".to_string(),
            });
        }
        let win = guard
            .windows
            .iter()
            .find(|w| w.window_id == window_id)
            .cloned()
            .ok_or_else(|| DesktopError::NotFound {
                detail: format!("window {window_id} not found"),
            })?;
        policy.check_window(&win)?;

        let raw_tree = guard.ui_trees.get(&window_id).cloned().unwrap_or_else(|| {
            UiNode::new("AXWindow")
                .with_title(win.title.clone())
                .with_bounds(win.bounds)
        });

        let generation = guard.next_generation;
        guard.next_generation = guard.next_generation.saturating_add(1);

        let pruned = prune_and_cap_tree(
            raw_tree,
            generation,
            win.pid,
            Some(win.window_id),
            win.bundle_id.as_deref(),
            options,
        );
        guard
            .ref_table
            .replace(generation, win.pid, Some(win.window_id), pruned.refs);

        let snapshot = UiTreeSnapshot {
            generation,
            pid: win.pid,
            window_id: Some(win.window_id),
            bundle_id: win.bundle_id,
            app_name: win.app_name,
            root: pruned.root,
            node_count: pruned.node_count,
            ref_count: pruned.ref_count,
            truncated: pruned.truncated,
        };
        let table = guard.ref_table.clone();
        Ok((snapshot, table))
    }

    fn capture_screenshot(
        &self,
        request: &ScreenshotRequest,
        policy: &AccessPolicy,
    ) -> DesktopResult<ScreenshotOutput> {
        request.validate()?;
        let mut guard = self.lock();
        if !guard.tcc_status.macos_supported {
            return Err(DesktopError::Unsupported {
                reason: "macOS 14.0+ is required for ScreenCaptureKit screenshots".to_string(),
            });
        }
        if !guard.tcc_status.screen_recording {
            return Err(DesktopError::PermissionDenied {
                permission: TccPermission::ScreenRecording,
                detail: "Screen Recording permission not granted".to_string(),
            });
        }
        guard.recorded_screenshots.push(request.clone());

        let (target_bounds, display_id, backing_scale, window_id, excluded_window_count) =
            match request.target {
                ScreenshotTarget::Display { display_id } => {
                    let display = match display_id {
                        Some(id) => guard
                            .displays
                            .iter()
                            .find(|d| d.display_id == id)
                            .copied()
                            .ok_or_else(|| DesktopError::NotFound {
                                detail: format!("display {id} not found"),
                            })?,
                        None => guard.displays.first().copied().unwrap_or_default(),
                    };
                    let excluded = guard
                        .windows
                        .iter()
                        .filter(|w| w.is_on_screen && policy.check_window(w).is_err())
                        .count();
                    (
                        display.bounds,
                        display.display_id,
                        display.backing_scale,
                        None,
                        excluded,
                    )
                }
                ScreenshotTarget::Window { window_id } => {
                    let win = guard
                        .windows
                        .iter()
                        .find(|w| w.window_id == window_id)
                        .cloned()
                        .ok_or_else(|| DesktopError::NotFound {
                            detail: format!("window {window_id} not found"),
                        })?;
                    policy.check_window(&win)?;
                    (
                        win.bounds,
                        win.display_id,
                        win.backing_scale.max(1.0),
                        Some(win.window_id),
                        0,
                    )
                }
            };

        let capture_bounds =
            ScreenshotCoordinateSpace::resolve_capture_bounds(target_bounds, request.region)?;
        let coordinate_space = ScreenshotCoordinateSpace::compute(
            capture_bounds,
            backing_scale,
            request.effective_max_dimension(),
        )?;

        let bytes = match &guard.screenshot_bytes {
            Some(custom) => custom.clone(),
            None => match request.format {
                ImageFormat::Png => MOCK_PNG_BYTES.to_vec(),
                ImageFormat::Jpeg { .. } => default_mock_jpeg_bytes().to_vec(),
            },
        };

        Ok(ScreenshotOutput {
            bytes,
            format: request.format,
            coordinate_space,
            display_id,
            window_id,
            excluded_window_count,
        })
    }

    fn hit_test(&self, x: f64, y: f64, policy: &AccessPolicy) -> DesktopResult<HitTestResult> {
        let point = Point::new(x, y);
        if !point.is_finite() {
            return Err(DesktopError::InvalidArgument {
                detail: format!("hit_test coordinates must be finite: ({x}, {y})"),
            });
        }
        let guard = self.lock();
        let mut candidates = Vec::new();
        for w in &guard.windows {
            if w.is_on_screen && w.layer >= 0 && w.bounds.contains_point(point) {
                candidates.push(w.clone());
                if w.layer == 0
                    || ((0..=10).contains(&w.layer)
                        && !crate::policy::is_transparent_system_overlay(
                            w.bundle_id.as_deref(),
                            &w.app_name,
                        ))
                {
                    break;
                }
            }
        }
        Ok(policy.classify_hit_candidates(point, &candidates, guard.ax_hit_pid))
    }

    fn perform_action(
        &self,
        action: &DesktopAction,
        policy: &AccessPolicy,
        cancel: &CancellationToken,
    ) -> DesktopResult<ActionOutcome> {
        self.perform_action_targeted(action, None, policy, cancel)
    }

    fn perform_action_targeted(
        &self,
        action: &DesktopAction,
        target: Option<&DesktopTarget>,
        policy: &AccessPolicy,
        cancel: &CancellationToken,
    ) -> DesktopResult<ActionOutcome> {
        validate_action(action)?;
        if cancel.is_cancelled() {
            return Err(DesktopError::Aborted {
                completed_actions: 0,
                reason: cancel
                    .reason()
                    .unwrap_or_else(|| "cancelled before action".to_string()),
            });
        }

        let hook = {
            let mut guard = self.lock();
            if !guard.tcc_status.accessibility {
                return Err(DesktopError::PermissionDenied {
                    permission: TccPermission::Accessibility,
                    detail: "Accessibility permission not granted".to_string(),
                });
            }
            if let Some(err) = guard.injected_errors.pop_front() {
                return Err(err);
            }
            guard.action_hook.clone()
        };

        let bg_target = target
            .filter(|t| t.pid > 0 && t.window_id > 0 && t.focus_mode == FocusMode::Background);
        let mut hit_test = None;
        let mut end_hit_test = None;
        let mut overlay_effect: Option<OverlayEffect> = None;
        let mut delivery_route = None;
        let mut focus_confirmed = None;
        let mut requires_observation = false;

        if let Some(t) = target {
            policy.check_target(t.pid, t.bundle_id.as_deref())?;
            let win = self.resolve_window(t.window_id, policy)?;
            if win.pid != t.pid
                || win.bundle_id != t.bundle_id
                || win.bounds != t.bounds()
                || !win.is_on_screen
                || (t.focus_mode == FocusMode::Foreground && !win.is_focused)
            {
                return Err(DesktopError::InvalidArgument {
                    detail: "Window changed before delivery".into(),
                });
            }
        }

        match action {
            DesktopAction::AxPress { ref_id } | DesktopAction::AxSetValue { ref_id, .. } => {
                let guard = self.lock();
                let entry = guard.ref_table.resolve(ref_id)?;
                if let Some(t) = target {
                    t.check_ref(entry)?;
                }
                policy.check_target(entry.pid, entry.bundle_id.as_deref())?;
                if let Some(bounds) = entry.bounds
                    && bounds.is_valid()
                {
                    overlay_effect = Some(OverlayEffect::HighlightRect { bounds });
                }
                delivery_route = Some(DeliveryRoute::BackgroundAx);
            }
            DesktopAction::Click { x, y, clicks, .. } => {
                if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
                    if crate::policy::is_chromium_family_bundle_id(t.bundle_id.as_deref()) {
                        return Err(DesktopError::InvalidArgument {
                            detail:
                                "Background first-mouse unreliable; use AX or explicit foreground"
                                    .into(),
                        });
                    }
                    delivery_route = Some(DeliveryRoute::BackgroundPid);
                    let fc = self.lock().bg_click_focus_confirmed.unwrap_or(true);
                    focus_confirmed = Some(fc);
                    requires_observation = !fc;
                } else {
                    let hit = self.hit_test(*x, *y, policy)?;
                    enforce_hit_allowed(&hit)?;
                    hit_test = Some(hit);
                    overlay_effect = Some(OverlayEffect::Click {
                        x: *x,
                        y: *y,
                        clicks: *clicks,
                    });
                    delivery_route = Some(DeliveryRoute::Foreground);
                    focus_confirmed = Some(true);
                }
            }
            DesktopAction::MoveMouse { x, y } => {
                if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
                    delivery_route = Some(DeliveryRoute::BackgroundPid);
                } else {
                    let hit = self.hit_test(*x, *y, policy)?;
                    enforce_hit_allowed(&hit)?;
                    hit_test = Some(hit);
                    overlay_effect = Some(OverlayEffect::CursorMove { x: *x, y: *y });
                    delivery_route = Some(DeliveryRoute::Foreground);
                }
            }
            DesktopAction::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
                    delivery_route = Some(DeliveryRoute::BackgroundPid);
                } else {
                    let hit = self.hit_test(*x, *y, policy)?;
                    enforce_hit_allowed(&hit)?;
                    hit_test = Some(hit);
                    overlay_effect = Some(OverlayEffect::Scroll {
                        x: *x,
                        y: *y,
                        delta_x: *delta_x,
                        delta_y: *delta_y,
                    });
                    delivery_route = Some(DeliveryRoute::Foreground);
                }
            }
            DesktopAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                duration_ms,
                ..
            } => {
                if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
                    delivery_route = Some(DeliveryRoute::BackgroundPid);
                } else {
                    let start_hit = self.hit_test(*from_x, *from_y, policy)?;
                    enforce_hit_allowed(&start_hit)?;
                    let end_hit = self.hit_test(*to_x, *to_y, policy)?;
                    enforce_hit_allowed(&end_hit)?;
                    hit_test = Some(start_hit);
                    end_hit_test = Some(end_hit);
                    overlay_effect = Some(OverlayEffect::Drag {
                        from_x: *from_x,
                        from_y: *from_y,
                        to_x: *to_x,
                        to_y: *to_y,
                        duration_ms: *duration_ms,
                    });
                    delivery_route = Some(DeliveryRoute::Foreground);
                }
            }
            DesktopAction::AxMenu { .. } => {
                if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
                    delivery_route = Some(DeliveryRoute::BackgroundAx);
                } else {
                    let guard = self.lock();
                    if let Some(frontmost) = guard.windows.iter().find(|w| w.is_focused) {
                        policy.check_window(frontmost)?;
                    }
                    delivery_route = Some(DeliveryRoute::Foreground);
                }
            }
            DesktopAction::TypeText { .. } | DesktopAction::Hotkey { .. } => {
                if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
                    delivery_route = Some(DeliveryRoute::BackgroundPid);
                } else {
                    let guard = self.lock();
                    if let Some(frontmost) = guard.windows.iter().find(|w| w.is_focused) {
                        policy.check_window(frontmost)?;
                    }
                    delivery_route = Some(DeliveryRoute::Foreground);
                }
            }
            DesktopAction::Wait { duration_ms } => {
                if cancel.wait_timeout(std::time::Duration::from_millis(*duration_ms)) {
                    return Err(DesktopError::Aborted {
                        completed_actions: 0,
                        reason: cancel
                            .reason()
                            .unwrap_or_else(|| "cancelled during wait".to_string()),
                    });
                }
            }
        }

        let allow_overlay = target.is_none_or(|t| t.show_overlay);
        if !cancel.deliver(|| {
            let mut guard = self.lock();
            if allow_overlay && let Some(effect) = overlay_effect {
                guard.overlay_visible = true;
                guard.overlay_history.push(Some(effect));
            }
            guard.recorded_actions.push(action.clone());
            guard.recorded_action_targets.push(target.cloned());
        }) {
            return Err(DesktopError::Aborted {
                completed_actions: 0,
                reason: "cancelled before dispatch".into(),
            });
        }
        if let Some(hook) = hook {
            hook(action);
        }

        Ok(ActionOutcome {
            index: 0,
            action_kind: action.kind_name().to_string(),
            hit_test,
            end_hit_test,
            requires_observation,
            focus_confirmed,
            delivery_route,
        })
    }

    fn release_background_focus(&self) -> DesktopResult<()> {
        self.lock().bg_focus_release_count += 1;
        Ok(())
    }

    fn spi_capabilities(&self) -> DesktopResult<SpiCapabilities> {
        Ok(SpiCapabilities {
            core_graphics_window_location: true,
            core_graphics_connection: true,
            core_graphics_window_ordering: true,
            core_graphics_window_bounds: true,
            hi_services_copy_hierarchy: true,
            hi_services_copy_hierarchy_keys: true,
            hi_services_get_window: true,
            hi_services_get_actual_pid: true,
            hi_services_desires_attention: true,
            hi_services_get_process_for_pid: true,
            sky_light_update_control: true,
            sky_light_hw_capture_window_list_in_rect: true,
        })
    }

    fn invalidate_refs(&self) {
        self.lock().ref_table.invalidate();
    }

    fn start_esc_monitor(
        &self,
        cancel: CancellationToken,
        on_escape: Arc<dyn Fn() + Send + Sync>,
    ) -> DesktopResult<EscMonitorGuard> {
        let id = {
            let mut guard = self.lock();
            if !guard.tcc_status.accessibility {
                return Err(DesktopError::PermissionDenied {
                    permission: TccPermission::Accessibility,
                    detail: "Accessibility permission not granted".to_string(),
                });
            }
            if guard.esc_unavailable {
                return Err(DesktopError::Platform {
                    detail: "Esc monitor unavailable".into(),
                });
            }
            let id = guard.next_esc_id;
            guard.next_esc_id = guard.next_esc_id.saturating_add(1);
            guard.esc_monitor = Some(ActiveEscMonitor {
                id,
                cancel,
                on_escape,
            });
            id
        };

        let state = Arc::clone(&self.state);
        Ok(EscMonitorGuard::new(move || {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.esc_monitor.as_ref().is_some_and(|m| m.id == id) {
                guard.esc_monitor = None;
            }
        }))
    }

    fn show_hud(&self, state: &HudState) -> DesktopResult<()> {
        let mut guard = self.lock();
        guard.current_hud = Some(state.clone());
        guard.hud_history.push(Some(state.clone()));
        Ok(())
    }

    fn hide_hud(&self) -> DesktopResult<()> {
        let mut guard = self.lock();
        guard.current_hud = None;
        guard.hud_history.push(None);
        Ok(())
    }

    fn show_overlay_effect(&self, effect: &OverlayEffect) -> DesktopResult<()> {
        let mut guard = self.lock();
        guard.overlay_visible = true;
        guard.overlay_history.push(Some(effect.clone()));
        Ok(())
    }

    fn hide_overlay(&self) -> DesktopResult<()> {
        let mut guard = self.lock();
        guard.overlay_visible = false;
        guard.overlay_history.push(None);
        Ok(())
    }

    fn start_capture_stream(&self, _policy: &AccessPolicy) -> DesktopResult<()> {
        let mut guard = self.lock();
        if !guard.tcc_status.macos_supported {
            return Err(DesktopError::Unsupported {
                reason: "macOS 14.0+ is required for persistent SCStream".to_string(),
            });
        }
        if !guard.tcc_status.screen_recording {
            return Err(DesktopError::PermissionDenied {
                permission: TccPermission::ScreenRecording,
                detail: "Screen Recording permission not granted".to_string(),
            });
        }
        if let Some(err) = guard.stream_start_error.clone() {
            return Err(err);
        }
        guard.stream_active = true;
        guard.stream_start_count += 1;
        Ok(())
    }

    fn stop_capture_stream(&self) -> DesktopResult<()> {
        let mut guard = self.lock();
        guard.stream_active = false;
        guard.stream_stop_count += 1;
        Ok(())
    }

    fn latest_frame_signature(&self) -> DesktopResult<Option<FrameSignature>> {
        let hook_and_idx = {
            let mut guard = self.lock();
            if !guard.stream_active {
                return Ok(None);
            }
            let idx = guard.frame_signature_probe_count;
            guard.frame_signature_probe_count = guard.frame_signature_probe_count.saturating_add(1);
            if let Some(hook) = guard.frame_signature_hook.clone() {
                Some((hook, idx))
            } else if let Some(next) = guard.frame_signature_queue.pop_front() {
                guard.current_frame_signature = Some(next.clone());
                return Ok(Some(next));
            } else {
                return Ok(guard.current_frame_signature.clone());
            }
        };
        if let Some((hook, idx)) = hook_and_idx {
            let sig = hook(idx);
            if let Some(ref s) = sig {
                self.lock().current_frame_signature = Some(s.clone());
            }
            return Ok(sig);
        }
        Ok(None)
    }

    fn app_identity_for_pid(&self, pid: u32) -> DesktopResult<Option<ResolvedAppInfo>> {
        let guard = self.lock();
        if let Some(explicit) = guard.self_app_identity.get(&pid) {
            return Ok(Some(explicit.clone()));
        }
        if let Some(win) = guard.windows.iter().find(|w| w.pid == pid) {
            return Ok(Some(ResolvedAppInfo {
                app_name: win.app_name.clone(),
                bundle_id: win.bundle_id.clone(),
                bundle_path: None,
                pid: Some(win.pid),
                is_running: true,
            }));
        }
        Ok(None)
    }

    fn resolve_app(&self, query: &AppTargetQuery) -> DesktopResult<ResolvedAppInfo> {
        let q = query.normalized();
        if q.is_empty() {
            return Err(DesktopError::InvalidArgument {
                detail: "open_app requires appName and/or bundleId".to_string(),
            });
        }
        let guard = self.lock();
        resolve_mock_app_locked(&guard, &q).ok_or_else(|| DesktopError::NotFound {
            detail: format!(
                "application not found (appName={:?}, bundleId={:?})",
                q.app_name, q.bundle_id
            ),
        })
    }

    fn open_app_with_options(
        &self,
        query: &AppTargetQuery,
        activate: bool,
        policy: &AccessPolicy,
    ) -> DesktopResult<OpenAppOutcome> {
        let q = query.normalized();
        if q.is_empty() {
            return Err(DesktopError::InvalidArgument {
                detail: "open_app requires appName and/or bundleId".to_string(),
            });
        }
        policy.check_app_target(None, q.app_name.as_deref(), q.bundle_id.as_deref())?;

        let mut guard = self.lock();
        let resolved =
            resolve_mock_app_locked(&guard, &q).ok_or_else(|| DesktopError::NotFound {
                detail: format!(
                    "application not found (appName={:?}, bundleId={:?})",
                    q.app_name, q.bundle_id
                ),
            })?;
        policy.check_app_target(
            resolved.pid,
            Some(&resolved.app_name),
            resolved.bundle_id.as_deref(),
        )?;

        guard.recorded_open_apps.push(q.clone());
        guard.recorded_open_app_activates.push(activate);

        // Already running: activate only if explicitly requested; otherwise attach in background.
        if resolved.is_running {
            let mut focused_pid = resolved.pid;
            if let Some(pos) = guard.windows.iter().position(|w| {
                resolved.pid.is_some_and(|p| w.pid == p)
                    || resolved.bundle_id.as_deref().is_some_and(|bid| {
                        w.bundle_id
                            .as_deref()
                            .is_some_and(|wb| wb.eq_ignore_ascii_case(bid))
                    })
                    || w.app_name.eq_ignore_ascii_case(&resolved.app_name)
            }) {
                focused_pid = Some(guard.windows[pos].pid);
                if activate {
                    let mut win = guard.windows.remove(pos);
                    for other in &mut guard.windows {
                        other.is_focused = false;
                    }
                    win.is_focused = true;
                    guard.windows.insert(0, win);
                }
            }
            let visible_window_ids: Vec<u32> = guard
                .windows
                .iter()
                .filter(|w| w.is_on_screen && w.layer == 0 && Some(w.pid) == focused_pid)
                .map(|w| w.window_id)
                .collect();
            let preferred_window_id = guard
                .windows
                .iter()
                .find(|w| {
                    w.is_on_screen && w.layer == 0 && Some(w.pid) == focused_pid && w.is_focused
                })
                .map(|w| w.window_id)
                .or_else(|| visible_window_ids.first().copied());
            return Ok(OpenAppOutcome {
                app_name: resolved.app_name,
                bundle_id: resolved.bundle_id,
                pid: focused_pid,
                launched: false,
                // Like the native bridge, report actual foreground state even
                // for a background attach to an already-focused application.
                activated: activate
                    || guard
                        .windows
                        .iter()
                        .any(|w| w.is_focused && Some(w.pid) == focused_pid),
                preferred_window_id,
                visible_window_ids,
            });
        }

        // Cold launch from installed apps.
        let installed = find_installed_app_locked(&guard, &q)
            .cloned()
            .ok_or_else(|| DesktopError::NotFound {
                detail: format!("installed application '{}' not found", resolved.app_name),
            })?;
        policy.check_app_target(
            Some(installed.launch_pid),
            Some(&installed.app_name),
            installed.bundle_id.as_deref(),
        )?;

        if let Some(mut win) = installed.launch_window {
            if installed.window_appear_delay_polls == 0 {
                if activate {
                    for other in &mut guard.windows {
                        other.is_focused = false;
                    }
                    win.is_focused = true;
                    guard.windows.retain(|w| w.window_id != win.window_id);
                    guard.windows.insert(0, win);
                } else {
                    win.is_focused = false;
                    guard.windows.retain(|w| w.window_id != win.window_id);
                    guard.windows.push(win);
                }
            } else {
                win.is_focused = activate;
                guard.pending_delayed_windows.push(PendingDelayedWindow {
                    remaining_polls: installed.window_appear_delay_polls,
                    window: win,
                });
            }
        }

        let visible_window_ids: Vec<u32> = guard
            .windows
            .iter()
            .filter(|w| w.is_on_screen && w.layer == 0 && w.pid == installed.launch_pid)
            .map(|w| w.window_id)
            .collect();
        let preferred_window_id = visible_window_ids.first().copied();
        Ok(OpenAppOutcome {
            app_name: installed.app_name,
            bundle_id: installed.bundle_id,
            pid: Some(installed.launch_pid),
            launched: true,
            activated: activate,
            preferred_window_id,
            visible_window_ids,
        })
    }

    fn present_window_for_user(
        &self,
        pid: u32,
        window_id: Option<u32>,
        policy: &AccessPolicy,
    ) -> DesktopResult<()> {
        policy.check_target(pid, None)?;
        let mut guard = self.lock();
        let pos = match window_id {
            Some(wid) => guard
                .windows
                .iter()
                .position(|w| w.pid == pid && w.window_id == wid),
            None => guard.windows.iter().position(|w| w.pid == pid),
        }
        .ok_or_else(|| DesktopError::NotFound {
            detail: format!("window for pid {pid} (window_id={window_id:?}) not found"),
        })?;
        policy.check_window(&guard.windows[pos])?;
        guard.recorded_present_windows.push((pid, window_id));
        let mut win = guard.windows.remove(pos);
        for other in &mut guard.windows {
            other.is_focused = false;
        }
        win.is_focused = true;
        guard.windows.insert(0, win);
        Ok(())
    }
}

fn find_running_window_locked<'a>(
    guard: &'a MockState,
    q: &AppTargetQuery,
) -> Option<&'a WindowInfo> {
    if let Some(bid) = q.bundle_id.as_deref()
        && let Some(win) = guard.windows.iter().find(|w| {
            w.bundle_id
                .as_deref()
                .is_some_and(|wb| wb.eq_ignore_ascii_case(bid))
        })
    {
        return Some(win);
    }
    if let Some(name) = q.app_name.as_deref() {
        let target = normalize_app_name(name);
        if let Some(win) = guard
            .windows
            .iter()
            .find(|w| normalize_app_name(&w.app_name).eq_ignore_ascii_case(target))
        {
            return Some(win);
        }
    }
    None
}

fn find_installed_app_locked<'a>(
    guard: &'a MockState,
    q: &AppTargetQuery,
) -> Option<&'a MockInstalledApp> {
    if let Some(bid) = q.bundle_id.as_deref()
        && let Some(app) = guard.installed_apps.iter().find(|a| {
            a.bundle_id
                .as_deref()
                .is_some_and(|ab| ab.eq_ignore_ascii_case(bid))
        })
    {
        return Some(app);
    }
    if let Some(name) = q.app_name.as_deref() {
        let target = normalize_app_name(name);
        if let Some(app) = guard
            .installed_apps
            .iter()
            .find(|a| normalize_app_name(&a.app_name).eq_ignore_ascii_case(target))
        {
            return Some(app);
        }
    }
    None
}

fn resolve_mock_app_locked(guard: &MockState, q: &AppTargetQuery) -> Option<ResolvedAppInfo> {
    if let Some(win) = find_running_window_locked(guard, q) {
        let bundle_path = guard
            .installed_apps
            .iter()
            .find(|a| {
                win.bundle_id.as_deref().is_some_and(|wb| {
                    a.bundle_id
                        .as_deref()
                        .is_some_and(|ab| ab.eq_ignore_ascii_case(wb))
                }) || a.app_name.eq_ignore_ascii_case(&win.app_name)
            })
            .and_then(|a| a.bundle_path.clone());
        return Some(ResolvedAppInfo {
            app_name: win.app_name.clone(),
            bundle_id: win.bundle_id.clone(),
            bundle_path,
            pid: Some(win.pid),
            is_running: true,
        });
    }
    if let Some(app) = find_installed_app_locked(guard, q) {
        // Also check if already running by resolved bundle_id / name.
        let running = guard.windows.iter().find(|w| {
            app.bundle_id.as_deref().is_some_and(|ab| {
                w.bundle_id
                    .as_deref()
                    .is_some_and(|wb| wb.eq_ignore_ascii_case(ab))
            }) || w.app_name.eq_ignore_ascii_case(&app.app_name)
        });
        return Some(ResolvedAppInfo {
            app_name: app.app_name.clone(),
            bundle_id: app.bundle_id.clone(),
            bundle_path: app.bundle_path.clone(),
            pid: running.map(|w| w.pid),
            is_running: running.is_some(),
        });
    }
    None
}

fn enforce_hit_allowed(hit: &HitTestResult) -> DesktopResult<()> {
    if hit.allowed {
        return Ok(());
    }
    match &hit.blocked_reason {
        Some(BlockedReason::SelfPid { pid }) => Err(DesktopError::SelfBlocked { pid: *pid }),
        Some(BlockedReason::BlockedApp { bundle_id }) => Err(DesktopError::AppBlocked {
            bundle_id: bundle_id.clone(),
        }),
        None => Err(DesktopError::Platform {
            detail: "hit-test rejected target without reason".to_string(),
        }),
    }
}
