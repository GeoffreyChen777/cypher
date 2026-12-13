//! [`edge_faded`] — wraps a child so its whole subtree paints inside a
//! [`gpui::EdgeFade`] scope: primitives fade by vertical distance to the
//! wrapper's own top/bottom edges (per-glyph granularity — a true static
//! gradient, unlike whole-row opacity). Built for the GLASS sidebar's scroll
//! fade: over a see-through blurred backdrop no painted overlay can fade
//! content out, because "what is behind the window" is not a paintable color.

use std::cell::RefCell;

use gpui::{
    AnyElement, App, Bounds, EdgeFade, Element, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, ScrollHandle, Window, point, px,
};

thread_local! {
    /// The fades of the [`EdgeFaded`] wrappers painting right now, innermost
    /// last (gpui applies only the innermost).
    static PAINTING: RefCell<Vec<EdgeFade>> = const { RefCell::new(Vec::new()) };
}

/// The fade applied to whatever paints right now, for painters that replay
/// it later (a [`LiveLayer`](crate::kit::live_layer::LiveLayer)).
pub fn current() -> Option<EdgeFade> {
    PAINTING.with(|painting| painting.borrow().last().copied())
}

/// Fade the child's content at its own edges: `top`/`bottom` select which
/// edges (pass the "is there hidden overflow" flags), `band` is the ramp
/// height in px. Horizontal edges via [`EdgeFaded::fade_left`] /
/// [`EdgeFaded::fade_right`].
pub fn edge_faded(band: f32, top: bool, bottom: bool, child: impl IntoElement) -> EdgeFaded {
    EdgeFaded {
        band,
        band_top: None,
        band_bottom: None,
        top,
        bottom,
        left: false,
        right: false,
        right_inset: 0.0,
        within_enclosing: false,
        scroll_x: None,
        child: child.into_any_element(),
    }
}

/// `inner` as one scope with the fade it is painted inside: gpui applies a
/// single scope (the innermost), so a wrapper that fades its own sides would
/// otherwise switch off the enclosing scroll fade at its top and bottom. Each
/// edge comes from the scope that turns it on, `inner` first; the left and
/// right edges come as a pair, and share one band.
pub fn composed(inner: EdgeFade, outer: Option<EdgeFade>) -> EdgeFade {
    let Some(outer) = outer else {
        return inner;
    };
    let sides = if inner.left || inner.right {
        &inner
    } else {
        &outer
    };
    let top = if inner.top { &inner } else { &outer };
    let bottom = if inner.bottom { &inner } else { &outer };
    EdgeFade {
        bounds: Bounds::from_corners(
            point(sides.bounds.left(), top.bounds.top()),
            point(sides.bounds.right(), bottom.bounds.bottom()),
        ),
        band: sides.band,
        band_top: Some(top.band_top.unwrap_or(top.band)),
        band_bottom: Some(bottom.band_bottom.unwrap_or(bottom.band)),
        top: top.top,
        bottom: bottom.bottom,
        left: sides.left,
        right: sides.right,
    }
}

pub struct EdgeFaded {
    band: f32,
    band_top: Option<f32>,
    band_bottom: Option<f32>,
    top: bool,
    bottom: bool,
    left: bool,
    right: bool,
    right_inset: f32,
    within_enclosing: bool,
    scroll_x: Option<ScrollHandle>,
    child: AnyElement,
}

impl EdgeFaded {
    pub fn fade_left(mut self, on: bool) -> Self {
        self.left = on;
        self
    }

    pub fn fade_right(mut self, on: bool) -> Self {
        self.right = on;
        self
    }

    /// Put the right fade's edge `inset` px in from the wrapper's right
    /// edge: content is gone by there, and stays gone past it — a mask for
    /// whatever overlays the wrapper's right end, which leaves the layout
    /// alone.
    pub fn right_inset(mut self, inset: f32) -> Self {
        self.right_inset = inset.max(0.0);
        self
    }

    /// Keep the fade this wrapper paints inside ([`composed`]) instead of
    /// replacing it.
    pub fn within_enclosing(mut self) -> Self {
        self.within_enclosing = true;
        self
    }

