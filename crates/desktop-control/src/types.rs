//! Shared geometry, TCC, window, hit-test, and HUD data structures.

use serde::{Deserialize, Serialize};

/// A point in global logical screen coordinates (CoreGraphics top-left origin, +Y down).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// A rectangle in global logical screen points (top-left origin, +Y down).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// True when all coordinates are finite and both dimensions are strictly positive.
    pub fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }

    pub fn max_x(self) -> f64 {
        self.x + self.width
    }

    pub fn max_y(self) -> f64 {
        self.y + self.height
    }

    pub fn center(self) -> Point {
        Point::new(self.x + self.width * 0.5, self.y + self.height * 0.5)
    }

    /// Half-open point containment `[x, x + width) x [y, y + height)`.
    pub fn contains_point(self, point: Point) -> bool {
        self.is_valid()
            && point.is_finite()
            && point.x >= self.x
            && point.x < self.max_x()
            && point.y >= self.y
            && point.y < self.max_y()
    }

    /// Returns the non-empty intersection of two valid rectangles, or `None`.
    pub fn intersect(self, other: Rect) -> Option<Rect> {
        if !self.is_valid() || !other.is_valid() {
            return None;
        }
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.max_x().min(other.max_x());
        let y2 = self.max_y().min(other.max_y());
        let w = x2 - x1;
        let h = y2 - y1;
        if w > 0.0 && h > 0.0 {
            Some(Rect::new(x1, y1, w, h))
        } else {
            None
        }
    }
}

/// Snapshot of macOS TCC grants and OS version eligibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TccStatus {
    pub accessibility: bool,
    pub screen_recording: bool,
    pub macos_supported: bool,
}

impl TccStatus {
    /// True when the OS is macOS 14+ and both required TCC permissions are granted.
    pub const fn all_granted(self) -> bool {
        self.macos_supported && self.accessibility && self.screen_recording
    }
}

/// Result of triggering a native macOS TCC permission request without directly
/// opening System Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TccPermissionRequestOutcome {
    /// The permission is already granted (or became granted immediately).
    Granted,
    /// macOS presented a native authorization prompt to the user.
    PromptShown,
    /// macOS did not show a native prompt (for example, Screen Recording after
    /// prior denial or binary re-signing); the UI should ask the user to confirm
    /// before opening System Settings.
    NeedsSystemSettings,
}

/// macOS System Settings privacy panes relevant to Computer Use v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemSettingsPane {
    Accessibility,
    ScreenRecording,
}

impl SystemSettingsPane {
    /// System Settings deep-link URL on macOS.
    pub const fn url(self) -> &'static str {
        match self {
            Self::Accessibility => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            }
            Self::ScreenRecording => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
        }
    }
}

/// Redacted, bounded prompt summary extracted from a genuine user-decision surface
/// (never contains passwords, raw text-field values, or foreign-process AX content).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionPrompt {
    /// Sanitized single-line prompt title / heading (capped to 80 chars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Sanitized button labels visible on the prompt (capped to 5 buttons, 40 chars each).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<String>,
    /// Compact one-line summary for UI pause cards, e.g. `"Notifications (Not Now / Enable Notifications)"`.
    pub summary: String,
}

