//! Hard PID self-block and sensitive-app blocklist policy.

use serde::{Deserialize, Serialize};

use crate::error::{DesktopError, DesktopResult};
use crate::types::{BlockedReason, HitTestResult, Point, WindowInfo};

/// Default macOS bundle IDs blocked from inspection, capture, focus, and input.
///
/// Covers 1Password (v7 & v8), Bitwarden, Apple Passwords, Keychain Access,
/// and macOS SecurityAgent authentication prompts.
pub const DEFAULT_BLOCKED_BUNDLE_IDS: &[&str] = &[
    "com.1password.1password",
    "com.agilebits.onepassword7",
    "com.bitwarden.desktop",
    "com.apple.Passwords",
    "com.apple.keychainaccess",
    "com.apple.SecurityAgent",
];

/// Default sensitive application display names blocked from `open_app` even when
/// requested by name alone (before or without bundle resolution).
pub const DEFAULT_BLOCKED_APP_NAMES: &[&str] = &[
    "1Password",
    "1Password 7",
    "1Password 8",
    "1Password for Mac",
    "Bitwarden",
    "Passwords",
    "Keychain Access",
    "SecurityAgent",
];

/// Strip whitespace and an optional trailing `.app` suffix for normalized app-name matching.
pub fn normalize_app_name(app_name: &str) -> &str {
    let trimmed = app_name.trim();
    if let Some(stem) = trimmed
        .strip_suffix(".app")
        .or_else(|| trimmed.strip_suffix(".APP"))
        .or_else(|| {
            trimmed.len().checked_sub(4).and_then(|idx| {
                let tail = trimmed.get(idx..)?;
                if tail.eq_ignore_ascii_case(".app") {
                    trimmed.get(..idx)
                } else {
                    None
                }
            })
        })
    {
        stem.trim()
    } else {
        trimmed
    }
}

/// Returns true if `bundle_id` matches [`DEFAULT_BLOCKED_BUNDLE_IDS`] (case-insensitively).
pub fn is_default_blocked_bundle_id(bundle_id: &str) -> bool {
    let trimmed = bundle_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    DEFAULT_BLOCKED_BUNDLE_IDS
        .iter()
        .any(|blocked| blocked.eq_ignore_ascii_case(trimmed))
}

/// Returns true if `app_name` matches [`DEFAULT_BLOCKED_APP_NAMES`] (case-insensitively,
/// ignoring an optional `.app` suffix).
pub fn is_default_blocked_app_name(app_name: &str) -> bool {
    let normalized = normalize_app_name(app_name);
    if normalized.is_empty() {
        return false;
    }
    DEFAULT_BLOCKED_APP_NAMES
        .iter()
        .any(|blocked| blocked.eq_ignore_ascii_case(normalized))
}

/// Isolation policy enforced across every desktop-control operation.
///
/// Always blocks `exclude_pid` (defaults to `std::process::id()`) and
/// [`DEFAULT_BLOCKED_BUNDLE_IDS`], plus any caller-supplied additional bundle IDs.
/// Self-blocking matches strictly on PID so a separate dev `Cypher.app` instance
/// with a distinct PID can still be inspected and automated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessPolicy {
    exclude_pid: u32,
    extra_blocked_bundle_ids: Vec<String>,
}

impl Default for AccessPolicy {
    fn default() -> Self {
        Self::current_process()
    }
}

impl AccessPolicy {
    /// Policy excluding the current process PID (`std::process::id()`) and all default blocked apps.
    pub fn current_process() -> Self {
        Self {
            exclude_pid: std::process::id(),
            extra_blocked_bundle_ids: Vec::new(),
        }
    }

    /// Policy excluding an explicit PID (useful for tests or explicit host binding).
    pub fn with_exclude_pid(exclude_pid: u32) -> Self {
        Self {
            exclude_pid,
            extra_blocked_bundle_ids: Vec::new(),
        }
    }

    /// Append additional sensitive bundle IDs to block alongside [`DEFAULT_BLOCKED_BUNDLE_IDS`].
    pub fn with_extra_blocked_bundle_ids<I, S>(mut self, bundle_ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for raw in bundle_ids {
            let trimmed = raw.into().trim().to_string();
            if trimmed.is_empty() {
                continue;
            }
            if !self.is_blocked_bundle_id(Some(&trimmed)) {
                self.extra_blocked_bundle_ids.push(trimmed);
            }
        }
        self
    }

    /// The PID excluded by the hard self-block.
    pub const fn exclude_pid(&self) -> u32 {
        self.exclude_pid
    }

    /// All effective blocked bundle IDs (defaults + configured extras).
    pub fn all_blocked_bundle_ids(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::with_capacity(
            DEFAULT_BLOCKED_BUNDLE_IDS.len() + self.extra_blocked_bundle_ids.len(),
        );
        out.extend_from_slice(DEFAULT_BLOCKED_BUNDLE_IDS);
        for extra in &self.extra_blocked_bundle_ids {
            out.push(extra.as_str());
        }
        out
    }

