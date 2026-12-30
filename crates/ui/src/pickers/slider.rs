//! Reusable macOS 26 Liquid Glass draggable stepped Thinking slider, divider-free
//! soft-inset tray, and Control Center–style Computer Use icon tile primitives
//! shared by the Chat Model Picker, the Computer Use session popover, and
//! `Settings → Computer Use`.

use std::{cell::Cell, rc::Rc, time::Instant};

use cypher_proto::{Model, ReasoningLevel};
use gpui::{
    AnyElement, AnyView, App, Bounds, Context, MouseButton, Pixels, SharedString, Window, div,
    prelude::*, px, relative,
};

use super::pure::reasoning_label;
use crate::kit::{
    icons, motion,
    theme::{Theme, ink},
};

type Measured = Rc<Cell<Option<Bounds<Pixels>>>>;

/// Drag payload tagging an active Thinking slider scrub by its `id_prefix`.
struct ThinkingSliderDrag(&'static str);

/// Zero-size drag ghost — the swollen Liquid Glass lens itself tracks the scrub.
struct SliderDragGhost;

impl gpui::Render for SliderDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// Per-slider interactive drag & Liquid Glass press-spring state owned by the
/// enclosing view (`Pickers` or `ComputerUsePage`).
#[derive(Clone, Default)]
pub(crate) struct ThinkingSliderState {
    bounds: Measured,
    dragging: bool,
    drag_preview: Option<ReasoningLevel>,
    pressed: bool,
    press_anim: Option<(f32, Instant)>,
}

impl ThinkingSliderState {
    pub(crate) fn new() -> Self {
        Self {
            bounds: Rc::new(Cell::new(None)),
            dragging: false,
            drag_preview: None,
            pressed: false,
            press_anim: None,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.dragging = false;
        self.drag_preview = None;
        self.pressed = false;
        self.press_anim = None;
    }

    /// Evaluate the thumb's press spring (`0.0` resting capsule → `1.0` held
    /// Liquid Glass lens, with slight overshoot) and whether it has settled.
    pub(crate) fn press_progress(&self, reduced_motion: bool) -> (f32, bool) {
        self.press_progress_at(Instant::now(), reduced_motion)
    }

    pub(crate) fn press_progress_at(&self, now: Instant, reduced_motion: bool) -> (f32, bool) {
        let target = if self.pressed { 1.0 } else { 0.0 };
        let Some((from, at)) = self.press_anim else {
            return (target, true);
        };
        if reduced_motion {
            return (target, true);
        }
        let elapsed = now.saturating_duration_since(at).as_secs_f32();
        motion::spring(from, target, elapsed)
    }

    pub(crate) fn set_pressed(&mut self, pressed: bool, reduced_motion: bool) -> bool {
        self.set_pressed_at(pressed, Instant::now(), reduced_motion)
    }

    pub(crate) fn set_pressed_at(
        &mut self,
        pressed: bool,
        now: Instant,
        reduced_motion: bool,
    ) -> bool {
        if self.pressed == pressed {
            return false;
        }
        let (from, _) = self.press_progress_at(now, reduced_motion);
        self.pressed = pressed;
        self.press_anim = if reduced_motion {
            None
        } else {
            Some((from, now))
        };
        true
    }

    fn level_at(&self, x: Pixels, levels: &[ReasoningLevel]) -> Option<ReasoningLevel> {
        let bounds = self.bounds.get()?;
        let ix = slider_step_index(
            f32::from(x),
            f32::from(bounds.left()),
            f32::from(bounds.size.width),
            levels.len(),
        );
        levels.get(ix).copied()
    }
}

/// Snap an X coordinate against a horizontal track `[left, left + width]` to
/// the nearest step index in `0..count`.
pub(crate) fn slider_step_index(x: f32, left: f32, width: f32, count: usize) -> usize {
    if count <= 1 || !x.is_finite() || !left.is_finite() || !width.is_finite() || width <= 0.0 {
        return 0;
    }
    let ratio = ((x - left) / width).clamp(0.0, 1.0);
    let raw = (ratio * (count - 1) as f32).round();
    (raw as usize).min(count - 1)
}

/// Normalized track position in `[0.0, 1.0]` for step `index` out of `count`.
pub(crate) fn slider_fraction(index: usize, count: usize) -> f32 {
    if count <= 1 {
        return 0.5;
    }
    (index.min(count - 1) as f32) / ((count - 1) as f32)
}

/// Stable lowercase slug for `debug_selector` IDs on Thinking slider ticks.
pub(crate) fn reasoning_slug(level: ReasoningLevel) -> &'static str {
    match level {
        ReasoningLevel::Minimal => "minimal",
        ReasoningLevel::Low => "low",
        ReasoningLevel::Medium => "medium",
        ReasoningLevel::High => "high",
        ReasoningLevel::XHigh => "xhigh",
        ReasoningLevel::Max => "max",
        ReasoningLevel::Ultra => "ultra",
        ReasoningLevel::Ultracode => "ultracode",
        ReasoningLevel::Ultrathink => "ultrathink",
    }
}

/// Compact tick label under the slider track (keeps 5-6 step ladders crisp on
/// a 360px popover while the header shows the full [`reasoning_label`]).
pub(crate) fn reasoning_tick_label(level: ReasoningLevel, compact: bool) -> &'static str {
    if !compact {
        return reasoning_label(level);
    }
    match level {
        ReasoningLevel::Minimal => "Min",
        ReasoningLevel::Low => "Low",
        ReasoningLevel::Medium => "Med",
        ReasoningLevel::High => "High",
        ReasoningLevel::XHigh => "XHigh",
        ReasoningLevel::Max => "Max",
        ReasoningLevel::Ultra => "Ultra",
        ReasoningLevel::Ultracode => "UCode",
        ReasoningLevel::Ultrathink => "UThink",
    }
}

