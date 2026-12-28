//! Loaders: the gradient matrix spinners, the running-tool arc, the pulsing
//! loading wash and the boot splash content. All motion routes through
//! `crate::kit::motion` pure helpers, so the math is unit-tested.
//!
//! Rendering pattern: a loader is a fixed-size element that paints its frame
//! at paint time from the one shared pulse clock ([`motion::pulse_delta`]),
//! deriving each cell's phase from it, so all loaders stay phase-locked and
//! never move surrounding layout. Inside a cached view's
//! [`LiveLayer`](crate::kit::live_layer::LiveLayer) a loader only records its
//! slot, and the layer paints its frames over the replayed view instead.

use std::f32::consts::TAU;

use gpui::{
    AnyElement, Bounds, EntityId, IntoElement, ParentElement, Pixels, SharedString, Styled,
    TransformationMatrix, Window, canvas, div, px,
};

use crate::kit::live_layer;
use crate::kit::motion::{
    self, CYPHER_PULSE, GRADIENT_SPIN, MotionSpec, PROGRESS_FLOW, RING_ORBIT, SPLASH_OUT,
    STATUS_SPIN,
};
use crate::kit::progress_bar::ProgressBar;
use crate::kit::progress_ring::ProgressRing;
use crate::kit::theme::{Appearance, MonoStyled, Theme, oklch};
use gpui::Hsla;

// Shared with the terminal viewport (`cypher_proto::motion`) so both animate the
// same loaders from the same numbers.
pub use cypher_proto::motion::MATRIX_SIDE;

pub use cypher_proto::motion::{GSPIN_DIM, GSPIN_ROW_TINTS};

/// Light-mode resting opacity for [`mini_gradient_spinner`] cells. At
/// [`GSPIN_DIM`] only the one or two pulsing cells showed on a light
/// surface, so the grid flickered instead of reading as a spinner; resting
/// brighter keeps its 2×3 shape between pulses.
const GSPIN_DIM_LIGHT: f32 = 0.3;

/// [`mini_gradient_spinner`] row tints for `appearance`. Dark keeps the
/// pastel sunrise ([`GSPIN_ROW_TINTS`]); light deepens the same hues, since
/// the pastel blue and peach sit at nearly the light frost's lightness and
/// vanished there (user report).
fn mini_row_tints(appearance: Appearance) -> [Hsla; 3] {
    match appearance {
        Appearance::Dark => GSPIN_ROW_TINTS.map(|tint| gpui::rgb(tint).into()),
        Appearance::Light => [
            oklch(0.62, 0.12, 250.0),
            oklch(0.68, 0.15, 55.0),
            oklch(0.63, 0.19, 10.0),
        ],
    }
}

/// One loader's look: what its element paints, and what a
/// [`LiveLayer`](crate::kit::live_layer::LiveLayer) slot replays.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Loader {
    /// [`gradient_spinner`]: the 3×3 matrix with `cell_px` cells.
    Matrix { cell_px: f32 },
    /// [`mini_gradient_spinner`]: the 2×3 ring with `cell_px` cells.
    Mini { cell_px: f32 },
    /// [`status_arc`]: the running tool's rotating arc glyph.
    Arc { color: Hsla },
    /// [`pulse_wash`]: a rounded wash with a hairline border, its opacity
    /// pulsing (a loading thumbnail).
    Wash { bg: Hsla, border: Hsla, radius: f32 },
    /// [`progress_bar`]: the working trailer's progress bar, its glint and
    /// breathing ring moving once per [`PROGRESS_FLOW`] period.
    Progress(ProgressBar),
    /// [`progress_ring`]: the steps done as an arc, its comet going round
    /// once per [`RING_ORBIT`] period.
    Ring(ProgressRing),
}

