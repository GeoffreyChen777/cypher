//! Reusable in-memory [`DesktopBackend`] mock for M1 unit tests and M2a engine integration tests.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use crate::action::{ActionOutcome, CancellationToken, DesktopAction, validate_action};
use crate::ax::{AxInspectOptions, UiNode, UiRefTable, UiTreeSnapshot, prune_and_cap_tree};
use crate::backend::DesktopBackend;
use crate::error::{DesktopError, DesktopResult, TccPermission};
use crate::esc::EscMonitorGuard;
use crate::policy::AccessPolicy;
use crate::screenshot::{
    ImageFormat, ScreenshotCoordinateSpace, ScreenshotOutput, ScreenshotRequest, ScreenshotTarget,
};
use crate::types::{
    BlockedReason, HitTestResult, HudState, OverlayEffect, Point, Rect, SystemSettingsPane,
    TccStatus, WindowInfo,
};

/// Minimal valid 1x1 PNG bytes used as default mock screenshot payload.
const MOCK_PNG_BYTES: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE,
    0x42, 0x60, 0x82,
];

/// Minimal JPEG SOI/EOI marker bytes used as default mock JPEG payload.
const MOCK_JPEG_BYTES: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0xFF, 0xD9,
];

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

/// Callback invoked whenever [`MockDesktopBackend`] executes a `perform_action` step.
pub type ActionHook = Arc<dyn Fn(&DesktopAction) + Send + Sync>;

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
    ui_trees: HashMap<u32, UiNode>,
    ref_table: UiRefTable,
    next_generation: u64,
    screenshot_bytes: Option<Vec<u8>>,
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
    esc_monitor: Option<ActiveEscMonitor>,
    next_esc_id: u64,
    injected_errors: VecDeque<DesktopError>,
    action_hook: Option<ActionHook>,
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
            ui_trees: HashMap::new(),
            ref_table: UiRefTable::new(),
            next_generation: 1,
            screenshot_bytes: None,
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
            esc_monitor: None,
            next_esc_id: 1,
            injected_errors: VecDeque::new(),
            action_hook: None,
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

    pub fn ref_generation(&self) -> u64 {
        self.lock().ref_table.generation()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl DesktopBackend for MockDesktopBackend {
    fn tcc_status(&self) -> DesktopResult<TccStatus> {
        Ok(self.lock().tcc_status)
    }

    fn open_system_settings(&self, pane: SystemSettingsPane) -> DesktopResult<()> {
        self.lock().opened_settings.push(pane);
        Ok(())
    }

    fn list_windows(&self, policy: &AccessPolicy) -> DesktopResult<Vec<WindowInfo>> {
        let windows = self.lock().windows.clone();
        Ok(policy.filter_windows(windows))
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
                ImageFormat::Jpeg { .. } => MOCK_JPEG_BYTES.to_vec(),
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
        let top_window = guard
            .windows
            .iter()
            .find(|w| w.is_on_screen && w.layer >= 0 && w.bounds.contains_point(point));
        Ok(policy.classify_hit(point, top_window))
    }

    fn perform_action(
        &self,
        action: &DesktopAction,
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

        let mut hit_test = None;
        let mut overlay_effect: Option<OverlayEffect> = None;

        match action {
            DesktopAction::AxPress { ref_id } | DesktopAction::AxSetValue { ref_id, .. } => {
                let guard = self.lock();
                let entry = guard.ref_table.resolve(ref_id)?;
                policy.check_target(entry.pid, entry.bundle_id.as_deref())?;
                if let Some(bounds) = entry.bounds
                    && bounds.is_valid()
                {
                    overlay_effect = Some(OverlayEffect::HighlightRect { bounds });
                }
            }
            DesktopAction::Click { x, y, clicks, .. } => {
                let hit = self.hit_test(*x, *y, policy)?;
                enforce_hit_allowed(&hit)?;
                hit_test = Some(hit);
                overlay_effect = Some(OverlayEffect::Click {
                    x: *x,
                    y: *y,
                    clicks: *clicks,
                });
            }
            DesktopAction::MoveMouse { x, y } => {
                let hit = self.hit_test(*x, *y, policy)?;
                enforce_hit_allowed(&hit)?;
                hit_test = Some(hit);
                overlay_effect = Some(OverlayEffect::CursorMove { x: *x, y: *y });
            }
            DesktopAction::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                let hit = self.hit_test(*x, *y, policy)?;
                enforce_hit_allowed(&hit)?;
                hit_test = Some(hit);
                overlay_effect = Some(OverlayEffect::Scroll {
                    x: *x,
                    y: *y,
                    delta_x: *delta_x,
                    delta_y: *delta_y,
                });
            }
            DesktopAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                duration_ms,
                ..
            } => {
                let start_hit = self.hit_test(*from_x, *from_y, policy)?;
                enforce_hit_allowed(&start_hit)?;
                let end_hit = self.hit_test(*to_x, *to_y, policy)?;
                enforce_hit_allowed(&end_hit)?;
                hit_test = Some(start_hit);
                overlay_effect = Some(OverlayEffect::Drag {
                    from_x: *from_x,
                    from_y: *from_y,
                    to_x: *to_x,
                    to_y: *to_y,
                    duration_ms: *duration_ms,
                });
            }
            DesktopAction::TypeText { .. } | DesktopAction::Hotkey { .. } => {
                let guard = self.lock();
                if let Some(frontmost) = guard.windows.iter().find(|w| w.is_focused) {
                    policy.check_window(frontmost)?;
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

        if let Some(effect) = overlay_effect {
            let mut guard = self.lock();
            guard.overlay_visible = true;
            guard.overlay_history.push(Some(effect));
            guard.recorded_actions.push(action.clone());
        } else {
            self.lock().recorded_actions.push(action.clone());
        }
        if let Some(hook) = hook {
            hook(action);
        }

        Ok(ActionOutcome {
            index: 0,
            action_kind: action.kind_name().to_string(),
            hit_test,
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
