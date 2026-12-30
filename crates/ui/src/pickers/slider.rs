//! Reusable draggable stepped Thinking slider and divider-free soft-inset tray
//! primitives shared by the Chat Model Picker, the Computer Use session
//! popover, and `Settings → Computer Use`.

use std::{cell::Cell, rc::Rc};

use cypher_proto::{Model, ReasoningLevel};
use gpui::{
    AnyElement, Bounds, Context, MouseButton, Pixels, SharedString, div, prelude::*, px, relative,
};

use super::pure::{COMPUTER_USE_REASONING_LEVELS, reasoning_label};
use crate::kit::theme::{Theme, ink};

type Measured = Rc<Cell<Option<Bounds<Pixels>>>>;

/// Per-slider interactive drag state owned by the enclosing view (`Pickers` or
/// `ComputerUsePage`).
#[derive(Clone, Default)]
pub(crate) struct ThinkingSliderState {
    bounds: Measured,
    dragging: bool,
    drag_preview: Option<ReasoningLevel>,
}

impl ThinkingSliderState {
    pub(crate) fn new() -> Self {
        Self {
            bounds: Rc::new(Cell::new(None)),
            dragging: false,
            drag_preview: None,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.dragging = false;
        self.drag_preview = None;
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

/// Resolve the Thinking levels offered for a dedicated Computer Use model:
/// narrows [`COMPUTER_USE_REASONING_LEVELS`] (`Minimal / Low / Medium`) to the
/// model's advertised subset when the model advertises a non-empty intersection,
/// otherwise uses all three standard Computer Use levels.
pub(crate) fn cu_reasoning_levels_for_model(model: Option<&Model>) -> Vec<ReasoningLevel> {
    if let Some(model) = model
        && !model.reasoning_levels.is_empty()
    {
        let subset: Vec<ReasoningLevel> = COMPUTER_USE_REASONING_LEVELS
            .iter()
            .copied()
            .filter(|level| model.reasoning_levels.contains(level))
            .collect();
        if !subset.is_empty() {
            return subset;
        }
    }
    COMPUTER_USE_REASONING_LEVELS.to_vec()
}

/// Divider-free soft inset tray (`ink(0.036)`, `rounded(10px)`, NO hairline
/// border) placed at the bottom of unified model and Computer Use pickers.
pub(crate) fn soft_inset_tray() -> gpui::Div {
    div()
        .flex_none()
        .mx(px(8.0))
        .mt(px(4.0))
        .px(px(11.0))
        .py(px(10.0))
        .rounded(px(10.0))
        .bg(ink(0.036))
        .flex()
        .flex_col()
        .gap(px(8.0))
}

/// Borderless soft option pill (`25px` height, `rounded(7px)`, `ink(0.045)`
/// idle / `ink(0.13)` active) used for both Chat model options and CU options.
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

/// Subtle red-tinted compact `Stop` pill shown in the CU session popover only
/// while this session currently holds the active desktop lock.
pub(crate) fn soft_danger_pill(theme: &Theme) -> gpui::Div {
    let hover_bg = theme.danger.opacity(0.22);
    div()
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
        .font_weight(gpui::FontWeight::MEDIUM)
        .bg(theme.danger.opacity(0.14))
        .text_color(theme.danger)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
}

/// Compact `25×25` borderless icon button for the right-aligned `⚙` settings
/// action inside the CU soft inset tray.
pub(crate) fn soft_icon_pill(theme: &Theme) -> gpui::Div {
    let hover_text = theme.text;
    div()
        .flex_none()
        .ml_auto()
        .size(px(25.0))
        .rounded(px(7.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(ink(0.045))
        .text_color(theme.text_muted)
        .cursor_pointer()
        .hover(move |s| s.bg(ink(0.085)).text_color(hover_text))
}

/// Render a draggable stepped Thinking slider inside a soft inset tray.
///
/// Clicking anywhere on the track, clicking any tick label below, or dragging
/// horizontally snaps cleanly across `levels` while keeping the enclosing
/// popover open.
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
    cx: &mut Context<V>,
) -> Option<AnyElement> {
    if levels.is_empty() {
        return None;
    }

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
    let fraction = slider_fraction(active_ix, levels.len());
    let compact_ticks = levels.len() >= 5;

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
    let count = levels.len();
    let fill_color = if disabled {
        ink(0.18)
    } else {
        theme.text.opacity(0.68)
    };
    let thumb_color = if disabled {
        theme.text_muted.opacity(0.5)
    } else {
        theme.text
    };

    let rail = div()
        .flex_1()
        .h_full()
        .mx(px(7.0))
        .relative()
        .flex()
        .items_center()
        .child(
            gpui::canvas(
                move |bounds, _, _| measure.set(Some(bounds)),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        // Base track
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .h(px(4.0))
                .rounded_full()
                .bg(ink(0.10)),
        )
        // Active filled segment
        .child(
            div()
                .absolute()
                .left_0()
                .w(relative(fraction))
                .h(px(4.0))
                .rounded_full()
                .bg(fill_color),
        )
        // Step tick dots
        .children((0..count).map(|ix| {
            let dot_frac = slider_fraction(ix, count);
            let filled = ix <= active_ix;
            div()
                .absolute()
                .left(relative(dot_frac))
                .ml(px(-2.0))
                .size(px(4.0))
                .rounded_full()
                .bg(if filled {
                    if disabled {
                        ink(0.24)
                    } else {
                        theme.text.opacity(0.85)
                    }
                } else {
                    ink(0.20)
                })
        }))
        // Draggable thumb
        .child(
            div()
                .absolute()
                .left(relative(fraction))
                .ml(px(-7.0))
                .size(px(14.0))
                .rounded_full()
                .bg(thumb_color)
                .border_1()
                .border_color(theme.surface_overlay.opacity(0.7))
                .shadow_sm(),
        );

    let track_id = SharedString::from(format!("{id_prefix}-track"));
    let track_selector = format!("{id_prefix}-track");
    let mut track = div()
        .id(track_id)
        .debug_selector(move || track_selector.clone())
        .w_full()
        .h(px(24.0))
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .child(rail);

    if disabled {
        track = track.cursor_default();
    } else {
        let levels_down = levels.to_vec();
        let levels_move = levels.to_vec();
        let levels_up = levels.to_vec();
        let levels_up_out = levels.to_vec();
        track = track
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    window.prevent_default();
                    let st = get_state(this);
                    st.dragging = true;
                    if let Some(level) = st.level_at(event.position.x, &levels_down) {
                        st.drag_preview = Some(level);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                    let st = get_state(this);
                    if st.dragging && event.pressed_button == Some(MouseButton::Left) {
                        let next = st.level_at(event.position.x, &levels_move);
                        if next.is_some() && next != st.drag_preview {
                            st.drag_preview = next;
                            cx.notify();
                        }
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseUpEvent, _, cx| {
                    let st = get_state(this);
                    if !st.dragging {
                        return;
                    }
                    st.dragging = false;
                    let picked = st
                        .level_at(event.position.x, &levels_up)
                        .or(st.drag_preview);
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
                    let st = get_state(this);
                    if !st.dragging {
                        return;
                    }
                    st.dragging = false;
                    let picked = st
                        .level_at(event.position.x, &levels_up_out)
                        .or(st.drag_preview);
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
    fn cu_reasoning_levels_narrows_when_model_advertises_subset() {
        let empty = Model {
            id: "gemini-4-flash".into(),
            label: "Gemini 4 Flash".into(),
            description: None,
            group_detail: None,
            reasoning_levels: Vec::new(),
            options: Vec::new(),
        };
        assert_eq!(
            cu_reasoning_levels_for_model(Some(&empty)),
            vec![
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
            ]
        );
        let narrowed = Model {
            reasoning_levels: vec![ReasoningLevel::Low, ReasoningLevel::Medium, ReasoningLevel::High],
            ..empty.clone()
        };
        assert_eq!(
            cu_reasoning_levels_for_model(Some(&narrowed)),
            vec![ReasoningLevel::Low, ReasoningLevel::Medium]
        );
        let disjoint = Model {
            reasoning_levels: vec![ReasoningLevel::High, ReasoningLevel::Max],
            ..empty
        };
        assert_eq!(
            cu_reasoning_levels_for_model(Some(&disjoint)),
            vec![
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
            ]
        );
    }
}