impl DecisionPrompt {
    /// Sanitize a single prompt text fragment by collapsing whitespace, stripping control
    /// characters, and capping to `max_chars` Unicode scalar values.
    pub fn sanitize_fragment(raw: &str, max_chars: usize) -> Option<String> {
        if max_chars == 0 {
            return None;
        }
        let mut out = String::new();
        let mut count = 0usize;
        let mut last_space = true;
        let mut truncated = false;
        for ch in raw.chars() {
            if ch.is_whitespace() || ch.is_control() {
                if !last_space && count < max_chars {
                    out.push(' ');
                    count += 1;
                    last_space = true;
                }
                continue;
            }
            if count >= max_chars {
                truncated = true;
                break;
            }
            out.push(ch);
            count += 1;
            last_space = false;
        }
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return None;
        }
        if truncated && max_chars > 1 {
            let mut s: String = trimmed.chars().take(max_chars - 1).collect();
            let trimmed_len = s.trim_end().len();
            s.truncate(trimmed_len);
            s.push('…');
            Some(s)
        } else {
            Some(trimmed.to_string())
        }
    }

    /// Build a sanitized, bounded [`DecisionPrompt`] from decision category, optional title,
    /// and button labels.
    pub fn from_parts(
        decision: UserDecision,
        raw_title: Option<&str>,
        raw_buttons: &[&str],
    ) -> Self {
        let title = raw_title.and_then(|t| Self::sanitize_fragment(t, 80));
        let mut buttons: Vec<String> = Vec::new();
        for b in raw_buttons {
            if buttons.len() >= 5 {
                break;
            }
            if let Some(clean) = Self::sanitize_fragment(b, 40)
                && !buttons.iter().any(|e| e.eq_ignore_ascii_case(&clean))
            {
                buttons.push(clean);
            }
        }
        let fallback = match decision {
            UserDecision::Notifications => "Notifications",
            UserDecision::Location => "Location",
            UserDecision::Sensitive => "Privacy / Authentication",
            UserDecision::System => "macOS System Prompt",
            UserDecision::Uncertain => "User Decision",
        };
        let heading = title.as_deref().unwrap_or(fallback);
        let raw_summary = if buttons.is_empty() {
            heading.to_string()
        } else {
            format!("{heading} ({})", buttons.join(" / "))
        };
        let summary =
            Self::sanitize_fragment(&raw_summary, 160).unwrap_or_else(|| fallback.to_string());
        Self {
            title,
            buttons,
            summary,
        }
    }
}

/// Only resolved *after* app consent. The serials are process-local AX
/// identities, not capabilities supplied by a caller or persisted metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowSurface {
    pub root_id: u32,
    pub window_id: u32,
    pub kind: SurfaceKind,
    pub blocking: bool,
    pub focused_id: u32,
    pub decision: Option<UserDecision>,
    /// Redacted/sanitized prompt summary when `decision` is `Some(_)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_prompt: Option<DecisionPrompt>,
    #[serde(skip_serializing)]
    pub epoch: u64,
    #[serde(skip_serializing)]
    pub stamp: u64,
    #[serde(skip_serializing)]
    pub root_stamp: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceKind {
    Window,
    Sheet,
    Dialog,
    Popover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserDecision {
    Notifications,
    Location,
    Sensitive,
    System,
    Uncertain,
}

/// Metadata for a visible desktop window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<WindowSurface>,
    pub window_id: u32,
    pub pid: u32,
    pub app_name: String,
    pub bundle_id: Option<String>,
    pub title: String,
    pub bounds: Rect,
    pub display_id: u32,
    pub backing_scale: f64,
    pub is_on_screen: bool,
    pub is_focused: bool,
    pub layer: i32,
}

/// Why a hit-test or target check rejected a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BlockedReason {
    SelfPid { pid: u32 },
    BlockedApp { bundle_id: String },
}

/// Result of a pre-click top-window hit-test at global logical screen coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HitTestResult {
    pub point: Point,
    pub window_id: Option<u32>,
    pub pid: Option<u32>,
    pub bundle_id: Option<String>,
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    pub allowed: bool,
    pub blocked_reason: Option<BlockedReason>,
}

/// Semantic mode of the click-through desktop control HUD pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum HudMode {
    /// Operating in the background without taking over the user's cursor/keyboard.
    #[default]
    Background = 0,
    /// Actively taking over system mouse & keyboard input.
    SystemInput = 1,
    /// Paused or waiting for user approval or action in the target app.
    Waiting = 2,
}

/// Content displayed in the click-through floating HUD (visible over Screen Sharing,
/// excluded from Cypher's own screenshots via `SCContentFilter` PID filtering).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudState {
    pub session_label: String,
    pub status: String,
    pub detail: Option<String>,
    #[serde(default)]
    pub mode: HudMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_app: Option<String>,
}

