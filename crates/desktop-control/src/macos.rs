//! macOS [`DesktopBackend`] implementation backed by the Obj-C ARC bridge (`macos/bridge.m`).

use std::ffi::{CStr, CString, c_char, c_double, c_float, c_int, c_void};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;

use crate::action::{
    ActionOutcome, CancellationToken, DesktopAction, MouseButton, TextInputSegment,
    split_text_for_cgevent, validate_action,
};
use crate::ax::{AxInspectOptions, UiNode, UiRefTable, UiTreeSnapshot, prune_and_cap_tree};
use crate::backend::DesktopBackend;
use crate::error::{DesktopError, DesktopResult, TccPermission};
use crate::esc::EscMonitorGuard;
use crate::policy::AccessPolicy;
use crate::screenshot::{
    ImageFormat, ScreenshotCoordinateSpace, ScreenshotOutput, ScreenshotRequest, ScreenshotTarget,
};
use crate::system::{self, ActivateOutcome, Driver, Environment, Event, SystemInput, SystemResult};
use crate::types::{
    AppTargetQuery, BlockedReason, DeliveryRoute, DesktopTarget, FRAME_SIGNATURE_LEN, FocusMode,
    FrameSignature, HitTestResult, HudState, OpenAppOutcome, OverlayEffect, Point, ResolvedAppInfo,
    SpiCapabilities, SystemSettingsPane, TccPermissionRequestOutcome, TccStatus, WindowInfo,
};

const CYPHER_DC_OK: i32 = 0;
const CYPHER_DC_ERR_UNSUPPORTED: i32 = 1;
const CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY: i32 = 2;
const CYPHER_DC_ERR_PERMISSION_SCREEN_RECORDING: i32 = 3;
const CYPHER_DC_ERR_SELF_BLOCKED: i32 = 4;
const CYPHER_DC_ERR_APP_BLOCKED: i32 = 5;
const CYPHER_DC_ERR_NOT_FOUND: i32 = 6;
const CYPHER_DC_ERR_INVALID_ARGUMENT: i32 = 7;
const CYPHER_DC_ERR_STALE_REF: i32 = 8;
const CYPHER_DC_ERR_ABORTED: i32 = 9;

const CYPHER_DC_ROUTE_BACKGROUND_AX: i32 = 0;
const CYPHER_DC_ROUTE_BACKGROUND_PID: i32 = 1;

const CYPHER_DC_TCC_ALREADY_GRANTED: i32 = 1;
const CYPHER_DC_TCC_PROMPT_SHOWN: i32 = 2;
const CYPHER_DC_TCC_NEEDS_SETTINGS: i32 = 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CypherDcTargetWindow {
    pid: u32,
    window_id: u32,
    origin_x: c_double,
    origin_y: c_double,
    width: c_double,
    height: c_double,
    epoch: u64,
    surface: u64,
}

impl From<&DesktopTarget> for CypherDcTargetWindow {
    fn from(target: &DesktopTarget) -> Self {
        Self {
            pid: target.pid,
            window_id: target.window_id,
            origin_x: target.origin_x,
            origin_y: target.origin_y,
            width: target.width,
            height: target.height,
            epoch: target.surface.as_ref().map_or(0, |s| s.epoch),
            surface: target.surface.as_ref().map_or(0, |s| s.stamp),
        }
    }
}

// All pointers in the native thread-local scope are borrowed until Drop. The
// scope cannot cross an await/thread boundary or be nested on a worker.
pub(crate) struct OperationScope<'a> {
    _cancel: &'a CancellationToken,
    _bundle: Option<CString>,
    _local: std::marker::PhantomData<*mut ()>,
}

impl<'a> OperationScope<'a> {
    pub(crate) fn enter(
        cancel: &'a CancellationToken,
        target: Option<&DesktopTarget>,
        launch: Option<&ResolvedAppInfo>,
    ) -> DesktopResult<Self> {
        let bundle = target
            .and_then(|t| t.bundle_id.as_deref())
            .or_else(|| launch.and_then(|a| a.bundle_id.as_deref()))
            .map(CString::new)
            .transpose()
            .map_err(|_| DesktopError::InvalidArgument {
                detail: "Invalid application identity".into(),
            })?;
        let mut raw = target.map(CypherDcTargetWindow::from).unwrap_or_default();
        if let Some(app) = launch {
            raw.pid = app.pid.unwrap_or(0);
        }
        let ok = unsafe {
            cypher_dc_enter(
                raw,
                bundle.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                target.is_some_and(|t| t.focus_mode == FocusMode::Foreground),
                check_cancellation_token,
                admit_post,
                ptr::from_ref(cancel).cast_mut().cast(),
            )
        };
        if !ok {
            return Err(DesktopError::Platform {
                detail: "Nested desktop operation".into(),
            });
        }
        Ok(Self {
            _cancel: cancel,
            _bundle: bundle,
            _local: std::marker::PhantomData,
        })
    }
}

impl Drop for OperationScope<'_> {
    fn drop(&mut self) {
        unsafe { cypher_dc_leave() }
    }
}

unsafe extern "C" {
    fn cypher_dc_process_epoch(pid: u32) -> u64;
    fn cypher_dc_resolve_surface(json: *mut *mut c_char, err: *mut *mut c_char) -> i32;
    fn cypher_dc_await_window_content(budget_ms: u64, deny: *const *const c_char, count: usize);
    fn cypher_dc_enter(
        target: CypherDcTargetWindow,
        bundle: *const c_char,
        foreground: bool,
        check: CypherDcCancelCheck,
        admit: extern "C" fn(*mut c_void, extern "C" fn(*mut c_void), *mut c_void) -> bool,
        ctx: *mut c_void,
    ) -> bool;
    fn cypher_dc_leave();
    fn cypher_dc_set_hit_check(
        check: extern "C" fn(*const c_void, f64, f64, u32, u32) -> bool,
        policy: *const c_void,
    );
    fn cypher_dc_resolve_window(wid: u32, json: *mut *mut c_char, err: *mut *mut c_char) -> i32;
}

extern "C" fn verify_foreground_hit(
    policy: *const c_void,
    x: f64,
    y: f64,
    pid: u32,
    window_id: u32,
) -> bool {
    // SAFETY: installed only inside perform_action_targeted, synchronously on
    // that thread, and cleared by OperationScope before its policy borrow ends.
    let policy = unsafe { &*policy.cast::<AccessPolicy>() };
    NativeDesktopBackend::new()
        .hit_test(x, y, policy)
        .is_ok_and(|hit| hit.allowed && hit.pid == Some(pid) && hit.window_id == Some(window_id))
}

extern "C" fn admit_post(
    ctx: *mut c_void,
    send: extern "C" fn(*mut c_void),
    block: *mut c_void,
) -> bool {
    // SAFETY: OperationScope borrows this token until the synchronous native call returns.
    let cancel = unsafe { &*ctx.cast::<CancellationToken>() };
    cancel.deliver(|| send(block))
}

#[repr(C)]
#[derive(Default)]
struct CypherDcScreenshotResult {
    bytes: *mut u8,
    len: usize,
    origin_x: c_double,
    origin_y: c_double,
    logical_width: c_double,
    logical_height: c_double,
    backing_scale: c_double,
    native_pixel_width: u32,
    native_pixel_height: u32,
    image_width: u32,
    image_height: u32,
    downscale_factor: c_double,
    display_id: u32,
    window_id: u32,
    excluded_window_count: usize,
}

type CypherDcCancelCheck = extern "C" fn(*mut c_void) -> bool;
type CypherDcEscCallback = extern "C" fn(*mut c_void);

/// Validate the signing requirement on the live managed Chrome child.
pub fn is_google_chrome(pid: u32) -> bool {
    // SAFETY: scalar PID in, scalar boolean out, no borrowed storage.
    unsafe { cypher_dc_is_google_chrome(pid) }
}

