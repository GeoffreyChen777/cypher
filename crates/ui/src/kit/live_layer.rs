//! Live loaders over a cached view.
//!
//! A view embedded with gpui's `cached()` replays its last frame until it is
//! notified, so a loader inside it would either freeze or, leasing the pulse
//! clock for its host, re-render the whole host on every pulse (20 a
//! second) — for the transcript, rebuilding and laying out every visible row
//! to step a few spinner cells.
//!
//! A [`LiveLayer`] splits the two. The host renders through
//! [`LiveLayer::scope`]: on its real paints, the loaders inside only record
//! their slot (bounds, clip, look). The layer's [`LiveLayer::overlay`],
//! placed right after the cached host by an uncached parent, paints every
//! slot's current frame on every frame and leases the pulse clock for a
//! ticker that nothing observes, so pulses replay the host instead of
//! rebuilding it.
//!
//! The overlay paints above the host's content and below whatever its parent
//! paints after it, each loader under the clip and [`edge_faded`] fade it
//! painted in; an opacity the host applies around a loader is not carried
//! over.
//!
//! [`edge_faded`]: crate::kit::edge_fade::edge_faded
//!
//! Hover fades read inside the host would freeze too, and are pruned when a
//! frame goes by without a read: the scope records the keys the host read,
//! the overlay keeps them alive and re-renders the host while one is
//! mid-fade.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, ContentMask, EdgeFade, Element, ElementId, EntityId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Styled, Window, canvas,
};

use crate::kit::edge_fade;
use crate::kit::loaders::Loader;
use crate::kit::motion;

/// The loaders of one cached host view; clones share the slots.
#[derive(Clone, Default)]
pub struct LiveLayer(Rc<RefCell<LayerState>>);

#[derive(Default)]
struct LayerState {
    /// The loaders the host's last real paint placed.
    slots: Vec<Slot>,
    /// The hover-fade keys the host's last render read.
    hover_keys: Vec<String>,
    /// Number of unforwarded overlay paint passes that painted at least one
    /// visible loader slot (for deterministic animation regression tests).
    #[cfg(test)]
    painted_frames: std::cell::Cell<usize>,
}

/// One loader: where it painted, clipped and faded as its element was.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Slot {
    loader: Loader,
    bounds: Bounds<Pixels>,
    mask: ContentMask<Pixels>,
    fade: Option<EdgeFade>,
}

impl Slot {
    /// Whether any of the loader shows through its clip.
    fn visible(&self) -> bool {
        !self.bounds.intersect(&self.mask.bounds).is_empty()
    }
}

thread_local! {
    /// The layers whose host is painting right now, innermost last.
    static PAINTING: RefCell<Vec<LiveLayer>> = const { RefCell::new(Vec::new()) };
}

impl LiveLayer {
    /// Render a host view's content through the layer: call from the cached
    /// view's `render` with its whole body.
    pub fn scope(&self, render: impl FnOnce() -> AnyElement) -> AnyElement {
        let (child, hover_keys) = motion::capture_hover_reads(render);
        Scope {
            layer: self.clone(),
            child,
            hover_keys,
        }
        .into_any_element()
    }

    /// The layer's painter, to place right after the cached `host` inside
    /// the same clip and fade. Leases the pulse clock for `ticker` while any
    /// recorded loader is visible.
    pub fn overlay(&self, host: EntityId, ticker: EntityId) -> AnyElement {
        let layer = self.clone();
        canvas(
            |_, _, _| (),
            move |_, _, window, cx| layer.paint(host, ticker, window, cx),
        )
        .absolute()
        .size_0()
        .into_any_element()
    }

    /// Whether the host's last paint placed any loader.
    pub fn has_loaders(&self) -> bool {
        !self.0.borrow().slots.is_empty()
    }

    /// Drop any recorded slots and hover keys (e.g. when a cached host
    /// unmounts or switches to an uncached branch so nothing stale lingers).
    pub fn clear(&self) {
        let mut state = self.0.borrow_mut();
        state.slots.clear();
        state.hover_keys.clear();
    }

    #[cfg(test)]
    pub fn has_visible_loaders(&self) -> bool {
        self.0.borrow().slots.iter().any(Slot::visible)
    }

    #[cfg(test)]
    pub fn painted_frames(&self) -> usize {
        self.0.borrow().painted_frames.get()
    }

