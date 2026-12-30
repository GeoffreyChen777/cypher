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
    "com.apple.CoreServicesUIAgent",
    "com.apple.UserNotificationCenter",
    "com.apple.usernotifications.UserNotificationsUI",
    "com.apple.LocalAuthentication.UIAgent",
    "com.apple.TCCUIService",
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

/// Known macOS elevated-layer (`layer > 0`) system overlay bundle IDs whose full-screen
/// or tall backdrop windows (`alpha == 1.0`) pass clicks through to underlying windows
/// outside their active interactive chrome.
///
/// NEVER includes security/auth UI (`com.apple.SecurityAgent`, `com.apple.CoreServicesUIAgent`),
/// password managers, or normal application windows.
pub const TRANSPARENT_SYSTEM_OVERLAY_BUNDLE_IDS: &[&str] = &[
    "com.apple.notificationcenterui",
    "com.apple.WindowManager",
    "com.apple.controlcenter",
    "com.apple.Spotlight",
    "com.apple.WindowServer",
    "com.apple.dock",
    "com.apple.SystemUIServer",
    "com.apple.wallpaper.agent",
];

/// Display-name fallback for [`TRANSPARENT_SYSTEM_OVERLAY_BUNDLE_IDS`] when a macOS
/// system overlay window has no bundle ID (e.g., `Window Server`).
pub const TRANSPARENT_SYSTEM_OVERLAY_APP_NAMES: &[&str] = &[
    "Window Server",
    "WindowServer",
    "Notification Center",
    "Notification Centre",
    "NotificationCenter",
    "Control Center",
    "Control Centre",
    "ControlCenter",
    "WindowManager",
    "Spotlight",
    "Dock",
    "SystemUIServer",
];

/// Returns true if `(bundle_id, app_name)` identifies a known macOS click-through system
/// overlay surface that may sit above normal app windows at `layer > 0`.
pub fn is_transparent_system_overlay(bundle_id: Option<&str>, app_name: &str) -> bool {
    if let Some(bid) = bundle_id.map(str::trim).filter(|s| !s.is_empty()) {
        if TRANSPARENT_SYSTEM_OVERLAY_BUNDLE_IDS
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(bid))
        {
            return true;
        }
        // When a bundle ID is present and not a known overlay surface, do not match by
        // display name alone so spoofed or security-sensitive apps cannot match.
        return false;
    }
    let normalized = normalize_app_name(app_name);
    if normalized.is_empty() {
        return false;
    }
    TRANSPARENT_SYSTEM_OVERLAY_APP_NAMES
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(normalized))
}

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

/// Known Chromium / Electron macOS bundle IDs whose `acceptsFirstMouse: NO` windows may drop
/// background coordinate clicks and require the HID-idle guarded brief bring-forward fallback.
pub const CHROMIUM_FAMILY_BUNDLE_IDS: &[&str] = &[
    "com.google.Chrome",
    "com.google.Chrome.canary",
    "com.google.Chrome.beta",
    "com.google.Chrome.dev",
    "org.chromium.Chromium",
    "com.brave.Browser",
    "com.brave.Browser.beta",
    "com.brave.Browser.nightly",
    "com.microsoft.edgemac",
    "com.microsoft.edgemac.Beta",
    "com.microsoft.edgemac.Dev",
    "company.thebrowser.Browser",
    "company.thebrowser.dia",
    "com.vivaldi.Vivaldi",
    "com.operasoftware.Opera",
    "com.github.Electron",
    "com.hnc.Discord",
    "com.tinyspeck.slackmacgap",
    "com.microsoft.VSCode",
    "com.microsoft.VSCodeInsiders",
    "com.todesktop.230313mzl4w4u92",
    "notion.id",
    "com.linear",
    "md.obsidian",
    "com.figma.Desktop",
    "com.spotify.client",
];

