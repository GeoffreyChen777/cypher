//! macOS [`DesktopBackend`] implementation backed by the Obj-C ARC bridge (`macos/bridge.m`).

use std::ffi::{CStr, CString, c_char, c_double, c_float, c_int, c_void};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;

use crate::action::{
    ActionOutcome, CancellationToken, DesktopAction, MouseButton, UNICODE_CHUNK_UTF16_UNITS,
    chunk_utf16_for_cgevent, should_use_clipboard_paste, validate_action,
};
use crate::ax::{AxInspectOptions, UiNode, UiRefTable, UiTreeSnapshot, prune_and_cap_tree};
use crate::backend::DesktopBackend;
use crate::error::{DesktopError, DesktopResult, TccPermission};
use crate::esc::EscMonitorGuard;
use crate::policy::AccessPolicy;
use crate::screenshot::{
    ImageFormat, ScreenshotCoordinateSpace, ScreenshotOutput, ScreenshotRequest, ScreenshotTarget,
};
use crate::types::{
    AppTargetQuery, BlockedReason, DeliveryRoute, DesktopTarget, FRAME_SIGNATURE_LEN, FocusMode,
    FrameSignature, HitTestResult, HudState, OpenAppOutcome, OverlayEffect, Point, ResolvedAppInfo,
    SpiCapabilities, SystemSettingsPane, TccStatus, WindowInfo,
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
const CYPHER_DC_ROUTE_GUARDED_FOREGROUND_FALLBACK: i32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CypherDcTargetWindow {
    pid: u32,
    window_id: u32,
    origin_x: c_double,
    origin_y: c_double,
    width: c_double,
    height: c_double,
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
        }
    }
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