impl Loader {
    /// The repeating spec whose phase drives this loader.
    pub fn spec(&self) -> &'static MotionSpec {
        match self {
            Loader::Matrix { .. } | Loader::Mini { .. } => &GRADIENT_SPIN,
            Loader::Arc { .. } => &STATUS_SPIN,
            Loader::Wash { .. } => &CYPHER_PULSE,
            Loader::Progress(_) => &PROGRESS_FLOW,
            Loader::Ring(_) => &RING_ORBIT,
        }
    }

    /// Paint this loader's frame at phase `delta` into `bounds`.
    pub fn paint(&self, bounds: Bounds<Pixels>, delta: f32, window: &mut Window, cx: &gpui::App) {
        match *self {
            Loader::Matrix { cell_px } => {
                for (offset, color) in matrix_cells(cell_px, delta) {
                    paint_cell(bounds.origin + offset, cell_px, color, window);
                }
            }
            Loader::Mini { cell_px } => paint_mini_spinner(bounds.origin, cell_px, delta, window),
            Loader::Arc { color } => {
                // `Transformation::rotate` about the glyph's center, built
                // here because the element-side conversion is private.
                let (center, scale) = (bounds.center(), window.scale_factor());
                let turn = TransformationMatrix::unit()
                    .translate(center.scale(scale))
                    .rotate(gpui::radians(delta * TAU))
                    .translate(center.scale(-scale));
                window
                    .paint_svg(bounds, ARC_GLYPH.into(), None, turn, color, cx)
                    .ok();
            }
            Loader::Progress(bar) => bar.paint(bounds, delta, window),
            Loader::Ring(ring) => ring.paint(bounds, delta, window),
            Loader::Wash { bg, border, radius } => {
                let opacity = 0.35 + 0.4 * motion::pulse_wave(delta);
                window.paint_quad(gpui::quad(
                    bounds,
                    px(radius),
                    bg.opacity(opacity),
                    px(1.0),
                    border.opacity(opacity),
                    gpui::BorderStyle::Solid,
                ));
            }
        }
    }
}

/// The glyph [`Loader::Arc`] rotates.
const ARC_GLYPH: &str = crate::kit::icons::SPINNER;

/// A loader element (the caller sizes it): paints `loader`'s frame, leasing
/// the pulse clock for `view`, or records its slot inside a live layer.
fn loader_element(loader: Loader, view: EntityId) -> gpui::Canvas<()> {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| live_layer::paint_loader(loader, bounds, view, window, cx),
    )
}

fn paint_cell(origin: gpui::Point<Pixels>, cell_px: f32, color: Hsla, window: &mut Window) {
    let cell = Bounds::new(origin, gpui::size(px(cell_px), px(cell_px)));
    window.paint_quad(gpui::fill(cell, color).corner_radii(px(cell_px / 2.0)));
}

/// Side length of a run of `cells` cells `cell_px` wide, half a cell apart.
fn span(cells: usize, cell_px: f32) -> Pixels {
    px(cells as f32 * cell_px + (cells - 1) as f32 * cell_px / 2.0)
}

/// Every cell of the matrix at pulse `delta`: its offset from the grid's
/// top-left and its color. The per-cell phase follows the "arrow-up" pattern
/// (the pulse enters at the bottom edge and converges toward the top-center
/// cell), so the wave reads as travelling upward.
fn matrix_cells(cell_px: f32, delta: f32) -> impl Iterator<Item = (gpui::Point<Pixels>, Hsla)> {
    let center = (MATRIX_SIDE as f32 - 1.0) / 2.0;
    let max = MATRIX_SIDE as f32 - 1.0 + center;
    let pitch = cell_px * 1.5;
    (0..MATRIX_SIDE).flat_map(move |row| {
        let tint: Hsla = gpui::rgb(GSPIN_ROW_TINTS[row]).into();
        (0..MATRIX_SIDE).map(move |col| {
            // Distance of this cell from the wave origin, normalized into a
            // phase offset (gradient-spin's `--gspin-phase`).
            let d = MATRIX_SIDE as f32 - 1.0 - row as f32 + (col as f32 - center).abs();
            let phase = if max == 0.0 { 0.0 } else { d / (max + 1.0) };
            (
                gpui::point(px(col as f32 * pitch), px(row as f32 * pitch)),
                tint.opacity(motion::gspin_opacity(delta + phase, GSPIN_DIM)),
            )
        })
    })
}