impl HudState {
    pub fn new(session_label: impl Into<String>, status: impl Into<String>) -> Self {
        Self {
            session_label: session_label.into(),
            status: status.into(),
            detail: None,
            mode: HudMode::Background,
            target_app: None,
        }
    }

    pub fn action(
        session_label: impl Into<String>,
        mode: HudMode,
        status: impl Into<String>,
        target_app: Option<String>,
    ) -> Self {
        Self {
            session_label: session_label.into(),
            status: status.into(),
            detail: None,
            mode,
            target_app: target_app
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn with_mode(mut self, mode: HudMode) -> Self {
        self.mode = mode;
        self
    }

    pub fn with_target_app(mut self, app: impl Into<String>) -> Self {
        let trimmed = app.into().trim().to_owned();
        self.target_app = (!trimmed.is_empty()).then_some(trimmed);
        self
    }
}

/// Visual feedback rendered in the click-through virtual cursor / action overlay
/// while desktop control is active.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OverlayEffect {
    /// Smoothly animate the virtual cursor pointer to global logical point `(x, y)`.
    CursorMove { x: f64, y: f64 },
    /// Smoothly animate the virtual cursor to `(x, y)` and trigger a brief click ripple ring.
    Click {
        x: f64,
        y: f64,
        #[serde(default = "default_overlay_clicks")]
        clicks: u32,
    },
    /// Animate the virtual cursor along a drag path from `(from_x, from_y)` to `(to_x, to_y)`.
    Drag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        duration_ms: u64,
    },
    /// Animate the virtual cursor to `(x, y)` with a subtle scroll pulse.
    Scroll {
        x: f64,
        y: f64,
        delta_x: i32,
        delta_y: i32,
    },
    /// Briefly highlight an Accessibility target rectangle in global logical points.
    HighlightRect { bounds: Rect },
}

const fn default_overlay_clicks() -> u32 {
    1
}

/// Coarse horizontal grid resolution for lightweight persistent-stream frame signatures.
pub const FRAME_SIGNATURE_GRID_W: usize = 32;
/// Coarse vertical grid resolution for lightweight persistent-stream frame signatures.
pub const FRAME_SIGNATURE_GRID_H: usize = 18;
/// Total cell count (`32 * 18 = 576`) in a standard [`FrameSignature`].
pub const FRAME_SIGNATURE_LEN: usize = FRAME_SIGNATURE_GRID_W * FRAME_SIGNATURE_GRID_H;
/// Default global mean absolute luma difference indicating visible UI change.
pub const DEFAULT_FRAME_CHANGE_MEAN_DIFF: f64 = 1.5;
/// Default single-cell peak luma difference indicating localized UI change (above caret blink).
pub const DEFAULT_FRAME_CHANGE_BLOCK_DIFF: u8 = 12;
/// Default global mean absolute luma threshold below which frames are considered visually stable.
pub const DEFAULT_FRAME_STABLE_MEAN_DIFF: f64 = 1.0;
/// Default single-cell peak luma threshold below which frames are considered visually stable.
pub const DEFAULT_FRAME_STABLE_BLOCK_DIFF: u8 = 10;

/// Quantitative comparison between two [`FrameSignature`] snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameDiffMetrics {
    pub mean_abs_diff: f64,
    pub max_block_diff: u8,
    pub changed_blocks: usize,
    pub dimension_mismatch: bool,
}

/// Lightweight downsampled grayscale block signature + monotonic sequence number from
/// the persistent `SCStream` frame cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameSignature {
    /// Monotonically increasing stream frame sequence number.
    pub sequence: u64,
    /// Display ID producing this frame stream, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_id: Option<u32>,
    pub grid_width: u16,
    pub grid_height: u16,
    /// Row-major `grid_width * grid_height` grayscale mean luma cells (`0..=255`).
    pub luma: Vec<u8>,
}