/// Resolve the Thinking levels offered for a dedicated Computer Use model,
/// matching [`super::Pickers::trait_ladder`]: returns the model's advertised
/// `reasoning_levels` verbatim (no Medium cap), falling back to
/// `harness_levels` when the model omits its own list, or empty when Follow
/// chat / disabled / ladder-less.
pub(crate) fn cu_reasoning_levels_for_model(
    model: Option<&Model>,
    harness_levels: &[ReasoningLevel],
) -> Vec<ReasoningLevel> {
    let Some(model) = model else {
        return Vec::new();
    };
    if !model.reasoning_levels.is_empty() {
        return model.reasoning_levels.clone();
    }
    harness_levels.to_vec()
}

/// Divider-free soft inset tray (`ink(0.036)`, `rounded(10px)`, NO hairline
/// border) placed at the bottom of unified model and Computer Use pickers.
pub(crate) fn soft_inset_tray() -> gpui::Div {
    div()
        .flex_none()
        .mx(px(8.0))
        .mt(px(6.0))
        .px(px(11.0))
        .py(px(10.0))
        .rounded(px(10.0))
        .bg(ink(0.036))
        .flex()
        .flex_col()
        .gap(px(8.0))
}

/// Borderless soft option pill (`25px` height, `rounded(7px)`, `ink(0.045)`
/// idle / `ink(0.13)` active) used for Chat model options (`Fast` / `1M` /
/// `Agent` / `Plan`).
pub(crate) fn soft_option_pill(theme: &Theme, active: bool, disabled: bool) -> gpui::Div {
    let mut pill = div()
        .flex_none()
        .h(px(25.0))
        .px(px(9.0))
        .rounded(px(7.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(5.0))
        .text_size(px(11.5))
        .font_weight(if active {
            gpui::FontWeight::MEDIUM
        } else {
            gpui::FontWeight::NORMAL
        })
        .bg(if active && !disabled {
            ink(0.13)
        } else {
            ink(0.045)
        })
        .text_color(if disabled {
            theme.text_faint
        } else if active {
            theme.text
        } else {
            theme.text_muted
        });
    if disabled {
        pill = pill.opacity(0.55).cursor_default();
    } else {
        let hover_text = theme.text;
        let hover_bg = if active { ink(0.16) } else { ink(0.085) };
        pill = pill
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg).text_color(hover_text));
    }
    pill
}

/// Shared tooltip copy `(title, detail)` for Computer Use option tiles, the
/// active-lock `Stop` bar, and the `⚙` settings button.
pub(crate) const CU_TOOLTIP_DEFAULT: (&str, &str) = (
    "Use default settings",
    "Reset this session to Settings → Computer Use defaults",
);
pub(crate) const CU_TOOLTIP_FOLLOW_CHAT_SESSION: (&str, &str) = (
    "Follow chat model",
    "Use this chat's model directly instead of a separate Computer Use model",
);
pub(crate) const CU_TOOLTIP_FOLLOW_CHAT_SETTINGS: (&str, &str) = (
    "Follow chat model",
    "Use each chat's own model instead of a separate default Computer Use model",
);
pub(crate) const CU_TOOLTIP_BACKGROUND_ONLY: (&str, &str) = (
    "Background only",
    "Operate windows in the background only — never steal focus or take over mouse & keyboard",
);
pub(crate) const CU_TOOLTIP_CURSOR: (&str, &str) = (
    "Show virtual cursor",
    "Display Cypher's on-screen pointer during actions (the top Esc bar always stays visible)",
);
pub(crate) const CU_TOOLTIP_STOP: (&str, &str) = (
    "Stop Computer Use",
    "Immediately stop active desktop control and release the lock",
);
pub(crate) const CU_TOOLTIP_SETTINGS: (&str, &str) = (
    "Computer Use settings",
    "Manage permissions, default model, and blocked apps",
);

/// Structured two-line hover tooltip card shared by the Computer Use session
/// popover and `Settings → Computer Use` option buttons.
pub(crate) struct CuOptionTooltip {
    pub(crate) title: SharedString,
    pub(crate) detail: SharedString,
}

/// Fixed card width for [`CuOptionTooltip`].
///
/// GPUI lays out `.tooltip(...)` views with `AvailableSpace::min_size()`
/// (`MinContent`), where GPUI's `TextElement` leaves `wrap_width = None` unless
/// an ancestor establishes a definite width. Setting an explicit `.w(...)`
/// (with `.max_w(...)` and `.overflow_hidden()` as a safety net) ensures Taffy
/// propagates a definite `214px` content width (`236 - 2*10 padding - 2*1 border`)
/// to both text blocks so multi-line descriptions always wrap cleanly.
const CU_TOOLTIP_WIDTH_PX: f32 = 236.0;

impl gpui::Render for CuOptionTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        motion::fade_quick(
            "cu-option-tooltip",
            div()
                .debug_selector(|| "cu-option-tooltip".into())
                .w(px(CU_TOOLTIP_WIDTH_PX))
                .max_w(px(CU_TOOLTIP_WIDTH_PX))
                .overflow_hidden()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.surface_overlay)
                .shadow_md()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .debug_selector(|| "cu-option-tooltip-title".into())
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(self.title.clone()),
                )
                .child(
                    div()
                        .debug_selector(|| "cu-option-tooltip-detail".into())
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .text_color(theme.text_muted)
                        .child(self.detail.clone()),
                ),
        )
    }
}

/// Build a GPUI `.tooltip(...)` view factory for a Computer Use option button.
pub(crate) fn cu_option_tooltip(
    title: &'static str,
    detail: &'static str,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| {
        cx.new(|_| CuOptionTooltip {
            title: title.into(),
            detail: detail.into(),
        })
        .into()
    }
}

