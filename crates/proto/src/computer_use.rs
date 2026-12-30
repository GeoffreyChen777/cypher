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

/// Device-local default dedicated execution model for Computer Use
/// (`Settings → Computer Use`). Absent (`None`) on [`ComputerUseSettings`]
/// means "Follow chat model" (direct `desktop_*` tools).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseModelChoice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<crate::HarnessId>,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<crate::ReasoningLevel>,
}

impl ComputerUseModelChoice {
    /// Maximum character length of a default model ID.
    pub const MAX_MODEL_ID_CHARS: usize = 256;

    pub fn new(
        harness: Option<crate::HarnessId>,
        model: impl Into<String>,
        reasoning: Option<crate::ReasoningLevel>,
    ) -> Self {
        Self {
            harness,
            model: model.into(),
            reasoning,
        }
    }

    /// Trimmed non-empty model id, if any.
    pub fn trimmed_model(&self) -> Option<&str> {
        let trimmed = self.model.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    }

    /// Validate a host-default Computer Use model selection before persisting.
    pub fn validate(&self) -> Result<(), String> {
        let trimmed = self.model.trim();
        if trimmed.is_empty() {
            return Err("defaultModel.model must not be blank".into());
        }
        if trimmed.chars().count() > Self::MAX_MODEL_ID_CHARS {
            return Err(format!(
                "defaultModel.model exceeds {} characters",
                Self::MAX_MODEL_ID_CHARS
            ));
        }
        if trimmed.chars().any(char::is_control) {
            return Err("defaultModel.model contains invalid control characters".into());
        }
        Ok(())
    }

    /// Return a normalized copy with trimmed model id, or `None` if blank.
    pub fn normalized(&self) -> Option<Self> {
        let trimmed = self.trimmed_model()?;
        Some(Self {
            harness: self.harness,
            model: trimmed.to_string(),
            reasoning: self.reasoning,
        })
    }

    /// Convert to an enabled dedicated [`crate::ChatComputerUseConfig`].
    pub fn to_chat_config(&self) -> crate::ChatComputerUseConfig {
        crate::ChatComputerUseConfig::dedicated(self.harness, self.model.clone(), self.reasoning)
    }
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
    /// Optional host-local default dedicated execution model (`None` = Follow chat model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<ComputerUseModelChoice>,
    /// Device-local default for background-only desktop control (`None` / `Some(false)` = allow
    /// automatic guarded foreground fallback; `Some(true)` = strictly background-only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_only: Option<bool>,
    /// Device-local default for virtual cursor & click-ripple overlay (`None` / `Some(true)` = show
    /// overlay; `Some(false)` = hide overlay while always keeping safety HUD active).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_cursor: Option<bool>,
}

impl Default for ComputerUseSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            blocked_bundle_ids: default_computer_use_blocked_bundle_ids(),
            default_model: None,
            background_only: None,
            show_cursor: None,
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
        if let Some(default_model) = self.default_model.as_ref() {
            default_model.validate()?;
        }
        Ok(())
    }

    /// Return a normalized copy with trimmed, case-insensitively deduplicated
    /// entries, all [`DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS`] guaranteed
    /// present in canonical order, and a normalized `default_model`.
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
            default_model: self
                .default_model
                .as_ref()
                .and_then(ComputerUseModelChoice::normalized),
            background_only: self.background_only,
            show_cursor: self.show_cursor,
        }
    }

    /// Effective background-only default (`false` when unset).
    pub fn effective_background_only(&self) -> bool {
        self.background_only.unwrap_or(false)
    }

    /// Effective virtual cursor overlay default (`true` when unset).
    pub fn effective_show_cursor(&self) -> bool {
        self.show_cursor.unwrap_or(true)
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
    /// Current persisted host-local default dedicated execution model (`None` = Follow chat model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<ComputerUseModelChoice>,
    /// Current persisted host-local background-only default (`None` / `Some(false)` = off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_only: Option<bool>,
    /// Current persisted host-local virtual cursor overlay default (`None` / `Some(true)` = on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_cursor: Option<bool>,
}

impl ComputerUseStatus {
    /// Effective host-local background-only default (`false` when unset).
    pub fn effective_background_only(&self) -> bool {
        self.background_only.unwrap_or(false)
    }

