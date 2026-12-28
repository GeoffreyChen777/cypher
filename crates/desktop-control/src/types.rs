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

/// Metadata for a visible desktop window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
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
    pub allowed: bool,
    pub blocked_reason: Option<BlockedReason>,
}

/// Content displayed in the click-through floating HUD (visible over Screen Sharing,
/// excluded from Cypher's own screenshots via `SCContentFilter` PID filtering).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudState {
    pub session_label: String,
    pub status: String,
    pub detail: Option<String>,
}

impl HudState {
    pub fn new(session_label: impl Into<String>, status: impl Into<String>) -> Self {
        Self {
            session_label: session_label.into(),
            status: status.into(),
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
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
