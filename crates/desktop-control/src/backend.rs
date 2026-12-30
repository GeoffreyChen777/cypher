//! Platform-abstracted desktop control backend trait.

use std::sync::Arc;

use crate::action::{ActionOutcome, CancellationToken, DesktopAction};
use crate::ax::{AxInspectOptions, UiRefTable, UiTreeSnapshot};
use crate::error::DesktopResult;
use crate::esc::EscMonitorGuard;
use crate::policy::AccessPolicy;
use crate::screenshot::{ScreenshotOutput, ScreenshotRequest};
use crate::types::{
    AppTargetQuery, DesktopTarget, FrameSignature, HitTestResult, HudState, OpenAppOutcome,
    OverlayEffect, Point, ResolvedAppInfo, SpiCapabilities, SystemSettingsPane,
    TccPermissionRequestOutcome, TccStatus, WindowInfo,
};

/// Platform backend implementing macOS Computer Use primitives (or a mock / stub).
pub trait DesktopBackend: Send + Sync {
    /// Stable only for this process lifetime. Never substitute a PID when the
    /// platform cannot distinguish PID reuse.
    fn process_epoch(&self, _pid: u32) -> Option<u64> {
        None
    }

    /// Authorized AX resolution, not part of metadata enumeration. Backends
    /// without native child windows can only represent a single flat window.
    fn resolve_surface(
        &self,
        window: &WindowInfo,
        _policy: &AccessPolicy,
        _cancel: &CancellationToken,
    ) -> DesktopResult<Option<crate::WindowSurface>> {
        Ok(window.surface.clone())
    }

    /// Opening a window may publish its native frame before an embedded
    /// document is attached. Wait on that edge *before* capturing either
    /// representation, without re-opening, inspecting twice or sending input.
    fn await_window_content(&self, _budget_ms: u64, _policy: &AccessPolicy) {}

    fn system_environment(&self, _window: &WindowInfo) -> Option<crate::system::Environment> {
        None
    }

    /// Capability probe only. An error is a refusal, never a reason to escalate.
    fn needs_system_input(
        &self,
        _window: &WindowInfo,
        _action: &DesktopAction,
        _policy: &AccessPolicy,
        _cancel: &CancellationToken,
    ) -> DesktopResult<bool> {
        Ok(false)
    }

    fn perform_system_input(
        &self,
        _input: &crate::system::SystemInput<'_>,
    ) -> DesktopResult<crate::system::SystemResult> {
        Err(crate::system::refused())
    }

    /// Query macOS Accessibility and Screen Recording TCC permissions without prompting.
    fn tcc_status(&self) -> DesktopResult<TccStatus>;

    /// Trigger the native macOS TCC authorization prompt for `pane` without directly
    /// launching System Settings, reporting whether a native dialog appeared or if
    /// System Settings confirmation is required.
    fn request_tcc_permission(
        &self,
        pane: SystemSettingsPane,
    ) -> DesktopResult<TccPermissionRequestOutcome>;

    /// Open a macOS System Settings privacy pane.
    fn open_system_settings(&self, pane: SystemSettingsPane) -> DesktopResult<()>;

    /// List visible windows in front-to-back Z-order, excluding self PID and blocked apps.
    fn list_windows(&self, policy: &AccessPolicy) -> DesktopResult<Vec<WindowInfo>>;

    /// Metadata only. A missing window is never permission to try a capture.
    fn resolve_window(&self, id: u32, policy: &AccessPolicy) -> DesktopResult<WindowInfo> {
        let win = self
            .list_windows(policy)?
            .into_iter()
            .find(|w| w.window_id == id)
            .ok_or_else(|| crate::DesktopError::InvalidArgument {
                detail: "Window not found or blocked; list windows again".into(),
            })?;
        policy.check_window(&win)?;
        Ok(win)
    }

    /// Focus and raise a window, rejecting self PID and blocked apps.
    fn focus_window(&self, window_id: u32, policy: &AccessPolicy) -> DesktopResult<WindowInfo>;

    /// Return the process ID of the currently frontmost application (including the host
    /// Cypher process itself, if frontmost) so the engine can cooperatively refocus an
    /// approved target window before sending keyboard input.
    fn frontmost_pid(&self) -> DesktopResult<Option<u32>> {
        Ok(None)
    }

    /// Inspect a window's bounded Accessibility UI tree and issue ephemeral refs `e1..e150`.
    fn inspect_ui(
        &self,
        window_id: u32,
        options: &AxInspectOptions,
        policy: &AccessPolicy,
    ) -> DesktopResult<(UiTreeSnapshot, UiRefTable)>;

    /// Capture a display or window screenshot via ScreenCaptureKit, excluding self PID and blocked apps.
    fn capture_screenshot(
        &self,
        request: &ScreenshotRequest,
        policy: &AccessPolicy,
    ) -> DesktopResult<ScreenshotOutput>;

    /// Determine the top-most window at `(x, y)` in global logical points and check policy.
    fn hit_test(&self, x: f64, y: f64, policy: &AccessPolicy) -> DesktopResult<HitTestResult>;

    /// Execute one validated desktop action under `policy` and `cancel`.
    fn perform_action(
        &self,
        action: &DesktopAction,
        policy: &AccessPolicy,
        cancel: &CancellationToken,
    ) -> DesktopResult<ActionOutcome>;