/// The gradient matrix spinner (WorkingIndicator), ported from zeron's
/// gradient-spin.tsx: a 3×3 grid of round `cell_px` cells tinted per row
/// from the sunrise gradient, each pulsing opacity once per 750ms period in
/// a wave travelling upward. Outside a live layer it leases the pulse clock
/// for `view`.
pub fn gradient_spinner(cell_px: f32, view: EntityId) -> impl IntoElement {
    let side = span(MATRIX_SIDE, cell_px);
    loader_element(Loader::Matrix { cell_px }, view)
        .flex_none()
        .w(side)
        .h(side)
}

const MINI_COLS: usize = 2;
const MINI_ROWS: usize = 3;
/// Clockwise ring position of each `(row, col)` mini-spinner cell, top-left
/// first: (0,0) → (0,1) → (1,1) → (2,1) → (2,0) → (1,0).
const MINI_RING: [[usize; MINI_COLS]; MINI_ROWS] = [[0, 1], [5, 2], [4, 3]];

/// Every cell of a mini spinner at pulse `delta`: its offset from the grid's
/// top-left and its color (the row tint at the cell's pulse opacity).
fn mini_spinner_cells(
    cell_px: f32,
    delta: f32,
) -> impl Iterator<Item = (gpui::Point<Pixels>, Hsla)> {
    let appearance = crate::kit::theme::current_appearance();
    let tints = mini_row_tints(appearance);
    let dim = match appearance {
        Appearance::Dark => GSPIN_DIM,
        Appearance::Light => GSPIN_DIM_LIGHT,
    };
    let pitch = cell_px * 1.5;
    (0..MINI_ROWS).flat_map(move |row| {
        (0..MINI_COLS).map(move |col| {
            let phase = MINI_RING[row][col] as f32 / (MINI_COLS * MINI_ROWS) as f32;
            let opacity = motion::gspin_opacity(delta + phase, dim);
            (
                gpui::point(px(col as f32 * pitch), px(row as f32 * pitch)),
                tints[row].opacity(opacity),
            )
        })
    })
}

/// The footprint of a [`mini_gradient_spinner`] with `cell_px` cells.
pub fn mini_spinner_size(cell_px: f32) -> gpui::Size<Pixels> {
    gpui::size(span(MINI_COLS, cell_px), span(MINI_ROWS, cell_px))
}

/// Paint a [`mini_gradient_spinner`]'s frame at pulse `delta` straight into
/// the scene, its grid's top-left at `origin`.
pub fn paint_mini_spinner(
    origin: gpui::Point<Pixels>,
    cell_px: f32,
    delta: f32,
    window: &mut Window,
) {
    for (offset, color) in mini_spinner_cells(cell_px, delta) {
        paint_cell(origin + offset, cell_px, color, window);
    }
}

/// A 2×3 miniature of [`gradient_spinner`] sized for a status-dot slot
/// (sessions-sidebar working rows): same row tints and pulse timing, but the
/// brightness SNAKES around the grid's perimeter (every cell of a 2×3 grid is
/// on the ring) instead of sweeping as a vertical wave — a tiny radial chase.
/// ~6×10px footprint at the default 2.5px cells. Light mode deepens the tints
/// and rests the cells brighter ([`mini_row_tints`], [`GSPIN_DIM_LIGHT`]).
pub fn mini_gradient_spinner(cell_px: f32, view: EntityId) -> impl IntoElement {
    let size = mini_spinner_size(cell_px);
    loader_element(Loader::Mini { cell_px }, view)
        .flex_none()
        .w(size.width)
        .h(size.height)
}

/// The running tool's status glyph: the spinner arc in `color`, turning once
/// per [`STATUS_SPIN`] period; `size` square. Under reduced motion the arc
/// holds still.
pub fn status_arc(color: Hsla, size: f32, view: EntityId) -> impl IntoElement {
    loader_element(Loader::Arc { color }, view)
        .flex_none()
        .size(px(size))
}