/// Returns true if `bundle_id` identifies a known Chromium or Electron application.
pub fn is_chromium_family_bundle_id(bundle_id: Option<&str>) -> bool {
    let Some(raw) = bundle_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if CHROMIUM_FAMILY_BUNDLE_IDS
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(raw))
    {
        return true;
    }
    let lower = raw.to_ascii_lowercase();
    lower.contains(".chromium") || lower.contains(".electron")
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

    /// Whether an elevated-layer (`layer > 0`) candidate window at a hit-test point
    /// should be skipped as a click-through macOS system overlay.
    ///
    /// Fail-safe guarantees:
    /// - NEVER skips windows owned by `self.exclude_pid` or any blocked app (`SecurityAgent`,
    ///   password managers, etc.);
    /// - NEVER skips normal windows (`layer <= 0`) or non-overlay apps (`CoreServicesUIAgent`,
    ///   normal apps);
    /// - Requires positive macOS Accessibility hit-test confirmation (`ax_pid > 0` and
    ///   `ax_pid != window.pid`) that the click actually passes through to a different process
    ///   underneath. When clicking a real notification banner or Control Center control,
    ///   `ax_pid == window.pid` so the overlay is NOT skipped.
    pub fn should_skip_transparent_overlay(
        &self,
        window: &WindowInfo,
        ax_pid: Option<u32>,
    ) -> bool {
        if self.is_self_pid(window.pid)
            || self.is_blocked_bundle_id(window.bundle_id.as_deref())
            || self.is_blocked_app_name(Some(&window.app_name))
        {
            return false;
        }
        if window.layer <= 0 {
            return false;
        }
        if !is_transparent_system_overlay(window.bundle_id.as_deref(), &window.app_name) {
            return false;
        }
        matches!(ax_pid, Some(pid) if pid > 0 && pid != window.pid)
    }

    /// Resolve the effective hit-test window from front-to-back overlapping `candidates`
    /// using optional macOS Accessibility `ax_pid` confirmation to skip click-through
    /// system overlay surfaces while preserving all self/blocklist/real-banner hits.
    pub fn classify_hit_candidates(
        &self,
        point: Point,
        candidates: &[WindowInfo],
        ax_pid: Option<u32>,
    ) -> HitTestResult {
        let ax_pid = ax_pid.filter(|&pid| {
            candidates.last().is_some_and(|under| {
                (0..=10).contains(&under.layer)
                    && under.pid == pid
                    && !self.is_self_pid(under.pid)
                    && !self.is_blocked_bundle_id(under.bundle_id.as_deref())
            })
        });
        let resolved = candidates
            .iter()
            .find(|win| !self.should_skip_transparent_overlay(win, ax_pid));
        self.classify_hit(point, resolved)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Rect;

    fn win(
        window_id: u32,
        pid: u32,
        app_name: &str,
        bundle_id: Option<&str>,
        layer: i32,
    ) -> WindowInfo {
        WindowInfo {
            surface: None,
            window_id,
            pid,
            app_name: app_name.into(),
            bundle_id: bundle_id.map(str::to_string),
            title: String::new(),
            bounds: Rect::new(0.0, 0.0, 1_920.0, 1_080.0),
            display_id: 1,
            backing_scale: 2.0,
            is_on_screen: true,
            is_focused: false,
            layer,
        }
    }

    #[test]
    fn elevated_dock_requires_confirmation_of_the_actual_underlying_candidate() {
        let policy = AccessPolicy::with_exclude_pid(9_999);
        let windows = [
            win(10, 410, "Dock", Some("com.apple.dock"), 20),
            win(11, 505, "Fixture", Some("test.fixture"), 0),
        ];
        let resolve = |ax| {
            policy
                .classify_hit_candidates(Point::new(1.0, 1.0), &windows, ax)
                .window_id
        };
        assert_eq!(resolve(Some(505)), Some(11));
        for ax in [None, Some(0), Some(410), Some(506), Some(9_999)] {
            assert_eq!(resolve(ax), Some(10));
        }
    }

    #[test]
    fn skips_transparent_notification_center_overlay_when_ax_confirms_underlying_app() {
        let policy = AccessPolicy::with_exclude_pid(9_999);
        let nc = win(
            28,
            500,
            "Notification Centre",
            Some("com.apple.notificationcenterui"),
            25,
        );
        let notes = win(101, 800, "Notes", Some("com.apple.Notes"), 0);
        let pt = Point::new(1_569.0, 432.0);

        // AX reports Notes (800) underneath -> Notification Center overlay is skipped!
        let hit = policy.classify_hit_candidates(pt, &[nc.clone(), notes.clone()], Some(800));
        assert!(hit.allowed);
        assert_eq!(hit.window_id, Some(101));
        assert_eq!(hit.pid, Some(800));
        assert_eq!(hit.bundle_id.as_deref(), Some("com.apple.Notes"));

        // Clicking an actual notification banner: AX reports Notification Center (500) -> NOT skipped!
        let banner_hit =
            policy.classify_hit_candidates(pt, &[nc.clone(), notes.clone()], Some(500));
        assert!(banner_hit.allowed);
        assert_eq!(banner_hit.window_id, Some(28));
        assert_eq!(
            banner_hit.bundle_id.as_deref(),
            Some("com.apple.notificationcenterui")
        );

        // When Accessibility is unavailable (ax_pid = None or Some(0)) -> fail safe, do NOT skip!
        let no_ax_hit = policy.classify_hit_candidates(pt, &[nc.clone(), notes.clone()], None);
        assert_eq!(no_ax_hit.window_id, Some(28));
        let zero_ax_hit = policy.classify_hit_candidates(pt, &[nc, notes], Some(0));
        assert_eq!(zero_ax_hit.window_id, Some(28));
    }

    #[test]
    fn skips_stacked_system_overlays_including_window_server_without_bundle_id() {
        let policy = AccessPolicy::with_exclude_pid(9_999);
        let wm = win(
            10,
            410,
            "WindowManager",
            Some("com.apple.WindowManager"),
            100,
        );
        let ws = win(11, 411, "Window Server", None, 25);
        let cc = win(
            12,
            412,
            "Control Center",
            Some("com.apple.controlcenter"),
            24,
        );
        let spot = win(13, 413, "Spotlight", Some("com.apple.Spotlight"), 23);
        let safari = win(200, 810, "Safari", Some("com.apple.Safari"), 0);
        let pt = Point::new(800.0, 400.0);

        let hit = policy.classify_hit_candidates(pt, &[wm, ws, cc, spot, safari], Some(810));
        assert!(hit.allowed);
        assert_eq!(hit.window_id, Some(200));
        assert_eq!(hit.bundle_id.as_deref(), Some("com.apple.Safari"));
    }

    #[test]
    fn never_skips_security_agent_core_services_self_pid_or_normal_windows() {
        let policy = AccessPolicy::with_exclude_pid(4_242);
        let notes = win(101, 800, "Notes", Some("com.apple.Notes"), 0);
        let pt = Point::new(500.0, 500.0);

        // SecurityAgent on elevated layer is ALWAYS blocked, never skipped even if ax_pid differs.
        let sec = win(
            900,
            900,
            "SecurityAgent",
            Some("com.apple.SecurityAgent"),
            1000,
        );
        let sec_hit = policy.classify_hit_candidates(pt, &[sec, notes.clone()], Some(800));
        assert!(!sec_hit.allowed);
        assert_eq!(
            sec_hit.blocked_reason,
            Some(BlockedReason::BlockedApp {
                bundle_id: "com.apple.SecurityAgent".into()
            })
        );

        // CoreServicesUIAgent is NEVER skipped.
        let csui = win(
            901,
            901,
            "CoreServicesUIAgent",
            Some("com.apple.CoreServicesUIAgent"),
            100,
        );
        let csui_hit = policy.classify_hit_candidates(pt, &[csui, notes.clone()], Some(800));
        assert_eq!(csui_hit.window_id, Some(901));

        // Self PID on elevated layer (even with spoofed overlay bundle ID) is NEVER skipped.
        let self_win = win(
            902,
            4_242,
            "Notification Centre",
            Some("com.apple.notificationcenterui"),
            25,
        );
        let self_hit = policy.classify_hit_candidates(pt, &[self_win, notes.clone()], Some(800));
        assert!(!self_hit.allowed);
        assert_eq!(
            self_hit.blocked_reason,
            Some(BlockedReason::SelfPid { pid: 4_242 })
        );

        // Normal layer == 0 window is NEVER skipped even if bundle matches an overlay name.
        let layer0_nc = win(
            903,
            500,
            "Notification Centre",
            Some("com.apple.notificationcenterui"),
            0,
        );
        let l0_hit = policy.classify_hit_candidates(pt, &[layer0_nc, notes.clone()], Some(800));
        assert_eq!(l0_hit.window_id, Some(903));

        // Normal app floating palette at layer > 0 is NEVER skipped.
        let floating_safari = win(904, 810, "Safari", Some("com.apple.Safari"), 3);
        let float_hit = policy.classify_hit_candidates(pt, &[floating_safari, notes], Some(800));
        assert_eq!(float_hit.window_id, Some(904));
    }

    #[test]
    fn skips_transparent_notification_center_overlay_over_layer3_sheet_and_guards_sensitive_under()
    {
        let policy = AccessPolicy::with_exclude_pid(9_999);
        let nc = win(
            28,
            500,
            "Notification Centre",
            Some("com.apple.notificationcenterui"),
            25,
        );
        let third_party_sheet = win(301, 700, "Weather", Some("com.example.ThirdParty"), 3);
        let pt = Point::new(600.0, 400.0);

        // AX confirms layer-3 sheet underneath transparent Notification Center -> overlay skipped!
        let hit = policy.classify_hit_candidates(
            pt,
            &[nc.clone(), third_party_sheet.clone()],
            Some(700),
        );
        assert!(hit.allowed);
        assert_eq!(hit.window_id, Some(301));
        assert_eq!(hit.pid, Some(700));
        assert_eq!(hit.bundle_id.as_deref(), Some("com.example.ThirdParty"));

        // Missing or mismatched ax_pid does NOT skip the overlay.
        for bad_ax in [None, Some(0), Some(500), Some(701)] {
            let unconfirmed = policy.classify_hit_candidates(
                pt,
                &[nc.clone(), third_party_sheet.clone()],
                bad_ax,
            );
            assert_eq!(unconfirmed.window_id, Some(28), "ax={bad_ax:?}");
        }

        // Layer > 10 under window is NOT eligible for overlay passthrough.
        let elevated_under = win(302, 700, "Weather", Some("com.example.ThirdParty"), 11);
        let high_hit =
            policy.classify_hit_candidates(pt, &[nc.clone(), elevated_under], Some(700));
        assert_eq!(high_hit.window_id, Some(28));

        // Self-PID or blocked bundle at layer 3 NEVER receives overlay passthrough confirmation.
        let self_sheet = win(303, 9_999, "Cypher", Some("app.letscypher.desktop"), 3);
        let self_hit = policy.classify_hit_candidates(pt, &[nc.clone(), self_sheet], Some(9_999));
        assert_eq!(self_hit.window_id, Some(28));

        let blocked_sheet = win(304, 777, "1Password", Some("com.1password.1password"), 3);
        let blocked_hit = policy.classify_hit_candidates(pt, &[nc, blocked_sheet], Some(777));
        assert_eq!(blocked_hit.window_id, Some(28));
    }
}
