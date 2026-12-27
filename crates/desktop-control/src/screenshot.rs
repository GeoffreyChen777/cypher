//! Screenshot requests, outputs, and Retina/zoom coordinate math.

use serde::{Deserialize, Serialize};

use crate::error::{DesktopError, DesktopResult};
use crate::types::{Point, Rect};

/// Maximum output width or height (in pixels) for Computer Use v1 screenshots.
pub const MAX_SCREENSHOT_DIMENSION: u32 = 1_280;
/// Default JPEG compression quality when [`ImageFormat::Jpeg`] is requested.
pub const DEFAULT_JPEG_QUALITY: f32 = 0.85;

/// Output image encoding supported by the ImageIO pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ImageFormat {
    #[default]
    Png,
    Jpeg {
        quality: f32,
    },
}

impl ImageFormat {
    pub const fn jpeg_default() -> Self {
        Self::Jpeg {
            quality: DEFAULT_JPEG_QUALITY,
        }
    }

    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg { .. } => "image/jpeg",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg { .. } => "jpg",
        }
    }

    pub fn validate(self) -> DesktopResult<()> {
        if let Self::Jpeg { quality } = self
            && (!quality.is_finite() || !(0.05..=1.0).contains(&quality))
        {
            return Err(DesktopError::InvalidArgument {
                detail: format!("JPEG quality must be within [0.05, 1.0], got {quality}"),
            });
        }
        Ok(())
    }
}

/// Which surface to capture via ScreenCaptureKit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScreenshotTarget {
    /// Capture a display (`None` selects the main display), excluding self PID & blocked apps.
    Display { display_id: Option<u32> },
    /// Capture a single desktop-independent window, rejecting self PID & blocked apps.
    Window { window_id: u32 },
}

/// Parameters for `desktop_screenshot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotRequest {
    pub target: ScreenshotTarget,
    /// Optional sub-rectangle in global logical screen points to zoom into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<Rect>,
    /// Longest-edge cap in output pixels; clamped to `1..=MAX_SCREENSHOT_DIMENSION`.
    #[serde(default = "default_max_dimension")]
    pub max_dimension: u32,
    #[serde(default)]
    pub format: ImageFormat,
    #[serde(default)]
    pub include_cursor: bool,
}

const fn default_max_dimension() -> u32 {
    MAX_SCREENSHOT_DIMENSION
}

impl ScreenshotRequest {
    pub fn display(display_id: Option<u32>) -> Self {
        Self {
            target: ScreenshotTarget::Display { display_id },
            region: None,
            max_dimension: MAX_SCREENSHOT_DIMENSION,
            format: ImageFormat::Png,
            include_cursor: false,
        }
    }

    pub fn window(window_id: u32) -> Self {
        Self {
            target: ScreenshotTarget::Window { window_id },
            region: None,
            max_dimension: MAX_SCREENSHOT_DIMENSION,
            format: ImageFormat::Png,
            include_cursor: false,
        }
    }

    pub fn with_region(mut self, region: Rect) -> Self {
        self.region = Some(region);
        self
    }

    pub fn with_max_dimension(mut self, max_dimension: u32) -> Self {
        self.max_dimension = max_dimension;
        self
    }

    pub fn with_format(mut self, format: ImageFormat) -> Self {
        self.format = format;
        self
    }

    pub fn with_cursor(mut self, include_cursor: bool) -> Self {
        self.include_cursor = include_cursor;
        self
    }

    /// Return the effective longest-edge cap clamped to `1..=MAX_SCREENSHOT_DIMENSION`.
    pub fn effective_max_dimension(&self) -> u32 {
        self.max_dimension.clamp(1, MAX_SCREENSHOT_DIMENSION)
    }

    /// Validate format, dimension, and optional zoom region.
    pub fn validate(&self) -> DesktopResult<()> {
        if self.max_dimension == 0 {
            return Err(DesktopError::InvalidArgument {
                detail: "max_dimension must be >= 1".to_string(),
            });
        }
        self.format.validate()?;
        if let Some(region) = self.region
            && !region.is_valid()
        {
            return Err(DesktopError::InvalidArgument {
                detail: format!("invalid screenshot zoom region: {region:?}"),
            });
        }
        Ok(())
    }
}

/// Exact bidirectional mapping between screenshot image pixels and global logical screen points.
///
/// Accounts for display Retina `backing_scale`, optional `region` zoom origin, and
/// aspect-preserving downscaling to `<= MAX_SCREENSHOT_DIMENSION`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotCoordinateSpace {
    pub origin_x: f64,
    pub origin_y: f64,
    pub logical_width: f64,
    pub logical_height: f64,
    pub backing_scale: f64,
    pub native_pixel_width: u32,
    pub native_pixel_height: u32,
    pub image_width: u32,
    pub image_height: u32,
    pub downscale_factor: f64,
}