    /// If an enclosing cached host's [`LiveLayer`] is currently painting on
    /// this thread (and is distinct from `self`, preventing a self-nested
    /// `RefCell` borrow panic), forward our slots (clipped to `clip`,
    /// preserving each slot's `fade`) and `hover_keys` up to it so it drives
    /// them outside the outer cache instead of baking a static frame inside.
    fn forward_to_outer(&self, clip: ContentMask<Pixels>) -> bool {
        let outer = PAINTING
            .with(|painting| painting.borrow().last().cloned())
            .filter(|outer| !Rc::ptr_eq(&outer.0, &self.0));
        let Some(outer) = outer else {
            return false;
        };
        let state = self.0.borrow();
        let mut outer_state = outer.0.borrow_mut();
        for slot in &state.slots {
            outer_state.slots.push(Slot {
                mask: ContentMask {
                    bounds: slot.mask.bounds.intersect(&clip.bounds),
                },
                ..*slot
            });
        }
        outer_state
            .hover_keys
            .extend(state.hover_keys.iter().cloned());
        true
    }

    fn paint(&self, host: EntityId, ticker: EntityId, window: &mut Window, cx: &mut App) {
        {
            let state = self.0.borrow();
            motion::keep_hover_alive(&state.hover_keys);
            if motion::hover_in_flight(&state.hover_keys) {
                window.on_next_frame(move |_, cx| cx.notify(host));
            }
        }
        if self.forward_to_outer(window.content_mask()) {
            return;
        }
        let state = self.0.borrow();
        // Loaders scrolled out of view hold no lease, so the clock parks
        // when nothing visible animates.
        let mut painted_any = false;
        for slot in state.slots.iter().filter(|slot| slot.visible()) {
            painted_any = true;
            let delta = motion::pulse_delta(slot.loader.spec(), ticker, cx);
            window.with_edge_fade(slot.fade, |window| {
                window.with_content_mask(Some(slot.mask), |window| {
                    slot.loader.paint(slot.bounds, delta, window, cx);
                });
            });
        }
        #[cfg(test)]
        if painted_any {
            state.painted_frames.set(state.painted_frames.get() + 1);
        }
        #[cfg(not(test))]
        let _ = painted_any;
    }

    fn record(&self, slot: Slot) {
        self.0.borrow_mut().slots.push(slot);
    }
}

/// Paint `loader`'s current frame into `bounds`, leasing the pulse clock for
/// `view` — or, inside a live layer's host, record it for the layer instead.
pub fn paint_loader(
    loader: Loader,
    bounds: Bounds<Pixels>,
    view: EntityId,
    window: &mut Window,
    cx: &mut App,
) {
    let layer = PAINTING.with(|painting| painting.borrow().last().cloned());
    if let Some(layer) = layer {
        layer.record(Slot {
            loader,
            bounds,
            mask: window.content_mask(),
            fade: edge_fade::current(),
        });
        return;
    }
    let delta = motion::pulse_delta(loader.spec(), view, cx);
    loader.paint(bounds, delta, window, cx);
}

/// A host's content: laid out and painted as its child, with the layer
/// collecting its loaders and hover reads. It only runs on frames the host
/// renders; replayed frames skip it, keeping the last record.
struct Scope {
    layer: LiveLayer,
    child: AnyElement,
    hover_keys: Vec<String>,
}

impl IntoElement for Scope {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Scope {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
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
        // The host rendered: what it places this frame replaces the record.
        {
            let mut state = self.layer.0.borrow_mut();
            state.slots.clear();
            state.hover_keys = std::mem::take(&mut self.hover_keys);
        }
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        // Lists build their rows here, after the host's render returned.
        let (_, keys) = motion::capture_hover_reads(|| self.child.prepaint(window, cx));
        self.layer.0.borrow_mut().hover_keys.extend(keys);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        PAINTING.with(|painting| painting.borrow_mut().push(self.layer.clone()));
        let ((), keys) = motion::capture_hover_reads(|| self.child.paint(window, cx));
        PAINTING.with(|painting| painting.borrow_mut().pop());
        self.layer.0.borrow_mut().hover_keys.extend(keys);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext, Context, Entity, ParentElement, Render, div, point, px, size};

    struct PaintingGuard;

    impl Drop for PaintingGuard {
        fn drop(&mut self) {
            PAINTING.with(|painting| {
                painting.borrow_mut().pop();
            });
        }
    }

    fn push_painting(layer: &LiveLayer) -> PaintingGuard {
        PAINTING.with(|painting| painting.borrow_mut().push(layer.clone()));
        PaintingGuard
    }

