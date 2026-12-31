//! Error types for `cypher-desktop-control`.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// macOS TCC privacy permissions required by Computer Use v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TccPermission {
    /// Accessibility (`AXIsProcessTrusted`): AX tree, AX actions, CGEvent input, Esc tap.
    Accessibility,
    /// Screen Recording (`CGPreflightScreenCaptureAccess`): ScreenCaptureKit screenshots.
    ScreenRecording,
}

/// Structured errors returned by [`crate::DesktopBackend`] and helpers.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum DesktopError {
    /// Platform or OS version does not support Computer Use v1 (non-macOS or macOS < 14.0).
    #[error("desktop control is unsupported: {reason}")]
    Unsupported { reason: String },

    /// Required macOS TCC permission has not been granted.
    #[error("macOS {permission:?} permission is required: {detail}")]
    PermissionDenied {
        permission: TccPermission,
        detail: String,
    },

    /// Operation targeted the current Cypher process PID (`AccessPolicy::exclude_pid`).
    #[error("target PID {pid} is blocked (current Cypher process)")]
    SelfBlocked { pid: u32 },

    /// Operation targeted an application on the sensitive-app blocklist.
    #[error("target application '{bundle_id}' is on the sensitive-app blocklist")]
    AppBlocked { bundle_id: String },

    /// Requested window, display, or UI element could not be found.
    #[error("not found: {detail}")]
    NotFound { detail: String },

    /// Caller supplied an invalid parameter, coordinate, hotkey, or batch.
    #[error("invalid argument: {detail}")]
    InvalidArgument { detail: String },

    /// Referenced AX ref ID was never issued in the active or prior snapshots.
    #[error("unknown UI ref '{ref_id}'")]
    UnknownRef { ref_id: String },

    /// Referenced AX ref ID belonged to a superseded or invalidated snapshot.
    #[error("stale UI ref '{ref_id}': {detail}")]
    StaleRef { ref_id: String, detail: String },

    /// Action or batch was cancelled (for example by physical `Esc`).
    #[error("desktop action aborted after {completed_actions} completed action(s): {reason}")]
    Aborted {
        completed_actions: usize,
        reason: String,
    },

    /// Underlying OS / framework failure.
    #[error("desktop platform error: {detail}")]
    Platform { detail: String },
}

/// Result alias for desktop-control operations.
pub type DesktopResult<T> = Result<T, DesktopError>;
