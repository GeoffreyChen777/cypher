//! Screenshot requests, outputs, Retina/zoom coordinate math, and click-marker annotation.

use image::{DynamicImage, ExtendedColorType, ImageEncoder as _, RgbaImage};
use serde::{Deserialize, Serialize};

use crate::error::{DesktopError, DesktopResult};
use crate::types::{Point, Rect};

/// Maximum output width or height (in pixels) for Computer Use v1 screenshots.
pub const MAX_SCREENSHOT_DIMENSION: u32 = 1_280;
/// Default JPEG compression quality when [`ImageFormat::Jpeg`] is requested.
pub const DEFAULT_JPEG_QUALITY: f32 = 0.78;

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
    /// When capturing a single window, include same-process non-sensitive attached child
    /// windows (sheets, dialogs, popovers) so the model can see overlays on the bound window.
    #[serde(default = "default_include_child_windows")]
    pub include_child_windows: bool,
}

const fn default_max_dimension() -> u32 {
    MAX_SCREENSHOT_DIMENSION
}

const fn default_include_child_windows() -> bool {
    true
}

impl ScreenshotRequest {
    pub fn display(display_id: Option<u32>) -> Self {
        Self {
            target: ScreenshotTarget::Display { display_id },
            region: None,
            max_dimension: MAX_SCREENSHOT_DIMENSION,
            format: ImageFormat::Png,
            include_cursor: false,
            include_child_windows: true,
        }
    }