/// macOS Control Center–style vertical icon tile (`56px` height, `rounded(10px)`,
/// borderless neutral ink) shared by the CU session popover (4-column grid)
/// and `Settings → Computer Use` (3-column grid).
pub(crate) fn cu_icon_tile(
    theme: &Theme,
    group: &'static str,
    icon_path: &'static str,
    label: &'static str,
    active: bool,
    disabled: bool,
) -> gpui::Div {
    let text_color = if disabled {
        theme.text_faint
    } else if active {
        theme.text
    } else {
        theme.text_muted
    };
    let hover_text = theme.text;
    let icon = icons::icon(icon_path)
        .size(px(16.0))
        .flex_none()
        .text_color(text_color)
        .when(!disabled, |s| {
            s.group_hover(group, move |st| st.text_color(hover_text))
        });
    let mut tile = div()
        .group(group)
        .flex_1()
        .min_w_0()
        .h(px(56.0))
        .rounded(px(10.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(5.0))
        .bg(if active && !disabled {
            ink(0.13)
        } else {
            ink(0.036)
        })
        .text_color(text_color)
        .child(icon)
        .child(
            div()
                .text_size(px(11.0))
                .line_height(px(13.0))
                .font_weight(if active && !disabled {
                    gpui::FontWeight::MEDIUM
                } else {
                    gpui::FontWeight::NORMAL
                })
                .child(SharedString::from(label)),
        );
    if disabled {
        tile = tile.opacity(0.45).cursor_default();
    } else {
        let hover_bg = if active { ink(0.16) } else { ink(0.075) };
        tile = tile
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg).text_color(hover_text));
    }
    tile
}

/// Full-width soft red stop bar shown above the CU icon tiles ONLY while the
/// current session holds the active desktop lock.
pub(crate) fn cu_stop_bar(theme: &Theme) -> gpui::Div {
    let hover_bg = theme.danger.opacity(0.22);
    div()
        .w_full()
        .h(px(34.0))
        .rounded(px(9.0))
        .bg(theme.danger.opacity(0.14))
        .text_color(theme.danger)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(
            icons::icon(icons::CLOSE_CIRCLE)
                .size(px(15.0))
                .flex_none()
                .text_color(theme.danger),
        )
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .child("Stop"),
        )
}