unsafe extern "C" {
    fn cypher_dc_is_google_chrome(pid: u32) -> bool;
    fn cypher_dc_free_string(ptr: *mut c_char);
    fn cypher_dc_free_bytes(ptr: *mut u8);

    fn cypher_dc_tcc_status(
        accessibility: *mut bool,
        screen_recording: *mut bool,
        macos_supported: *mut bool,
    );
    fn cypher_dc_spi_capabilities(json_out: *mut *mut c_char, err_out: *mut *mut c_char) -> i32;
    fn cypher_dc_current_cursor_position(x_out: *mut c_double, y_out: *mut c_double) -> bool;
    fn cypher_dc_count_modifying_keyboard_taps(
        count_out: *mut u32,
        err_out: *mut *mut c_char,
    ) -> i32;
    fn cypher_dc_request_tcc_permission(
        pane: i32,
        outcome_out: *mut i32,
        err_out: *mut *mut c_char,
    ) -> i32;
    fn cypher_dc_open_system_settings(pane: i32, err_out: *mut *mut c_char) -> i32;

    fn cypher_dc_list_windows(
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        json_out: *mut *mut c_char,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_focus_window(
        window_id: u32,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        json_out: *mut *mut c_char,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_frontmost_app(
        pid_out: *mut u32,
        bundle_id_out: *mut *mut c_char,
        app_name_out: *mut *mut c_char,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_hit_test(
        x: c_double,
        y: c_double,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        json_out: *mut *mut c_char,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_inspect_ui(
        window_id: u32,
        generation: u64,
        max_depth: u32,
        max_nodes: u32,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        json_out: *mut *mut c_char,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_ax_press(
        generation: u64,
        native_token: u64,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        err_out: *mut *mut c_char,
    ) -> i32;
    fn cypher_dc_ax_set_value(
        generation: u64,
        native_token: u64,
        value_utf8: *const c_char,
        err_out: *mut *mut c_char,
    ) -> i32;
    fn cypher_dc_ax_menu(
        target_pid: u32,
        path: *const *const c_char,
        path_len: usize,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        err_out: *mut *mut c_char,
    ) -> i32;
    fn cypher_dc_ax_clear_refs();

    fn cypher_dc_capture_screenshot(
        is_window: bool,
        target_id: u32,
        has_region: bool,
        region_x: c_double,
        region_y: c_double,
        region_w: c_double,
        region_h: c_double,
        max_dimension: u32,
        is_jpeg: bool,
        jpeg_quality: c_float,
        include_cursor: bool,
        include_child_windows: bool,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        result_out: *mut CypherDcScreenshotResult,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_release_bg_focus();

    fn cypher_dc_present_window_for_user(
        pid: u32,
        window_id: u32,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_mouse_click_bg(
        target: *const CypherDcTargetWindow,
        x: c_double,
        y: c_double,
        button: c_int,
        clicks: u32,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        cancel_check: CypherDcCancelCheck,
        cancel_ctx: *mut c_void,
        route_out: *mut i32,
        editor_focus_out: *mut bool,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_mouse_move_bg(
        target: *const CypherDcTargetWindow,
        x: c_double,
        y: c_double,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_mouse_drag_bg(
        target: *const CypherDcTargetWindow,
        from_x: c_double,
        from_y: c_double,
        to_x: c_double,
        to_y: c_double,
        button: c_int,
        duration_ms: u64,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        cancel_check: CypherDcCancelCheck,
        cancel_ctx: *mut c_void,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_mouse_scroll_bg(
        target: *const CypherDcTargetWindow,
        x: c_double,
        y: c_double,
        delta_x: i32,
        delta_y: i32,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_type_utf16_chunk_bg(
        target: *const CypherDcTargetWindow,
        units: *const u16,
        len: usize,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_press_hotkey_bg(
        target: *const CypherDcTargetWindow,
        key_code: u16,
        modifier_flags: u64,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_esc_monitor_start(
        callback: CypherDcEscCallback,
        ctx: *mut c_void,
        handle_out: *mut *mut c_void,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_esc_monitor_stop(handle: *mut c_void);

    fn cypher_dc_hud_show(mode: u32, action_text: *const c_char, target_app: *const c_char);
    fn cypher_dc_hud_hide();
    #[cfg(test)]
    fn cypher_dc_test_hud_contracts() -> bool;

    fn cypher_dc_stream_start(
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        err_out: *mut *mut c_char,
    ) -> i32;
    fn cypher_dc_stream_stop();

    fn cypher_dc_stream_frame_signature(
        sequence_out: *mut u64,
        display_id_out: *mut u32,
        grid_w_out: *mut u16,
        grid_h_out: *mut u16,
        luma_out: *mut u8,
        luma_cap: usize,
    ) -> bool;

    fn cypher_dc_app_identity_for_pid(
        pid: u32,
        json_out: *mut *mut c_char,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_resolve_app(
        app_name: *const c_char,
        bundle_id: *const c_char,
        json_out: *mut *mut c_char,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_open_app(
        app_name: *const c_char,
        bundle_id: *const c_char,
        activate: bool,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        json_out: *mut *mut c_char,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_overlay_move(x: c_double, y: c_double, duration_ms: u32) -> bool;
    fn cypher_dc_overlay_set_pos(x: c_double, y: c_double);
    fn cypher_dc_overlay_click_ripple(x: c_double, y: c_double, clicks: u32);
    fn cypher_dc_overlay_scroll_pulse(x: c_double, y: c_double, delta_x: i32, delta_y: i32);
    fn cypher_dc_overlay_highlight_rect(x: c_double, y: c_double, w: c_double, h: c_double);
    fn cypher_dc_overlay_hide();
}

struct BackendState {
    ref_table: UiRefTable,
}

impl Default for BackendState {
    fn default() -> Self {
        Self {
            ref_table: UiRefTable::new(),
        }
    }
}

/// Native macOS [`DesktopBackend`] backed by AppKit, Accessibility, CoreGraphics,
/// ImageIO, and weak-linked ScreenCaptureKit.
#[derive(Default)]
pub struct NativeDesktopBackend {
    state: Mutex<BackendState>,
}

impl std::fmt::Debug for NativeDesktopBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeDesktopBackend").finish()
    }
}

impl Drop for NativeDesktopBackend {
    fn drop(&mut self) {
        // Ensure synthetic background focus and WindowOrderingObserver are always torn down.
        unsafe { cypher_dc_release_bg_focus() };
    }
}

impl NativeDesktopBackend {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BackendState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl DesktopBackend for NativeDesktopBackend {
    fn await_window_content(&self, budget_ms: u64, policy: &AccessPolicy) {
        let blocked = BlockedCList::from_policy(policy);
        unsafe { cypher_dc_await_window_content(budget_ms, blocked.as_ptr(), blocked.len()) }
    }

    fn system_environment(&self, window: &WindowInfo) -> Option<Environment> {
        let token = CancellationToken::new();
        let target = DesktopTarget::from_window(window, FocusMode::Background);
        let _scope = OperationScope::enter(&token, Some(&target), None).ok()?;
        let mut env = Environment::default();
        unsafe { cypher_dc_system_environment(&mut env) }.then_some(env)
    }

    fn needs_system_input(
        &self,
        win: &WindowInfo,
        action: &DesktopAction,
        policy: &AccessPolicy,
        cancel: &CancellationToken,
    ) -> DesktopResult<bool> {
        policy.check_window(win)?;
        let (x, y) = match action {
            DesktopAction::Click { x, y, .. }
            | DesktopAction::MoveMouse { x, y }
            | DesktopAction::Scroll { x, y, .. } => (*x, *y),
            DesktopAction::Drag { .. } => return Ok(true),
            _ => return Ok(false),
        };
        let target = DesktopTarget::from_window(win, FocusMode::Background);
        let _scope = OperationScope::enter(cancel, Some(&target), None)?;
        let blocked = BlockedCList::from_policy(policy);
        match unsafe { cypher_dc_system_plan(x, y, blocked.as_ptr(), blocked.len()) } {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(system::refused()),
        }
    }

    fn perform_system_input(&self, input: &SystemInput<'_>) -> DesktopResult<SystemResult> {
        system::execute(self, input)
    }

    fn process_epoch(&self, pid: u32) -> Option<u64> {
        let epoch = unsafe { cypher_dc_process_epoch(pid) };
        (epoch != 0).then_some(epoch)
    }

    fn resolve_surface(
        &self,
        window: &WindowInfo,
        policy: &AccessPolicy,
        cancel: &CancellationToken,
    ) -> DesktopResult<Option<crate::WindowSurface>> {
        policy.check_window(window)?;
        if !window.is_on_screen {
            return Ok(None);
        }
        crate::approved_operation(cancel, Some(window), None, || {
            let mut out = ptr::null_mut();
            let mut err = ptr::null_mut();
            let status = unsafe { cypher_dc_resolve_surface(&mut out, &mut err) };
            map_status(status, err, None)?;
            serde_json::from_str(&take_c_string(out).unwrap_or_default())
                .map(Some)
                .map_err(|_| DesktopError::Platform {
                    detail: "[surface.unverified] Invalid native identity".into(),
                })
        })
    }

    fn tcc_status(&self) -> DesktopResult<TccStatus> {
        let mut accessibility = false;
        let mut screen_recording = false;
        let mut macos_supported = false;
        unsafe {
            cypher_dc_tcc_status(
                &mut accessibility,
                &mut screen_recording,
                &mut macos_supported,
            );
        }
        Ok(TccStatus {
            accessibility,
            screen_recording,
            macos_supported,
        })
    }

    fn request_tcc_permission(
        &self,
        pane: SystemSettingsPane,
    ) -> DesktopResult<TccPermissionRequestOutcome> {
        let pane_id = match pane {
            SystemSettingsPane::Accessibility => 0,
            SystemSettingsPane::ScreenRecording => 1,
        };
        let mut outcome_code: i32 = 0;
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status =
            unsafe { cypher_dc_request_tcc_permission(pane_id, &mut outcome_code, &mut err_ptr) };
        map_status(status, err_ptr, None)?;
        match outcome_code {
            CYPHER_DC_TCC_ALREADY_GRANTED => Ok(TccPermissionRequestOutcome::Granted),
            CYPHER_DC_TCC_PROMPT_SHOWN => Ok(TccPermissionRequestOutcome::PromptShown),
            CYPHER_DC_TCC_NEEDS_SETTINGS => Ok(TccPermissionRequestOutcome::NeedsSystemSettings),
            other => Err(DesktopError::Platform {
                detail: format!("unexpected TCC permission request outcome code: {other}"),
            }),
        }
    }

    fn open_system_settings(&self, pane: SystemSettingsPane) -> DesktopResult<()> {
        let pane_id = match pane {
            SystemSettingsPane::Accessibility => 0,
            SystemSettingsPane::ScreenRecording => 1,
        };
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe { cypher_dc_open_system_settings(pane_id, &mut err_ptr) };
        map_status(status, err_ptr, None)
    }

    fn list_windows(&self, policy: &AccessPolicy) -> DesktopResult<Vec<WindowInfo>> {
        let blocked = BlockedCList::from_policy(policy);
        let mut json_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe {
            cypher_dc_list_windows(
                policy.exclude_pid(),
                blocked.as_ptr(),
                blocked.len(),
                &mut json_ptr,
                &mut err_ptr,
            )
        };
        map_status(status, err_ptr, None)?;
        let json = take_c_string(json_ptr).unwrap_or_else(|| "[]".to_string());
        let windows: Vec<WindowInfo> =
            serde_json::from_str(&json).map_err(|e| DesktopError::Platform {
                detail: format!("failed to parse window list JSON: {e}"),
            })?;
        Ok(policy.filter_windows(windows))
    }

    fn resolve_window(&self, id: u32, policy: &AccessPolicy) -> DesktopResult<WindowInfo> {
        let mut out = ptr::null_mut();
        let mut err = ptr::null_mut();
        let status = unsafe { cypher_dc_resolve_window(id, &mut out, &mut err) };
        map_status(status, err, None)?;
        let win: WindowInfo = serde_json::from_str(&take_c_string(out).unwrap_or_default())
            .map_err(|_| DesktopError::Platform {
                detail: "Missing window identity".into(),
            })?;
        policy.check_window(&win)?;
        Ok(win)
    }

    fn focus_window(&self, window_id: u32, policy: &AccessPolicy) -> DesktopResult<WindowInfo> {
        let blocked = BlockedCList::from_policy(policy);
        let mut json_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe {
            cypher_dc_focus_window(
                window_id,
                policy.exclude_pid(),
                blocked.as_ptr(),
                blocked.len(),
                &mut json_ptr,
                &mut err_ptr,
            )
        };
        map_status(status, err_ptr, None)?;
        let json = take_c_string(json_ptr).ok_or_else(|| DesktopError::Platform {
            detail: "focus_window returned empty JSON".to_string(),
        })?;
        let win: WindowInfo = serde_json::from_str(&json).map_err(|e| DesktopError::Platform {
            detail: format!("failed to parse focused window JSON: {e}"),
        })?;
        policy.check_window(&win)?;

        let mut guard = self.lock();
        if guard.ref_table.window_id() != Some(window_id) {
            guard.ref_table.invalidate();
            unsafe { cypher_dc_ax_clear_refs() };
        }
        Ok(win)
    }

    fn frontmost_pid(&self) -> DesktopResult<Option<u32>> {
        let mut pid: u32 = 0;
        let mut bundle_ptr: *mut c_char = ptr::null_mut();
        let mut name_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe {
            cypher_dc_frontmost_app(&mut pid, &mut bundle_ptr, &mut name_ptr, &mut err_ptr)
        };
        let _bundle_id = take_c_string(bundle_ptr);
        let _app_name = take_c_string(name_ptr);
        map_status(status, err_ptr, None)?;
        Ok((pid != 0).then_some(pid))
    }

    fn inspect_ui(
        &self,
        window_id: u32,
        options: &AxInspectOptions,
        policy: &AccessPolicy,
    ) -> DesktopResult<(UiTreeSnapshot, UiRefTable)> {
        let clamped = options.clamped();
        static NEXT_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let generation = NEXT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let blocked = BlockedCList::from_policy(policy);
        let mut json_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe {
            cypher_dc_inspect_ui(
                window_id,
                generation,
                clamped.max_depth as u32,
                clamped.max_nodes as u32,
                policy.exclude_pid(),
                blocked.as_ptr(),
                blocked.len(),
                &mut json_ptr,
                &mut err_ptr,
            )
        };
        map_status(status, err_ptr, None)?;

        let json = take_c_string(json_ptr).ok_or_else(|| DesktopError::Platform {
            detail: "inspect_ui returned empty JSON".to_string(),
        })?;
        let raw: RawInspectPayload =
            serde_json::from_str(&json).map_err(|e| DesktopError::Platform {
                detail: format!("failed to parse AX inspect JSON: {e}"),
            })?;
        policy.check_target(raw.pid, raw.bundle_id.as_deref())?;

        let pruned = prune_and_cap_tree(
            raw.root,
            generation,
            raw.pid,
            Some(raw.window_id),
            raw.bundle_id.as_deref(),
            &clamped,
        );

        let mut guard = self.lock();
        guard
            .ref_table
            .replace(generation, raw.pid, Some(raw.window_id), pruned.refs);

        let snapshot = UiTreeSnapshot {
            generation,
            pid: raw.pid,
            window_id: Some(raw.window_id),
            bundle_id: raw.bundle_id,
            app_name: raw.app_name,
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
        let blocked = BlockedCList::from_policy(policy);
        let (is_window, target_id) = match request.target {
            ScreenshotTarget::Display { display_id } => (false, display_id.unwrap_or(0)),
            ScreenshotTarget::Window { window_id } => (true, window_id),
        };
        let (has_region, rx, ry, rw, rh) = match request.region {
            Some(r) => (true, r.x, r.y, r.width, r.height),
            None => (false, 0.0, 0.0, 0.0, 0.0),
        };
        let (is_jpeg, quality) = match request.format {
            ImageFormat::Png => (false, 0.0),
            ImageFormat::Jpeg { quality } => (true, quality),
        };

        let mut result = CypherDcScreenshotResult::default();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe {
            cypher_dc_capture_screenshot(
                is_window,
                target_id,
                has_region,
                rx,
                ry,
                rw,
                rh,
                request.effective_max_dimension(),
                is_jpeg,
                quality,
                request.include_cursor,
                request.include_child_windows,
                policy.exclude_pid(),
                blocked.as_ptr(),
                blocked.len(),
                &mut result,
                &mut err_ptr,
            )
        };
        map_status(status, err_ptr, None)?;

        let bytes = if !result.bytes.is_null() && result.len > 0 {
            let slice = unsafe { std::slice::from_raw_parts(result.bytes, result.len) };
            let vec = slice.to_vec();
            unsafe { cypher_dc_free_bytes(result.bytes) };
            vec
        } else {
            if !result.bytes.is_null() {
                unsafe { cypher_dc_free_bytes(result.bytes) };
            }
            return Err(DesktopError::Platform {
                detail: "screenshot returned empty image buffer".to_string(),
            });
        };

        let coordinate_space = ScreenshotCoordinateSpace {
            origin_x: result.origin_x,
            origin_y: result.origin_y,
            logical_width: result.logical_width,
            logical_height: result.logical_height,
            backing_scale: result.backing_scale,
            native_pixel_width: result.native_pixel_width,
            native_pixel_height: result.native_pixel_height,
            image_width: result.image_width,
            image_height: result.image_height,
            downscale_factor: result.downscale_factor,
        };

        Ok(ScreenshotOutput {
            bytes,
            format: request.format,
            coordinate_space,
            display_id: result.display_id,
            window_id: (result.window_id != 0).then_some(result.window_id),
            excluded_window_count: result.excluded_window_count,
        })
    }

    fn hit_test(&self, x: f64, y: f64, policy: &AccessPolicy) -> DesktopResult<HitTestResult> {
        let point = Point::new(x, y);
        if !point.is_finite() {
            return Err(DesktopError::InvalidArgument {
                detail: format!("hit_test coordinates must be finite: ({x}, {y})"),
            });
        }
        let mut json_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let blocked = BlockedCList::from_policy(policy);
        let status = unsafe {
            cypher_dc_hit_test(
                x,
                y,
                blocked.as_ptr(),
                blocked.len(),
                &mut json_ptr,
                &mut err_ptr,
            )
        };
        map_status(status, err_ptr, None)?;

        let json = take_c_string(json_ptr).ok_or_else(|| DesktopError::Platform {
            detail: "hit_test returned empty JSON".to_string(),
        })?;
        let payload: RawHitTestPayload =
            serde_json::from_str(&json).map_err(|e| DesktopError::Platform {
                detail: format!("failed to parse hit_test JSON: {e}"),
            })?;
        let result = if !payload.candidates.is_empty() {
            policy.classify_hit_candidates(point, &payload.candidates, payload.ax_pid)
        } else {
            policy.classify_hit(point, payload.window.as_ref())
        };
        Ok(result)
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

        if let Some(t) = target {
            policy.check_target(t.pid, t.bundle_id.as_deref())?;
        }
        let t = target
            .filter(|t| t.pid > 0 && t.window_id > 0)
            .ok_or_else(|| DesktopError::InvalidArgument {
                detail: "Input requires a verified window target".into(),
            })?;
        let _scope = OperationScope::enter(cancel, Some(t), None)?;
        if t.focus_mode == FocusMode::Foreground {
            unsafe {
                cypher_dc_set_hit_check(verify_foreground_hit, ptr::from_ref(policy).cast());
            }
        }
        let checked_hit = |x, y| -> DesktopResult<Option<HitTestResult>> {
            if t.focus_mode == FocusMode::Background {
                return Ok(None);
            }
            let hit = self.hit_test(x, y, policy)?;
            enforce_hit_allowed(&hit)?;
            if hit.pid != Some(t.pid) || hit.window_id != Some(t.window_id) {
                return Err(DesktopError::InvalidArgument {
                    detail: "Foreground hit changed".into(),
                });
            }
            Ok(Some(hit))
        };
        // Background operations neither need the identity of the user's
        // frontmost app nor an overlay on their active workspace.
        let frontmost = if t.focus_mode == FocusMode::Foreground {
            self.frontmost_pid().ok().flatten()
        } else {
            None
        };
        let mut hit_test = None;
        let mut end_hit_test = None;
        let mut delivery_route = None;
        let mut requires_observation = false;
        let mut focus_confirmed = None;

        match action {
            DesktopAction::AxPress { ref_id } => {
                let entry = {
                    let guard = self.lock();
                    guard.ref_table.resolve(ref_id)?.clone()
                };
                policy.check_target(entry.pid, entry.bundle_id.as_deref())?;
                t.check_ref(&entry)?;
                requires_observation = entry.press_only;
                let token = entry.native_token.ok_or_else(|| DesktopError::StaleRef {
                    ref_id: ref_id.clone(),
                    detail: "AX ref has no native element handle".to_string(),
                })?;
                if t.show_overlay
                    && frontmost == Some(entry.pid)
                    && let Some(bounds) = entry.bounds
                    && bounds.is_valid()
                {
                    unsafe {
                        cypher_dc_overlay_highlight_rect(
                            bounds.x,
                            bounds.y,
                            bounds.width,
                            bounds.height,
                        );
                    }
                }
                let mut err_ptr: *mut c_char = ptr::null_mut();
                let blocked = BlockedCList::from_policy(policy);
                let status = unsafe {
                    cypher_dc_ax_press(
                        entry.generation,
                        token,
                        policy.exclude_pid(),
                        blocked.as_ptr(),
                        blocked.len(),
                        &mut err_ptr,
                    )
                };
                map_status(status, err_ptr, Some(ref_id))?;
                delivery_route = Some(DeliveryRoute::BackgroundAx);
            }
            DesktopAction::AxSetValue { ref_id, value } => {
                let entry = {
                    let guard = self.lock();
                    guard.ref_table.resolve(ref_id)?.clone()
                };
                policy.check_target(entry.pid, entry.bundle_id.as_deref())?;
                t.check_ref(&entry)?;
                let token = entry.native_token.ok_or_else(|| DesktopError::StaleRef {
                    ref_id: ref_id.clone(),
                    detail: "AX ref has no native element handle".to_string(),
                })?;
                let c_val =
                    CString::new(value.as_str()).map_err(|_| DesktopError::InvalidArgument {
                        detail: "AX value must not contain NUL bytes".to_string(),
                    })?;
                if t.show_overlay
                    && frontmost == Some(entry.pid)
                    && let Some(bounds) = entry.bounds
                    && bounds.is_valid()
                {
                    unsafe {
                        cypher_dc_overlay_highlight_rect(
                            bounds.x,
                            bounds.y,
                            bounds.width,
                            bounds.height,
                        );
                    }
                }
                let mut err_ptr: *mut c_char = ptr::null_mut();
                let status = unsafe {
                    cypher_dc_ax_set_value(entry.generation, token, c_val.as_ptr(), &mut err_ptr)
                };
                map_status(status, err_ptr, Some(ref_id))?;
                delivery_route = Some(DeliveryRoute::BackgroundAx);
            }
            DesktopAction::AxMenu { path } => {
                let target_pid = t.pid;
                let mut owned_path = Vec::with_capacity(path.len());
                for comp in path {
                    let c =
                        CString::new(comp.trim()).map_err(|_| DesktopError::InvalidArgument {
                            detail: "ax_menu path component must not contain NUL bytes".to_string(),
                        })?;
                    owned_path.push(c);
                }
                let path_ptrs: Vec<*const c_char> = owned_path.iter().map(|s| s.as_ptr()).collect();
                let blocked = BlockedCList::from_policy(policy);
                let mut err_ptr: *mut c_char = ptr::null_mut();
                let status = unsafe {
                    cypher_dc_ax_menu(
                        target_pid,
                        path_ptrs.as_ptr(),
                        path_ptrs.len(),
                        policy.exclude_pid(),
                        blocked.as_ptr(),
                        blocked.len(),
                        &mut err_ptr,
                    )
                };
                map_status(status, err_ptr, None)?;
                delivery_route = Some(DeliveryRoute::BackgroundAx);
            }
            DesktopAction::Click {
                x,
                y,
                button,
                clicks,
            } => {
                hit_test = checked_hit(*x, *y)?;
                let c_target = CypherDcTargetWindow::from(t);
                let blocked = BlockedCList::from_policy(policy);
                let cancel_ptr = (cancel as *const CancellationToken) as *mut c_void;
                let mut route_c: i32 = CYPHER_DC_ROUTE_BACKGROUND_PID;
                let mut editor_focus = false;
                let mut err_ptr: *mut c_char = ptr::null_mut();
                let status = unsafe {
                    cypher_dc_mouse_click_bg(
                        &c_target,
                        *x,
                        *y,
                        button_to_c(*button),
                        *clicks,
                        policy.exclude_pid(),
                        blocked.as_ptr(),
                        blocked.len(),
                        check_cancellation_token,
                        cancel_ptr,
                        &mut route_c,
                        &mut editor_focus,
                        &mut err_ptr,
                    )
                };
                map_status(status, err_ptr, None)?;
                if t.show_overlay && frontmost == Some(t.pid) {
                    unsafe { cypher_dc_overlay_click_ripple(*x, *y, *clicks) };
                }
                delivery_route = Some(map_route(route_c));
                focus_confirmed = Some(editor_focus);
                requires_observation = t.focus_mode == FocusMode::Background && !editor_focus;
            }
            DesktopAction::MoveMouse { x, y } => {
                hit_test = checked_hit(*x, *y)?;
                let c_target = CypherDcTargetWindow::from(t);
                let blocked = BlockedCList::from_policy(policy);
                let mut err_ptr: *mut c_char = ptr::null_mut();
                let status = unsafe {
                    cypher_dc_mouse_move_bg(
                        &c_target,
                        *x,
                        *y,
                        policy.exclude_pid(),
                        blocked.as_ptr(),
                        blocked.len(),
                        &mut err_ptr,
                    )
                };
                map_status(status, err_ptr, None)?;
                if t.show_overlay && frontmost == Some(t.pid) {
                    unsafe {
                        let _ = cypher_dc_overlay_move(*x, *y, 100);
                    }
                }
                delivery_route = Some(DeliveryRoute::BackgroundPid);
            }
            DesktopAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                button,
                duration_ms,
            } => {
                hit_test = checked_hit(*from_x, *from_y)?;
                end_hit_test = checked_hit(*to_x, *to_y)?;
                let c_target = CypherDcTargetWindow::from(t);
                let blocked = BlockedCList::from_policy(policy);
                let cancel_ptr = (cancel as *const CancellationToken) as *mut c_void;
                let mut err_ptr: *mut c_char = ptr::null_mut();
                let status = unsafe {
                    cypher_dc_mouse_drag_bg(
                        &c_target,
                        *from_x,
                        *from_y,
                        *to_x,
                        *to_y,
                        button_to_c(*button),
                        *duration_ms,
                        policy.exclude_pid(),
                        blocked.as_ptr(),
                        blocked.len(),
                        check_cancellation_token,
                        cancel_ptr,
                        &mut err_ptr,
                    )
                };
                map_status(status, err_ptr, None)?;
                delivery_route = Some(DeliveryRoute::BackgroundPid);
            }
            DesktopAction::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                hit_test = checked_hit(*x, *y)?;
                let c_target = CypherDcTargetWindow::from(t);
                let blocked = BlockedCList::from_policy(policy);
                let mut err_ptr: *mut c_char = ptr::null_mut();
                let status = unsafe {
                    cypher_dc_mouse_scroll_bg(
                        &c_target,
                        *x,
                        *y,
                        *delta_x,
                        *delta_y,
                        policy.exclude_pid(),
                        blocked.as_ptr(),
                        blocked.len(),
                        &mut err_ptr,
                    )
                };
                map_status(status, err_ptr, None)?;
                if t.show_overlay && frontmost == Some(t.pid) {
                    unsafe { cypher_dc_overlay_scroll_pulse(*x, *y, *delta_x, *delta_y) };
                }
                delivery_route = Some(DeliveryRoute::BackgroundPid);
            }
            DesktopAction::TypeText { text, .. } => {
                let c_target = CypherDcTargetWindow::from(t);
                let blocked = BlockedCList::from_policy(policy);

                for segment in split_text_for_cgevent(text) {
                    if cancel.is_cancelled() {
                        return Err(DesktopError::Aborted {
                            completed_actions: 0,
                            reason: cancel
                                .reason()
                                .unwrap_or_else(|| "cancelled during text input".to_string()),
                        });
                    }
                    let mut err_ptr: *mut c_char = ptr::null_mut();
                    let status = match segment {
                        TextInputSegment::Unicode(chunk) => unsafe {
                            cypher_dc_type_utf16_chunk_bg(
                                &c_target,
                                chunk.as_ptr(),
                                chunk.len(),
                                policy.exclude_pid(),
                                blocked.as_ptr(),
                                blocked.len(),
                                &mut err_ptr,
                            )
                        },
                        TextInputSegment::Return => unsafe {
                            cypher_dc_press_hotkey_bg(
                                &c_target,
                                0x24,
                                0,
                                policy.exclude_pid(),
                                blocked.as_ptr(),
                                blocked.len(),
                                &mut err_ptr,
                            )
                        },
                        TextInputSegment::Tab => unsafe {
                            cypher_dc_press_hotkey_bg(
                                &c_target,
                                0x30,
                                0,
                                policy.exclude_pid(),
                                blocked.as_ptr(),
                                blocked.len(),
                                &mut err_ptr,
                            )
                        },
                    };
                    map_status(status, err_ptr, None)?;
                }
                delivery_route = Some(DeliveryRoute::BackgroundPid);
            }
            DesktopAction::Hotkey { spec } => {
                let key_code =
                    spec.virtual_key_code()
                        .ok_or_else(|| DesktopError::InvalidArgument {
                            detail: format!("unknown hotkey key '{}'", spec.key),
                        })?;

                let c_target = CypherDcTargetWindow::from(t);
                let blocked = BlockedCList::from_policy(policy);
                let mut err_ptr: *mut c_char = ptr::null_mut();
                let status = unsafe {
                    cypher_dc_press_hotkey_bg(
                        &c_target,
                        key_code,
                        spec.modifier_flags(),
                        policy.exclude_pid(),
                        blocked.as_ptr(),
                        blocked.len(),
                        &mut err_ptr,
                    )
                };
                map_status(status, err_ptr, None)?;
                delivery_route = Some(DeliveryRoute::BackgroundPid);
            }
            DesktopAction::Wait { duration_ms } => {
                if cancel.wait_timeout(Duration::from_millis(*duration_ms)) {
                    return Err(DesktopError::Aborted {
                        completed_actions: 0,
                        reason: cancel
                            .reason()
                            .unwrap_or_else(|| "cancelled during wait".to_string()),
                    });
                }
            }
        }

        Ok(ActionOutcome {
            index: 0,
            action_kind: action.kind_name().to_string(),
            hit_test,
            end_hit_test,
            requires_observation,
            focus_confirmed,
            delivery_route: delivery_route.map(|route| {
                if t.focus_mode == FocusMode::Foreground && route != DeliveryRoute::BackgroundAx {
                    DeliveryRoute::Foreground
                } else {
                    route
                }
            }),
        })
    }

    fn release_background_focus(&self) -> DesktopResult<()> {
        unsafe { cypher_dc_release_bg_focus() };
        Ok(())
    }

    fn spi_capabilities(&self) -> DesktopResult<SpiCapabilities> {
        let mut json_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe { cypher_dc_spi_capabilities(&mut json_ptr, &mut err_ptr) };
        map_status(status, err_ptr, None)?;
        let json = take_c_string(json_ptr).ok_or_else(|| DesktopError::Platform {
            detail: "spi_capabilities returned empty JSON".to_string(),
        })?;
        serde_json::from_str(&json).map_err(|e| DesktopError::Platform {
            detail: format!("failed to parse spi_capabilities JSON: {e}"),
        })
    }

    fn current_cursor_position(&self) -> DesktopResult<Option<Point>> {
        let mut x: c_double = 0.0;
        let mut y: c_double = 0.0;
        let ok = unsafe { cypher_dc_current_cursor_position(&mut x, &mut y) };
        Ok(ok.then_some(Point::new(x, y)))
    }

    fn modifying_keyboard_tap_count(&self) -> DesktopResult<u32> {
        let mut count: u32 = 0;
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe { cypher_dc_count_modifying_keyboard_taps(&mut count, &mut err_ptr) };
        map_status(status, err_ptr, None)?;
        Ok(count)
    }

    fn invalidate_refs(&self) {
        self.lock().ref_table.invalidate();
        unsafe { cypher_dc_ax_clear_refs() };
    }

    fn start_esc_monitor(
        &self,
        cancel: CancellationToken,
        on_escape: Arc<dyn Fn() + Send + Sync>,
    ) -> DesktopResult<EscMonitorGuard> {
        let ctx_box = Box::new(EscCallbackContext { cancel, on_escape });
        let ctx_raw = Box::into_raw(ctx_box);
        let mut handle: *mut c_void = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();

        let status = unsafe {
            cypher_dc_esc_monitor_start(
                esc_callback_trampoline,
                ctx_raw.cast::<c_void>(),
                &mut handle,
                &mut err_ptr,
            )
        };
        if status != CYPHER_DC_OK {
            // SAFETY: start failed so no thread holds `ctx_raw`.
            unsafe { drop(Box::from_raw(ctx_raw)) };
            return map_status(status, err_ptr, None).map(|()| unreachable!());
        }

        let handle_addr = handle as usize;
        let ctx_addr = ctx_raw as usize;
        Ok(EscMonitorGuard::new(move || {
            // Stop and join the monitor thread first so the callback can never fire again,
            // then reclaim the context box.
            unsafe {
                cypher_dc_esc_monitor_stop(handle_addr as *mut c_void);
                drop(Box::from_raw(ctx_addr as *mut EscCallbackContext));
            }
        }))
    }

    fn show_hud(&self, state: &HudState) -> DesktopResult<()> {
        let action_text = match (&state.detail, &state.target_app) {
            (Some(d), None) if !d.trim().is_empty() => format!("{} · {}", state.status, d.trim()),
            _ => state.status.clone(),
        };
        let c_action =
            CString::new(action_text.as_str()).map_err(|_| DesktopError::InvalidArgument {
                detail: "HUD action text must not contain NUL bytes".to_string(),
            })?;
        let c_target_app = match &state.target_app {
            Some(app) => {
                Some(
                    CString::new(app.as_str()).map_err(|_| DesktopError::InvalidArgument {
                        detail: "HUD target_app must not contain NUL bytes".to_string(),
                    })?,
                )
            }
            None => None,
        };
        let app_ptr = c_target_app.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        unsafe {
            cypher_dc_hud_show(state.mode as u32, c_action.as_ptr(), app_ptr);
        }
        Ok(())
    }

    fn hide_hud(&self) -> DesktopResult<()> {
        unsafe { cypher_dc_clear_receiver() };
        unsafe { cypher_dc_hud_hide() };
        Ok(())
    }

    fn show_overlay_effect(&self, effect: &OverlayEffect) -> DesktopResult<()> {
        match effect {
            OverlayEffect::CursorMove { x, y } => unsafe {
                let _ = cypher_dc_overlay_move(*x, *y, 100);
            },
            OverlayEffect::Click { x, y, clicks } => unsafe {
                let _ = cypher_dc_overlay_move(*x, *y, 90);
                cypher_dc_overlay_click_ripple(*x, *y, (*clicks).max(1));
            },
            OverlayEffect::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                duration_ms,
            } => unsafe {
                cypher_dc_overlay_set_pos(*from_x, *from_y);
                let _ = cypher_dc_overlay_move(*to_x, *to_y, (*duration_ms).min(140) as u32);
            },
            OverlayEffect::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                unsafe { cypher_dc_overlay_scroll_pulse(*x, *y, *delta_x, *delta_y) };
            }
            OverlayEffect::HighlightRect { bounds } => {
                if bounds.is_valid() {
                    unsafe {
                        cypher_dc_overlay_highlight_rect(
                            bounds.x,
                            bounds.y,
                            bounds.width,
                            bounds.height,
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn hide_overlay(&self) -> DesktopResult<()> {
        unsafe { cypher_dc_overlay_hide() };
        Ok(())
    }

    fn start_capture_stream(&self, policy: &AccessPolicy) -> DesktopResult<()> {
        let blocked = BlockedCList::from_policy(policy);
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe {
            cypher_dc_stream_start(
                policy.exclude_pid(),
                blocked.as_ptr(),
                blocked.len(),
                &mut err_ptr,
            )
        };
        map_status(status, err_ptr, None)
    }

    fn stop_capture_stream(&self) -> DesktopResult<()> {
        unsafe { cypher_dc_stream_stop() };
        Ok(())
    }

    fn latest_frame_signature(&self) -> DesktopResult<Option<FrameSignature>> {
        let mut sequence: u64 = 0;
        let mut display_id: u32 = 0;
        let mut grid_width: u16 = 0;
        let mut grid_height: u16 = 0;
        let mut luma = vec![0u8; FRAME_SIGNATURE_LEN];

        let ok = unsafe {
            cypher_dc_stream_frame_signature(
                &mut sequence,
                &mut display_id,
                &mut grid_width,
                &mut grid_height,
                luma.as_mut_ptr(),
                luma.len(),
            )
        };
        if !ok {
            return Ok(None);
        }
        let expected_len = usize::from(grid_width) * usize::from(grid_height);
        luma.truncate(expected_len);
        Ok(Some(FrameSignature {
            sequence,
            display_id: (display_id != 0).then_some(display_id),
            grid_width,
            grid_height,
            luma,
        }))
    }

    fn app_identity_for_pid(&self, pid: u32) -> DesktopResult<Option<ResolvedAppInfo>> {
        let mut json_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe { cypher_dc_app_identity_for_pid(pid, &mut json_ptr, &mut err_ptr) };
        map_status(status, err_ptr, None)?;
        let Some(json) = take_c_string(json_ptr) else {
            return Ok(None);
        };
        let info: ResolvedAppInfo =
            serde_json::from_str(&json).map_err(|e| DesktopError::Platform {
                detail: format!("failed to parse app identity JSON: {e}"),
            })?;
        Ok(Some(info))
    }

    fn resolve_app(&self, query: &AppTargetQuery) -> DesktopResult<ResolvedAppInfo> {
        let q = query.normalized();
        if q.is_empty() {
            return Err(DesktopError::InvalidArgument {
                detail: "open_app requires appName and/or bundleId".to_string(),
            });
        }
        let c_name = match &q.app_name {
            Some(s) => {
                Some(
                    CString::new(s.as_str()).map_err(|_| DesktopError::InvalidArgument {
                        detail: "appName must not contain NUL bytes".to_string(),
                    })?,
                )
            }
            None => None,
        };
        let c_bundle = match &q.bundle_id {
            Some(s) => {
                Some(
                    CString::new(s.as_str()).map_err(|_| DesktopError::InvalidArgument {
                        detail: "bundleId must not contain NUL bytes".to_string(),
                    })?,
                )
            }
            None => None,
        };
        let mut json_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe {
            cypher_dc_resolve_app(
                c_name.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                c_bundle.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                &mut json_ptr,
                &mut err_ptr,
            )
        };
        map_status(status, err_ptr, None)?;
        let json = take_c_string(json_ptr).ok_or_else(|| DesktopError::Platform {
            detail: "resolve_app returned empty JSON".to_string(),
        })?;
        serde_json::from_str(&json).map_err(|e| DesktopError::Platform {
            detail: format!("failed to parse resolve_app JSON: {e}"),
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

        let c_name = match &q.app_name {
            Some(s) => {
                Some(
                    CString::new(s.as_str()).map_err(|_| DesktopError::InvalidArgument {
                        detail: "appName must not contain NUL bytes".to_string(),
                    })?,
                )
            }
            None => None,
        };
        let c_bundle = match &q.bundle_id {
            Some(s) => {
                Some(
                    CString::new(s.as_str()).map_err(|_| DesktopError::InvalidArgument {
                        detail: "bundleId must not contain NUL bytes".to_string(),
                    })?,
                )
            }
            None => None,
        };
        let blocked = BlockedCList::from_policy(policy);
        let mut json_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe {
            cypher_dc_open_app(
                c_name.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                c_bundle.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                activate,
                policy.exclude_pid(),
                blocked.as_ptr(),
                blocked.len(),
                &mut json_ptr,
                &mut err_ptr,
            )
        };
        map_status(status, err_ptr, None)?;
        let json = take_c_string(json_ptr).ok_or_else(|| DesktopError::Platform {
            detail: "open_app returned empty JSON".to_string(),
        })?;
        let outcome: OpenAppOutcome =
            serde_json::from_str(&json).map_err(|e| DesktopError::Platform {
                detail: format!("failed to parse open_app JSON: {e}"),
            })?;
        policy.check_app_target(
            outcome.pid,
            Some(&outcome.app_name),
            outcome.bundle_id.as_deref(),
        )?;
        Ok(outcome)
    }

    fn present_window_for_user(
        &self,
        pid: u32,
        window_id: Option<u32>,
        policy: &AccessPolicy,
    ) -> DesktopResult<()> {
        policy.check_target(pid, None)?;
        let blocked = BlockedCList::from_policy(policy);
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe {
            cypher_dc_present_window_for_user(
                pid,
                window_id.unwrap_or(0),
                policy.exclude_pid(),
                blocked.as_ptr(),
                blocked.len(),
                &mut err_ptr,
            )
        };
        map_status(status, err_ptr, None)
    }
}

struct EscCallbackContext {
    cancel: CancellationToken,
    on_escape: Arc<dyn Fn() + Send + Sync>,
}

extern "C" fn esc_callback_trampoline(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` remains valid until after `cypher_dc_esc_monitor_stop` joins this thread.
    let context = unsafe { &*(ctx as *const EscCallbackContext) };
    context.cancel.cancel("physical Esc pressed");
    unsafe { cypher_dc_release_bg_focus() };
    (context.on_escape)();
}

extern "C" fn check_cancellation_token(ctx: *mut c_void) -> bool {
    if ctx.is_null() {
        return false;
    }
    // SAFETY: `ctx` points to the live `CancellationToken` on the caller's stack for the
    // synchronous duration of `cypher_dc_mouse_drag`.
    let token = unsafe { &*(ctx as *const CancellationToken) };
    token.is_cancelled()
}

struct BlockedCList {
    _owned: Vec<CString>,
    ptrs: Vec<*const c_char>,
}

impl BlockedCList {
    fn from_policy(policy: &AccessPolicy) -> Self {
        let owned: Vec<CString> = policy
            .all_blocked_bundle_ids()
            .into_iter()
            .filter_map(|id| CString::new(id).ok())
            .collect();
        let ptrs: Vec<*const c_char> = owned.iter().map(|s| s.as_ptr()).collect();
        Self {
            _owned: owned,
            ptrs,
        }
    }

    fn as_ptr(&self) -> *const *const c_char {
        if self.ptrs.is_empty() {
            ptr::null()
        } else {
            self.ptrs.as_ptr()
        }
    }

    fn len(&self) -> usize {
        self.ptrs.len()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawInspectPayload {
    pid: u32,
    window_id: u32,
    bundle_id: Option<String>,
    app_name: String,
    root: UiNode,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHitTestPayload {
    #[allow(dead_code)]
    hit: bool,
    window: Option<WindowInfo>,
    #[serde(default)]
    candidates: Vec<WindowInfo>,
    #[serde(default)]
    ax_pid: Option<u32>,
}

#[repr(C)]
struct RawSystemEvent {
    kind: u32,
    x: f64,
    y: f64,
    dx: i32,
    dy: i32,
    button: u32,
    click_state: u32,
    code: u16,
    flags: u64,
    text: *const u16,
    units: usize,
}

impl From<Event<'_>> for RawSystemEvent {
    fn from(e: Event<'_>) -> Self {
        Self {
            kind: e.kind as u32,
            x: e.point.x,
            y: e.point.y,
            dx: e.delta.0,
            dy: e.delta.1,
            button: button_to_c(e.button) as u32,
            click_state: e.click_state,
            code: e.code,
            flags: e.flags,
            text: e.text.as_ptr(),
            units: e.text.len(),
        }
    }
}

unsafe extern "C" {
    fn cypher_dc_system_environment(env: *mut Environment) -> bool;
    fn cypher_dc_system_dispatch_ok(env: Environment) -> bool;
    fn cypher_dc_system_plan(x: f64, y: f64, deny: *const *const c_char, count: usize) -> i32;
    fn cypher_dc_system_warn() -> bool;
    fn cypher_dc_system_idle() -> bool;
    fn cypher_dc_system_check_point(
        x: f64,
        y: f64,
        display: u32,
        scale: f64,
        deny: *const *const c_char,
        count: usize,
    ) -> bool;
    fn cypher_dc_system_activate(
        env: Environment,
        check: extern "C" fn(*const c_void) -> bool,
        ctx: *const c_void,
    ) -> i32;
    fn cypher_dc_system_submit(
        env: Environment,
        e: RawSystemEvent,
        display: u32,
        scale: f64,
        exclude: u32,
        deny: *const *const c_char,
        count: usize,
        cleanup: bool,
        check: extern "C" fn(*const c_void) -> bool,
        ctx: *const c_void,
    ) -> bool;
    fn cypher_dc_check_constructed_event(e: RawSystemEvent) -> bool;
    fn cypher_dc_clear_receiver();
}

pub(crate) fn check_constructed_event(event: Event<'_>) -> bool {
    unsafe { cypher_dc_check_constructed_event(event.into()) }
}

extern "C" fn still_authorized(ctx: *const c_void) -> bool {
    // Borrowed only for this synchronous activation/post, outside the
    // cancellation mutex. Never unwind through Obj-C.
    let input = unsafe { &*ctx.cast::<SystemInput<'_>>() };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        !input.cancel.is_cancelled() && (input.authorized)()
    }))
    .unwrap_or(false)
}

impl Driver for NativeDesktopBackend {
    fn check_point(&self, input: &SystemInput<'_>, point: Point) -> bool {
        let win = input.window;
        let is_front = self.frontmost_pid().ok().flatten() == Some(win.pid);
        let mode = if is_front {
            FocusMode::Foreground
        } else {
            FocusMode::Background
        };
        let target = DesktopTarget::from_window(win, mode);
        let Ok(_scope) = OperationScope::enter(input.cancel, Some(&target), None) else {
            return false;
        };
        let blocked = BlockedCList::from_policy(input.policy);
        unsafe {
            cypher_dc_set_hit_check(verify_foreground_hit, ptr::from_ref(input.policy).cast());
            cypher_dc_system_check_point(
                point.x,
                point.y,
                win.display_id,
                win.backing_scale,
                blocked.as_ptr(),
                blocked.len(),
            )
        }
    }

    fn warn(&self) -> bool {
        unsafe { cypher_dc_system_warn() }
    }

    fn quiet(&self) -> bool {
        unsafe { cypher_dc_system_idle() }
    }

    fn dispatch_env_matches(&self, window: &WindowInfo, expected: Environment) -> bool {
        let token = CancellationToken::new();
        let target = DesktopTarget::from_window(window, FocusMode::Foreground);
        let Ok(_scope) = OperationScope::enter(&token, Some(&target), None) else {
            return false;
        };
        unsafe { cypher_dc_system_dispatch_ok(expected) }
    }

    fn activate(&self, input: &SystemInput<'_>, env: Environment) -> ActivateOutcome {
        let target = DesktopTarget::from_window(input.window, FocusMode::Background);
        let Ok(_scope) = OperationScope::enter(input.cancel, Some(&target), None) else {
            return ActivateOutcome::Failed;
        };
        match unsafe {
            cypher_dc_system_activate(env, still_authorized, ptr::from_ref(input).cast())
        } {
            1 => ActivateOutcome::ReadyUnchanged,
            2 => ActivateOutcome::ReadyGeometryChanged,
            _ => ActivateOutcome::Failed,
        }
    }

    fn submit(
        &self,
        input: &SystemInput<'_>,
        env: Environment,
        event: Event<'_>,
        cleanup: bool,
    ) -> bool {
        let target = DesktopTarget::from_window(input.window, FocusMode::Foreground);
        // A cancelled scope cannot perform AX checks. An up-only cleanup may
        // still validate the last point, never start another gesture.
        let release = CancellationToken::new();
        let token = if cleanup { &release } else { input.cancel };
        let Ok(_scope) = OperationScope::enter(token, Some(&target), None) else {
            return false;
        };
        let blocked = BlockedCList::from_policy(input.policy);
        // All borrows including the UTF-16 chunk remain alive for the
        // synchronous FFI call; the bridge does not retain the event.
        unsafe {
            cypher_dc_set_hit_check(verify_foreground_hit, ptr::from_ref(input.policy).cast());
            cypher_dc_system_submit(
                env,
                event.into(),
                input.window.display_id,
                input.window.backing_scale,
                input.policy.exclude_pid(),
                blocked.as_ptr(),
                blocked.len(),
                cleanup,
                still_authorized,
                ptr::from_ref(input).cast(),
            )
        }
    }
}

fn button_to_c(button: MouseButton) -> c_int {
    match button {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
    }
}

fn map_route(route: i32) -> DeliveryRoute {
    match route {
        CYPHER_DC_ROUTE_BACKGROUND_AX => DeliveryRoute::BackgroundAx,
        CYPHER_DC_ROUTE_BACKGROUND_PID => DeliveryRoute::BackgroundPid,

        _ => DeliveryRoute::Foreground,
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

fn take_c_string(ptr: *mut c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: allocated with `strdup` in `bridge.m` and freed immediately via `cypher_dc_free_string`.
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    unsafe { cypher_dc_free_string(ptr) };
    Some(text)
}

fn map_status(status: i32, err_ptr: *mut c_char, ref_id: Option<&str>) -> DesktopResult<()> {
    let msg = take_c_string(err_ptr).unwrap_or_default();
    match status {
        CYPHER_DC_OK => Ok(()),
        CYPHER_DC_ERR_UNSUPPORTED => Err(DesktopError::Unsupported { reason: msg }),
        CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY => Err(DesktopError::PermissionDenied {
            permission: TccPermission::Accessibility,
            detail: msg,
        }),
        CYPHER_DC_ERR_PERMISSION_SCREEN_RECORDING => Err(DesktopError::PermissionDenied {
            permission: TccPermission::ScreenRecording,
            detail: msg,
        }),
        CYPHER_DC_ERR_SELF_BLOCKED => Err(DesktopError::SelfBlocked {
            pid: msg.parse::<u32>().unwrap_or_else(|_| std::process::id()),
        }),
        CYPHER_DC_ERR_APP_BLOCKED => Err(DesktopError::AppBlocked { bundle_id: msg }),
        CYPHER_DC_ERR_NOT_FOUND => Err(DesktopError::NotFound { detail: msg }),
        CYPHER_DC_ERR_INVALID_ARGUMENT => Err(DesktopError::InvalidArgument { detail: msg }),
        CYPHER_DC_ERR_STALE_REF => Err(DesktopError::StaleRef {
            ref_id: ref_id.unwrap_or_default().to_string(),
            detail: msg,
        }),
        CYPHER_DC_ERR_ABORTED => Err(DesktopError::Aborted {
            completed_actions: 0,
            reason: msg,
        }),
        _ => Err(DesktopError::Platform { detail: msg }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn assert_window_json_booleans(win: &Value, context: &str) {
        let on_screen = win
            .get("isOnScreen")
            .unwrap_or_else(|| panic!("{context}: missing isOnScreen in {win}"));
        assert!(
            on_screen.is_boolean(),
            "{context}: isOnScreen must be a JSON boolean, got {on_screen}"
        );
        let focused = win
            .get("isFocused")
            .unwrap_or_else(|| panic!("{context}: missing isFocused in {win}"));
        assert!(
            focused.is_boolean(),
            "{context}: isFocused must be a JSON boolean, got {focused}"
        );
    }

    #[test]
    fn native_hit_test_ffi_returns_strict_json_booleans_and_deserializes() {
        let backend = NativeDesktopBackend::new();
        let policy = AccessPolicy::current_process();

        // Exercise both a normal on-screen origin and an off-screen miss coordinate so both
        // `hit: true` and `hit: false` branches of `cypher_dc_hit_test` are verified.
        for &(x, y, expect_hit_false) in
            &[(0.0_f64, 0.0_f64, false), (-999_999.0, -999_999.0, true)]
        {
            let mut json_ptr: *mut c_char = ptr::null_mut();
            let mut err_ptr: *mut c_char = ptr::null_mut();
            let status =
                unsafe { cypher_dc_hit_test(x, y, ptr::null(), 0, &mut json_ptr, &mut err_ptr) };
            map_status(status, err_ptr, None)
                .unwrap_or_else(|e| panic!("cypher_dc_hit_test({x}, {y}) failed: {e}"));
            let raw = take_c_string(json_ptr).expect("cypher_dc_hit_test returned non-empty JSON");
            let parsed: Value = serde_json::from_str(&raw)
                .unwrap_or_else(|e| panic!("invalid JSON from cypher_dc_hit_test: {e}\nraw={raw}"));

            let hit_val = parsed
                .get("hit")
                .unwrap_or_else(|| panic!("missing `hit` field in {raw}"));
            assert!(
                hit_val.is_boolean(),
                "cypher_dc_hit_test `hit` must be JSON true/false (never integer 0/1), got {hit_val} in {raw}"
            );
            if expect_hit_false {
                assert_eq!(
                    hit_val,
                    &Value::Bool(false),
                    "off-screen point must not hit: {raw}"
                );
            }
            if let Some(window) = parsed.get("window") {
                assert_window_json_booleans(window, "hit_test.window");
            }
            if let Some(candidates) = parsed.get("candidates").and_then(Value::as_array) {
                for (i, cand) in candidates.iter().enumerate() {
                    assert_window_json_booleans(cand, &format!("hit_test.candidates[{i}]"));
                }
            }

            // Verify full Rust deserialization & policy classification succeed without error.
            let res = backend
                .hit_test(x, y, &policy)
                .unwrap_or_else(|e| panic!("NativeDesktopBackend::hit_test({x}, {y}) failed: {e}"));
            assert_eq!(res.point, Point::new(x, y));
            if expect_hit_false {
                assert!(
                    res.window_id.is_none(),
                    "off-screen hit_test must have no window"
                );
                assert!(res.allowed);
            }
        }
    }

    #[test]
    fn native_list_windows_ffi_returns_strict_json_booleans_and_filters_self() {
        let backend = NativeDesktopBackend::new();
        let policy = AccessPolicy::current_process();
        let blocked = BlockedCList::from_policy(&policy);

        let mut json_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe {
            cypher_dc_list_windows(
                policy.exclude_pid(),
                blocked.as_ptr(),
                blocked.len(),
                &mut json_ptr,
                &mut err_ptr,
            )
        };
        map_status(status, err_ptr, None).expect("cypher_dc_list_windows should succeed");
        let raw = take_c_string(json_ptr).unwrap_or_else(|| "[]".to_string());
        let parsed: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON from cypher_dc_list_windows: {e}\nraw={raw}"));
        let arr = parsed
            .as_array()
            .unwrap_or_else(|| panic!("expected array from cypher_dc_list_windows, got {raw}"));
        for (i, win) in arr.iter().enumerate() {
            assert_window_json_booleans(win, &format!("list_windows[{i}]"));
        }

        let windows = backend
            .list_windows(&policy)
            .expect("NativeDesktopBackend::list_windows should succeed");
        assert!(
            windows.iter().all(|w| w.pid != policy.exclude_pid()),
            "list_windows must never include current process PID"
        );
    }

    #[test]
    fn native_tcc_status_app_identity_and_resolve_app_ffi_contract() {
        let backend = NativeDesktopBackend::new();

        // Requires no TCC grants: reports macOS 14+ support and boolean permission states.
        let status = backend
            .tcc_status()
            .expect("NativeDesktopBackend::tcc_status should succeed");
        let _ = (
            status.accessibility,
            status.screen_recording,
            status.macos_supported,
        );

        // App identity lookup for current process PID must not fail (may be None for an
        // unbundled cargo test binary, or Some with `is_running == true`).
        let self_pid = std::process::id();
        let self_identity = backend
            .app_identity_for_pid(self_pid)
            .expect("app_identity_for_pid(self) should succeed");
        if let Some(info) = self_identity {
            assert_eq!(info.pid, Some(self_pid));
            assert!(info.is_running);
        }

        // Finder is always present on macOS and resolves without TCC grants; verify raw JSON
        // boolean contract (`isRunning`) and Rust deserialization.
        let c_name = CString::new("Finder").unwrap();
        let c_bundle = CString::new("com.apple.finder").unwrap();
        let mut json_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe {
            cypher_dc_resolve_app(
                c_name.as_ptr(),
                c_bundle.as_ptr(),
                &mut json_ptr,
                &mut err_ptr,
            )
        };
        map_status(status, err_ptr, None).expect("cypher_dc_resolve_app(Finder) should succeed");
        let raw = take_c_string(json_ptr).expect("cypher_dc_resolve_app returned non-empty JSON");
        let parsed: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON from cypher_dc_resolve_app: {e}\nraw={raw}"));
        let is_running = parsed
            .get("isRunning")
            .unwrap_or_else(|| panic!("missing isRunning in {raw}"));
        assert!(
            is_running.is_boolean(),
            "cypher_dc_resolve_app `isRunning` must be a JSON boolean, got {is_running} in {raw}"
        );

        let resolved = backend
            .resolve_app(&AppTargetQuery {
                app_name: Some("Finder".into()),
                bundle_id: Some("com.apple.finder".into()),
            })
            .expect("NativeDesktopBackend::resolve_app(Finder) should succeed");
        assert_eq!(resolved.bundle_id.as_deref(), Some("com.apple.finder"));
    }

    #[test]
    fn native_spi_capabilities_reports_optional_symbols_independently() {
        let backend = NativeDesktopBackend::new();

        let mut json_ptr: *mut c_char = ptr::null_mut();
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let status = unsafe { cypher_dc_spi_capabilities(&mut json_ptr, &mut err_ptr) };
        map_status(status, err_ptr, None).expect("cypher_dc_spi_capabilities must succeed");
        let raw = take_c_string(json_ptr).expect("spi_capabilities returned non-empty JSON");
        let parsed: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid spi_capabilities JSON: {e}\nraw={raw}"));
        for (key, val) in parsed
            .as_object()
            .expect("spi_capabilities must be a JSON object")
        {
            assert!(
                val.is_boolean(),
                "spi_capabilities.{key} must be strict JSON boolean, got {val}"
            );
        }

        let caps = backend
            .spi_capabilities()
            .expect("NativeDesktopBackend::spi_capabilities should succeed");
        assert_eq!(serde_json::to_value(caps).unwrap(), parsed);
    }

    #[test]
    fn native_background_ffi_policy_guards_cursor_and_zero_modifying_keyboard_taps() {
        let backend = NativeDesktopBackend::new();
        let self_pid = std::process::id();
        let policy = AccessPolicy::with_exclude_pid(self_pid);
        let blocked = BlockedCList::from_policy(&policy);
        let cancel = CancellationToken::new();

        // 1. Self-PID target must be rejected with SelfBlocked at the native FFI boundary
        //    (defense-in-depth, even when invoked directly without Accessibility grants).
        let self_target = CypherDcTargetWindow {
            pid: self_pid,
            window_id: 999_999,
            origin_x: 0.0,
            origin_y: 0.0,
            width: 400.0,
            height: 300.0,
            ..Default::default()
        };
        let mut route_c: i32 = -1;
        let mut err_ptr: *mut c_char = ptr::null_mut();
        let cancel_ptr = (&cancel as *const CancellationToken) as *mut c_void;
        let click_status = unsafe {
            cypher_dc_mouse_click_bg(
                &self_target,
                100.0,
                100.0,
                0,
                1,
                policy.exclude_pid(),
                blocked.as_ptr(),
                blocked.len(),
                check_cancellation_token,
                cancel_ptr,
                &mut route_c,
                ptr::null_mut(),
                &mut err_ptr,
            )
        };
        assert_eq!(
            map_status(click_status, err_ptr, None),
            Err(DesktopError::SelfBlocked { pid: self_pid })
        );

        // Invalid PID and expired scope fail before delivery, regardless of TCC.
        let mut bad = self_target;
        bad.pid = 0;
        let mut err = ptr::null_mut();
        let status = unsafe {
            cypher_dc_mouse_click_bg(
                &bad,
                0.,
                0.,
                0,
                1,
                self_pid,
                ptr::null(),
                0,
                check_cancellation_token,
                cancel_ptr,
                &mut route_c,
                ptr::null_mut(),
                &mut err,
            )
        };
        assert!(matches!(
            map_status(status, err, None),
            Err(DesktopError::InvalidArgument { .. })
        ));

        // 2. Rust-side `perform_action_targeted` enforces SelfBlocked & AppBlocked before FFI.
        let blocked_target = DesktopTarget {
            surface: None,
            ax_identity: None,
            pid: self_pid.wrapping_add(1).max(1),
            window_id: 42,
            origin_x: 0.0,
            origin_y: 0.0,
            width: 500.0,
            height: 400.0,
            bundle_id: Some("com.1password.1password".into()),
            app_name: Some("1Password".into()),
            focus_mode: FocusMode::Background,
            show_overlay: true,
        };
        let err = backend
            .perform_action_targeted(
                &DesktopAction::Click {
                    x: 50.0,
                    y: 50.0,
                    button: MouseButton::Left,
                    clicks: 1,
                },
                Some(&blocked_target),
                &policy,
                &cancel,
            )
            .unwrap_err();
        assert_eq!(
            err,
            DesktopError::AppBlocked {
                bundle_id: "com.1password.1password".into()
            }
        );

        let menu_err = backend
            .perform_action_targeted(
                &DesktopAction::AxMenu {
                    path: vec!["File".into(), "New".into()],
                },
                Some(&blocked_target),
                &policy,
                &cancel,
            )
            .unwrap_err();
        assert_eq!(
            menu_err,
            DesktopError::AppBlocked {
                bundle_id: "com.1password.1password".into()
            }
        );

        // 3. Releasing background focus is always safe and idempotent.
        backend
            .release_background_focus()
            .expect("release_background_focus must succeed cleanly");

        // 4. Cursor position helper returns finite coordinates.
        let pos = backend
            .current_cursor_position()
            .expect("current_cursor_position must succeed")
            .expect("cursor position must be present on macOS");
        assert!(pos.is_finite(), "cursor position must be finite: {pos:?}");

        // 5. Modifying keyboard CGEventTap count (0x1c00) must be 0.
        let taps = backend
            .modifying_keyboard_tap_count()
            .expect("modifying_keyboard_tap_count must succeed");
        assert_eq!(
            taps, 0,
            "Computer Use v2 must install ZERO modifying keyboard CGEventTaps (found {taps})"
        );
    }

    #[test]
    fn native_offline_crop_bulk_and_completion_contracts() {
        unsafe extern "C" {
            fn cypher_dc_test_offline_contracts() -> bool;
        }
        assert!(unsafe { cypher_dc_test_offline_contracts() });
    }

    #[test]
    fn native_sc_window_cache_invalidation_and_retry_contracts() {
        unsafe extern "C" {
            fn cypher_dc_test_sc_window_cache_contracts() -> bool;
        }
        assert!(unsafe { cypher_dc_test_sc_window_cache_contracts() });
    }

    #[test]
    fn native_system_idle_self_cooldown_and_physical_user_contracts() {
        unsafe extern "C" {
            fn cypher_dc_test_system_idle_contracts() -> bool;
        }
        assert!(unsafe { cypher_dc_test_system_idle_contracts() });
    }

    #[test]
    fn native_self_pid_window_restore_guards_bypass_self_ax_off_main_thread() {
        unsafe extern "C" {
            fn cypher_dc_test_self_pid_off_main_guards() -> bool;
        }
        // Spawn an explicit non-main thread to exercise the exact off-main-thread
        // condition hit by WindowOrderingObserver when Cypher itself is frontmost.
        let ok = std::thread::spawn(|| unsafe { cypher_dc_test_self_pid_off_main_guards() })
            .join()
            .expect("background guard thread must not panic or trap");
        assert!(
            ok,
            "self-PID background helpers must bypass AXUIElement off the main thread"
        );
    }

    #[test]
    fn native_decision_classifier_and_prompt_summary_contracts() {
        use crate::{DecisionPrompt, UserDecision};

        unsafe extern "C" {
            fn cypher_dc_test_classify_decision(
                texts: *const *const c_char,
                texts_len: usize,
                buttons: *const *const c_char,
                buttons_len: usize,
                has_secure_field: bool,
                is_system_dialog: bool,
                json_out: *mut *mut c_char,
                err_out: *mut *mut c_char,
            ) -> i32;
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RawDecision {
            decision: Option<UserDecision>,
            decision_prompt: Option<DecisionPrompt>,
        }

        let classify = |texts: &[&str], buttons: &[&str], secure: bool, sys: bool| -> RawDecision {
            let c_texts: Vec<CString> = texts.iter().map(|s| CString::new(*s).unwrap()).collect();
            let c_buttons: Vec<CString> =
                buttons.iter().map(|s| CString::new(*s).unwrap()).collect();
            let t_ptrs: Vec<*const c_char> = c_texts.iter().map(|s| s.as_ptr()).collect();
            let b_ptrs: Vec<*const c_char> = c_buttons.iter().map(|s| s.as_ptr()).collect();
            let mut json_ptr: *mut c_char = ptr::null_mut();
            let mut err_ptr: *mut c_char = ptr::null_mut();
            let status = unsafe {
                cypher_dc_test_classify_decision(
                    t_ptrs.as_ptr(),
                    t_ptrs.len(),
                    b_ptrs.as_ptr(),
                    b_ptrs.len(),
                    secure,
                    sys,
                    &mut json_ptr,
                    &mut err_ptr,
                )
            };
            map_status(status, err_ptr, None).expect("cypher_dc_test_classify_decision");
            let raw = take_c_string(json_ptr).expect("non-empty JSON");
            serde_json::from_str(&raw).expect("valid RawDecision JSON")
        };

        // 1. Apple Maps Notifications sheet -> Notifications + redacted summary with buttons
        let notif = classify(
            &[
                "Notifications",
                "\"Maps\" would like to send you notifications.",
            ],
            &["Not Now", "Enable Notifications"],
            false,
            false,
        );
        assert_eq!(notif.decision, Some(UserDecision::Notifications));
        let p = notif.decision_prompt.expect("prompt summary");
        assert_eq!(p.title.as_deref(), Some("Notifications"));
        assert_eq!(p.buttons, vec!["Not Now", "Enable Notifications"]);
        assert_eq!(p.summary, "Notifications (Not Now / Enable Notifications)");

        // 2. Location permission sheet
        let loc = classify(
            &["Allow \"Maps\" to use your current location?"],
            &["Don't Allow", "Allow While Using App"],
            false,
            false,
        );
        assert_eq!(loc.decision, Some(UserDecision::Location));
        assert!(
            loc.decision_prompt
                .as_ref()
                .unwrap()
                .summary
                .contains("Allow While Using App")
        );

        // 3. Camera / Microphone / Screen Recording / Bluetooth / Local Network / Keychain
        for (title, btns) in [
            (
                "\"Zoom\" would like to access the camera.",
                &["Don't Allow", "OK"][..],
            ),
            (
                "Allow access to the Microphone",
                &["Don't Allow", "Allow"][..],
            ),
            (
                "Grant Screen Recording permission in System Settings",
                &["Deny", "Open System Settings"][..],
            ),
            (
                "\"App\" would like to find devices on local networks.",
                &["Don't Allow", "Allow"][..],
            ),
            (
                "Allow Bluetooth access for nearby devices",
                &["Don't Allow", "Allow"][..],
            ),
            (
                "\"App\" wants to use your confidential information stored in your keychain.",
                &["Deny", "Allow"][..],
            ),
        ] {
            let res = classify(&[title], btns, false, false);
            assert_eq!(
                res.decision,
                Some(UserDecision::Sensitive),
                "expected Sensitive for {title}"
            );
            assert!(res.decision_prompt.is_some());
        }

        // 4. AXSecureTextField inside System Settings / unlock sheet -> Sensitive
        let auth = classify(
            &["System Settings is trying to unlock Privacy & Security."],
            &["Cancel", "Unlock"],
            true,
            false,
        );
        assert_eq!(auth.decision, Some(UserDecision::Sensitive));
        assert_eq!(
            auth.decision_prompt.as_ref().unwrap().buttons,
            vec!["Cancel", "Unlock"]
        );

        // 5. Ordinary dialogs/sheets/overlays must NEVER false-positive or return Uncertain
        for (texts, btns) in [
            (
                &["Save Document", "Choose save location"][..],
                &["Don't Save", "Cancel", "Save"][..],
            ),
            (&["Find & Replace"][..], &["Previous", "Next", "Done"][..]),
            (&["Search location"][..], &["Clear", "Search"][..]),
            (
                &["Editor Preferences", "Allow line wrapping"][..],
                &["Cancel", "Apply"][..],
            ),
            (&["Confirm quantity"][..], &["Cancel", "OK"][..]),
            (&[][..], &[][..]), // Unnamed non-modal overlay -> NEVER Uncertain!
        ] {
            let res = classify(texts, btns, false, false);
            assert_eq!(
                res.decision, None,
                "ordinary UI ({texts:?}, {btns:?}) must not trigger a decision pause"
            );
            assert_eq!(res.decision_prompt, None);
        }
    }

    #[test]
    fn native_present_window_for_user_enforces_self_pid_and_invalid_pid_guards() {
        let backend = NativeDesktopBackend::new();
        let self_pid = std::process::id();
        let policy = AccessPolicy::with_exclude_pid(self_pid);

        assert_eq!(
            backend.present_window_for_user(self_pid, Some(1), &policy),
            Err(DesktopError::SelfBlocked { pid: self_pid })
        );
        assert!(matches!(
            backend.present_window_for_user(0, None, &policy),
            Err(DesktopError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn native_hud_layout_formatting_and_system_notice_gate_contracts() {
        assert!(
            unsafe { cypher_dc_test_hud_contracts() },
            "Obj-C HUD Plan 1 centering, width clamping, target app formatting, and system notice gate contracts must pass"
        );
    }
}