/// A loading wash for a slot its parent sizes: `bg` filled, rounded
/// `radius`, with a 1px `border`, its opacity pulsing over [`CYPHER_PULSE`].
pub fn pulse_wash(bg: Hsla, border: Hsla, radius: f32, view: EntityId) -> impl IntoElement {
    loader_element(Loader::Wash { bg, border, radius }, view).size_full()
}

/// The working trailer's progress bar ([`ProgressBar`]), as wide as its
/// parent allows and [`crate::kit::progress_bar::HEIGHT`] tall.
pub fn progress_bar(bar: ProgressBar, view: EntityId) -> impl IntoElement {
    loader_element(Loader::Progress(bar), view)
        .w_full()
        .h(px(crate::kit::progress_bar::HEIGHT))
}

/// A job's progress ring ([`ProgressRing`]), `size` square, its comet going
/// round while the job runs.
pub fn progress_ring(ring: ProgressRing, size: f32, view: EntityId) -> impl IntoElement {
    loader_element(Loader::Ring(ring), view)
        .flex_none()
        .size(px(size))
}

/// [`progress_ring`] holding still: a job that waits (to start, on its
/// owner). It leases no clock.
pub fn still_ring(ring: ProgressRing, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| ring.paint(bounds, 0.0, window),
    )
    .flex_none()
    .size(px(size))
}

/// Full-window boot splash: a compact ASCII cypher wordmark that decrypts
/// left-to-right through scrambled accent characters before locking into ink,
/// over an opaque background with an uppercase tracked "Loading" line (shown
/// only once the decode finishes if the app is still waiting to connect).
/// While `fading` it plays `splash-out` (150ms hold, then 0.5s fade + 6px
/// lift); the shell removes it once [`SPLASH_OUT`] has run its course.
pub fn splash_overlay(theme: &Theme, t: f64, show_loading: bool, fading: bool) -> AnyElement {
    let subtitle = if show_loading {
        motion::fade_quick("boot-splash-loading", loading_word(theme)).into_any_element()
    } else {
        // Reserve the subtitle's height while hidden so the wordmark never
        // shifts vertically if "LOADING" fades in after a slow cold boot.
        loading_word(theme).opacity(0.0).into_any_element()
    };
    let content = div()
        .absolute()
        .inset_0()
        // Loading uses a fully opaque backing; normal window/sidebar frost
        // remains unchanged once the splash has faded out.
        .bg(theme.glass().opacity(1.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(28.0))
        .child(loading_wordmark(theme, t))
        .child(subtitle);
    if fading {
        motion::splash_out("boot-splash-out", content).into_any_element()
    } else {
        content.into_any_element()
    }
}

// ---- boot splash decrypt animation (parity with iOS BootSplash.swift) ----

/// The appear front crosses every column in this long (seconds).
pub const SPLASH_SWEEP: f64 = 0.36;
/// Per-glyph jitter on the front, so it reads as a ragged edge.
pub const SPLASH_FRONT_JITTER: f64 = 0.05;
/// How long a glyph scrambles before locking (plus up to [`SPLASH_SCRAMBLE_JITTER`]).
pub const SPLASH_SCRAMBLE: f64 = 0.22;
pub const SPLASH_SCRAMBLE_JITTER: f64 = 0.08;
/// A freshly locked glyph flashes to full ink, then settles to 70%.
pub const SPLASH_LOCK_FLASH: f64 = 0.12;
/// Scrambled glyphs re-roll at ~18Hz — fast enough to read as noise, slow
/// enough not to strobe.
pub const SPLASH_REROLL_INTERVAL: f64 = 0.055;
/// Total decode time (0.83s): every glyph has settled to resting ink by here.
pub const SPLASH_DECODE_DURATION: f64 = SPLASH_SWEEP
    + SPLASH_FRONT_JITTER
    + SPLASH_SCRAMBLE
    + SPLASH_SCRAMBLE_JITTER
    + SPLASH_LOCK_FLASH;
/// Maximum advance per presented frame so launch stalls pause the decode
/// rather than skipping it.
pub const SPLASH_MAX_STEP: f64 = 1.0 / 30.0;

const SPLASH_SCRAMBLE_POOL: &[u8] = b"_/\\|()<>[]{}-=+*#%&$@01";

/// Visual state of one wordmark cell at decode time `t`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SplashGlyph {
    /// Not reached by the front yet (or a space in the source mark) — rendered
    /// as a space so the monospace grid holds its geometry.
    Blank,
    /// Actively flickering through [`SPLASH_SCRAMBLE_POOL`] in accent ink.
    Scrambled(char),
    /// Locked to the real character; `flash` decays 1 → 0 over [`SPLASH_LOCK_FLASH`].
    Locked { flash: f64 },
}