impl FrameSignature {
    /// Construct a standard 32x18 signature filled with a uniform grayscale luma value.
    pub fn uniform(sequence: u64, luma_value: u8) -> Self {
        Self {
            sequence,
            display_id: None,
            grid_width: FRAME_SIGNATURE_GRID_W as u16,
            grid_height: FRAME_SIGNATURE_GRID_H as u16,
            luma: vec![luma_value; FRAME_SIGNATURE_LEN],
        }
    }

    /// Attach a display ID to this signature.
    pub const fn with_display_id(mut self, display_id: u32) -> Self {
        self.display_id = Some(display_id);
        self
    }

    /// Construct a standard 32x18 signature with a localized changed block (useful for tests).
    pub fn with_block_override(
        sequence: u64,
        base_luma: u8,
        block_index: usize,
        block_luma: u8,
    ) -> Self {
        let mut sig = Self::uniform(sequence, base_luma);
        if let Some(slot) = sig.luma.get_mut(block_index) {
            *slot = block_luma;
        }
        sig
    }

    /// Compute global mean diff, max block diff, and count of blocks changing by `>= block_threshold`.
    pub fn diff_metrics(&self, other: &Self, block_threshold: u8) -> FrameDiffMetrics {
        if self.grid_width != other.grid_width
            || self.grid_height != other.grid_height
            || self.luma.len() != other.luma.len()
            || self.luma.is_empty()
        {
            return FrameDiffMetrics {
                mean_abs_diff: 255.0,
                max_block_diff: 255,
                changed_blocks: self.luma.len().max(other.luma.len()).max(1),
                dimension_mismatch: true,
            };
        }

        let mut sum: u64 = 0;
        let mut max_diff: u8 = 0;
        let mut changed_blocks: usize = 0;
        for (&a, &b) in self.luma.iter().zip(other.luma.iter()) {
            let d = a.abs_diff(b);
            sum += u64::from(d);
            if d > max_diff {
                max_diff = d;
            }
            if d >= block_threshold {
                changed_blocks += 1;
            }
        }
        FrameDiffMetrics {
            mean_abs_diff: (sum as f64) / (self.luma.len() as f64),
            max_block_diff: max_diff,
            changed_blocks,
            dimension_mismatch: false,
        }
    }

    /// True when visual content has changed meaningfully relative to `baseline`
    /// (either across the frame or in at least one localized UI block).
    pub fn has_meaningful_change(&self, baseline: &Self) -> bool {
        let m = self.diff_metrics(baseline, DEFAULT_FRAME_CHANGE_BLOCK_DIFF);
        m.dimension_mismatch
            || m.mean_abs_diff >= DEFAULT_FRAME_CHANGE_MEAN_DIFF
            || m.max_block_diff >= DEFAULT_FRAME_CHANGE_BLOCK_DIFF
    }

    /// True when visual content is stable relative to `anchor` (no significant frame-to-frame motion).
    pub fn is_stable_relative_to(&self, anchor: &Self) -> bool {
        let m = self.diff_metrics(anchor, DEFAULT_FRAME_STABLE_BLOCK_DIFF);
        !m.dimension_mismatch
            && m.mean_abs_diff < DEFAULT_FRAME_STABLE_MEAN_DIFF
            && m.max_block_diff < DEFAULT_FRAME_STABLE_BLOCK_DIFF
    }
}

/// Query identifying a macOS application to resolve or open via `open_app`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppTargetQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
}

impl AppTargetQuery {
    pub fn normalized(&self) -> Self {
        Self {
            app_name: self
                .app_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            bundle_id: self
                .bundle_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.app_name.as_deref().is_none_or(|s| s.trim().is_empty())
            && self
                .bundle_id
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
    }
}

/// Metadata resolved for a macOS application prior to launching or activating it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAppInfo {
    pub app_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub is_running: bool,
}

/// Result returned by [`crate::DesktopBackend::open_app`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenAppOutcome {
    pub app_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// True when the application was newly launched (cold start); false if already running.
    pub launched: bool,
    /// True when the application was activated / brought to the foreground.
    pub activated: bool,
    /// Preferred visible layer-0 window ID (focused > main > frontmost), if any window is visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_window_id: Option<u32>,
    /// All visible on-screen layer-0 window IDs for this app in front-to-back Z-order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub visible_window_ids: Vec<u32>,
}