    #[test]
    fn slots_outside_their_clip_are_hidden() {
        let slot = |y: f32| Slot {
            loader: Loader::Mini { cell_px: 2.0 },
            bounds: Bounds::new(point(px(10.0), px(y)), size(px(5.0), px(8.0))),
            mask: ContentMask {
                bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(50.0))),
            },
            fade: None,
        };
        assert!(slot(20.0).visible());
        assert!(slot(46.0).visible(), "partly clipped still shows");
        assert!(!slot(60.0).visible(), "scrolled out under the clip");
    }

    #[test]
    fn nested_overlay_forwards_slots_clip_mask_fade_and_hover_keys_to_outer() {
        let outer = LiveLayer::default();
        let inner = LiveLayer::default();
        let fade = EdgeFade {
            bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(80.0))),
            band: px(12.0),
            band_top: Some(px(12.0)),
            band_bottom: Some(px(16.0)),
            top: true,
            bottom: true,
            left: false,
            right: false,
        };
        let visible_slot = Slot {
            loader: Loader::Matrix { cell_px: 2.5 },
            bounds: Bounds::new(point(px(20.0), px(25.0)), size(px(10.0), px(10.0))),
            mask: ContentMask {
                bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(100.0))),
            },
            fade: Some(fade),
        };
        let clipped_out_slot = Slot {
            loader: Loader::Mini { cell_px: 2.0 },
            bounds: Bounds::new(point(px(20.0), px(70.0)), size(px(5.0), px(8.0))),
            mask: ContentMask {
                bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(100.0))),
            },
            fade: None,
        };
        {
            let mut inner_state = inner.0.borrow_mut();
            inner_state.slots.push(visible_slot);
            inner_state.slots.push(clipped_out_slot);
            inner_state.hover_keys.push("row-hover-1".into());
            inner_state.hover_keys.push("row-hover-2".into());
        }

        let outer_clip = ContentMask {
            bounds: Bounds::new(point(px(10.0), px(15.0)), size(px(50.0), px(40.0))),
        };
        let _guard = push_painting(&outer);
        assert!(
            inner.forward_to_outer(outer_clip),
            "nested overlay must forward to outer PAINTING layer"
        );

        let outer_state = outer.0.borrow();
        assert_eq!(outer_state.slots.len(), 2);
        let expected_mask = ContentMask {
            bounds: visible_slot.mask.bounds.intersect(&outer_clip.bounds),
        };
        assert_eq!(outer_state.slots[0].loader, visible_slot.loader);
        assert_eq!(outer_state.slots[0].bounds, visible_slot.bounds);
        assert_eq!(outer_state.slots[0].mask, expected_mask);
        assert_eq!(outer_state.slots[0].fade, Some(fade));
        assert!(outer_state.slots[0].visible());
        assert_eq!(outer_state.slots[1].mask, expected_mask);
        assert_eq!(outer_state.slots[1].fade, None);
        assert!(
            !outer_state.slots[1].visible(),
            "slot clipped out by outer content mask must stay hidden"
        );
        assert_eq!(
            outer_state.hover_keys,
            vec!["row-hover-1".to_string(), "row-hover-2".to_string()]
        );
    }

    #[test]
    fn self_nested_overlay_does_not_panic_or_duplicate_slots() {
        let layer = LiveLayer::default();
        let slot = Slot {
            loader: Loader::Mini { cell_px: 2.0 },
            bounds: Bounds::new(point(px(4.0), px(4.0)), size(px(5.0), px(8.0))),
            mask: ContentMask {
                bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(40.0), px(40.0))),
            },
            fade: None,
        };
        {
            let mut state = layer.0.borrow_mut();
            state.slots.push(slot);
            state.hover_keys.push("self-hover".into());
        }
        let clip = ContentMask {
            bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(40.0), px(40.0))),
        };
        let _guard = push_painting(&layer);
        assert!(
            !layer.forward_to_outer(clip),
            "self-nested layer must not forward into itself"
        );
        let state = layer.0.borrow();
        assert_eq!(state.slots.len(), 1);
        assert_eq!(state.hover_keys, vec!["self-hover".to_string()]);
    }

    struct Ticker;
    impl Render for Ticker {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            gpui::Empty
        }
    }

    struct InnerCached {
        live: LiveLayer,
        ticker: EntityId,
    }
    impl Render for InnerCached {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let ticker = self.ticker;
            self.live.scope(move || {
                div()
                    .size(px(40.0))
                    .child(crate::kit::loaders::gradient_spinner(2.5, ticker))
                    .into_any_element()
            })
        }
    }

    struct OuterCached {
        live: LiveLayer,
        inner: Entity<InnerCached>,
        inner_live: LiveLayer,
        ticker: EntityId,
        renders: usize,
    }
    impl Render for OuterCached {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let inner = self.inner.clone();
            let inner_live = self.inner_live.clone();
            let ticker = self.ticker;
            self.live.scope(move || {
                div()
                    .relative()
                    .size(px(80.0))
                    .child(
                        inner
                            .clone()
                            .cached(gpui::StyleRefinement::default().size_full()),
                    )
                    .child(inner_live.overlay(inner.entity_id(), ticker))
                    .into_any_element()
            })
        }
    }

    struct NestedRoot {
        outer: Entity<OuterCached>,
        outer_live: LiveLayer,
        ticker: Entity<Ticker>,
    }
    impl Render for NestedRoot {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .relative()
                .size(px(120.0))
                .child(
                    self.outer
                        .clone()
                        .cached(gpui::StyleRefinement::default().size_full()),
                )
                .child(
                    self.outer_live
                        .overlay(self.outer.entity_id(), self.ticker.entity_id()),
                )
                .child(div().absolute().size_0().child(self.ticker.clone()))
        }
    }

    #[gpui::test]
    fn nested_live_layers_repaint_on_pulse_through_outer_overlay(cx: &mut gpui::TestAppContext) {
        let ticker = cx.new(|_| Ticker);
        let ticker_id = ticker.entity_id();
        let inner_live = LiveLayer::default();
        let outer_live = LiveLayer::default();
        let inner = cx.new(|_| InnerCached {
            live: inner_live.clone(),
            ticker: ticker_id,
        });
        let outer = cx.new(|_| OuterCached {
            live: outer_live.clone(),
            inner: inner.clone(),
            inner_live: inner_live.clone(),
            ticker: ticker_id,
            renders: 0,
        });
        let (_root, vcx) = cx.add_window_view({
            let outer = outer.clone();
            let outer_live = outer_live.clone();
            let ticker = ticker.clone();
            move |_, _| NestedRoot {
                outer,
                outer_live,
                ticker,
            }
        });
        vcx.update(|window, cx| {
            cx.set_reduce_motion(true);
            window.refresh();
        });
        vcx.run_until_parked();

        assert_eq!(
            inner_live.painted_frames(),
            0,
            "inner overlay must forward slots instead of painting a frozen frame into outer cache"
        );
        assert!(
            outer_live.has_visible_loaders(),
            "outer LiveLayer must receive forwarded visible loader slots"
        );
        let renders_at_rest = outer.read_with(vcx, |o, _| o.renders);
        let frames_before = outer_live.painted_frames();
        assert!(frames_before >= 1);

        for _ in 0..3 {
            ticker.update(vcx, |_, cx| cx.notify());
            vcx.run_until_parked();
        }
        assert_eq!(
            outer.read_with(vcx, |o, _| o.renders),
            renders_at_rest,
            "pulse ticks must replay outer cached view without rebuilding it"
        );
        assert_eq!(
            outer_live.painted_frames(),
            frames_before + 3,
            "outer LiveLayer must paint forwarded loader slots on every pulse tick"
        );
    }

    struct SelfNestedRoot {
        live: LiveLayer,
        ticker: Entity<Ticker>,
    }
    impl Render for SelfNestedRoot {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let live = self.live.clone();
            let host = cx.entity_id();
            let ticker = self.ticker.entity_id();
            self.live.scope(move || {
                div()
                    .relative()
                    .size(px(60.0))
                    .child(crate::kit::loaders::gradient_spinner(2.5, ticker))
                    .child(live.overlay(host, ticker))
                    .into_any_element()
            })
        }
    }

    #[gpui::test]
    fn self_nested_live_layer_overlay_paints_without_panicking(cx: &mut gpui::TestAppContext) {
        let ticker = cx.new(|_| Ticker);
        let live = LiveLayer::default();
        let (_root, vcx) = cx.add_window_view({
            let live = live.clone();
            move |_, _| SelfNestedRoot { live, ticker }
        });
        vcx.update(|window, cx| {
            cx.set_reduce_motion(true);
            window.refresh();
        });
        vcx.run_until_parked();
        assert!(live.painted_frames() >= 1);
    }
}