    /// True if `pid` matches the excluded current-process PID.
    pub const fn is_self_pid(&self, pid: u32) -> bool {
        pid == self.exclude_pid
    }

    /// True if `bundle_id` matches either [`DEFAULT_BLOCKED_BUNDLE_IDS`] or an extra blocked entry.
    pub fn is_blocked_bundle_id(&self, bundle_id: Option<&str>) -> bool {
        let Some(raw) = bundle_id else {
            return false;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        if is_default_blocked_bundle_id(trimmed) {
            return true;
        }
        self.extra_blocked_bundle_ids
            .iter()
            .any(|blocked| blocked.eq_ignore_ascii_case(trimmed))
    }

    /// True if `app_name` matches [`DEFAULT_BLOCKED_APP_NAMES`] or matches the trailing
    /// component of any blocked bundle ID (e.g. `"MyVault"` vs `"com.example.MyVault"`).
    pub fn is_blocked_app_name(&self, app_name: Option<&str>) -> bool {
        let Some(raw) = app_name else {
            return false;
        };
        let normalized = normalize_app_name(raw);
        if normalized.is_empty() {
            return false;
        }
        if is_default_blocked_app_name(normalized) {
            return true;
        }
        // Also check if caller passed a full bundle ID in the appName field.
        if self.is_blocked_bundle_id(Some(normalized)) {
            return true;
        }
        false
    }

    /// Validate a `(pid, app_name, bundle_id)` application target against self-block
    /// and sensitive-app bundle/name blocklists (used by `open_app` defense-in-depth).
    pub fn check_app_target(
        &self,
        pid: Option<u32>,
        app_name: Option<&str>,
        bundle_id: Option<&str>,
    ) -> DesktopResult<()> {
        if let Some(p) = pid
            && self.is_self_pid(p)
        {
            return Err(DesktopError::SelfBlocked { pid: p });
        }
        if let Some(id) = bundle_id
            && self.is_blocked_bundle_id(Some(id))
        {
            return Err(DesktopError::AppBlocked {
                bundle_id: id.trim().to_string(),
            });
        }
        if let Some(name) = app_name
            && self.is_blocked_app_name(Some(name))
        {
            return Err(DesktopError::AppBlocked {
                bundle_id: normalize_app_name(name).to_string(),
            });
        }
        Ok(())
    }

    /// Validate a `(pid, bundle_id)` target against self-block and sensitive-app rules.
    pub fn check_target(&self, pid: u32, bundle_id: Option<&str>) -> DesktopResult<()> {
        if self.is_self_pid(pid) {
            return Err(DesktopError::SelfBlocked { pid });
        }
        if let Some(id) = bundle_id
            && self.is_blocked_bundle_id(Some(id))
        {
            return Err(DesktopError::AppBlocked {
                bundle_id: id.trim().to_string(),
            });
        }
        Ok(())
    }

    /// Validate a [`WindowInfo`] target against self-block and sensitive-app rules.
    pub fn check_window(&self, window: &WindowInfo) -> DesktopResult<()> {
        self.check_target(window.pid, window.bundle_id.as_deref())
    }

    /// Filter out all windows matching self PID or blocked bundle IDs.
    pub fn filter_windows(&self, windows: Vec<WindowInfo>) -> Vec<WindowInfo> {
        windows
            .into_iter()
            .filter(|w| self.check_window(w).is_ok())
            .collect()
    }

    /// Classify the top-most window at `point` into a [`HitTestResult`].
    pub fn classify_hit(&self, point: Point, top_window: Option<&WindowInfo>) -> HitTestResult {
        match top_window {
            None => HitTestResult {
                point,
                window_id: None,
                pid: None,
                bundle_id: None,
                app_name: None,
                window_title: None,
                allowed: true,
                blocked_reason: None,
            },
            Some(win) => {
                let blocked_reason = if self.is_self_pid(win.pid) {
                    Some(BlockedReason::SelfPid { pid: win.pid })
                } else if self.is_blocked_bundle_id(win.bundle_id.as_deref()) {
                    Some(BlockedReason::BlockedApp {
                        bundle_id: win.bundle_id.clone().unwrap_or_default(),
                    })
                } else {
                    None
                };
                HitTestResult {
                    point,
                    window_id: Some(win.window_id),
                    pid: Some(win.pid),
                    bundle_id: win.bundle_id.clone(),
                    app_name: Some(win.app_name.clone()),
                    window_title: (!win.title.trim().is_empty()).then(|| win.title.clone()),
                    allowed: blocked_reason.is_none(),
                    blocked_reason,
                }
            }
        }
    }
}