/// Deterministic `0.0..1.0` per `(row, col, salt)` — splitmix64's finalizer,
/// matching `BootSplash.unit(_:_:salt:)` on iOS.
pub fn splash_unit(row: usize, col: usize, salt: u64) -> f64 {
    let mut x = (row as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (col as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ salt.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    x = x.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    x ^= x >> 32;
    (x % 10_000) as f64 / 10_000.0
}

/// Evaluate one cell of the wordmark at decode time `t` (seconds since start;
/// `f64::INFINITY` for the settled static mark).
pub fn splash_glyph(row: usize, col: usize, ch: char, columns: usize, t: f64) -> SplashGlyph {
    if ch == ' ' {
        return SplashGlyph::Blank;
    }
    if t.is_infinite() && t.is_sign_positive() {
        return SplashGlyph::Locked { flash: 0.0 };
    }
    let denom = columns.saturating_sub(1).max(1) as f64;
    let appear =
        (col as f64 / denom) * SPLASH_SWEEP + splash_unit(row, col, 1) * SPLASH_FRONT_JITTER;
    let lock = appear + SPLASH_SCRAMBLE + splash_unit(row, col, 2) * SPLASH_SCRAMBLE_JITTER;
    if t < appear {
        return SplashGlyph::Blank;
    }
    if t < lock {
        let tick = (t / SPLASH_REROLL_INTERVAL).max(0.0) as u64;
        let ix = (splash_unit(row, col, 3u64.wrapping_add(tick))
            * SPLASH_SCRAMBLE_POOL.len() as f64) as usize;
        let noise = SPLASH_SCRAMBLE_POOL[ix.min(SPLASH_SCRAMBLE_POOL.len() - 1)] as char;
        return SplashGlyph::Scrambled(noise);
    }
    let flash = (1.0 - (t - lock) / SPLASH_LOCK_FLASH).max(0.0);
    SplashGlyph::Locked { flash }
}

/// Whether the splash should reveal the `"L O A D I N G"` subtitle: only once
/// the wordmark decode finished and the engine is still connecting, so a warm
/// local launch never flashes "LOADING".
pub fn splash_shows_loading(decoded: bool, ready: bool) -> bool {
    decoded && !ready
}

/// Frame-clamped decode clock (matching `SplashClock` on iOS): each frame
/// advances by at most [`SPLASH_MAX_STEP`] so startup stalls pause the decode
/// instead of skipping straight to the settled mark.
#[derive(Debug, Clone, Copy, Default)]
pub struct SplashClock {
    elapsed: f64,
    last_frame: Option<std::time::Instant>,
}

impl SplashClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn elapsed(&self) -> f64 {
        self.elapsed
    }

    pub fn finished(&self) -> bool {
        self.elapsed >= SPLASH_DECODE_DURATION
    }

    /// Pure advance helper: clamps `dt` to `[0, SPLASH_MAX_STEP]`.
    pub fn advance_by(elapsed: f64, dt: f64) -> f64 {
        elapsed + dt.clamp(0.0, SPLASH_MAX_STEP)
    }

    /// Advance by one presented frame at `now`. The first tick anchors the
    /// clock at `elapsed = 0.0`.
    pub fn tick(&mut self, now: std::time::Instant) -> f64 {
        if let Some(prev) = self.last_frame {
            let dt = now.saturating_duration_since(prev).as_secs_f64();
            self.elapsed = Self::advance_by(self.elapsed, dt);
        }
        self.last_frame = Some(now);
        self.elapsed
    }
}

fn wordmark_columns() -> usize {
    LOADING_WORDMARK
        .lines()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0)
}

