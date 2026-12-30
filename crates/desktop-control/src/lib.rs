//! `cypher-desktop-control` — macOS 14+ desktop inspection, ScreenCaptureKit screenshots,
//! bounded Accessibility / CGEvent actions, physical `Esc` kill switch, and click-through HUD.
//!
//! Sits in the workspace `foundation` layer with zero workspace crate dependencies.
//! On non-macOS targets, [`NativeDesktopBackend`] compiles as a zero-dependency stub
//! returning [`DesktopError::Unsupported`]. Design contract: `docs/design/computer-use.md`.

pub mod action;
pub mod ax;
pub mod backend;
pub mod error;
pub mod esc;
pub mod mock;
pub mod policy;
pub mod screenshot;
pub mod types;

#[cfg(target_os = "macos")]
mod macos;
pub mod stub;
pub mod system;

#[cfg(target_os = "macos")]
pub use macos::{NativeDesktopBackend, is_google_chrome};
#[cfg(not(target_os = "macos"))]
pub use stub::UnsupportedDesktopBackend as NativeDesktopBackend;
pub use stub::UnsupportedDesktopBackend;

pub use action::{
    ActionOutcome, BatchOutcome, CancellationToken, DesktopAction, HotkeySpec, KeyModifier,
    MAX_AX_MENU_DEPTH, MAX_BATCH_ACTIONS, MAX_WAIT_MS, MouseButton, SYNTHETIC_EVENT_TAG,
    TextInputSegment, UNICODE_CHUNK_UTF16_UNITS, chunk_utf16_for_cgevent, execute_action_batch,
    execute_action_batch_with_wait, split_text_for_cgevent, validate_action, validate_batch,
};
pub use ax::{
    AxInspectOptions, DEFAULT_AX_MAX_DEPTH, DEFAULT_AX_MAX_NODES, INSPECT_UI_OUTLINE_MAX_BYTES,
    MAX_AX_DEPTH, MAX_AX_NODES, MAX_AX_REFS, MAX_AX_TEXT_CHARS, MAX_OUTLINE_NODE_TEXT_CHARS,
    POST_ACTION_OUTLINE_MAX_BYTES, PrunedUiTree, UiNode, UiRefEntry, UiRefTable, UiTreeSnapshot,
    prune_and_cap_tree,
};
pub use backend::DesktopBackend;
pub use error::{DesktopError, DesktopResult, TccPermission};
pub use esc::EscMonitorGuard;
pub use mock::{ActionHook, FrameSignatureHook, MockDesktopBackend, MockDisplay, MockInstalledApp};
pub use policy::{
    AccessPolicy, CHROMIUM_FAMILY_BUNDLE_IDS, DEFAULT_BLOCKED_APP_NAMES,
    DEFAULT_BLOCKED_BUNDLE_IDS, TRANSPARENT_SYSTEM_OVERLAY_APP_NAMES,
    TRANSPARENT_SYSTEM_OVERLAY_BUNDLE_IDS, is_chromium_family_bundle_id,
    is_default_blocked_app_name, is_default_blocked_bundle_id, is_transparent_system_overlay,
    normalize_app_name,
};
pub use screenshot::{
    DEFAULT_JPEG_QUALITY, ImageFormat, MAX_SCREENSHOT_DIMENSION, ScreenshotCoordinateSpace,
    ScreenshotMarker, ScreenshotOutput, ScreenshotRequest, ScreenshotTarget,
    annotate_screenshot_marker,
};
pub use types::{
    AppTargetQuery, BlockedReason, DEFAULT_FRAME_CHANGE_BLOCK_DIFF, DEFAULT_FRAME_CHANGE_MEAN_DIFF,
    DEFAULT_FRAME_STABLE_BLOCK_DIFF, DEFAULT_FRAME_STABLE_MEAN_DIFF, DecisionPrompt, DeliveryRoute,
    DesktopTarget, FRAME_SIGNATURE_GRID_H, FRAME_SIGNATURE_GRID_W, FRAME_SIGNATURE_LEN, FocusMode,
    FrameDiffMetrics, FrameSignature, HitTestResult, HudMode, HudState, OpenAppOutcome,
    OverlayEffect, Point, Rect, ResolvedAppInfo, SpiCapabilities, SurfaceKind, SystemSettingsPane,
    TccPermissionRequestOutcome, TccStatus, UserDecision, WindowInfo, WindowSurface,
};

/// Construct the platform-native [`DesktopBackend`] (macOS Obj-C ARC bridge on macOS,
/// zero-dep `Unsupported` stub on other operating systems).
pub fn native_backend() -> NativeDesktopBackend {
    NativeDesktopBackend::new()
}

/// Run one synchronous platform operation with a pinned approval, never inherited by
/// another worker or retained by asynchronous completion handlers.
pub fn approved_operation<T>(
    cancel: &CancellationToken,
    window: Option<&WindowInfo>,
    launch: Option<&ResolvedAppInfo>,
    op: impl FnOnce() -> DesktopResult<T>,
) -> DesktopResult<T> {
    if cancel.is_cancelled() {
        return Err(DesktopError::Aborted {
            completed_actions: 0,
            reason: "cancelled".into(),
        });
    }
    #[cfg(target_os = "macos")]
    let _scope = macos::OperationScope::enter(
        cancel,
        window
            .map(|w| DesktopTarget::from_window(w, FocusMode::Background))
            .as_ref(),
        launch,
    )?;
    #[cfg(not(target_os = "macos"))]
    let _ = (window, launch);
    op()
}