    /// Effective host-local virtual cursor overlay default (`true` when unset).
    pub fn effective_show_cursor(&self) -> bool {
        self.show_cursor.unwrap_or(true)
    }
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
            default_model: Some(ComputerUseModelChoice::new(
                Some(crate::HarnessId::Pi),
                "  openai-codex/gpt-6.1-terra  ",
                Some(crate::ReasoningLevel::Low),
            )),
            background_only: Some(true),
            show_cursor: Some(false),
        };
        assert!(raw.validate().is_ok());
        let normalized = raw.normalized();
        assert!(normalized.enabled);
        assert_eq!(normalized.background_only, Some(true));
        assert_eq!(normalized.show_cursor, Some(false));
        assert_eq!(
            normalized.default_model,
            Some(ComputerUseModelChoice::new(
                Some(crate::HarnessId::Pi),
                "openai-codex/gpt-6.1-terra",
                Some(crate::ReasoningLevel::Low),
            ))
        );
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
            ..Default::default()
        };
        assert!(with_space.validate().is_err());

        let with_slash = ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: vec!["com.bad/id".into()],
            ..Default::default()
        };
        assert!(with_slash.validate().is_err());

        let too_long = ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: vec!["a".repeat(ComputerUseSettings::MAX_BUNDLE_ID_CHARS + 1)],
            ..Default::default()
        };
        assert!(too_long.validate().is_err());

        let too_many = ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: (0..=ComputerUseSettings::MAX_BLOCKED_BUNDLE_IDS)
                .map(|i| format!("com.example.app{i}"))
                .collect(),
            ..Default::default()
        };
        assert!(too_many.validate().is_err());

        let blank_model = ComputerUseSettings {
            enabled: true,
            default_model: Some(ComputerUseModelChoice::new(None, "   ", None)),
            ..Default::default()
        };
        assert!(blank_model.validate().is_err());
        assert_eq!(blank_model.normalized().default_model, None);

        let control_char_model = ComputerUseSettings {
            enabled: true,
            default_model: Some(ComputerUseModelChoice::new(None, "bad\nmodel", None)),
            ..Default::default()
        };
        assert!(control_char_model.validate().is_err());

        let oversized_model = ComputerUseSettings {
            enabled: true,
            default_model: Some(ComputerUseModelChoice::new(
                None,
                "m".repeat(ComputerUseModelChoice::MAX_MODEL_ID_CHARS + 1),
                None,
            )),
            ..Default::default()
        };
        assert!(oversized_model.validate().is_err());
    }

    #[test]
    fn settings_default_model_round_trip_and_legacy_fallback() {
        let base = ComputerUseSettings::default();
        let raw = serde_json::to_string(&base).unwrap();
        assert!(!raw.contains("defaultModel"), "expected omission: {raw}");
        assert!(!raw.contains("backgroundOnly"), "expected omission: {raw}");
        assert!(!raw.contains("showCursor"), "expected omission: {raw}");
        assert!(!base.effective_background_only());
        assert!(base.effective_show_cursor());

        let legacy: ComputerUseSettings =
            serde_json::from_str(r#"{"enabled":true,"blockedBundleIds":["com.example.App"]}"#)
                .unwrap();
        assert!(legacy.enabled);
        assert_eq!(legacy.default_model, None);
        assert_eq!(legacy.background_only, None);
        assert_eq!(legacy.show_cursor, None);
        assert!(!legacy.effective_background_only());
        assert!(legacy.effective_show_cursor());

        let configured = ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: default_computer_use_blocked_bundle_ids(),
            default_model: Some(ComputerUseModelChoice::new(
                Some(crate::HarnessId::Antigravity),
                "gemini-4-flash",
                Some(crate::ReasoningLevel::Minimal),
            )),
            background_only: Some(true),
            show_cursor: Some(false),
        };
        let json = serde_json::to_value(&configured).unwrap();
        assert_eq!(
            json["defaultModel"],
            serde_json::json!({
                "harness": "antigravity",
                "model": "gemini-4-flash",
                "reasoning": "minimal"
            })
        );
        assert_eq!(json["backgroundOnly"], serde_json::json!(true));
        assert_eq!(json["showCursor"], serde_json::json!(false));
        let parsed: ComputerUseSettings = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, configured);
        assert!(parsed.effective_background_only());
        assert!(!parsed.effective_show_cursor());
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