/// Build the rendered text and batched monospace [`gpui::TextRun`]s for one
/// wordmark line at decode time `t`. Adjacent characters with identical color
/// share a run so shaping stays fast while preserving exact 1-char columns.
fn wordmark_line_runs(
    row: usize,
    line: &str,
    columns: usize,
    t: f64,
    theme: &Theme,
) -> (String, Vec<gpui::TextRun>) {
    let mono = theme.mono();
    let mut text = String::with_capacity(line.len());
    let mut runs: Vec<gpui::TextRun> = Vec::new();
    for (col, ch) in line.chars().enumerate() {
        let (display, color) = match splash_glyph(row, col, ch, columns, t) {
            SplashGlyph::Blank => (' ', theme.text.opacity(0.7)),
            SplashGlyph::Scrambled(noise) => (noise, theme.accent.opacity(0.8)),
            SplashGlyph::Locked { flash } => (ch, theme.text.opacity(0.7 + 0.3 * flash as f32)),
        };
        text.push(display);
        let byte_len = display.len_utf8();
        if let Some(last) = runs.last_mut()
            && last.color == color
        {
            last.len += byte_len;
        } else {
            runs.push(gpui::TextRun {
                len: byte_len,
                font: mono.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
                font_size: None,
            });
        }
    }
    (text, runs)
}

/// Keep rows left-aligned inside a centered block: centering each line would
/// break the glyph grid. Unlike the old comet, this compact mark needs no edge
/// fade, which would erase its ascender and descenders.
fn loading_wordmark(theme: &Theme, t: f64) -> AnyElement {
    const FONT: f32 = 12.0;
    const LINE: f32 = 14.5;
    let columns = wordmark_columns();
    div()
        .flex()
        .flex_col()
        .items_start()
        // `.mono` preserves one advance per ASCII character with ligatures off.
        .mono(theme)
        .text_size(px(FONT))
        .line_height(px(LINE))
        .children(LOADING_WORDMARK.lines().enumerate().map(|(row, line)| {
            let (rendered, runs) = wordmark_line_runs(row, line, columns, t, theme);
            div()
                .h(px(LINE))
                .whitespace_nowrap()
                .child(gpui::StyledText::new(SharedString::from(rendered)).with_runs(runs))
        }))
        .into_any_element()
}

/// Separate from the landing-page comet asset.
const LOADING_WORDMARK: &str = include_str!("../../assets/loading-wordmark.txt");

/// "L O A D I N G" — `text-[11px] uppercase tracking-[0.32em]
/// text-muted-foreground/70`; tracking approximated with thin spaces (gpui has
/// no letter-spacing at the pinned rev).
pub fn loading_word(theme: &Theme) -> gpui::Div {
    div()
        .text_size(px(11.0))
        .text_color(theme.text_muted.opacity(0.7))
        .child(SharedString::from(
            "L\u{2009}O\u{2009}A\u{2009}D\u{2009}I\u{2009}N\u{2009}G",
        ))
}

// Compile-time proof the specs referenced here stay wired to the catalog.
const _: () = {
    assert!(SPLASH_OUT.delay_ms == 150);
    assert!(GRADIENT_SPIN.duration_ms == 750);
};

#[cfg(test)]
mod tests {
    use super::*;