    pub fn window(window_id: u32) -> Self {
        Self {
            target: ScreenshotTarget::Window { window_id },
            region: None,
            max_dimension: MAX_SCREENSHOT_DIMENSION,
            format: ImageFormat::Png,
            include_cursor: false,
            include_child_windows: true,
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

    pub fn with_include_child_windows(mut self, include_child_windows: bool) -> Self {
        self.include_child_windows = include_child_windows;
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

impl ScreenshotOutput {
    /// Burn a subtle high-contrast click/drag target marker into this screenshot's image bytes
    /// when the marker falls inside the screenshot's bounds. Returns `true` if annotated.
    pub fn apply_marker(&mut self, marker: ScreenshotMarker) -> DesktopResult<bool> {
        if let Some(annotated) =
            annotate_screenshot_marker(&self.bytes, self.format, &self.coordinate_space, marker)?
        {
            self.bytes = annotated;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

/// Last landed pointer action to annotate on a post-action model screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScreenshotMarker {
    /// Click / double-click / right-click at global logical screen coordinates.
    Click { point: Point },
    /// Drag path from `from` to `to` in global logical screen coordinates.
    Drag { from: Point, to: Point },
}

const MARKER_WHITE: [u8; 3] = [255, 255, 255];
const MARKER_CORAL: [u8; 3] = [239, 68, 68];

/// Annotate encoded PNG or JPEG screenshot bytes with a crisp, high-contrast target ring +
/// crosshair (for `Click`) or start ring -> thin line -> target ring (for `Drag`) mapped
/// accurately into output pixel coordinates via `coordinate_space`.
///
/// Returns `Ok(None)` when the marker lies completely outside the screenshot's logical bounds
/// so callers avoid unnecessary re-encoding.
pub fn annotate_screenshot_marker(
    bytes: &[u8],
    format: ImageFormat,
    coordinate_space: &ScreenshotCoordinateSpace,
    marker: ScreenshotMarker,
) -> DesktopResult<Option<Vec<u8>>> {
    if !coordinate_space.logical_width.is_finite()
        || !coordinate_space.logical_height.is_finite()
        || coordinate_space.logical_width <= 0.0
        || coordinate_space.logical_height <= 0.0
    {
        return Err(DesktopError::InvalidArgument {
            detail: "screenshot coordinate_space must have positive logical dimensions".to_string(),
        });
    }

    // Check visibility against logical bounds before spending CPU decoding.
    let bounds = coordinate_space.logical_bounds();
    match marker {
        ScreenshotMarker::Click { point } => {
            if !point.is_finite() || !bounds.contains_point(point) {
                return Ok(None);
            }
        }
        ScreenshotMarker::Drag { from, to } => {
            if !from.is_finite() || !to.is_finite() {
                return Ok(None);
            }
            let min_x = from.x.min(to.x);
            let max_x = from.x.max(to.x);
            let min_y = from.y.min(to.y);
            let max_y = from.y.max(to.y);
            let intersects = max_x >= bounds.x
                && min_x < bounds.max_x()
                && max_y >= bounds.y
                && min_y < bounds.max_y();
            if !intersects {
                return Ok(None);
            }
        }
    }

    let decoded = image::load_from_memory(bytes).map_err(|e| DesktopError::Platform {
        detail: format!("failed to decode screenshot for click marker: {e}"),
    })?;
    let mut rgba = decoded.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return Ok(None);
    }

    let scale_x = f64::from(w) / coordinate_space.logical_width;
    let scale_y = f64::from(h) / coordinate_space.logical_height;
    let map_pt = |pt: Point| -> (f64, f64) {
        (
            (pt.x - coordinate_space.origin_x) * scale_x,
            (pt.y - coordinate_space.origin_y) * scale_y,
        )
    };

    match marker {
        ScreenshotMarker::Click { point } => {
            let (cx, cy) = map_pt(point);
            draw_target_reticle(&mut rgba, cx, cy);
        }
        ScreenshotMarker::Drag { from, to } => {
            let (fx, fy) = map_pt(from);
            let (tx, ty) = map_pt(to);
            draw_drag_marker(&mut rgba, fx, fy, tx, ty);
        }
    }

    let mut out = Vec::with_capacity(bytes.len() + 1024);
    match format {
        ImageFormat::Png => {
            let encoder = image::codecs::png::PngEncoder::new(&mut out);
            encoder
                .write_image(rgba.as_raw(), w, h, ExtendedColorType::Rgba8)
                .map_err(|e| DesktopError::Platform {
                    detail: format!("failed to re-encode annotated PNG screenshot: {e}"),
                })?;
        }
        ImageFormat::Jpeg { quality } => {
            let rgb = DynamicImage::ImageRgba8(rgba).into_rgb8();
            let q = (quality.clamp(0.05, 1.0) * 100.0).round() as u8;
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, q);
            encoder
                .encode(rgb.as_raw(), w, h, ExtendedColorType::Rgb8)
                .map_err(|e| DesktopError::Platform {
                    detail: format!("failed to re-encode annotated JPEG screenshot: {e}"),
                })?;
        }
    }

    Ok(Some(out))
}

fn blend_pixel(img: &mut RgbaImage, x: i32, y: i32, color: [u8; 3], alpha: f64) {
    if alpha <= 0.0 || x < 0 || y < 0 {
        return;
    }
    let (w, h) = img.dimensions();
    let (ux, uy) = (x as u32, y as u32);
    if ux >= w || uy >= h {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    let px = img.get_pixel_mut(ux, uy);
    px[0] = (f64::from(color[0]) * a + f64::from(px[0]) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    px[1] = (f64::from(color[1]) * a + f64::from(px[1]) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    px[2] = (f64::from(color[2]) * a + f64::from(px[2]) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    px[3] = 255;
}

fn draw_ring(
    img: &mut RgbaImage,
    cx: f64,
    cy: f64,
    radius: f64,
    half_thickness: f64,
    color: [u8; 3],
    max_alpha: f64,
) {
    let (w, h) = img.dimensions();
    let reach = radius + half_thickness + 1.5;
    let min_x = ((cx - reach).floor() as i32).max(0);
    let max_x = ((cx + reach).ceil() as i32).min(w as i32 - 1);
    let min_y = ((cy - reach).floor() as i32).max(0);
    let max_y = ((cy + reach).ceil() as i32).min(h as i32 - 1);

    for py in min_y..=max_y {
        let dy = f64::from(py) - cy;
        for px in min_x..=max_x {
            let dx = f64::from(px) - cx;
            let dist = (dx.hypot(dy) - radius).abs();
            let cov = ((half_thickness + 0.75 - dist) / 1.5).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(img, px, py, color, cov * max_alpha);
            }
        }
    }
}

fn draw_segment(
    img: &mut RgbaImage,
    start: (f64, f64),
    end: (f64, f64),
    half_width: f64,
    color: [u8; 3],
    max_alpha: f64,
) {
    let (x0, y0) = start;
    let (x1, y1) = end;
    let (w, h) = img.dimensions();
    let pad = half_width + 1.5;
    let min_x = ((x0.min(x1) - pad).floor() as i32).max(0);
    let max_x = ((x0.max(x1) + pad).ceil() as i32).min(w as i32 - 1);
    let min_y = ((y0.min(y1) - pad).floor() as i32).max(0);
    let max_y = ((y0.max(y1) + pad).ceil() as i32).min(h as i32 - 1);

    let vx = x1 - x0;
    let vy = y1 - y0;
    let len_sq = vx * vx + vy * vy;

    for py in min_y..=max_y {
        let fy = f64::from(py);
        for px in min_x..=max_x {
            let fx = f64::from(px);
            let t = if len_sq > 1e-9 {
                (((fx - x0) * vx + (fy - y0) * vy) / len_sq).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let proj_x = x0 + t * vx;
            let proj_y = y0 + t * vy;
            let dist = (fx - proj_x).hypot(fy - proj_y);
            let cov = ((half_width + 0.75 - dist) / 1.5).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(img, px, py, color, cov * max_alpha);
            }
        }
    }
}

fn draw_target_reticle(img: &mut RgbaImage, cx: f64, cy: f64) {
    // Outer white halo + inner red/coral ring for clean contrast on light and dark surfaces.
    draw_ring(img, cx, cy, 12.2, 1.55, MARKER_WHITE, 0.94);
    draw_ring(img, cx, cy, 9.8, 1.35, MARKER_CORAL, 0.96);

    // Subtle white-haloed tiny center crosshair (`-3.5..+3.5` px around landed pixel).
    draw_segment(
        img,
        (cx - 4.0, cy),
        (cx + 4.0, cy),
        1.35,
        MARKER_WHITE,
        0.86,
    );
    draw_segment(
        img,
        (cx, cy - 4.0),
        (cx, cy + 4.0),
        1.35,
        MARKER_WHITE,
        0.86,
    );
    draw_segment(
        img,
        (cx - 3.5, cy),
        (cx + 3.5, cy),
        0.65,
        MARKER_CORAL,
        0.98,
    );
    draw_segment(
        img,
        (cx, cy - 3.5),
        (cx, cy + 3.5),
        0.65,
        MARKER_CORAL,
        0.98,
    );
}

fn draw_drag_marker(img: &mut RgbaImage, fx: f64, fy: f64, tx: f64, ty: f64) {
    let dx = tx - fx;
    let dy = ty - fy;
    let len = dx.hypot(dy);
    if len > 20.0 {
        let ux = dx / len;
        let uy = dy / len;
        let lx0 = fx + ux * 7.2;
        let ly0 = fy + uy * 7.2;
        let lx1 = tx - ux * 13.8;
        let ly1 = ty - uy * 13.8;
        draw_segment(img, (lx0, ly0), (lx1, ly1), 1.55, MARKER_WHITE, 0.78);
        draw_segment(img, (lx0, ly0), (lx1, ly1), 0.75, MARKER_CORAL, 0.92);
    }
    // Start point: smaller hollow ring.
    draw_ring(img, fx, fy, 6.8, 1.25, MARKER_WHITE, 0.90);
    draw_ring(img, fx, fy, 5.2, 1.05, MARKER_CORAL, 0.94);
    // End point: full target ring + crosshair.
    draw_target_reticle(img, tx, ty);
}
