//! Platform-abstracted desktop control backend trait.

use std::sync::Arc;

use crate::action::{ActionOutcome, CancellationToken, DesktopAction};
use crate::ax::{AxInspectOptions, UiRefTable, UiTreeSnapshot};
use crate::error::DesktopResult;
use crate::esc::EscMonitorGuard;
use crate::policy::AccessPolicy;
use crate::screenshot::{ScreenshotOutput, ScreenshotRequest};
use crate::types::{
    AppTargetQuery, FrameSignature, HitTestResult, HudState, OpenAppOutcome, OverlayEffect,
    ResolvedAppInfo, SystemSettingsPane, TccStatus, WindowInfo,
};

/// Platform backend implementing macOS Computer Use primitives (or a mock / stub).
pub trait DesktopBackend: Send + Sync {
    /// Query macOS Accessibility and Screen Recording TCC permissions without prompting.
    fn tcc_status(&self) -> DesktopResult<TccStatus>;

    /// Open a macOS System Settings privacy pane.
    fn open_system_settings(&self, pane: SystemSettingsPane) -> DesktopResult<()>;

    /// List visible windows in front-to-back Z-order, excluding self PID and blocked apps.
    fn list_windows(&self, policy: &AccessPolicy) -> DesktopResult<Vec<WindowInfo>>;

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

    /// Launch or activate a macOS application identified by `query` (with `policy`
    /// re-checked as defense-in-depth).
    fn open_app(
        &self,
        query: &AppTargetQuery,
        policy: &AccessPolicy,
    ) -> DesktopResult<OpenAppOutcome>;
}