unsafe extern "C" {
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

    fn cypher_dc_ax_press(generation: u64, native_token: u64, err_out: *mut *mut c_char) -> i32;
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
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        result_out: *mut CypherDcScreenshotResult,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_mouse_click(
        x: c_double,
        y: c_double,
        button: c_int,
        clicks: u32,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_mouse_move(x: c_double, y: c_double, err_out: *mut *mut c_char) -> i32;

    fn cypher_dc_mouse_drag(
        from_x: c_double,
        from_y: c_double,
        to_x: c_double,
        to_y: c_double,
        button: c_int,
        duration_ms: u64,
        cancel_check: CypherDcCancelCheck,
        cancel_ctx: *mut c_void,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_mouse_scroll(
        x: c_double,
        y: c_double,
        delta_x: i32,
        delta_y: i32,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_type_utf16_chunk(units: *const u16, len: usize, err_out: *mut *mut c_char) -> i32;

    fn cypher_dc_paste_text_stealth(
        text_utf8: *const c_char,
        cancel_check: CypherDcCancelCheck,
        cancel_ctx: *mut c_void,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_press_hotkey(key_code: u16, modifier_flags: u64, err_out: *mut *mut c_char)
    -> i32;

    #[cfg(test)]
    fn cypher_dc_enforce_bg_focus(
        target_pid: u32,
        window_id: u32,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        err_out: *mut *mut c_char,
    ) -> i32;

    fn cypher_dc_release_bg_focus();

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

    fn cypher_dc_paste_text_stealth_bg(
        target: *const CypherDcTargetWindow,
        text_utf8: *const c_char,
        exclude_pid: u32,
        blocked_bundle_ids: *const *const c_char,
        blocked_len: usize,
        cancel_check: CypherDcCancelCheck,
        cancel_ctx: *mut c_void,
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

    fn cypher_dc_hud_show(
        session_label: *const c_char,
        status: *const c_char,
        detail: *const c_char,
    );
    fn cypher_dc_hud_hide();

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
    next_generation: u64,
}

impl Default for BackendState {
    fn default() -> Self {
        Self {
            ref_table: UiRefTable::new(),
            next_generation: 1,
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

impl NativeDesktopBackend {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BackendState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl DesktopBackend for NativeDesktopBackend {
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
        let generation = {
            let mut guard = self.lock();
            let next_gen = guard.next_generation;
            guard.next_generation = guard.next_generation.saturating_add(1);
            next_gen
        };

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
        let status = unsafe { cypher_dc_hit_test(x, y, &mut json_ptr, &mut err_ptr) };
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

        let bg_target = target
            .filter(|t| t.pid > 0 && t.window_id > 0 && t.focus_mode == FocusMode::Background);
        let frontmost = self.frontmost_pid().ok().flatten();
        let mut hit_test = None;
        let mut end_hit_test = None;
        let mut delivery_route = None;

        match action {
            DesktopAction::AxPress { ref_id } => {
                let entry = {
                    let guard = self.lock();
                    guard.ref_table.resolve(ref_id)?.clone()
                };
                policy.check_target(entry.pid, entry.bundle_id.as_deref())?;
                let token = entry.native_token.ok_or_else(|| DesktopError::StaleRef {
                    ref_id: ref_id.clone(),
                    detail: "AX ref has no native element handle".to_string(),
                })?;
                if frontmost == Some(entry.pid)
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
                let status = unsafe { cypher_dc_ax_press(entry.generation, token, &mut err_ptr) };
                map_status(status, err_ptr, Some(ref_id))?;
                delivery_route = Some(DeliveryRoute::BackgroundAx);
            }
            DesktopAction::AxSetValue { ref_id, value } => {
                let entry = {
                    let guard = self.lock();
                    guard.ref_table.resolve(ref_id)?.clone()
                };
                policy.check_target(entry.pid, entry.bundle_id.as_deref())?;
                let token = entry.native_token.ok_or_else(|| DesktopError::StaleRef {
                    ref_id: ref_id.clone(),
                    detail: "AX ref has no native element handle".to_string(),
                })?;
                let c_val =
                    CString::new(value.as_str()).map_err(|_| DesktopError::InvalidArgument {
                        detail: "AX value must not contain NUL bytes".to_string(),
                    })?;
                if frontmost == Some(entry.pid)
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
                let target_pid = if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
                    t.pid
                } else {
                    check_frontmost_allowed(policy)?;
                    0
                };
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
                delivery_route = Some(if target_pid != 0 {
                    DeliveryRoute::BackgroundAx
                } else {
                    DeliveryRoute::Foreground
                });
            }
            DesktopAction::Click {
                x,
                y,
                button,
                clicks,
            } => {
                if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
                    let c_target = CypherDcTargetWindow::from(t);
                    let blocked = BlockedCList::from_policy(policy);
                    let cancel_ptr = (cancel as *const CancellationToken) as *mut c_void;
                    let mut route_c: i32 = CYPHER_DC_ROUTE_BACKGROUND_PID;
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
                            &mut err_ptr,
                        )
                    };
                    map_status(status, err_ptr, None)?;
                    if frontmost == Some(t.pid) {
                        unsafe { cypher_dc_overlay_click_ripple(*x, *y, *clicks) };
                    }
                    hit_test = Some(target_hit_result(Point::new(*x, *y), t));
                    delivery_route = Some(map_route(route_c));
                } else {
                    let hit = self.hit_test(*x, *y, policy)?;
                    enforce_hit_allowed(&hit)?;
                    let animated = unsafe { cypher_dc_overlay_move(*x, *y, 90) };
                    if animated && cancel.wait_timeout(Duration::from_millis(85)) {
                        return Err(DesktopError::Aborted {
                            completed_actions: 0,
                            reason: cancel
                                .reason()
                                .unwrap_or_else(|| "cancelled during cursor animation".to_string()),
                        });
                    }
                    let mut err_ptr: *mut c_char = ptr::null_mut();
                    let status = unsafe {
                        cypher_dc_mouse_click(*x, *y, button_to_c(*button), *clicks, &mut err_ptr)
                    };
                    map_status(status, err_ptr, None)?;
                    unsafe { cypher_dc_overlay_click_ripple(*x, *y, *clicks) };
                    hit_test = Some(hit);
                    delivery_route = Some(DeliveryRoute::Foreground);
                }
            }
            DesktopAction::MoveMouse { x, y } => {
                if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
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
                    if frontmost == Some(t.pid) {
                        unsafe {
                            let _ = cypher_dc_overlay_move(*x, *y, 100);
                        }
                    }
                    hit_test = Some(target_hit_result(Point::new(*x, *y), t));
                    delivery_route = Some(DeliveryRoute::BackgroundPid);
                } else {
                    let hit = self.hit_test(*x, *y, policy)?;
                    enforce_hit_allowed(&hit)?;
                    unsafe {
                        let _ = cypher_dc_overlay_move(*x, *y, 100);
                    }
                    let mut err_ptr: *mut c_char = ptr::null_mut();
                    let status = unsafe { cypher_dc_mouse_move(*x, *y, &mut err_ptr) };
                    map_status(status, err_ptr, None)?;
                    hit_test = Some(hit);
                    delivery_route = Some(DeliveryRoute::Foreground);
                }
            }
            DesktopAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                button,
                duration_ms,
            } => {
                if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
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
                    hit_test = Some(target_hit_result(Point::new(*from_x, *from_y), t));
                    end_hit_test = Some(target_hit_result(Point::new(*to_x, *to_y), t));
                    delivery_route = Some(DeliveryRoute::BackgroundPid);
                } else {
                    let start_hit = self.hit_test(*from_x, *from_y, policy)?;
                    enforce_hit_allowed(&start_hit)?;
                    let end_hit = self.hit_test(*to_x, *to_y, policy)?;
                    enforce_hit_allowed(&end_hit)?;
                    let animated = unsafe { cypher_dc_overlay_move(*from_x, *from_y, 80) };
                    if animated && cancel.wait_timeout(Duration::from_millis(75)) {
                        return Err(DesktopError::Aborted {
                            completed_actions: 0,
                            reason: cancel
                                .reason()
                                .unwrap_or_else(|| "cancelled during drag setup".to_string()),
                        });
                    }
                    let mut err_ptr: *mut c_char = ptr::null_mut();
                    let cancel_ptr = (cancel as *const CancellationToken) as *mut c_void;
                    let status = unsafe {
                        cypher_dc_mouse_drag(
                            *from_x,
                            *from_y,
                            *to_x,
                            *to_y,
                            button_to_c(*button),
                            *duration_ms,
                            check_cancellation_token,
                            cancel_ptr,
                            &mut err_ptr,
                        )
                    };
                    map_status(status, err_ptr, None)?;
                    hit_test = Some(start_hit);
                    end_hit_test = Some(end_hit);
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
                    if frontmost == Some(t.pid) {
                        unsafe { cypher_dc_overlay_scroll_pulse(*x, *y, *delta_x, *delta_y) };
                    }
                    hit_test = Some(target_hit_result(Point::new(*x, *y), t));
                    delivery_route = Some(DeliveryRoute::BackgroundPid);
                } else {
                    let hit = self.hit_test(*x, *y, policy)?;
                    enforce_hit_allowed(&hit)?;
                    unsafe { cypher_dc_overlay_scroll_pulse(*x, *y, *delta_x, *delta_y) };
                    let mut err_ptr: *mut c_char = ptr::null_mut();
                    let status =
                        unsafe { cypher_dc_mouse_scroll(*x, *y, *delta_x, *delta_y, &mut err_ptr) };
                    map_status(status, err_ptr, None)?;
                    hit_test = Some(hit);
                    delivery_route = Some(DeliveryRoute::Foreground);
                }
            }
            DesktopAction::TypeText { text, paste } => {
                if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
                    let c_target = CypherDcTargetWindow::from(t);
                    let blocked = BlockedCList::from_policy(policy);
                    let mut pasted = false;
                    if should_use_clipboard_paste(text, *paste)
                        && let Ok(c_text) = CString::new(text.as_str())
                    {
                        let mut err_ptr: *mut c_char = ptr::null_mut();
                        let cancel_ptr = (cancel as *const CancellationToken) as *mut c_void;
                        let status = unsafe {
                            cypher_dc_paste_text_stealth_bg(
                                &c_target,
                                c_text.as_ptr(),
                                policy.exclude_pid(),
                                blocked.as_ptr(),
                                blocked.len(),
                                check_cancellation_token,
                                cancel_ptr,
                                &mut err_ptr,
                            )
                        };
                        match map_status(status, err_ptr, None) {
                            Ok(()) => pasted = true,
                            Err(err @ DesktopError::Aborted { .. })
                            | Err(err @ DesktopError::PermissionDenied { .. })
                            | Err(err @ DesktopError::SelfBlocked { .. })
                            | Err(err @ DesktopError::AppBlocked { .. }) => return Err(err),
                            Err(_) => {}
                        }
                    }
                    if !pasted {
                        let chunks = chunk_utf16_for_cgevent(text, UNICODE_CHUNK_UTF16_UNITS);
                        for chunk in chunks {
                            if cancel.is_cancelled() {
                                return Err(DesktopError::Aborted {
                                    completed_actions: 0,
                                    reason: cancel.reason().unwrap_or_else(|| {
                                        "cancelled during text input".to_string()
                                    }),
                                });
                            }
                            let mut err_ptr: *mut c_char = ptr::null_mut();
                            let status = unsafe {
                                cypher_dc_type_utf16_chunk_bg(
                                    &c_target,
                                    chunk.as_ptr(),
                                    chunk.len(),
                                    policy.exclude_pid(),
                                    blocked.as_ptr(),
                                    blocked.len(),
                                    &mut err_ptr,
                                )
                            };
                            map_status(status, err_ptr, None)?;
                        }
                    }
                    delivery_route = Some(DeliveryRoute::BackgroundPid);
                } else {
                    check_frontmost_allowed(policy)?;
                    let mut pasted = false;
                    if should_use_clipboard_paste(text, *paste)
                        && let Ok(c_text) = CString::new(text.as_str())
                    {
                        let mut err_ptr: *mut c_char = ptr::null_mut();
                        let cancel_ptr = (cancel as *const CancellationToken) as *mut c_void;
                        let status = unsafe {
                            cypher_dc_paste_text_stealth(
                                c_text.as_ptr(),
                                check_cancellation_token,
                                cancel_ptr,
                                &mut err_ptr,
                            )
                        };
                        match map_status(status, err_ptr, None) {
                            Ok(()) => pasted = true,
                            Err(err @ DesktopError::Aborted { .. })
                            | Err(err @ DesktopError::PermissionDenied { .. }) => return Err(err),
                            Err(_) => {
                                // Fall back cleanly to chunked UTF-16 CGEvent typing if pasteboard fails.
                            }
                        }
                    }
                    if !pasted {
                        let chunks = chunk_utf16_for_cgevent(text, UNICODE_CHUNK_UTF16_UNITS);
                        for chunk in chunks {
                            if cancel.is_cancelled() {
                                return Err(DesktopError::Aborted {
                                    completed_actions: 0,
                                    reason: cancel.reason().unwrap_or_else(|| {
                                        "cancelled during text input".to_string()
                                    }),
                                });
                            }
                            let mut err_ptr: *mut c_char = ptr::null_mut();
                            let status = unsafe {
                                cypher_dc_type_utf16_chunk(
                                    chunk.as_ptr(),
                                    chunk.len(),
                                    &mut err_ptr,
                                )
                            };
                            map_status(status, err_ptr, None)?;
                        }
                    }
                    delivery_route = Some(DeliveryRoute::Foreground);
                }
            }
            DesktopAction::Hotkey { spec } => {
                let key_code =
                    spec.virtual_key_code()
                        .ok_or_else(|| DesktopError::InvalidArgument {
                            detail: format!("unknown hotkey key '{}'", spec.key),
                        })?;
                if let Some(t) = bg_target {
                    policy.check_target(t.pid, t.bundle_id.as_deref())?;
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
                } else {
                    check_frontmost_allowed(policy)?;
                    let mut err_ptr: *mut c_char = ptr::null_mut();
                    let status = unsafe {
                        cypher_dc_press_hotkey(key_code, spec.modifier_flags(), &mut err_ptr)
                    };
                    map_status(status, err_ptr, None)?;
                    delivery_route = Some(DeliveryRoute::Foreground);
                }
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
            delivery_route,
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
        let c_session = CString::new(state.session_label.as_str()).map_err(|_| {
            DesktopError::InvalidArgument {
                detail: "HUD session_label must not contain NUL bytes".to_string(),
            }
        })?;
        let c_status =
            CString::new(state.status.as_str()).map_err(|_| DesktopError::InvalidArgument {
                detail: "HUD status must not contain NUL bytes".to_string(),
            })?;
        let c_detail = match &state.detail {
            Some(d) => {
                Some(
                    CString::new(d.as_str()).map_err(|_| DesktopError::InvalidArgument {
                        detail: "HUD detail must not contain NUL bytes".to_string(),
                    })?,
                )
            }
            None => None,
        };
        let detail_ptr = c_detail.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        unsafe {
            cypher_dc_hud_show(c_session.as_ptr(), c_status.as_ptr(), detail_ptr);
        }
        Ok(())
    }

    fn hide_hud(&self) -> DesktopResult<()> {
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
        CYPHER_DC_ROUTE_GUARDED_FOREGROUND_FALLBACK => DeliveryRoute::GuardedForegroundFallback,
        _ => DeliveryRoute::Foreground,
    }
}

fn target_hit_result(point: Point, target: &DesktopTarget) -> HitTestResult {
    HitTestResult {
        point,
        window_id: Some(target.window_id),
        pid: Some(target.pid),
        bundle_id: target.bundle_id.clone(),
        app_name: target.app_name.clone(),
        window_title: None,
        allowed: true,
        blocked_reason: None,
    }
}

fn check_frontmost_allowed(policy: &AccessPolicy) -> DesktopResult<()> {
    let mut pid: u32 = 0;
    let mut bundle_ptr: *mut c_char = ptr::null_mut();
    let mut name_ptr: *mut c_char = ptr::null_mut();
    let mut err_ptr: *mut c_char = ptr::null_mut();
    let status =
        unsafe { cypher_dc_frontmost_app(&mut pid, &mut bundle_ptr, &mut name_ptr, &mut err_ptr) };
    let bundle_id = take_c_string(bundle_ptr);
    let _app_name = take_c_string(name_ptr);
    map_status(status, err_ptr, None)?;
    if pid != 0 {
        policy.check_target(pid, bundle_id.as_deref())?;
    }
    Ok(())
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
            let status = unsafe { cypher_dc_hit_test(x, y, &mut json_ptr, &mut err_ptr) };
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
    fn native_spi_capabilities_resolves_all_required_macos_symbols() {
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
        assert!(
            caps.all_available(),
            "expected all Computer Use v2 SPI groups to resolve on this macOS host, got {caps:?}"
        );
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
                &mut err_ptr,
            )
        };
        assert_eq!(
            map_status(click_status, err_ptr, None),
            Err(DesktopError::SelfBlocked { pid: self_pid })
        );

        // 1b. Native cypher_dc_enforce_bg_focus also blocks self PID before touching WindowServer.
        let mut focus_err: *mut c_char = ptr::null_mut();
        let focus_status = unsafe {
            cypher_dc_enforce_bg_focus(self_pid, 1, self_pid, ptr::null(), 0, &mut focus_err)
        };
        assert_eq!(
            map_status(focus_status, focus_err, None),
            Err(DesktopError::SelfBlocked { pid: self_pid })
        );

        let mut foc_err: *mut c_char = ptr::null_mut();
        let foc_status = unsafe {
            cypher_dc_enforce_bg_focus(
                self_pid,
                999_999,
                policy.exclude_pid(),
                blocked.as_ptr(),
                blocked.len(),
                &mut foc_err,
            )
        };
        assert_eq!(
            map_status(foc_status, foc_err, None),
            Err(DesktopError::SelfBlocked { pid: self_pid })
        );

        // 1b. Native cypher_dc_enforce_bg_focus also blocks self PID before touching WindowServer.
        let mut focus_err: *mut c_char = ptr::null_mut();
        let focus_status = unsafe {
            cypher_dc_enforce_bg_focus(self_pid, 1, self_pid, ptr::null(), 0, &mut focus_err)
        };
        assert_eq!(
            map_status(focus_status, focus_err, None),
            Err(DesktopError::SelfBlocked { pid: self_pid })
        );

        // 2. Rust-side `perform_action_targeted` enforces SelfBlocked & AppBlocked before FFI.
        let blocked_target = DesktopTarget {
            pid: self_pid.wrapping_add(1).max(1),
            window_id: 42,
            origin_x: 0.0,
            origin_y: 0.0,
            width: 500.0,
            height: 400.0,
            bundle_id: Some("com.1password.1password".into()),
            app_name: Some("1Password".into()),
            focus_mode: FocusMode::Background,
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
}