    /// Override the ramp height at the TOP edge only. Asymmetric bands let
    /// content fade across chrome of different heights — a short titlebar
    /// above vs a tall composer stack below.
    pub fn band_top(mut self, px: f32) -> Self {
        self.band_top = Some(px);
        self
    }

    /// [`Self::band_top`], for the bottom edge.
    pub fn band_bottom(mut self, px: f32) -> Self {
        self.band_bottom = Some(px);
        self
    }

    /// Gate [`Self::fade_left`]/[`Self::fade_right`] on the handle's x
    /// overflow, read at PAINT time — after the tracked div's prepaint has
    /// clamped the offset for this frame. Render-time gating rides the LAST
    /// frame's offset, which goes stale on the final frame of a content
    /// shrink: prepaint clamps the offset to fit, nothing re-renders, and a
    /// fade with no overflow sticks on screen (user report). `left`/`right`
    /// become enables; the handle decides per frame (the right-pane
    /// surface-tab strip).
    pub fn fade_overflow_x(mut self, handle: &ScrollHandle) -> Self {
        self.scroll_x = Some(handle.clone());
        self
    }
}

impl Element for EdgeFaded {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (top, bottom) = (self.top, self.bottom);
        let (mut left, mut right) = (self.left, self.right);
        if let Some(scroll) = &self.scroll_x {
            let scrolled = -f32::from(scroll.offset().x);
            let max_scroll = f32::from(scroll.max_offset().x);
            left &= scrolled > 1.0;
            right &= scrolled < max_scroll - 1.0;
        }
        let mut faded = bounds;
        if right {
            faded.size.width = px((f32::from(faded.size.width) - self.right_inset).max(0.0));
        }
        let fade = (top || bottom || left || right).then(|| EdgeFade {
            bounds: faded,
            band: px(self.band),
            band_top: self.band_top.map(px),
            band_bottom: self.band_bottom.map(px),
            top,
            bottom,
            left,
            right,
        });
        let Some(mut fade) = fade else {
            self.child.paint(window, cx);
            return;
        };
        if self.within_enclosing {
            fade = composed(fade, current());
        }
        PAINTING.with(|painting| painting.borrow_mut().push(fade));
        window.with_edge_fade(Some(fade), |window| self.child.paint(window, cx));
        PAINTING.with(|painting| painting.borrow_mut().pop());
    }
}

impl IntoElement for EdgeFaded {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    fn fade(x: f32, y: f32, w: f32, h: f32) -> EdgeFade {
        EdgeFade {
            bounds: Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
            band: px(32.0),
            band_top: None,
            band_bottom: None,
            top: false,
            bottom: false,
            left: false,
            right: false,
        }
    }

    /// A side fade inside a scroll fade keeps the scroll fade's top and
    /// bottom (edges, bands) and brings its own right edge.
    #[test]
    fn a_side_fade_keeps_the_scroll_fade_around_it() {
        let scroll = EdgeFade {
            top: true,
            bottom: true,
            band: px(24.0),
            band_bottom: Some(px(60.0)),
            ..fade(0.0, 40.0, 800.0, 500.0)
        };
        let side = EdgeFade {
            right: true,
            ..fade(100.0, 200.0, 300.0, 17.0)
        };
        let both = composed(side, Some(scroll));
        assert_eq!(both.bounds.left(), px(100.0));
        assert_eq!(both.bounds.right(), px(400.0));
        assert_eq!(both.bounds.top(), px(40.0));
        assert_eq!(both.bounds.bottom(), px(540.0));
        assert!(both.top && both.bottom && both.right && !both.left);
        assert_eq!(both.band, px(32.0));
        assert_eq!(both.band_top, Some(px(24.0)));
        assert_eq!(both.band_bottom, Some(px(60.0)));
        // Alone, it is itself.
        let alone = composed(side, None);
        assert_eq!(alone.bounds, side.bounds);
        assert!(alone.right && !alone.top && !alone.bottom);
    }
}