/// Delivery mode for desktop control interactions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusMode {
    /// Sky-style background delivery (PID-targeted events & AX without focus stealing).
    #[default]
    Background,
    /// Explicit foreground delivery to a verified focused target; never auto-activate.
    Foreground,
}

impl FocusMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Foreground => "foreground",
        }
    }
}

const fn default_show_overlay() -> bool {
    true
}

/// Explicit target window context for PID-targeted background input delivery.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopTarget {
    #[serde(skip)]
    pub surface: Option<WindowSurface>,
    /// Pinned by the controller, not available to model-supplied JSON.
    #[serde(skip)]
    pub ax_identity: Option<(u64, Option<u64>)>,
    pub pid: u32,
    pub window_id: u32,
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default)]
    pub focus_mode: FocusMode,
    /// Whether virtual cursor / click-ripple / highlight overlays should be shown
    /// during this action (defaults to `true`; safety HUD is always active).
    #[serde(default = "default_show_overlay")]
    pub show_overlay: bool,
}

impl DesktopTarget {
    pub fn from_window(win: &WindowInfo, focus_mode: FocusMode) -> Self {
        Self {
            ax_identity: None,
            surface: win.surface.clone(),
            pid: win.pid,
            window_id: win.window_id,
            origin_x: win.bounds.x,
            origin_y: win.bounds.y,
            width: win.bounds.width,
            height: win.bounds.height,
            bundle_id: win.bundle_id.clone(),
            app_name: Some(win.app_name.clone()),
            focus_mode,
            show_overlay: true,
        }
    }

    pub const fn bounds(&self) -> Rect {
        Rect::new(self.origin_x, self.origin_y, self.width, self.height)
    }

    pub fn check_ref(&self, entry: &crate::UiRefEntry) -> crate::DesktopResult<()> {
        if self.pid != entry.pid
            || Some(self.window_id) != entry.window_id
            || self.bundle_id != entry.bundle_id
            || self.ax_identity != Some((entry.generation, entry.native_token))
        {
            return Err(crate::DesktopError::StaleRef {
                ref_id: entry.ref_id.clone(),
                detail: "Target or AX generation changed".into(),
            });
        }
        Ok(())
    }
}

/// Transport route used to deliver a desktop action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryRoute {
    BackgroundAx,
    BackgroundPid,
    GuardedForegroundFallback,
    Mixed,
    Foreground,
}

impl DeliveryRoute {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BackgroundAx => "background_ax",
            Self::BackgroundPid => "background_pid",
            Self::GuardedForegroundFallback => "guarded_foreground_fallback",
            Self::Mixed => "mixed",
            Self::Foreground => "foreground",
        }
    }
}

/// Read-only diagnostic availability of dynamically soft-linked macOS SPI groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpiCapabilities {
    pub core_graphics_window_location: bool,
    pub core_graphics_connection: bool,
    pub core_graphics_window_ordering: bool,
    pub core_graphics_window_bounds: bool,
    pub hi_services_copy_hierarchy: bool,
    pub hi_services_copy_hierarchy_keys: bool,
    pub hi_services_get_window: bool,
    pub hi_services_get_actual_pid: bool,
    pub hi_services_desires_attention: bool,
    pub hi_services_get_process_for_pid: bool,
    pub sky_light_update_control: bool,
    pub sky_light_hw_capture_window_list_in_rect: bool,
}

impl SpiCapabilities {
    pub const fn all_available(self) -> bool {
        self.core_graphics_window_location
            && self.core_graphics_connection
            && self.core_graphics_window_ordering
            && self.core_graphics_window_bounds
            && self.hi_services_copy_hierarchy
            && self.hi_services_copy_hierarchy_keys
            && self.hi_services_get_window
            && self.hi_services_get_actual_pid
            && self.hi_services_desires_attention
            && self.hi_services_get_process_for_pid
            && self.sky_light_update_control
            && self.sky_light_hw_capture_window_list_in_rect
    }
}
