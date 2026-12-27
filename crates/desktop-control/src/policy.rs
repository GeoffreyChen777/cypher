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
                    allowed: blocked_reason.is_none(),
                    blocked_reason,
                }
            }
        }
    }
}
