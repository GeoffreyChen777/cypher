//! Computer Use v1 wire types: device settings, status, lock holder summary,
//! and desktop tool RPC replies.
//!
//! `cypher-proto` stays in the `foundation` layer with zero dependency on
//! `cypher-desktop-control`; default blocklist parity with
//! `cypher_desktop_control::DEFAULT_BLOCKED_BUNDLE_IDS` is asserted in
//! `cypher-engine` tests.

use serde::{Deserialize, Serialize};

/// Direct agent-facing Computer Use v1 desktop tools (Mode A and dedicated sub-runner).
pub const COMPUTER_USE_TOOLS: &[&str] = &[
    "desktop_windows",
    "desktop_inspect_ui",
    "desktop_screenshot",
    "desktop_act",
];

/// Delegated Computer Use sub-runner tool exposed to the main session in Mode B.
pub const DESKTOP_RUN_TOOL: &str = "desktop_run";

// Keep the wire acknowledgement distinct from the visible option. Legacy
// clients echo option labels (including from folded/icon-only cards); that
// must never count as confirmation of local system mouse & keyboard input.
// Not an RPC credential.
pub const CU_ALLOW_SESSION_OPTION: &str = "Allow for this session";
pub const CU_ALLOW_SESSION_ACK: &str = "Allow for this session (local confirmation v3)";
pub const CU_BACKGROUND_OPTION: &str = "Background only";
pub const CU_ALLOW_ALL_OPTION: &str = "Allow all non-sensitive apps";
pub const CU_ALLOW_ALL_ACK: &str = "Allow all non-sensitive apps (local confirmation v3)";
pub const CU_DENY_OPTION: &str = "Deny";
pub const CU_SYSTEM_OPTION: &str = "Allow system mouse & keyboard";
pub const CU_SYSTEM_ACK: &str = "Allow system mouse & keyboard (local confirmation v1)";
pub const CU_RESUME_PREFIX: &str = "computer-use-resume-";
pub const CU_CONTINUE_OPTION: &str = "Continue";
pub const CU_CONTINUE_ACK: &str = "Continue (local recheck v1)";
pub const CU_SHOW_APP_PREFIX: &str = "Show ";
pub const CU_STOP_OPTION: &str = "Stop";

/// All Computer Use tool names (direct tools plus delegated `desktop_run`).
pub const ALL_COMPUTER_USE_TOOLS: &[&str] = &[
    "desktop_windows",
    "desktop_inspect_ui",
    "desktop_screenshot",
    "desktop_act",
    DESKTOP_RUN_TOOL,
];

/// Default macOS bundle IDs always blocked by Computer Use v1.
///
/// Mirrors `cypher_desktop_control::DEFAULT_BLOCKED_BUNDLE_IDS`.
pub const DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS: &[&str] = &[
    "com.1password.1password",
    "com.agilebits.onepassword7",
    "com.bitwarden.desktop",
    "com.apple.Passwords",
    "com.apple.keychainaccess",
    "com.apple.SecurityAgent",
    "com.apple.CoreServicesUIAgent",
    "com.apple.UserNotificationCenter",
    "com.apple.usernotifications.UserNotificationsUI",
    "com.apple.LocalAuthentication.UIAgent",
    "com.apple.TCCUIService",
];

/// Default seeded list of blocked bundle IDs for [`ComputerUseSettings`].
pub fn default_computer_use_blocked_bundle_ids() -> Vec<String> {
    DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS
        .iter()
        .map(|id| (*id).to_string())
        .collect()
}

/// Device-local Computer Use v1 settings (`computer-use-settings.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseSettings {
    /// Opt-in master toggle (defaults to `false`).
    #[serde(default)]
    pub enabled: bool,
    /// Sensitive macOS bundle IDs blocked from inspection, capture, focus, and input.
    /// Always seeded with [`DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS`]; defaults
    /// cannot be removed via [`Self::normalized`].
    #[serde(default = "default_computer_use_blocked_bundle_ids")]
    pub blocked_bundle_ids: Vec<String>,
}