    /// Execute one validated desktop action with an optional target window context for
    /// PID-targeted background delivery (`CGEventPostToPid`, background `ax_menu`, etc.).
    fn perform_action_targeted(
        &self,
        action: &DesktopAction,
        target: Option<&DesktopTarget>,
        policy: &AccessPolicy,
        cancel: &CancellationToken,
    ) -> DesktopResult<ActionOutcome> {
        if target.is_some() {
            return Err(crate::DesktopError::InvalidArgument {
                detail: "Backend cannot guarantee targeted delivery".into(),
            });
        }
        self.perform_action(action, policy, cancel)
    }

    /// Release any synthetically activated background focus state and stop window-ordering
    /// observers (called on lock release or target window switch).
    fn release_background_focus(&self) -> DesktopResult<()> {
        Ok(())
    }

    /// Query read-only availability of dynamically soft-linked macOS SPI groups.
    fn spi_capabilities(&self) -> DesktopResult<SpiCapabilities> {
        Ok(SpiCapabilities::default())
    }

    /// Query the current global physical cursor position (diagnostic helper for E2E checks).
    fn current_cursor_position(&self) -> DesktopResult<Option<Point>> {
        Ok(None)
    }

    /// Count active modifying keyboard `CGEventTap` instances (`keyDown|keyUp|flagsChanged`).
    fn modifying_keyboard_tap_count(&self) -> DesktopResult<u32> {
        Ok(0)
    }

    /// Invalidate cached AX refs (for example on window switch, turn end, or abort).
    fn invalidate_refs(&self);

    /// Start monitoring physical `Esc` key presses, cancelling `cancel` and invoking `on_escape`.
    fn start_esc_monitor(
        &self,
        cancel: CancellationToken,
        on_escape: Arc<dyn Fn() + Send + Sync>,
    ) -> DesktopResult<EscMonitorGuard>;

    /// Display or update the click-through HUD overlay (visible over Screen Sharing,
    /// excluded from Cypher's own screenshots via `SCContentFilter` PID filtering).
    fn show_hud(&self, state: &HudState) -> DesktopResult<()>;

    /// Hide the click-through HUD overlay.
    fn hide_hud(&self) -> DesktopResult<()>;

    /// Render visual feedback in the click-through virtual cursor / action overlay.
    fn show_overlay_effect(&self, effect: &OverlayEffect) -> DesktopResult<()>;

    /// Hide and clear the click-through virtual cursor / action overlay immediately.
    fn hide_overlay(&self) -> DesktopResult<()>;

    /// Start a lightweight persistent `SCStream` frame cache while a desktop lock is held.
    ///
    /// Keeps macOS's native Screen Recording menu-bar indicator visible and caches recent
    /// display frames for fast redacted display capture. Callers treat `Unsupported` or
    /// `PermissionDenied(ScreenRecording)` as non-fatal and fall back to one-shot capture.
    fn start_capture_stream(&self, policy: &AccessPolicy) -> DesktopResult<()>;

    /// Stop and tear down the persistent `SCStream` frame cache immediately.
    fn stop_capture_stream(&self) -> DesktopResult<()>;

    /// Probe the latest downsampled luma frame signature + monotonic sequence number from
    /// the persistent `SCStream` frame cache, if active and populated.
    ///
    /// Returns `Ok(None)` when persistent streaming is unavailable or has no cached frame yet.
    fn latest_frame_signature(&self) -> DesktopResult<Option<FrameSignature>>;

    /// Look up the bundle ID and localized application name for `pid`, if running.
    ///
    /// Used for defense-in-depth self-app protection before `open_app`.
    fn app_identity_for_pid(&self, pid: u32) -> DesktopResult<Option<ResolvedAppInfo>>;

    /// Resolve a macOS application by `app_name` and/or `bundle_id` without launching or
    /// activating it so callers can run policy & approval gates before launch.
    fn resolve_app(&self, query: &AppTargetQuery) -> DesktopResult<ResolvedAppInfo>;

    /// Launch or attach to a macOS application identified by `query` (with `policy`
    /// re-checked as defense-in-depth). Defaults to non-activating background mode (`activate = false`).
    fn open_app(
        &self,
        query: &AppTargetQuery,
        policy: &AccessPolicy,
    ) -> DesktopResult<OpenAppOutcome> {
        self.open_app_with_options(query, false, policy)
    }

    /// Launch or attach to a macOS application with explicit foreground activation control.
    fn open_app_with_options(
        &self,
        query: &AppTargetQuery,
        activate: bool,
        policy: &AccessPolicy,
    ) -> DesktopResult<OpenAppOutcome>;

    /// User-initiated non-input helper that brings an approved target application window
    /// (and any attached sheet/dialog) to the front so the user can inspect or answer a
    /// prompt directly (for example from a "Show <App>" button on a pause card).
    ///
    /// Enforces self-PID and sensitive-app policy checks; never sends mouse or keyboard input.
    fn present_window_for_user(
        &self,
        pid: u32,
        window_id: Option<u32>,
        policy: &AccessPolicy,
    ) -> DesktopResult<()> {
        let _ = (pid, window_id, policy);
        Err(crate::DesktopError::Unsupported {
            reason: "present_window_for_user is not supported by this backend".to_string(),
        })
    }
}