impl ScreenshotCoordinateSpace {
    /// Intersect an optional zoom `region` with `target_bounds` in global logical points.
    pub fn resolve_capture_bounds(
        target_bounds: Rect,
        region: Option<Rect>,
    ) -> DesktopResult<Rect> {
        if !target_bounds.is_valid() {
            return Err(DesktopError::InvalidArgument {
                detail: format!("target bounds must be positive and finite: {target_bounds:?}"),
            });
        }
        match region {
            None => Ok(target_bounds),
            Some(r) => {
                if !r.is_valid() {
                    return Err(DesktopError::InvalidArgument {
                        detail: format!("zoom region must be positive and finite: {r:?}"),
                    });
                }
                target_bounds
                    .intersect(r)
                    .ok_or_else(|| DesktopError::InvalidArgument {
                        detail: format!(
                            "zoom region {r:?} does not intersect target bounds {target_bounds:?}"
                        ),
                    })
            }
        }
    }

    /// Compute the output dimensions and coordinate space for `capture_bounds` at `backing_scale`.
    pub fn compute(
        capture_bounds: Rect,
        backing_scale: f64,
        max_dimension: u32,
    ) -> DesktopResult<Self> {
        if !capture_bounds.is_valid() {
            return Err(DesktopError::InvalidArgument {
                detail: format!("capture bounds must be positive and finite: {capture_bounds:?}"),
            });
        }
        if !backing_scale.is_finite() || backing_scale <= 0.0 {
            return Err(DesktopError::InvalidArgument {
                detail: format!("backing_scale must be > 0 and finite, got {backing_scale}"),
            });
        }
        if max_dimension == 0 {
            return Err(DesktopError::InvalidArgument {
                detail: "max_dimension must be >= 1".to_string(),
            });
        }

        let cap = max_dimension.min(MAX_SCREENSHOT_DIMENSION);
        let native_pixel_width = (capture_bounds.width * backing_scale).round().max(1.0) as u32;
        let native_pixel_height = (capture_bounds.height * backing_scale).round().max(1.0) as u32;
        let longest = native_pixel_width.max(native_pixel_height);

        let (downscale_factor, image_width, image_height) = if longest > cap {
            let factor = f64::from(cap) / f64::from(longest);
            let w = ((f64::from(native_pixel_width) * factor).round().max(1.0) as u32).min(cap);
            let h = ((f64::from(native_pixel_height) * factor).round().max(1.0) as u32).min(cap);
            (factor, w, h)
        } else {
            (1.0, native_pixel_width, native_pixel_height)
        };

        Ok(Self {
            origin_x: capture_bounds.x,
            origin_y: capture_bounds.y,
            logical_width: capture_bounds.width,
            logical_height: capture_bounds.height,
            backing_scale,
            native_pixel_width,
            native_pixel_height,
            image_width,
            image_height,
            downscale_factor,
        })
    }

    /// Logical bounds covered by this screenshot in global screen points.
    pub const fn logical_bounds(&self) -> Rect {
        Rect::new(
            self.origin_x,
            self.origin_y,
            self.logical_width,
            self.logical_height,
        )
    }

    /// Logical points per output image pixel `(dx, dy)`.
    pub fn points_per_image_pixel(&self) -> (f64, f64) {
        (
            self.logical_width / f64::from(self.image_width.max(1)),
            self.logical_height / f64::from(self.image_height.max(1)),
        )
    }

    /// Convert screenshot image pixel coordinates `(img_x, img_y)` into global logical screen points.
    pub fn image_to_screen(&self, img_x: f64, img_y: f64) -> Point {
        let (sx, sy) = self.points_per_image_pixel();
        Point::new(self.origin_x + img_x * sx, self.origin_y + img_y * sy)
    }

    /// Convert global logical screen points `(screen_x, screen_y)` into screenshot image pixels.
    pub fn screen_to_image(&self, screen_x: f64, screen_y: f64) -> Point {
        let img_x =
            ((screen_x - self.origin_x) / self.logical_width) * f64::from(self.image_width.max(1));
        let img_y = ((screen_y - self.origin_y) / self.logical_height)
            * f64::from(self.image_height.max(1));
        Point::new(img_x, img_y)
    }

    /// Convert a rectangle in screenshot image pixels into global logical screen points.
    pub fn image_rect_to_screen(&self, rect: Rect) -> Rect {
        let tl = self.image_to_screen(rect.x, rect.y);
        let (sx, sy) = self.points_per_image_pixel();
        Rect::new(tl.x, tl.y, rect.width * sx, rect.height * sy)
    }

    /// Convert a rectangle in global logical screen points into screenshot image pixels.
    pub fn screen_rect_to_image(&self, rect: Rect) -> Rect {
        let tl = self.screen_to_image(rect.x, rect.y);
        let (sx, sy) = self.points_per_image_pixel();
        Rect::new(tl.x, tl.y, rect.width / sx, rect.height / sy)
    }

    /// True if `point` lies within this screenshot's logical bounds.
    pub fn contains_screen_point(&self, point: Point) -> bool {
        self.logical_bounds().contains_point(point)
    }
}

/// Encoded screenshot bytes and metadata returned by [`crate::DesktopBackend::capture_screenshot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotOutput {
    pub bytes: Vec<u8>,
    pub format: ImageFormat,
    pub coordinate_space: ScreenshotCoordinateSpace,
    pub display_id: u32,
    pub window_id: Option<u32>,
    pub excluded_window_count: usize,
}
