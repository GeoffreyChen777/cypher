//! Zero-dependency non-macOS stub returning [`DesktopError::Unsupported`].

use std::sync::Arc;

use crate::action::{ActionOutcome, CancellationToken, DesktopAction};
use crate::ax::{AxInspectOptions, UiRefTable, UiTreeSnapshot};
use crate::backend::DesktopBackend;
use crate::error::{DesktopError, DesktopResult};
use crate::esc::EscMonitorGuard;
use crate::policy::AccessPolicy;
use crate::screenshot::{ScreenshotOutput, ScreenshotRequest};
use crate::types::{
    AppTargetQuery, DesktopTarget, FrameSignature, HitTestResult, HudState, OpenAppOutcome,
    OverlayEffect, ResolvedAppInfo, SpiCapabilities, SystemSettingsPane,
    TccPermissionRequestOutcome, TccStatus, WindowInfo,
};

/// Zero-dependency stub backend returning [`DesktopError::Unsupported`] for all operations.
///
/// Used as [`crate::NativeDesktopBackend`] on non-macOS targets and exported across all
/// platforms so tests and callers can exercise the unsupported contract everywhere.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedDesktopBackend;

impl UnsupportedDesktopBackend {
    pub fn new() -> Self {
        Self
    }
}

fn unsupported() -> DesktopError {
    DesktopError::Unsupported {
        reason: "Computer Use v1 is only supported on local macOS 14+ Cypher.app".to_string(),
    }
}

impl DesktopBackend for UnsupportedDesktopBackend {
    fn tcc_status(&self) -> DesktopResult<TccStatus> {
        Err(unsupported())
    }

    fn request_tcc_permission(
        &self,
        _pane: SystemSettingsPane,
    ) -> DesktopResult<TccPermissionRequestOutcome> {
        Err(unsupported())
    }

    fn open_system_settings(&self, _pane: SystemSettingsPane) -> DesktopResult<()> {
        Err(unsupported())
    }

    fn list_windows(&self, _policy: &AccessPolicy) -> DesktopResult<Vec<WindowInfo>> {
        Err(unsupported())
    }

    fn focus_window(&self, _window_id: u32, _policy: &AccessPolicy) -> DesktopResult<WindowInfo> {
        Err(unsupported())
    }

    fn frontmost_pid(&self) -> DesktopResult<Option<u32>> {
        Err(unsupported())
    }

    fn inspect_ui(
        &self,
        _window_id: u32,
        _options: &AxInspectOptions,
        _policy: &AccessPolicy,
    ) -> DesktopResult<(UiTreeSnapshot, UiRefTable)> {
        Err(unsupported())
    }

    fn capture_screenshot(
        &self,
        _request: &ScreenshotRequest,
        _policy: &AccessPolicy,
    ) -> DesktopResult<ScreenshotOutput> {
        Err(unsupported())
    }

    fn hit_test(&self, _x: f64, _y: f64, _policy: &AccessPolicy) -> DesktopResult<HitTestResult> {
        Err(unsupported())
    }

    fn perform_action(
        &self,
        _action: &DesktopAction,
        _policy: &AccessPolicy,
        _cancel: &CancellationToken,
    ) -> DesktopResult<ActionOutcome> {
        Err(unsupported())
    }

    fn perform_action_targeted(
        &self,
        _action: &DesktopAction,
        _target: Option<&DesktopTarget>,
        _policy: &AccessPolicy,
        _cancel: &CancellationToken,
    ) -> DesktopResult<ActionOutcome> {
        Err(unsupported())
    }

    fn spi_capabilities(&self) -> DesktopResult<SpiCapabilities> {
        Err(unsupported())
    }

    fn invalidate_refs(&self) {}

    fn start_esc_monitor(
        &self,
        _cancel: CancellationToken,
        _on_escape: Arc<dyn Fn() + Send + Sync>,
    ) -> DesktopResult<EscMonitorGuard> {
        Err(unsupported())
    }

    fn show_hud(&self, _state: &HudState) -> DesktopResult<()> {
        Err(unsupported())
    }

    fn hide_hud(&self) -> DesktopResult<()> {
        Err(unsupported())
    }

    fn show_overlay_effect(&self, _effect: &OverlayEffect) -> DesktopResult<()> {
        Err(unsupported())
    }

    fn hide_overlay(&self) -> DesktopResult<()> {
        Err(unsupported())
    }

    fn start_capture_stream(&self, _policy: &AccessPolicy) -> DesktopResult<()> {
        Err(unsupported())
    }

    fn stop_capture_stream(&self) -> DesktopResult<()> {
        Err(unsupported())
    }

    fn latest_frame_signature(&self) -> DesktopResult<Option<FrameSignature>> {
        Ok(None)
    }

    fn app_identity_for_pid(&self, _pid: u32) -> DesktopResult<Option<ResolvedAppInfo>> {
        Ok(None)
    }

    fn resolve_app(&self, _query: &AppTargetQuery) -> DesktopResult<ResolvedAppInfo> {
        Err(unsupported())
    }

    fn open_app_with_options(
        &self,
        _query: &AppTargetQuery,
        _activate: bool,
        _policy: &AccessPolicy,
    ) -> DesktopResult<OpenAppOutcome> {
        Err(unsupported())
    }

    fn present_window_for_user(
        &self,
        _pid: u32,
        _window_id: Option<u32>,
        _policy: &AccessPolicy,
    ) -> DesktopResult<()> {
        Err(unsupported())
    }
}