impl Default for ComputerUseSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            blocked_bundle_ids: default_computer_use_blocked_bundle_ids(),
        }
    }
}

impl ComputerUseSettings {
    /// Maximum number of bundle IDs permitted in [`Self::blocked_bundle_ids`].
    pub const MAX_BLOCKED_BUNDLE_IDS: usize = 256;
    /// Maximum character length of one bundle ID entry.
    pub const MAX_BUNDLE_ID_CHARS: usize = 256;

    /// Validate user-supplied settings before persisting.
    pub fn validate(&self) -> Result<(), String> {
        if self.blocked_bundle_ids.len() > Self::MAX_BLOCKED_BUNDLE_IDS {
            return Err(format!(
                "blockedBundleIds may contain at most {} entries",
                Self::MAX_BLOCKED_BUNDLE_IDS
            ));
        }
        for raw in &self.blocked_bundle_ids {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.chars().count() > Self::MAX_BUNDLE_ID_CHARS {
                return Err(format!(
                    "blocked bundle ID exceeds {} characters",
                    Self::MAX_BUNDLE_ID_CHARS
                ));
            }
            if trimmed
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '/' || c == '\\')
            {
                return Err(format!("invalid bundle ID '{trimmed}'"));
            }
        }
        Ok(())
    }

    /// Return a normalized copy with trimmed, case-insensitively deduplicated
    /// entries and all [`DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS`] guaranteed
    /// present in canonical order.
    pub fn normalized(&self) -> Self {
        let mut out = default_computer_use_blocked_bundle_ids();
        for raw in &self.blocked_bundle_ids {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !out
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed))
            {
                out.push(trimmed.to_string());
            }
        }
        Self {
            enabled: self.enabled,
            blocked_bundle_ids: out,
        }
    }
}

/// macOS TCC privacy permission state reported by `GetComputerUseStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ComputerUsePermissionState {
    Granted,
    Denied,
    #[default]
    Unsupported,
}

/// Summary of the session currently holding desktop control on this device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseLockHolder {
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_label: Option<String>,
    pub acquired_at_ms: i64,
    pub last_activity_at_ms: i64,
}

/// Platform eligibility, macOS TCC state, and active lock summary for Computer Use v1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseStatus {
    /// True on macOS 14.0+ (Sonoma or newer).
    pub platform_supported: bool,
    /// True when the engine is running inside an active local desktop host (false for headless).
    pub desktop_host_active: bool,
    /// Current persisted `ComputerUseSettings::enabled` value.
    pub enabled: bool,
    /// True when `platform_supported && desktop_host_active && enabled`.
    pub eligible: bool,
    /// macOS Screen Recording TCC status.
    pub screen_recording: ComputerUsePermissionState,
    /// macOS Accessibility TCC status.
    pub accessibility: ComputerUsePermissionState,
    /// True when `eligible` and both TCC permissions are granted.
    pub ready: bool,
    /// Optional human-readable explanation when unavailable or missing permissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Active desktop control lock holder summary, if a session currently holds the lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_lock: Option<ComputerUseLockHolder>,
}

/// macOS System Settings privacy pane targeted by `OpenComputerUseSystemSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerUseSystemSettingsPane {
    Accessibility,
    #[serde(alias = "screenRecording")]
    ScreenRecording,
}

/// Reply returned by `StopDesktopControl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopDesktopControlReply {
    pub stopped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_chat_id: Option<String>,
}

/// Reply returned by `PresentDesktopPauseWindow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresentDesktopPauseWindowReply {
    pub presented: bool,
}

/// Base64-encoded image attachment returned inline by `DesktopTool` (never stored in ChatRoom).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopToolImage {
    pub data: String,
    pub mime_type: String,
}

/// Reply returned by the `DesktopTool` agent RPC (`{ text, images?, isError? }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopToolReply {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<DesktopToolImage>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_error: bool,
}