    /// Every cell lands inside `size`, and the grid reaches its far edges.
    fn assert_fills(cells: &[(gpui::Point<Pixels>, Hsla)], cell: f32, size: gpui::Size<Pixels>) {
        for (offset, _) in cells {
            assert!(offset.x >= px(0.0) && offset.x + px(cell) <= size.width);
            assert!(offset.y >= px(0.0) && offset.y + px(cell) <= size.height);
        }
        let right = cells.iter().map(|(o, _)| o.x + px(cell)).max().unwrap();
        let bottom = cells.iter().map(|(o, _)| o.y + px(cell)).max().unwrap();
        assert_eq!((right, bottom), (size.width, size.height));
    }

    #[test]
    fn mini_spinner_cells_fill_their_footprint() {
        // The element is sized by `mini_spinner_size` and paints its cells
        // (or a live layer does) at these offsets.
        let cell = 2.0;
        let cells: Vec<_> = mini_spinner_cells(cell, 0.3).collect();
        assert_eq!(cells.len(), MINI_COLS * MINI_ROWS);
        assert_fills(&cells, cell, mini_spinner_size(cell));
    }

    #[test]
    fn matrix_cells_fill_their_footprint() {
        let cell = 2.5;
        let cells: Vec<_> = matrix_cells(cell, 0.3).collect();
        assert_eq!(cells.len(), MATRIX_SIDE * MATRIX_SIDE);
        let side = span(MATRIX_SIDE, cell);
        assert_fills(&cells, cell, gpui::size(side, side));
    }

    #[test]
    fn the_matrix_wave_rises_from_the_bottom_edge() {
        // At the cycle start the bottom-center cell is at full opacity and
        // the top-center one (the wave's far end) is still dim.
        let cells: Vec<_> = matrix_cells(2.0, 0.0).collect();
        let at = |row: usize, col: usize| cells[row * MATRIX_SIDE + col].1.a;
        assert_eq!(at(MATRIX_SIDE - 1, 1), 1.0);
        assert!(at(0, 1) < at(MATRIX_SIDE - 1, 1));
    }