/// Render a macOS 26 Liquid Glass draggable stepped Thinking slider inside a
/// soft inset tray (1:1 visual & spring-lens parity with the Session date
/// filter slider in `shell/sidebar.rs`).
///
/// At rest the thumb is a crisp capsule; pressed or dragged, it springs into a
/// frosted glass lens (`1.45×` magnification, `2.5px` backdrop blur, specular
/// rim & top sheen) that magnifies the rail, filled segment, and discrete stop
/// dots beneath it. Clicking anywhere on the track, clicking any tick label
/// below, or dragging across (or past) the track ends snaps cleanly across
/// `levels` while keeping the enclosing popover open.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_thinking_slider<V: 'static>(
    id_prefix: &'static str,
    levels: &[ReasoningLevel],
    selected: Option<ReasoningLevel>,
    disabled: bool,
    state: &ThinkingSliderState,
    theme: &Theme,
    get_state: fn(&mut V) -> &mut ThinkingSliderState,
    on_commit: fn(&mut V, ReasoningLevel, &mut Context<V>),
    window: &mut Window,
    cx: &mut Context<V>,
) -> Option<AnyElement> {
    if levels.is_empty() {
        return None;
    }

    // Geometry constants matching `shell/sidebar.rs::render_sidebar_time_slider`.
    const TRACK_H: f32 = 24.0;
    const RAIL: f32 = 5.0;
    const DOT_DROP: f32 = 8.0;
    const DOT: f32 = 2.0;
    const REST: (f32, f32) = (22.0, 14.0);
    const HELD: (f32, f32) = (36.0, 24.0);
    const ZOOM: f32 = 1.45;
    const BLUR: f32 = 2.5;
    let mid = TRACK_H / 2.0;

    let displayed = if !disabled {
        state
            .drag_preview
            .filter(|lvl| levels.contains(lvl))
            .or_else(|| selected.filter(|lvl| levels.contains(lvl)))
            .unwrap_or(levels[0])
    } else {
        selected
            .filter(|lvl| levels.contains(lvl))
            .unwrap_or(levels[0])
    };
    let active_ix = levels
        .iter()
        .position(|&lvl| lvl == displayed)
        .unwrap_or(0);
    let count = levels.len();
    let fraction = slider_fraction(active_ix, count);
    let compact_ticks = count >= 5;

    let reduced = motion::reduced_motion(cx);
    let (press, settled) = if disabled {
        (0.0, true)
    } else {
        state.press_progress(reduced)
    };
    if !settled {
        window.request_animation_frame();
    }
    let glass = press.clamp(0.0, 1.0);

    let value_selector = format!("{id_prefix}-value");
    let header = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(if disabled {
                    theme.text_faint
                } else {
                    theme.text_muted
                })
                .child("Thinking"),
        )
        .child(
            div()
                .id(SharedString::from(value_selector.clone()))
                .debug_selector(move || value_selector.clone())
                .text_size(px(11.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(if disabled {
                    theme.text_faint
                } else {
                    theme.text
                })
                .child(SharedString::from(reasoning_label(displayed))),
        );

    let measure = state.bounds.clone();
    let track_w = state.bounds.get().map_or(0.0, |b| f32::from(b.size.width));
    let rail = theme.hairline(0.10);
    let fill = if disabled {
        theme.text_faint.opacity(0.45)
    } else {
        theme.text_faint
    };
    let dot = theme.hairline(0.28);
    let stop_at = |ix: usize| slider_fraction(ix, count);

    let dots = (0..count).map(|ix| {
        div()
            .absolute()
            .top(px(mid + DOT_DROP - DOT / 2.0))
            .left(relative(stop_at(ix)))
            .ml(px(-DOT / 2.0))
            .size(px(DOT))
            .rounded_full()
            .bg(dot)
    });

    // Thumb: resting capsule → Liquid Glass lens on a spring. Sizes ride the
    // spring (with overshoot); colours and lens contents blend on `glass`.
    let w = motion::lerp(REST.0, HELD.0, press);
    let h = motion::lerp(REST.1, HELD.1, press);
    let dark = theme.appearance.is_dark();
    let capsule = if dark {
        gpui::hsla(0.0, 0.0, 0.92, 1.0)
    } else {
        gpui::white()
    };
    let veil = theme
        .surface_overlay
        .opacity(if dark { 0.55 } else { 0.62 });
    let body = motion::mix(capsule, veil, glass);
    let shadow = |alpha: f32, y: f32, blur: f32| gpui::BoxShadow {
        color: gpui::black().opacity(alpha),
        offset: gpui::point(px(0.0), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.0),
        inset: false,
    };
    let inner = |color: gpui::Hsla, x: f32, y: f32, blur: f32| gpui::BoxShadow {
        color,
        offset: gpui::point(px(x), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.0),
        inset: true,
    };
    let shadows = vec![
        // Rest: crisp contact shadow under the capsule.
        shadow(0.22 * (1.0 - glass), 0.5, 1.5),
        shadow(0.10 * (1.0 - glass), 1.0, 4.0),
        // Held: floating lens drop shadow.
        shadow(0.16 * glass, 3.0, 10.0),
    ];

    // Inside the lens: magnify the rail, filled segment, and dots covered by
    // the capsule silhouette about the thumb's centre.
    let zoom = motion::lerp(1.0, ZOOM, glass);
    let centre = fraction * track_w;
    let to_lens = |x: f32| (x - centre) * zoom + w / 2.0;
    let band = |from: f32, to: f32, color: gpui::Hsla| {
        div()
            .absolute()
            .left(px(to_lens(from)))
            .w(px((to - from) * zoom))
            .top(px(h / 2.0 - RAIL * zoom / 2.0))
            .h(px(RAIL * zoom))
            .rounded_full()
            .bg(color)
    };
    let radius = h / 2.0;
    let dot_y = DOT_DROP * zoom;
    let inset_at_dot = radius - (radius * radius - dot_y * dot_y).max(0.0).sqrt();
    let lens_dots = (0..count).filter_map(|ix| {
        let x = to_lens(stop_at(ix) * track_w);
        let size = DOT * zoom;
        (x - size / 2.0 >= inset_at_dot && x + size / 2.0 <= w - inset_at_dot).then(|| {
            div()
                .absolute()
                .left(px(x - size / 2.0))
                .top(px(h / 2.0 + dot_y - size / 2.0))
                .size(px(size))
                .rounded_full()
                .bg(dot)
        })
    });
    let lens = div()
        .absolute()
        .inset_0()
        .opacity(glass)
        .child(band(0.0, track_w, rail))
        .child(band(0.0, centre, fill))
        .children(lens_dots);

    // Over the backdrop blur: specular rim, inner refraction shadows, and top sheen.
    let rim = div()
        .absolute()
        .inset_0()
        .rounded_full()
        .border_1()
        .border_color(motion::mix(
            theme.hairline(0.12),
            gpui::white().opacity(if dark { 0.35 } else { 0.85 }),
            glass,
        ))
        .shadow(vec![
            inner(gpui::white().opacity(0.95 * glass), 0.0, 1.0, 1.5),
            inner(gpui::black().opacity(0.10 * glass), 0.0, -1.0, 2.0),
            inner(gpui::white().opacity(0.55 * glass), 0.0, 0.0, 4.0),
        ])
        .when(glass > 0.0, |el| {
            el.child(div().absolute().inset_0().rounded_full().opacity(glass).bg(
                gpui::linear_gradient(
                    180.0,
                    gpui::linear_color_stop(gpui::white().opacity(0.35), 0.0),
                    gpui::linear_color_stop(gpui::white().opacity(0.0), 0.55),
                ),
            ))
        });

    let thumb = div()
        .absolute()
        .top(px(mid - h / 2.0))
        .left(relative(fraction))
        .ml(px(-w / 2.0))
        .w(px(w))
        .h(px(h))
        .rounded_full()
        .overflow_hidden()
        .shadow(shadows)
        .child(div().absolute().inset_0().rounded_full().bg(body))
        .when(glass > 0.0, |el| el.child(lens))
        .child(crate::kit::frost::frosted_always(
            h / 2.0,
            BLUR * glass,
            rim,
        ));

    let rail_box = div()
        .relative()
        .w_full()
        .h(px(TRACK_H))
        .child(
            gpui::canvas(
                move |bounds, _, _| measure.set(Some(bounds)),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(mid - RAIL / 2.0))
                .h(px(RAIL))
                .rounded_full()
                .bg(rail),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .top(px(mid - RAIL / 2.0))
                .w(relative(fraction))
                .h(px(RAIL))
                .rounded_full()
                .bg(fill),
        )
        .children(dots)
        .child(thumb);

    let track_id = SharedString::from(format!("{id_prefix}-track"));
    let track_selector = format!("{id_prefix}-track");
    let mut track = div()
        .id(track_id)
        .debug_selector(move || track_selector.clone())
        .w_full()
        .px(px(REST.0 / 2.0))
        .child(rail_box);

    if disabled {
        track = track.cursor_default();
    } else {
        let levels_down = levels.to_vec();
        let levels_drag = levels.to_vec();
        let levels_move = levels.to_vec();
        let levels_up = levels.to_vec();
        let levels_up_out = levels.to_vec();
        track = track
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    window.prevent_default();
                    let reduced = motion::reduced_motion(cx);
                    let st = get_state(this);
                    st.dragging = true;
                    st.set_pressed(true, reduced);
                    if let Some(level) = st.level_at(event.position.x, &levels_down) {
                        st.drag_preview = Some(level);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_drag(ThinkingSliderDrag(id_prefix), |_, _, _, cx| {
                cx.new(|_| SliderDragGhost)
            })
            .on_drag_move(cx.listener(
                move |this, event: &gpui::DragMoveEvent<ThinkingSliderDrag>, window, cx| {
                    if event.drag(cx).0 != id_prefix {
                        return;
                    }
                    let reduced = motion::reduced_motion(cx);
                    if event.event.pressed_button != Some(MouseButton::Left) {
                        cx.stop_active_drag(window);
                        let st = get_state(this);
                        if st.dragging || st.pressed {
                            st.dragging = false;
                            st.set_pressed(false, reduced);
                            let pending = st.drag_preview.take();
                            if let Some(level) = pending {
                                on_commit(this, level, cx);
                            } else {
                                cx.notify();
                            }
                        }
                        return;
                    }
                    let st = get_state(this);
                    st.dragging = true;
                    let pressed_changed = st.set_pressed(true, reduced);
                    let next = st.level_at(event.event.position.x, &levels_drag);
                    if next.is_some() && next != st.drag_preview {
                        st.drag_preview = next;
                        cx.notify();
                    } else if pressed_changed {
                        cx.notify();
                    }
                },
            ))
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                    let reduced = motion::reduced_motion(cx);
                    let st = get_state(this);
                    if st.dragging && event.pressed_button == Some(MouseButton::Left) {
                        let next = st.level_at(event.position.x, &levels_move);
                        if next.is_some() && next != st.drag_preview {
                            st.drag_preview = next;
                            cx.notify();
                        }
                    } else if (st.dragging || st.pressed)
                        && event.pressed_button != Some(MouseButton::Left)
                    {
                        // A release the up listeners missed (e.g. swallowed by drag
                        // machinery or released outside the window): release the lens
                        // and commit any pending preview cleanly.
                        st.dragging = false;
                        st.set_pressed(false, reduced);
                        let pending = st.drag_preview.take();
                        if let Some(level) = pending {
                            on_commit(this, level, cx);
                        } else {
                            cx.notify();
                        }
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseUpEvent, _, cx| {
                    let reduced = motion::reduced_motion(cx);
                    let st = get_state(this);
                    if !st.dragging && !st.pressed {
                        return;
                    }
                    let was_dragging = st.dragging;
                    st.dragging = false;
                    st.set_pressed(false, reduced);
                    let picked = if was_dragging {
                        st.level_at(event.position.x, &levels_up)
                            .or(st.drag_preview)
                    } else {
                        None
                    };
                    st.drag_preview = None;
                    if let Some(level) = picked {
                        on_commit(this, level, cx);
                    } else {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseUpEvent, _, cx| {
                    let reduced = motion::reduced_motion(cx);
                    let st = get_state(this);
                    if !st.dragging && !st.pressed {
                        return;
                    }
                    let was_dragging = st.dragging;
                    st.dragging = false;
                    st.set_pressed(false, reduced);
                    let picked = if was_dragging {
                        st.level_at(event.position.x, &levels_up_out)
                            .or(st.drag_preview)
                    } else {
                        None
                    };
                    st.drag_preview = None;
                    if let Some(level) = picked {
                        on_commit(this, level, cx);
                    } else {
                        cx.notify();
                    }
                }),
            );
    }

    let ticks = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(2.0))
        .children(levels.iter().copied().enumerate().map(|(ix, level)| {
            let is_active = ix == active_ix;
            let slug = reasoning_slug(level);
            let tick_id = SharedString::from(format!("{id_prefix}-{slug}"));
            let tick_selector = format!("{id_prefix}-{slug}");
            let label = reasoning_tick_label(level, compact_ticks);
            let mut tick = div()
                .id(tick_id)
                .debug_selector(move || tick_selector.clone())
                .px(px(2.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .text_size(px(10.0))
                .font_weight(if is_active && !disabled {
                    gpui::FontWeight::MEDIUM
                } else {
                    gpui::FontWeight::NORMAL
                })
                .text_color(if disabled {
                    theme.text_faint
                } else if is_active {
                    theme.text
                } else {
                    theme.text_muted.opacity(0.65)
                })
                .child(SharedString::from(label));
            if !disabled {
                let hover_text = theme.text;
                tick = tick
                    .cursor_pointer()
                    .hover(move |s| s.text_color(hover_text))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        get_state(this).reset();
                        on_commit(this, level, cx);
                    }));
            }
            tick
        }));

    let root_id = SharedString::from(format!("{id_prefix}-slider"));
    let root_selector = format!("{id_prefix}-slider");
    Some(
        div()
            .id(root_id)
            .debug_selector(move || root_selector.clone())
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .when(disabled, |el| el.opacity(0.55))
            .child(header)
            .child(track)
            .child(ticks)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn slider_step_index_clamps_and_snaps_cleanly() {
        assert_eq!(slider_step_index(0.0, 0.0, 100.0, 0), 0);
        assert_eq!(slider_step_index(50.0, 0.0, 100.0, 1), 0);
        assert_eq!(slider_step_index(-20.0, 10.0, 100.0, 3), 0);
        assert_eq!(slider_step_index(10.0, 10.0, 100.0, 3), 0);
        assert_eq!(slider_step_index(34.0, 10.0, 100.0, 3), 0);
        assert_eq!(slider_step_index(36.0, 10.0, 100.0, 3), 1);
        assert_eq!(slider_step_index(60.0, 10.0, 100.0, 3), 1);
        assert_eq!(slider_step_index(86.0, 10.0, 100.0, 3), 2);
        assert_eq!(slider_step_index(250.0, 10.0, 100.0, 3), 2);
        assert_eq!(slider_step_index(f32::NAN, 10.0, 100.0, 3), 0);
        assert_eq!(slider_step_index(50.0, 10.0, 0.0, 3), 0);
    }

    #[test]
    fn cu_reasoning_levels_preserves_full_model_ladder_and_harness_fallback() {
        let bare = Model {
            id: "claude-haiku-5-5".into(),
            label: "Claude Haiku 5.5".into(),
            description: None,
            group_detail: None,
            reasoning_levels: Vec::new(),
            options: Vec::new(),
        };

        // Follow chat / disabled (`None`) always yields empty even if harness has levels.
        assert_eq!(
            cu_reasoning_levels_for_model(None, &[ReasoningLevel::Low, ReasoningLevel::High]),
            Vec::new()
        );

        // Model with full ladder preserves every level above Medium verbatim.
        let five_step = Model {
            reasoning_levels: vec![
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
            ],
            ..bare.clone()
        };
        assert_eq!(
            cu_reasoning_levels_for_model(Some(&five_step), &[ReasoningLevel::Low]),
            vec![
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
            ]
        );

        let high_tiers = Model {
            reasoning_levels: vec![
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::Max,
                ReasoningLevel::Ultra,
                ReasoningLevel::Ultracode,
                ReasoningLevel::Ultrathink,
            ],
            ..bare.clone()
        };
        assert_eq!(
            cu_reasoning_levels_for_model(Some(&high_tiers), &[]),
            vec![
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::Max,
                ReasoningLevel::Ultra,
                ReasoningLevel::Ultracode,
                ReasoningLevel::Ultrathink,
            ]
        );

        // Empty model levels falls back to harness levels, or empty when neither has levels.
        assert_eq!(
            cu_reasoning_levels_for_model(
                Some(&bare),
                &[
                    ReasoningLevel::Low,
                    ReasoningLevel::Medium,
                    ReasoningLevel::High,
                ]
            ),
            vec![
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
            ]
        );
        assert_eq!(cu_reasoning_levels_for_model(Some(&bare), &[]), Vec::new());
    }

    #[test]
    fn thinking_slider_press_state_machine_and_spring_settling() {
        let mut state = ThinkingSliderState::new();
        let t0 = Instant::now();

        // Resting state starts settled at 0.0.
        assert!(!state.pressed);
        assert_eq!(state.press_progress_at(t0, false), (0.0, true));

        // Pressing transitions false -> true once; duplicate press is a no-op.
        assert!(state.set_pressed_at(true, t0, false));
        assert!(!state.set_pressed_at(true, t0 + Duration::from_millis(5), false));
        assert!(state.pressed);
        assert!(state.press_anim.is_some());

        // Mid-flight spring moves past 0 and is not yet settled.
        let (mid_val, mid_settled) =
            state.press_progress_at(t0 + Duration::from_millis(24), false);
        assert!(!mid_settled);
        assert!(mid_val > 0.0, "spring should advance on press, got {mid_val}");

        // After enough time the spring settles cleanly at 1.0.
        let (held_val, held_settled) =
            state.press_progress_at(t0 + Duration::from_secs(2), false);
        assert!(held_settled);
        assert!(
            (held_val - 1.0).abs() <= 1e-3,
            "held spring should settle at 1.0, got {held_val}"
        );

        // Releasing mid-flight captures the current spring value and settles back to 0.0.
        let t_release = t0 + Duration::from_millis(40);
        let (before_release, _) = state.press_progress_at(t_release, false);
        assert!(state.set_pressed_at(false, t_release, false));
        assert!(!state.pressed);
        assert!(
            (state.press_anim.unwrap().0 - before_release).abs() <= 1e-4,
            "release spring must start from live mid-flight value"
        );
        let (rest_val, rest_settled) =
            state.press_progress_at(t_release + Duration::from_secs(2), false);
        assert!(rest_settled);
        assert!(
            rest_val.abs() <= 1e-3,
            "release spring should settle at 0.0, got {rest_val}"
        );

        // Reduced motion snaps directly without scheduling an animation.
        assert!(state.set_pressed_at(true, t0, true));
        assert!(state.press_anim.is_none());
        assert_eq!(state.press_progress_at(t0, true), (1.0, true));
        assert!(state.set_pressed_at(false, t0, true));
        assert_eq!(state.press_progress_at(t0, true), (0.0, true));

        // Reset clears every interactive field.
        state.dragging = true;
        state.drag_preview = Some(ReasoningLevel::High);
        state.set_pressed_at(true, t0, false);
        state.reset();
        assert!(!state.dragging);
        assert_eq!(state.drag_preview, None);
        assert!(!state.pressed);
        assert!(state.press_anim.is_none());
    }

    struct SliderHarness {
        levels: Vec<ReasoningLevel>,
        selected: ReasoningLevel,
        disabled: bool,
        slider: ThinkingSliderState,
        commits: Vec<ReasoningLevel>,
    }

    impl SliderHarness {
        fn commit(&mut self, level: ReasoningLevel, cx: &mut Context<Self>) {
            self.selected = level;
            self.commits.push(level);
            cx.notify();
        }
    }

    impl gpui::Render for SliderHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::of(cx).clone();
            let slider = render_thinking_slider(
                "test-thinking",
                &self.levels,
                Some(self.selected),
                self.disabled,
                &self.slider,
                &theme,
                |this| &mut this.slider,
                SliderHarness::commit,
                window,
                cx,
            );
            div()
                .w(px(340.0))
                .p(px(12.0))
                .child(soft_inset_tray().children(slider))
        }
    }

    fn redraw_slider(visual: &mut gpui::VisualTestContext) {
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear();
        });
        visual.run_until_parked();
    }

    #[gpui::test]
    fn thinking_slider_click_drag_and_missed_release_fallback(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        });
        let window = cx.open_window(gpui::size(px(400.0), px(200.0)), |_, _| SliderHarness {
            levels: vec![
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::Max,
            ],
            selected: ReasoningLevel::Low,
            disabled: false,
            slider: ThinkingSliderState::new(),
            commits: Vec::new(),
        });
        let view = window.root(cx).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        redraw_slider(&mut visual);

        let track = visual
            .debug_bounds("test-thinking-track")
            .expect("slider track");

        // 1. Click center of track -> snaps to Medium and unpresses.
        visual.simulate_click(track.center(), Default::default());
        redraw_slider(&mut visual);
        view.read_with(&visual, |v, _| {
            assert_eq!(v.selected, ReasoningLevel::Medium);
            assert!(!v.slider.pressed);
            assert!(!v.slider.dragging);
            assert_eq!(v.slider.drag_preview, None);
        });

        // 2. Press on left edge -> pressed=true & drag_preview=Minimal; drag to right edge & release -> commits Max and unpresses.
        let left_pt = gpui::point(track.left() + px(8.0), track.center().y);
        let right_pt = gpui::point(track.right() - px(4.0), track.center().y);
        visual.simulate_mouse_down(left_pt, MouseButton::Left, Default::default());
        redraw_slider(&mut visual);
        view.read_with(&visual, |v, _| {
            assert!(v.slider.pressed);
            assert!(v.slider.dragging);
            assert_eq!(v.slider.drag_preview, Some(ReasoningLevel::Minimal));
        });
        visual.simulate_mouse_move(right_pt, Some(MouseButton::Left), Default::default());
        visual.simulate_mouse_up(right_pt, MouseButton::Left, Default::default());
        redraw_slider(&mut visual);
        view.read_with(&visual, |v, _| {
            assert_eq!(v.selected, ReasoningLevel::Max);
            assert!(!v.slider.pressed);
            assert!(!v.slider.dragging);
            assert_eq!(v.slider.drag_preview, None);
        });

        // 3a. Missed MouseUp fallback during an active drag (e.g. button released
        //     outside the window): `on_drag_move` with no button held cancels drag,
        //     releases the lens, and commits the live drag preview.
        let mid_pt = track.center();
        let mid_nudge = gpui::point(mid_pt.x + px(1.0), mid_pt.y);
        visual.simulate_mouse_down(left_pt, MouseButton::Left, Default::default());
        redraw_slider(&mut visual);
        visual.simulate_mouse_move(mid_pt, Some(MouseButton::Left), Default::default());
        visual.simulate_mouse_move(mid_nudge, Some(MouseButton::Left), Default::default());
        redraw_slider(&mut visual);
        view.read_with(&visual, |v, _| {
            assert!(v.slider.pressed);
            assert_eq!(v.slider.drag_preview, Some(ReasoningLevel::Medium));
        });
        visual.simulate_mouse_move(mid_pt, None, Default::default());
        redraw_slider(&mut visual);
        view.read_with(&visual, |v, _| {
            assert!(
                !v.slider.pressed,
                "active-drag fallback must release pressed lens when button is up"
            );
            assert!(!v.slider.dragging);
            assert_eq!(v.selected, ReasoningLevel::Medium);
        });

        // 3b. Missed MouseUp fallback without crossing drag threshold:
        //     `on_mouse_move` with no button held releases lens and commits preview.
        visual.simulate_mouse_down(left_pt, MouseButton::Left, Default::default());
        redraw_slider(&mut visual);
        view.read_with(&visual, |v, _| {
            assert!(v.slider.pressed);
            assert_eq!(v.slider.drag_preview, Some(ReasoningLevel::Minimal));
        });
        visual.simulate_mouse_move(left_pt, None, Default::default());
        redraw_slider(&mut visual);
        view.read_with(&visual, |v, _| {
            assert!(
                !v.slider.pressed,
                "fallback mouse_move must release pressed lens"
            );
            assert!(!v.slider.dragging);
            assert_eq!(v.selected, ReasoningLevel::Minimal);
        });

        // 4. Disabled slider stays resting and ignores clicks.
        let commits_before = view.read_with(&visual, |v, _| v.commits.len());
        view.update(&mut visual, |v, cx| {
            v.disabled = true;
            cx.notify();
        });
        redraw_slider(&mut visual);
        visual.simulate_click(right_pt, Default::default());
        redraw_slider(&mut visual);
        view.read_with(&visual, |v, _| {
            assert!(!v.slider.pressed);
            assert!(!v.slider.dragging);
            assert_eq!(v.commits.len(), commits_before);
        });
    }

    #[gpui::test]
    fn cu_option_tooltip_builds_and_renders_all_copy_entries(cx: &mut gpui::TestAppContext) {
        let entries: [(&str, &str, &str); 7] = [
            (
                "default",
                CU_TOOLTIP_DEFAULT.0,
                CU_TOOLTIP_DEFAULT.1,
            ),
            (
                "follow-session",
                CU_TOOLTIP_FOLLOW_CHAT_SESSION.0,
                CU_TOOLTIP_FOLLOW_CHAT_SESSION.1,
            ),
            (
                "follow-settings",
                CU_TOOLTIP_FOLLOW_CHAT_SETTINGS.0,
                CU_TOOLTIP_FOLLOW_CHAT_SETTINGS.1,
            ),
            (
                "background-only",
                CU_TOOLTIP_BACKGROUND_ONLY.0,
                CU_TOOLTIP_BACKGROUND_ONLY.1,
            ),
            ("cursor", CU_TOOLTIP_CURSOR.0, CU_TOOLTIP_CURSOR.1),
            ("stop", CU_TOOLTIP_STOP.0, CU_TOOLTIP_STOP.1),
            ("settings", CU_TOOLTIP_SETTINGS.0, CU_TOOLTIP_SETTINGS.1),
        ];

        assert_eq!(
            CU_TOOLTIP_DEFAULT,
            (
                "Use default settings",
                "Reset this session to Settings → Computer Use defaults",
            )
        );
        assert_eq!(
            CU_TOOLTIP_FOLLOW_CHAT_SESSION,
            (
                "Follow chat model",
                "Use this chat's model directly instead of a separate Computer Use model",
            )
        );
        assert_eq!(
            CU_TOOLTIP_FOLLOW_CHAT_SETTINGS,
            (
                "Follow chat model",
                "Use each chat's own model instead of a separate default Computer Use model",
            )
        );
        assert_eq!(
            CU_TOOLTIP_BACKGROUND_ONLY,
            (
                "Background only",
                "Operate windows in the background only — never steal focus or take over mouse & keyboard",
            )
        );
        assert_eq!(
            CU_TOOLTIP_CURSOR,
            (
                "Show virtual cursor",
                "Display Cypher's on-screen pointer during actions (the top Esc bar always stays visible)",
            )
        );
        assert_eq!(
            CU_TOOLTIP_STOP,
            (
                "Stop Computer Use",
                "Immediately stop active desktop control and release the lock",
            )
        );
        assert_eq!(
            CU_TOOLTIP_SETTINGS,
            (
                "Computer Use settings",
                "Manage permissions, default model, and blocked apps",
            )
        );

        struct MinSizeTooltipHost {
            tooltip: AnyView,
            measured_root: Rc<Cell<Option<gpui::Size<Pixels>>>>,
        }

        impl gpui::Render for MinSizeTooltipHost {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let tooltip = self.tooltip.clone();
                let measured_root = self.measured_root.clone();
                gpui::canvas(
                    move |_bounds, window, cx| {
                        let mut element = tooltip.clone().into_any_element();
                        let size =
                            element.layout_as_root(gpui::AvailableSpace::min_size(), window, cx);
                        measured_root.set(Some(size));
                        element.prepaint_at(gpui::Point::default(), window, cx);
                        element
                    },
                    |_bounds, mut element, window, cx| {
                        element.paint(window, cx);
                    },
                )
                .size_full()
            }
        }

        for appearance in [
            crate::kit::theme::Appearance::Dark,
            crate::kit::theme::Appearance::Light,
        ] {
            cx.update(|cx| {
                cx.set_reduce_motion(true);
                cx.set_global(Theme::for_appearance(appearance));
            });

            for (name, title, detail) in entries {
                let factory = cu_option_tooltip(title, detail);
                let measured_root = Rc::new(Cell::new(None));
                let measured_for_view = measured_root.clone();
                let window = cx.open_window(gpui::size(px(640.0), px(240.0)), |window, cx| {
                    let tooltip = factory(window, cx);
                    let entity = tooltip
                        .clone()
                        .downcast::<CuOptionTooltip>()
                        .expect("factory must produce CuOptionTooltip view");
                    assert_eq!(entity.read(cx).title.as_ref(), title, "{name} title");
                    assert_eq!(entity.read(cx).detail.as_ref(), detail, "{name} detail");
                    MinSizeTooltipHost {
                        tooltip,
                        measured_root: measured_for_view,
                    }
                });
                let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
                redraw_slider(&mut visual);
                let root_size = measured_root
                    .get()
                    .unwrap_or_else(|| panic!("{name} root must be measured in {appearance:?}"));
                let card = visual
                    .debug_bounds("cu-option-tooltip")
                    .unwrap_or_else(|| panic!("{name} tooltip must render in {appearance:?}"));
                let title_bounds = visual
                    .debug_bounds("cu-option-tooltip-title")
                    .unwrap_or_else(|| panic!("{name} title must render in {appearance:?}"));
                let detail_bounds = visual
                    .debug_bounds("cu-option-tooltip-detail")
                    .unwrap_or_else(|| panic!("{name} detail must render in {appearance:?}"));
                let root_w = f32::from(root_size.width);
                let root_h = f32::from(root_size.height);
                let card_w = f32::from(card.size.width);
                let card_h = f32::from(card.size.height);
                let title_w = f32::from(title_bounds.size.width);
                let title_h = f32::from(title_bounds.size.height);
                let detail_w = f32::from(detail_bounds.size.width);
                let detail_h = f32::from(detail_bounds.size.height);
                assert!(
                    (235.0..=236.5).contains(&root_w) && (235.0..=236.5).contains(&card_w),
                    "{name} tooltip width under AvailableSpace::min_size() must be ~236px, got root={root_w} card={card_w}"
                );
                assert!(
                    title_w <= card_w - 20.0 && detail_w <= card_w - 20.0,
                    "{name} text boxes must not overflow card horizontally: title_w={title_w} detail_w={detail_w} card_w={card_w}"
                );
                assert!(
                    title_h >= 12.0
                        && detail_bounds.right() <= card.right() - px(10.0)
                        && detail_bounds.bottom() <= card.bottom() - px(7.0),
                    "{name} detail bounds {detail_bounds:?} must stay inside card padding box {card:?}"
                );
                assert!(
                    detail_h >= 28.0,
                    "{name} detail text must wrap to >= 2 lines (>= 28px), got detail_h={detail_h}"
                );
                assert!(
                    card_h >= 52.0 && root_h >= 52.0 && (card_h - root_h).abs() <= 0.5,
                    "{name} tooltip card height must fit title + wrapped detail without clipping (>= 52px), got root_h={root_h} card_h={card_h}"
                );
            }
        }
    }

    #[gpui::test]
    fn cu_option_tooltip_hover_popup_wraps_under_real_gpui_tooltip_path(
        cx: &mut gpui::TestAppContext,
    ) {
        struct HoverTarget {
            title: &'static str,
            detail: &'static str,
        }

        impl gpui::Render for HoverTarget {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .p(px(24.0))
                    .child(
                        div()
                            .id("cu-tooltip-hover-target")
                            .debug_selector(|| "cu-tooltip-hover-target".into())
                            .size(px(80.0))
                            .tooltip(cu_option_tooltip(self.title, self.detail)),
                    )
            }
        }

        cx.update(|cx| {
            cx.set_reduce_motion(true);
            cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        });

        let cases = [
            ("background-only", CU_TOOLTIP_BACKGROUND_ONLY),
            ("cursor", CU_TOOLTIP_CURSOR),
            ("follow-session", CU_TOOLTIP_FOLLOW_CHAT_SESSION),
        ];

        for (name, (title, detail)) in cases {
            let window = cx.open_window(gpui::size(px(640.0), px(320.0)), |_, _| HoverTarget {
                title,
                detail,
            });
            let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
            redraw_slider(&mut visual);

            let target = visual
                .debug_bounds("cu-tooltip-hover-target")
                .expect("hover target bounds");
            visual.simulate_mouse_move(target.center(), None, Default::default());
            visual.executor().advance_clock(Duration::from_millis(600));
            redraw_slider(&mut visual);

            let card = visual
                .debug_bounds("cu-option-tooltip")
                .unwrap_or_else(|| panic!("{name} real hover tooltip must appear"));
            let detail_bounds = visual
                .debug_bounds("cu-option-tooltip-detail")
                .unwrap_or_else(|| panic!("{name} real hover tooltip detail must appear"));
            let card_w = f32::from(card.size.width);
            let card_h = f32::from(card.size.height);
            let detail_w = f32::from(detail_bounds.size.width);
            let detail_h = f32::from(detail_bounds.size.height);
            assert!(
                (235.0..=236.5).contains(&card_w),
                "{name} real hover tooltip width must be ~236px, got {card_w}"
            );
            assert!(
                detail_w <= card_w - 20.0,
                "{name} real hover detail width must not overflow card: detail_w={detail_w} card_w={card_w}"
            );
            assert!(
                detail_bounds.right() <= card.right() - px(10.0)
                    && detail_bounds.bottom() <= card.bottom() - px(7.0),
                "{name} real hover detail {detail_bounds:?} must stay within card padding box {card:?}"
            );
            assert!(
                detail_h >= 28.0,
                "{name} real hover detail must wrap to >= 2 lines (>= 28px), got {detail_h}"
            );
            assert!(
                card_h >= 52.0,
                "{name} real hover card height must fit wrapped detail (>= 52px), got {card_h}"
            );
        }
    }
}