impl DesktopToolReply {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
            is_error: false,
        }
    }

    pub fn with_image(
        text: impl Into<String>,
        data: impl Into<String>,
        mime_type: impl Into<String>,
    ) -> Self {
        Self {
            text: text.into(),
            images: vec![DesktopToolImage {
                data: data.into(),
                mime_type: mime_type.into(),
            }],
            is_error: false,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
            is_error: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_is_disabled_and_seeded_with_defaults() {
        let defaults = ComputerUseSettings::default();
        assert!(!defaults.enabled);
        assert_eq!(
            defaults.blocked_bundle_ids,
            default_computer_use_blocked_bundle_ids()
        );
        // Deserializing `{}` yields disabled + seeded defaults.
        let from_empty: ComputerUseSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(from_empty, defaults);
    }

    #[test]
    fn settings_normalize_preserves_defaults_and_deduplicates_case_insensitively() {
        let raw = ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: vec![
                "  COM.1PASSWORD.1PASSWORD  ".into(),
                "com.example.SecretApp".into(),
                "".into(),
                "COM.EXAMPLE.SECRETAPP".into(),
            ],
        };
        assert!(raw.validate().is_ok());
        let normalized = raw.normalized();
        assert!(normalized.enabled);
        assert_eq!(
            normalized.blocked_bundle_ids.len(),
            DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS.len() + 1
        );
        for default_id in DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS {
            assert!(
                normalized
                    .blocked_bundle_ids
                    .iter()
                    .any(|id| id == default_id),
                "missing default {default_id}"
            );
        }
        assert_eq!(
            normalized.blocked_bundle_ids.last().map(String::as_str),
            Some("com.example.SecretApp")
        );
    }

    #[test]
    fn settings_validate_rejects_malformed_and_oversized_entries() {
        let with_space = ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: vec!["com.bad id".into()],
        };
        assert!(with_space.validate().is_err());

        let with_slash = ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: vec!["com.bad/id".into()],
        };
        assert!(with_slash.validate().is_err());

        let too_long = ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: vec!["a".repeat(ComputerUseSettings::MAX_BUNDLE_ID_CHARS + 1)],
        };
        assert!(too_long.validate().is_err());

        let too_many = ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: (0..=ComputerUseSettings::MAX_BLOCKED_BUNDLE_IDS)
                .map(|i| format!("com.example.app{i}"))
                .collect(),
        };
        assert!(too_many.validate().is_err());
    }

    #[test]
    fn desktop_tool_reply_omits_empty_images_and_false_error() {
        let plain = serde_json::to_value(DesktopToolReply::ok("ok")).unwrap();
        assert_eq!(plain, serde_json::json!({ "text": "ok" }));

        let err = serde_json::to_value(DesktopToolReply::error("nope")).unwrap();
        assert_eq!(err, serde_json::json!({ "text": "nope", "isError": true }));

        let shot = serde_json::to_value(DesktopToolReply::with_image("meta", "AQID", "image/png"))
            .unwrap();
        assert_eq!(
            shot,
            serde_json::json!({
                "text": "meta",
                "images": [{ "data": "AQID", "mimeType": "image/png" }]
            })
        );
    }

    #[test]
    fn system_settings_pane_accepts_snake_and_camel_case() {
        assert_eq!(
            serde_json::from_str::<ComputerUseSystemSettingsPane>("\"accessibility\"").unwrap(),
            ComputerUseSystemSettingsPane::Accessibility
        );
        assert_eq!(
            serde_json::from_str::<ComputerUseSystemSettingsPane>("\"screen_recording\"").unwrap(),
            ComputerUseSystemSettingsPane::ScreenRecording
        );
        assert_eq!(
            serde_json::from_str::<ComputerUseSystemSettingsPane>("\"screenRecording\"").unwrap(),
            ComputerUseSystemSettingsPane::ScreenRecording
        );
    }
}