    #[test]
    fn splash_wordmark_matches_expected_dimensions() {
        let lines: Vec<&str> = LOADING_WORDMARK.lines().collect();
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[0], format!("{}_", " ".repeat(24)));
        assert_eq!(lines[2], r" / __| | | | | | '_ \  | '_ \   / _ \ | '__|");
        assert_eq!(lines[5], "        |___/  |_|");
        assert_eq!(wordmark_columns(), 44);
        assert!((SPLASH_DECODE_DURATION - 0.83).abs() < 1e-12);
    }

    #[test]
    fn splash_unit_is_deterministic_and_bounded() {
        for row in 0..6 {
            for col in 0..44 {
                for salt in [1u64, 2, 3, 42] {
                    let a = splash_unit(row, col, salt);
                    let b = splash_unit(row, col, salt);
                    assert_eq!(a, b);
                    assert!((0.0..1.0).contains(&a), "unit({row},{col},{salt}) = {a}");
                }
            }
        }
        assert_ne!(splash_unit(1, 2, 1), splash_unit(1, 2, 2));
        assert_ne!(splash_unit(1, 2, 1), splash_unit(2, 1, 1));
    }

    #[test]
    fn splash_decode_sweeps_blank_scrambled_then_locked() {
        let lines: Vec<&str> = LOADING_WORDMARK.lines().collect();
        let columns = wordmark_columns();
        let last_col = lines[2].chars().count() - 1;

        assert_eq!(splash_glyph(1, 2, '_', columns, 0.0), SplashGlyph::Blank);
        assert_eq!(
            splash_glyph(2, last_col, '|', columns, 0.2),
            SplashGlyph::Blank
        );
        match splash_glyph(1, 2, '_', columns, 0.1) {
            SplashGlyph::Scrambled(ch) => {
                assert!(SPLASH_SCRAMBLE_POOL.contains(&(ch as u8)));
            }
            other => panic!("expected left edge to scramble at t=0.1, got {other:?}"),
        }

        // Just after lock, flash starts near 1.0 and decays monotonically to 0.0.
        let appear = (2.0 / (columns - 1) as f64) * SPLASH_SWEEP
            + splash_unit(1, 2, 1) * SPLASH_FRONT_JITTER;
        let lock = appear + SPLASH_SCRAMBLE + splash_unit(1, 2, 2) * SPLASH_SCRAMBLE_JITTER;
        match splash_glyph(1, 2, '_', columns, lock + 0.001) {
            SplashGlyph::Locked { flash } => assert!(flash > 0.9 && flash <= 1.0),
            other => panic!("expected freshly locked flash, got {other:?}"),
        }
        assert_eq!(
            splash_glyph(1, 2, '_', columns, lock + SPLASH_LOCK_FLASH + 0.001),
            SplashGlyph::Locked { flash: 0.0 }
        );

        // Every non-space glyph is settled at SPLASH_DECODE_DURATION and infinity.
        for (row, line) in lines.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                if ch == ' ' {
                    assert_eq!(
                        splash_glyph(row, col, ch, columns, 0.25),
                        SplashGlyph::Blank
                    );
                } else {
                    assert_eq!(
                        splash_glyph(row, col, ch, columns, SPLASH_DECODE_DURATION),
                        SplashGlyph::Locked { flash: 0.0 },
                        "row {row} col {col} not settled"
                    );
                    assert_eq!(
                        splash_glyph(row, col, ch, columns, f64::INFINITY),
                        SplashGlyph::Locked { flash: 0.0 }
                    );
                }
            }
        }
    }

    #[test]
    fn splash_clock_clamps_stall_and_never_runs_backwards() {
        let after_stall = SplashClock::advance_by(0.0, 2.0);
        assert!((after_stall - SPLASH_MAX_STEP).abs() < 1e-12);
        assert!(after_stall < SPLASH_DECODE_DURATION);
        let small = SplashClock::advance_by(0.1, 1.0 / 120.0);
        assert!((small - (0.1 + 1.0 / 120.0)).abs() < 1e-12);
        assert_eq!(SplashClock::advance_by(0.1, -1.0), 0.1);

        let mut clock = SplashClock::new();
        let t0 = std::time::Instant::now();
        // First frame anchors without jumping even after a long startup stall.
        assert_eq!(clock.tick(t0), 0.0);
        assert!(!clock.finished());
        // A 2s stall advances by at most SPLASH_MAX_STEP.
        let t1 = t0 + std::time::Duration::from_secs(2);
        assert!((clock.tick(t1) - SPLASH_MAX_STEP).abs() < 1e-12);
        // Driving 30 frames at max step completes the 0.83s decode.
        let mut now = t1;
        for _ in 0..30 {
            now += std::time::Duration::from_millis(50);
            clock.tick(now);
        }
        assert!(clock.finished());
    }

    #[test]
    fn splash_loading_subtitle_shows_only_when_decoded_and_not_ready() {
        assert!(!splash_shows_loading(false, false));
        assert!(!splash_shows_loading(false, true));
        assert!(splash_shows_loading(true, false));
        assert!(!splash_shows_loading(true, true));
    }

    #[test]
    fn wordmark_runs_batch_contiguous_styles_and_preserve_columns() {
        let theme = Theme::dark();
        let lines: Vec<&str> = LOADING_WORDMARK.lines().collect();
        let columns = wordmark_columns();
        // Fully settled line collapses into a single TextRun.
        let (settled_text, settled_runs) =
            wordmark_line_runs(2, lines[2], columns, f64::INFINITY, &theme);
        assert_eq!(settled_text, lines[2]);
        assert_eq!(settled_runs.len(), 1);
        assert_eq!(settled_runs[0].len, lines[2].len());

        // Mid-decode line preserves exact column count and covers every byte.
        let (mid_text, mid_runs) = wordmark_line_runs(2, lines[2], columns, 0.25, &theme);
        assert_eq!(mid_text.chars().count(), lines[2].chars().count());
        assert_eq!(
            mid_runs.iter().map(|r| r.len).sum::<usize>(),
            mid_text.len()
        );
    }
}
