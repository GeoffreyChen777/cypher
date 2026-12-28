//! A session tile's right dock — the surface host (t3code RightPanelTabs):
//! Git diff / Files / Side chat tabs bound to the tile's session, hidden by
//! default, drag-resizable, with its own surface tab strip in its top row.
//! Terminals live only in the tile's bottom dock ([`super::session`]).

use super::session::{SessionSlot, SlotId};
use super::*;

/// One dock surface tab: a git-diff page (each tab its own [`Changes`]
/// viewer — multiple diff panels, user request), a file browser/editor over
/// the chat's checkout ([`FilesPanel`]), a temporary Side Chat, or a page
/// from the chat ([`crate::artifacts::ArtifactPanel`]). `Picker` is the
/// empty state ("Open a surface").
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DockSurface {
    #[default]
    Picker,
    Diff(u64),
    Files(u64),
    SideChat(u64),
    Artifact(u64),
}

/// A tile's right dock state. Everything defaults CLOSED (user request —
/// a default-open pane popped open on every session you visited): opening
/// is an explicit act, remembered by the tile for the rest of the app run; a
/// fresh open with no surface tabs lands on the picker.
pub(super) struct Dock {
    pub(super) open: bool,
    /// Which surface tab renders; validated against the live tab list each
    /// frame (a closed tab falls back gracefully).
    pub(super) active: DockSurface,
    /// Ordered surface tabs (drag-reorderable; stale entries are skipped at
    /// read time).
    pub(super) surfaces: Vec<DockSurface>,
    /// Takeover (the dock's expand button): the dock fills the session area
    /// and the conversation column collapses to zero. View state — never
    /// persisted, reset on close.
    pub(super) expanded: bool,
    /// Open/close/expand width tween.
    pub(super) tween: Option<WidthTween>,
    /// In-flight surface-tab drag (slide animation state).
    pub(super) tab_drag: Option<DockTabDragState>,
    /// Surface-tab strip scroll (the strip overflows horizontally, t3
    /// ScrollArea-style; drag drop-math reads the offset back out).
    pub(super) tab_scroll: gpui::ScrollHandle,
    /// The rail shows every button while hovered; otherwise only the
    /// necessary ones ([`Shell::render_session_rail`]).
    pub(super) rail_hovered: bool,
    /// The pointer is over the rail's card now (`rail_hovered` lags it on
    /// the way out).
    pub(super) rail_inside: bool,
    /// Bumped on every rail hover change, so a delayed collapse drops when
    /// the pointer came back.
    pub(super) rail_hover_seq: u64,
    /// The rail's expand/collapse tween: whether it is (heading) expanded,
    /// its progress when that last changed, and since when.
    pub(super) rail_shown: bool,
    pub(super) rail_from: f32,
    pub(super) rail_since: Option<std::time::Instant>,
    /// What the collapsed rail showed when it started to expand: those
    /// buttons stay first, where they were, until it has collapsed again
    /// ([`rail_order`]). `None` while collapsed.
    pub(super) rail_pins: Option<RailPins>,
}

impl Dock {
    pub(super) fn new() -> Self {
        Self {
            open: false,
            active: DockSurface::Picker,
            surfaces: Vec::new(),
            expanded: false,
            tween: None,
            tab_drag: None,
            tab_scroll: gpui::ScrollHandle::new(),
            rail_hovered: false,
            rail_inside: false,
            rail_hover_seq: 0,
            rail_shown: false,
            rail_from: 0.0,
            rail_since: None,
            rail_pins: None,
        }
    }
}

/// What the collapsed rail shows besides the side panel toggle: the
/// terminal while open (or where there is no dock), the zoom while
/// zoomed, and the side panel's shown surface.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct RailPins {
    pub(super) terminal: bool,
    pub(super) zoom: bool,
    pub(super) surface: Option<DockSurface>,
}

/// One button of the rail's card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RailItem {
    Terminal,
    Dock,
    Split,
    Zoom,
    Surface(DockSurface),
    Plus,
}

impl RailItem {
    /// Whether the collapsed rail shows it under `pins`.
    fn pinned(self, pins: RailPins) -> bool {
        match self {
            Self::Dock => true,
            Self::Terminal => pins.terminal,
            Self::Zoom => pins.zoom,
            Self::Surface(surface) => pins.surface == Some(surface),
            Self::Split | Self::Plus => false,
        }
    }

    /// Surfaces and the `+` sit apart from the tile actions, a divider
    /// between them.
    fn is_surface(self) -> bool {
        matches!(self, Self::Surface(_) | Self::Plus)
    }
}

/// The rail's buttons top-down: what the collapsed rail shows (`pins`)
/// first, in their usual order, then the rest in theirs. Expanding only
/// adds buttons under the ones already shown, so the button under the
/// pointer never moves away (user request). `available` is every button
/// in the usual order. Pure.
fn rail_order(available: &[RailItem], pins: RailPins) -> Vec<RailItem> {
    let (mut head, tail): (Vec<_>, Vec<_>) = available.iter().partition(|item| item.pinned(pins));
    head.extend(tail);
    head
}

/// The surfaces the rail's draggable column holds: every row but the
/// pinned one, which stays at the top. Pure.
fn rail_column(rows: &[DockSurface], pins: Option<RailPins>) -> Vec<DockSurface> {
    let pinned = pins.and_then(|pins| pins.surface);
    rows.iter()
        .copied()
        .filter(|s| Some(*s) != pinned)
        .collect()
}

/// Move the `column` surface at `from` to `to` inside `surfaces`: the
/// column's entries keep their places in `surfaces` and swap contents, so
/// what the column leaves out (the pinned surface, stale entries) stays
/// put. Returns whether anything moved. Pure.
fn reorder_dock_column(
    surfaces: &mut [DockSurface],
    column: &[DockSurface],
    from: usize,
    to: usize,
) -> bool {
    let mut moved = column.to_vec();
    if !reorder_dock_surfaces(&mut moved, from, to) {
        return false;
    }
    let mut next = moved.into_iter();
    for surface in surfaces.iter_mut() {
        if column.contains(surface)
            && let Some(new) = next.next()
        {
            *surface = new;
        }
    }
    true
}

/// How long the rail stays expanded after the pointer leaves it.
const RAIL_COLLAPSE_DELAY: std::time::Duration = std::time::Duration::from_millis(250);

/// The rail's expand/collapse tween.
const RAIL_MOTION: motion::MotionSpec = motion::COLLAPSE;

/// The rail's expansion (0 collapsed, 1 expanded) at `now`.
fn rail_progress(dock: &Dock, now: std::time::Instant) -> f32 {
    let to = if dock.rail_shown { 1.0 } else { 0.0 };
    match dock.rail_since {
        Some(since) => {
            let raw = now.duration_since(since).as_secs_f32() / RAIL_MOTION.total().as_secs_f32();
            motion::lerp(dock.rail_from, to, RAIL_MOTION.progress(raw))
        }
        None => to,
    }
}

/// How the rail lays out this frame.
#[derive(Clone, Copy, PartialEq)]
enum RailPhase {
    /// The necessary buttons only.
    Collapsed,
    /// Every button; the surfaces as their draggable column.
    Expanded,
    /// Every button, the extra ones revealed this far (0..1) into the tween.
    Animating(f32),
}

impl RailPhase {
    /// How much of a button shows: an `extra` (expanded-only) one is gone
    /// collapsed and partly revealed while animating; the rest always show.
    fn shown(self, extra: bool) -> f32 {
        match self {
            Self::Collapsed if extra => 0.0,
            Self::Animating(p) if extra => p,
            _ => 1.0,
        }
    }
}

/// One column of the rail, its items [`RAIL_GAP`] apart. While the rail
/// animates, a partly shown item grows from nothing (its height, and the gap
/// before it), fading with it, so everything below glides.
///
/// The gaps are padding, not a flex `gap` cancelled by negative margins:
/// taffy sizes a column around negative margins wrongly (it scales them by
/// the item's height), so the card shrank to its padding mid-tween and its
/// buttons spilled out over the transcript.
struct RailStack {
    phase: RailPhase,
    /// Each item and the gap above it.
    items: Vec<(AnyElement, f32)>,
    /// The most any item so far shows.
    shown: f32,
}

impl RailStack {
    fn new(phase: RailPhase) -> Self {
        Self {
            phase,
            items: Vec::new(),
            shown: 0.0,
        }
    }

    /// Add a `height`-tall button that shows `shown` (0 skips it).
    fn push(&mut self, el: impl IntoElement, shown: f32, height: f32) {
        if shown >= 1.0 {
            self.place(el.into_any_element(), shown);
        } else if shown > 0.0 {
            let reveal = div()
                .flex_none()
                .h(px(height * shown))
                .overflow_hidden()
                .opacity(shown)
                .child(el);
            self.place(reveal.into_any_element(), shown);
        }
    }

    /// The gap above an item is as open as it is and as anything above it
    /// is: none before the first, all of it between two shown items.
    fn place(&mut self, el: AnyElement, shown: f32) {
        let gap = RAIL_GAP * shown.min(self.shown);
        self.shown = self.shown.max(shown);
        self.items.push((el, gap));
    }

    /// Settled, a plain flex `gap`; animating, padding above each item.
    fn into_div(self) -> gpui::Div {
        let column = div().flex().flex_col().items_center();
        if !matches!(self.phase, RailPhase::Animating(_)) {
            return column
                .gap(px(RAIL_GAP))
                .children(self.items.into_iter().map(|(el, _)| el));
        }
        column.children(self.items.into_iter().map(|(el, gap)| {
            div()
                .flex_none()
                .flex()
                .flex_col()
                .items_center()
                .pt(px(gap))
                .child(el)
        }))
    }
}

/// Drag marker for a dock's width handle.
pub(super) struct DockResize(pub(super) SlotId);

/// The dragged surface-tab payload (strip reorder).
struct DockTabDrag {
    slot: SlotId,
    from: usize,
    title: SharedString,
}

/// Live drag-over state for the surface-tab strip — the terminal drawer's
/// [`crate::terminal::panel`] DragState, ported: `epoch` keys the 150ms
/// slide-animation restarts as the hovered slot changes.
pub(super) struct DockTabDragState {
    from: usize,
    over: usize,
    epoch: usize,
    prev_over: usize,
}

/// Ghost chip following the pointer while a surface tab drags.
struct SurfaceTabGhost {
    title: SharedString,
}

impl Render for SurfaceTabGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        div()
            .h(px(RIGHT_TAB_HEIGHT))
            .w(px(112.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .rounded(px(RIGHT_TAB_RADIUS))
            .bg(theme.surface_raised)
            .border_1()
            .border_color(theme.border_strong)
            .text_size(px(11.5))
            .text_color(theme.text)
            .opacity(0.85)
            .child(div().truncate().child(self.title.clone()))
    }
}

/// The drag-drop spec for the dock surface tab strip: move the surface at
/// `from` to `to` (both must be in bounds and distinct). Pure so the reorder
/// behaviour — including mixed diff/files/side-chat strips — is testable
/// without a live shell. Returns whether the strip changed.
pub fn reorder_dock_surfaces(tabs: &mut [DockSurface], from: usize, to: usize) -> bool {
    if from < tabs.len() && to < tabs.len() && from != to {
        let surface = tabs[from];
        if from < to {
            tabs.copy_within(from + 1..=to, from);
            tabs[to] = surface;
        } else {
            tabs.copy_within(to..from, to + 1);
            tabs[to] = surface;
        }
        true
    } else {
        false
    }
}

/// The dock's minimum width inside a session area. Narrower than the old
/// right pane's `RIGHT_PANE_MIN` (settings): a tile holds far less than a window, and a
/// half-window tile should keep its chat beside the dock.
pub const DOCK_MIN_WIDTH: f32 = 280.0;

/// Whether a session area this wide is too narrow for the chat column and
/// the dock side by side — the dock then takes the area over (decision 6).
pub fn dock_takes_over(area_width: f32) -> bool {
    area_width < session::CHAT_MIN_WIDTH + DOCK_MIN_WIDTH
}

/// A dock size as a fraction of the session area's `extent` (what a session
/// remembers); `None` before the area is measured.
pub fn fraction_of(size: f32, extent: f32) -> Option<f32> {
    (extent > 0.0)
        .then(|| size / extent)
        .and_then(crate::prefs::clamp_fraction)
}

/// A remembered fraction back in pixels of `extent`; a dock never dragged
/// (`None`) uses the legacy global pixel size.
pub fn preferred_size(fraction: Option<f32>, legacy_px: f32, extent: f32) -> f32 {
    fraction.map_or(legacy_px, |fraction| fraction * extent)
}

/// The terminal dock's resting height in a session area `area_height` tall:
/// the session's fraction (or the legacy height), kept between
/// `TERMINAL_MIN_HEIGHT` and the viewport-relative cap.
pub fn terminal_dock_height(fraction: Option<f32>, legacy_px: f32, area_height: f32) -> f32 {
    clamp_terminal_height(
        preferred_size(fraction, legacy_px, area_height),
        area_height,
    )
}

/// Terminal body kept under the dock's tab bar before the dock gives up its
/// body and shows the bar alone.
pub const TERMINAL_BODY_MIN: f32 = 48.0;

/// The terminal dock's height in a short tile. Priority, top down: the tile
/// header (outside the session area), the composer stack (`stack_h`, never
/// clipped), the terminal, then the transcript (may shrink to nothing). The
/// terminal keeps `height` while it fits under the composer, else takes the
/// room left; with less than a tab bar plus [`TERMINAL_BODY_MIN`] it
/// collapses to its tab bar, and without room for that it hides (0 — still
/// open, it comes back as the tile grows).
pub fn fit_terminal_height(height: f32, area_height: f32, stack_h: f32) -> f32 {
    let room = area_height - stack_h;
    // The tab bar plus the dock's top border.
    let bar = crate::terminal::panel::TAB_BAR_HEIGHT + 1.0;
    if room >= height {
        height
    } else if room >= bar + TERMINAL_BODY_MIN {
        room
    } else if room >= bar {
        bar
    } else {
        0.0
    }
}

/// The dock's resting width in a session area `area_width` wide: the
/// preferred width, clamped so the chat column keeps its minimum; the
/// whole area in takeover (expanded, or too narrow for both).
pub fn dock_width(area_width: f32, preferred: f32, expanded: bool) -> f32 {
    if expanded || dock_takes_over(area_width) {
        area_width.max(0.0)
    } else {
        let max = (area_width - session::CHAT_MIN_WIDTH).min(RIGHT_PANE_MAX);
        preferred.clamp(DOCK_MIN_WIDTH, max.max(DOCK_MIN_WIDTH))
    }
}

impl Shell {
    // ---- dock geometry ----

    fn dock_target(&self, sid: SlotId, slot: &SessionSlot) -> f32 {
        if !slot.dock.open {
            return 0.0;
        }
        self.dock_open_width(sid, slot)
    }

    /// The dock's width when open: the session's fraction of its area (the
    /// legacy global width if never dragged), clamped to what the area holds.
    /// In 2-Topic split mode on the Botboard, each Topic's Dock expands via
    /// in-card takeover so it stays clearly scoped to that Topic card.
    fn dock_open_width(&self, sid: SlotId, slot: &SessionSlot) -> f32 {
        let area_w = f32::from(slot.area.get().size.width);
        let preferred = preferred_size(slot.right_fraction, self.settings.right_pane_width, area_w);
        let expanded = slot.dock.expanded || self.is_split_board_slot(sid);
        dock_width(area_w, preferred, expanded)
    }

    /// The dock's width this frame (mid-tween while opening/closing).
    pub(super) fn dock_width_now(&self, sid: SlotId, slot: &SessionSlot) -> f32 {
        self.eval_tween(slot.dock.tween, self.dock_target(sid, slot))
    }

    /// Does the slot's space folder have git? Owner-stamped and synced —
    /// gates the Git surface rows with zero RPCs. A workspace's own chat:
    /// is one of its roots a checkout?
    pub(super) fn slot_git_detected(&self, slot: &SessionSlot, cx: &App) -> bool {
        let state = slot.state.read(cx);
        if state.workspace_chat_selected() {
            return !state.git_roots().is_empty();
        }
        state.selected_space_git()
    }

    /// Files is only meaningful for a session bound to a project checkout
    /// (the engine resolves paths against the chat's verified cwd), or a
    /// workspace's own chat (its folder and granted projects).
    pub(super) fn files_available(&self, slot: &SessionSlot, cx: &App) -> bool {
        let state = slot.state.read(cx);
        state.selected_chat.is_some()
            && (state.workspace_chat_selected() || crate::files::context_for(state).is_ok())
    }

    // ---- open / close ----

    /// The tile header's dock button, ⌘B (focused tile), and the dock's own
    /// close button. Not gated on git: the dock is a surface HOST, and only
    /// the Git surface rows check git.
    pub(super) fn toggle_dock(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        self.toggle_dock_inner(sid, true, cx);
    }

    pub(super) fn toggle_dock_inner(
        &mut self,
        sid: SlotId,
        restore_beside: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        // Never on the new-session canvas (nothing to host yet) nor a hidden
        // bot thread (no folder); closing stays possible.
        if !slot.dock.open
            && (slot.tab.chat_id().is_none() || self.slot_is_hidden_bot_thread(sid, cx))
        {
            return;
        }
        let from = self.dock_width_now(sid, slot);
        let open = !slot.dock.open;
        let active = self.resolved_dock_active(slot, cx);
        let diff = match active {
            DockSurface::Diff(id) => slot.diffs.get(&id).cloned(),
            _ => None,
        };
        // In single-Topic Botboard mode, the chat's dock and right-column
        // Detail Panel share the right slot. In 2-Topic split mode, each Topic
        // card owns its own in-card Dock independently (leaving Beside Topic
        // and any centered global sheet untouched).
        if open && self.board.slot == Some(sid) && !self.is_split_board_slot(sid) {
            self.board.side = super::bots::BoardSide::Dock;
            if self
                .board
                .panel
                .as_ref()
                .is_some_and(|p| !p.is_global_sheet())
            {
                self.close_panel_for_right_handoff(false, cx);
            } else if self.board.panel_under_sheet.is_some() {
                self.board.panel_under_sheet = None;
            }
        }
        if let Some(slot) = self.tiles.slots.get_mut(&sid) {
            slot.dock.open = open;
            if !open {
                // Closing always leaves takeover mode — reopening at full
                // bleed with the conversation gone read as a broken chat.
                slot.dock.expanded = false;
            }
        }
        let _ = restore_beside;
        if let Some(changes) = diff {
            if open {
                // Reopening onto a diff tab revalidates its watch.
                changes.update(cx, |changes, cx| changes.ensure_content(cx));
            } else {
                // The dock is gone: an outgoing diff's selection/comment must
                // not linger over the conversation.
                changes.update(cx, |changes, cx| changes.detach(cx));
            }
        }
        if let Some(slot) = self.tiles.slots.get(&sid) {
            let to = self.dock_target(sid, slot);
            if let Some(slot) = self.tiles.slots.get_mut(&sid) {
                slot.dock.tween = Some(WidthTween::new(from, to));
            }
        }
        self.remember_slot_docks(sid, cx);
        cx.notify();
    }

    /// Toggle the dock takeover (its expand button, t3code parity): the dock
    /// fills the session area, hiding the conversation column; toggling back
    /// restores the saved width. When the area is too narrow for both (or
    /// during a 2-Topic split where the dock is already an in-card takeover)
    /// the toggle returns to the chat (closes the dock).
    fn toggle_dock_expand(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        if !slot.dock.expanded
            && (dock_takes_over(f32::from(slot.area.get().size.width))
                || self.is_split_board_slot(sid))
        {
            self.toggle_dock(sid, cx);
            return;
        }
        let from = self.dock_width_now(sid, slot);
        if let Some(slot) = self.tiles.slots.get_mut(&sid) {
            slot.dock.expanded = !slot.dock.expanded;
        }
        if let Some(slot) = self.tiles.slots.get(&sid) {
            let to = self.dock_target(sid, slot);
            if let Some(slot) = self.tiles.slots.get_mut(&sid) {
                slot.dock.tween = Some(WidthTween::new(from, to));
            }
        }
        cx.notify();
    }

    pub(super) fn on_dock_drag(
        &mut self,
        event: &gpui::DragMoveEvent<DockResize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sid = event.drag(cx).0;
        let Some(slot) = self.tiles.slots.get_mut(&sid) else {
            return;
        };
        let area = slot.area.get();
        let width = f32::from(area.right()) - f32::from(event.event.position.x);
        let area_w = f32::from(area.size.width);
        slot.dock.tween = None;
        slot.dock.expanded = false;
        slot.horizontal_hold = super::session::HorizontalWidthHold::Idle;
        // Clamp to what the area can hold beside the chat's minimum; the
        // session remembers the share of its area.
        slot.right_fraction = fraction_of(dock_width(area_w, width, false), area_w);
        self.remember_slot_docks(sid, cx);
        cx.notify();
    }

    // ---- surfaces ----

    /// The dock's surface tabs in the STORED (drag-reorderable) order —
    /// `(surface, title)`; entries whose backing entity is gone are skipped.
    pub(super) fn dock_surface_rows(
        &self,
        slot: &SessionSlot,
        cx: &App,
    ) -> Vec<(DockSurface, SharedString)> {
        slot.dock
            .surfaces
            .iter()
            .filter_map(|surface| match surface {
                DockSurface::Diff(id) => slot
                    .diffs
                    .get(id)
                    // Contextual title (user request): the pane's scope
                    // label, or the pinned commit's subject.
                    .map(|changes| (*surface, changes.read(cx).tab_title())),
                DockSurface::Files(id) => slot
                    .files
                    .get(id)
                    .map(|panel| (*surface, panel.read(cx).tab_title())),
                DockSurface::SideChat(id) => slot
                    .side_chats
                    .get(id)
                    .map(|panel| (*surface, panel.read(cx).tab_title())),
                DockSurface::Artifact(id) => slot
                    .artifacts
                    .get(id)
                    .map(|panel| (*surface, panel.read(cx).tab_title())),
                DockSurface::Picker => None,
            })
            .collect()
    }

    /// The surface that actually renders: the stored pick when it still
    /// exists, else the first remaining tab, else the picker — never render
    /// a dead surface.
    fn resolved_dock_active(&self, slot: &SessionSlot, cx: &App) -> DockSurface {
        let picked = slot.dock.active;
        let rows = self.dock_surface_rows(slot, cx);
        let exists = match picked {
            DockSurface::Picker => false,
            surface => rows.iter().any(|(s, _)| *s == surface),
        };
        if exists {
            picked
        } else {
            rows.first().map(|(s, _)| *s).unwrap_or(DockSurface::Picker)
        }
    }

    /// Drag-reorder a surface within the rail's surface column (`from` and
    /// `to` index the column, which leaves out the pinned surface).
    fn reorder_dock_tabs(&mut self, sid: SlotId, from: usize, to: usize, cx: &mut Context<Self>) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        let rows: Vec<DockSurface> = self
            .dock_surface_rows(slot, cx)
            .into_iter()
            .map(|(surface, _)| surface)
            .collect();
        let column = rail_column(&rows, slot.dock.rail_pins);
        if let Some(slot) = self.tiles.slots.get_mut(&sid)
            && reorder_dock_column(&mut slot.dock.surfaces, &column, from, to)
        {
            self.remember_slot_docks(sid, cx);
            cx.notify();
        }
    }

    /// Track the hovered drop slot mid-drag (the terminal drawer's
    /// `update_drag_over`, ported: epoch bumps restart the slide tween).
    fn update_dock_tab_drag_over(
        &mut self,
        sid: SlotId,
        from: usize,
        over: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.tiles.slots.get_mut(&sid) else {
            return;
        };
        match &mut slot.dock.tab_drag {
            Some(drag) if drag.over != over => {
                drag.prev_over = drag.over;
                drag.over = over;
                drag.epoch += 1;
                cx.notify();
            }
            Some(_) => {}
            None => {
                slot.dock.tab_drag = Some(DockTabDragState {
                    from,
                    over,
                    epoch: 0,
                    prev_over: from,
                });
                cx.notify();
            }
        }
    }

    pub(super) fn set_dock_active(
        &mut self,
        sid: SlotId,
        surface: DockSurface,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        // The surface being replaced: an outgoing diff's selection/comment
        // must clear — but ONLY the outgoing ACTIVE one, never a hidden
        // pane's.
        let outgoing = self.resolved_dock_active(slot, cx);
        if let DockSurface::Diff(id) = outgoing
            && outgoing != surface
            && let Some(changes) = slot.diffs.get(&id).cloned()
        {
            changes.update(cx, |changes, cx| changes.detach(cx));
        }
        let Some(slot) = self.tiles.slots.get_mut(&sid) else {
            return;
        };
        slot.dock.active = surface;
        match surface {
            DockSurface::Diff(id) => {
                if let Some(changes) = slot.diffs.get(&id).cloned() {
                    changes.update(cx, |changes, cx| changes.ensure_content(cx));
                }
            }
            DockSurface::Files(id) => {
                if let Some(panel) = slot.files.get(&id).cloned() {
                    panel.update(cx, |panel, cx| panel.ensure_content(cx));
                }
            }
            DockSurface::SideChat(_) | DockSurface::Artifact(_) | DockSurface::Picker => {}
        }
        self.remember_slot_docks(sid, cx);
        cx.notify();
    }

    /// An artifact card's click: the page opens in its own tab — or the tab
    /// already showing it (a named page's revision included) comes forward
    /// with it.
    pub(in crate::shell) fn open_artifact(
        &mut self,
        sid: SlotId,
        artifact: crate::markdown::artifact::ArtifactOpen,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        let open = slot
            .artifacts
            .iter()
            .find(|(_, panel)| panel.read(cx).shows(&artifact))
            .map(|(id, panel)| (*id, panel.clone()));
        self.ensure_dock_open(sid, cx);
        let id = match open {
            Some((id, panel)) => {
                panel.update(cx, |panel, cx| panel.show(artifact, cx));
                id
            }
            None => {
                let panel = cx.new(|cx| crate::artifacts::ArtifactPanel::new(artifact, cx));
                let Some(slot) = self.tiles.slots.get_mut(&sid) else {
                    return;
                };
                slot.artifact_seq += 1;
                let id = slot.artifact_seq;
                slot.artifacts.insert(id, panel);
                slot.dock.surfaces.push(DockSurface::Artifact(id));
                id
            }
        };
        self.set_dock_active(sid, DockSurface::Artifact(id), cx);
    }

    /// A named page's revision landed in the chat: its open tab reloads in
    /// place, without coming forward.
    pub(in crate::shell) fn refresh_artifact(
        &mut self,
        sid: SlotId,
        artifact: crate::markdown::artifact::ArtifactOpen,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.tiles.slots.get(&sid).and_then(|slot| {
            slot.artifacts
                .values()
                .find(|panel| panel.read(cx).shows(&artifact))
                .cloned()
        }) else {
            return;
        };
        panel.update(cx, |panel, cx| panel.show(artifact, cx));
    }

    /// The picker's Files card / the `+` menu's Files row: a fresh file
    /// browser tab over the session's checkout.
    fn add_files_surface(&mut self, sid: SlotId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.tiles.slots.get(&sid).map(|slot| slot.state.clone()) else {
            return;
        };
        let panel = cx.new(|cx| FilesPanel::new(state, cx));
        let Some(id) = self.insert_files_surface(sid, panel, cx) else {
            return;
        };
        self.hook_files_surfaces(sid, window, cx);
        self.set_dock_active(sid, DockSurface::Files(id), cx);
    }

    /// Add a Files tab (last in the dock's order, not shown yet) and watch
    /// its view for the saved docks. Its "Mention in Chat" needs the window:
    /// [`Self::hook_files_surfaces`] connects it.
    fn insert_files_surface(
        &mut self,
        sid: SlotId,
        panel: Entity<FilesPanel>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let watch = cx.observe(&panel, move |this: &mut Self, _, cx| {
            this.remember_slot_docks(sid, cx)
        });
        let slot = self.tiles.slots.get_mut(&sid)?;
        slot.files_seq += 1;
        let id = slot.files_seq;
        slot.files.insert(id, panel);
        slot.dock.surfaces.push(DockSurface::Files(id));
        slot.surface_watches.insert(DockSurface::Files(id), watch);
        Some(id)
    }

    /// Connect the slot's Files tabs that aren't yet to the composer ("Mention
    /// in Chat"): a new tab at once, a restored one on its slot's first
    /// frame ([`Self::render_session`]), since that takes the window.
    pub(super) fn hook_files_surfaces(
        &mut self,
        sid: SlotId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        let unhooked: Vec<(u64, Entity<FilesPanel>)> = slot
            .files
            .iter()
            .filter(|(id, _)| !slot.files_subs.contains_key(id))
            .map(|(id, panel)| (*id, panel.clone()))
            .collect();
        for (id, panel) in unhooked {
            let sub = cx.subscribe_in(
                &panel,
                window,
                move |this: &mut Self, _, event, window, cx| match event {
                    crate::files::FilesEvent::Mention { path, is_dir } => {
                        if let Some(composer) =
                            this.tiles.slots.get(&sid).map(|s| s.composer.clone())
                        {
                            composer.update(cx, |composer, cx| {
                                composer.insert_file_mention(path, *is_dir, window, cx)
                            });
                        }
                    }
                },
            );
            if let Some(slot) = self.tiles.slots.get_mut(&sid) {
                slot.files_subs.insert(id, sub);
            }
        }
    }

    /// The picker's Git card / the `+` menu's Git row: every click opens a
    /// FRESH diff tab with its own scope/base selection (multiple diff
    /// panels, user request).
    fn add_diff_surface(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        let Some(state) = self.tiles.slots.get(&sid).map(|slot| slot.state.clone()) else {
            return;
        };
        let popup = self.comments.popup.clone().downgrade();
        let changes = cx.new(|cx| Changes::new(state, popup, cx));
        self.register_diff_surface(sid, changes, cx);
    }

    /// A History row click: the commit opens as its own pinned diff tab
    /// (user request).
    pub(in crate::shell) fn add_commit_diff_surface(
        &mut self,
        sid: SlotId,
        commit: cypher_proto::GitHistoryCommit,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.tiles.slots.get(&sid).map(|slot| slot.state.clone()) else {
            return;
        };
        let popup = self.comments.popup.clone().downgrade();
        let changes = cx.new(|cx| Changes::for_commit(state, popup, commit, cx));
        self.register_diff_surface(sid, changes, cx);
    }

    /// Open a live Git diff surface for a worker session (`chat_id`) in the
    /// workspace's right dock so owners can inspect a Delegate/Orchestrate
    /// worker's worktree branch changes directly from Work Detail.
    pub(in crate::shell) fn open_worker_session_diff(
        &mut self,
        chat_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(sid) = self.board.slot else {
            self.open_chat(chat_id, cx);
            return;
        };
        let worker_state =
            crate::state::AppState::new_session_context(&self.state, Some(chat_id), cx);
        let popup = self.comments.popup.clone().downgrade();
        let changes = cx.new(|cx| Changes::new(worker_state, popup, cx));
        self.ensure_dock_open(sid, cx);
        self.register_diff_surface(sid, changes, cx);
    }

    /// A transcript changed-files card: the round's diff opens as its own
    /// pinned tab — or the tab already showing that round comes forward —
    /// brought to the clicked file.
    pub(in crate::shell) fn open_turn_diff(
        &mut self,
        sid: SlotId,
        turn: std::sync::Arc<cypher_proto::TurnChanges>,
        path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        let open = slot
            .diffs
            .iter()
            .find(|(_, changes)| changes.read(cx).shows_turn(&turn))
            .map(|(id, changes)| (*id, changes.clone()));
        let state = slot.state.clone();
        self.ensure_dock_open(sid, cx);
        match open {
            Some((id, changes)) => {
                changes.update(cx, |changes, cx| changes.focus_file(path, cx));
                self.set_dock_active(sid, DockSurface::Diff(id), cx);
            }
            None => {
                let popup = self.comments.popup.clone().downgrade();
                let changes = cx.new(|cx| Changes::for_turn(state, popup, turn, path, cx));
                self.register_diff_surface(sid, changes, cx);
            }
        }
    }

    /// A reply's file link: the file opens in the session's Files tab (the
    /// active one, else the first, else a new one), at its line. A path
    /// outside the checkout can't show there; one on this device is
    /// revealed in the system file manager instead. A workspace's own chat
    /// looks in each of its roots ([`Self::open_workspace_file_link`]).
    pub(in crate::shell) fn open_file_link(
        &mut self,
        sid: SlotId,
        link: crate::files::links::FileLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        if slot.state.read(cx).workspace_chat_selected() {
            return self.open_workspace_file_link(sid, link, window, cx);
        }
        let state = slot.state.read(cx);
        let here = state
            .selected_chat_row()
            .is_some_and(|chat| state.local_device_id.as_deref() == Some(chat.device_id.as_str()));
        let home = crate::files::chat_home(state);
        let expanded = crate::files::links::expand_tilde(&link.path, home.as_deref())
            .unwrap_or_else(|| link.path.clone());
        let context = crate::files::context_for(state);
        let resolved = match &context {
            Ok(context) => {
                let base = crate::files::links::expand_tilde(&context.cwd, home.as_deref())
                    .unwrap_or_else(|| context.cwd.clone());
                crate::files::roots::resolve_in_root(&expanded, &base)
            }
            Err(_) => Err(expanded.clone()),
        };
        let path = match resolved {
            Ok(path) => path,
            Err(outside) => {
                // Check session-scoped read-only folder grants (and canonical
                // default root aliases) before falling back to local reveal.
                if let Ok(contexts) = crate::files::link_contexts(state)
                    && expanded.starts_with('/')
                    && let Some((root, relative)) =
                        crate::files::roots::containing(&contexts.roots, &expanded)
                    && let Some(ix) = contexts.roots.iter().position(|r| std::ptr::eq(r, root))
                {
                    if root.read_only {
                        if !link.dir && !relative.is_empty() {
                            let display = crate::files::roots::display(root, &relative);
                            let grant_ctx = contexts.contexts[ix].clone();
                            self.show_read_only_in_files(
                                sid, grant_ctx, relative, display, &link, window, cx,
                            );
                            return;
                        }
                    } else {
                        self.show_in_files(sid, relative, &link, window, cx);
                        return;
                    }
                }
                reveal_if_here(&outside, here || context.is_err(), cx);
                return;
            }
        };
        self.show_in_files(sid, path, &link, window, cx);
    }

    /// A workspace's own chat's file link: an absolute path opens in the
    /// root it lies in; a relative one in the first root that has it — the
    /// chat's folder, then each granted project — else in the chat's
    /// folder (which then says it is missing). A writable root becomes the one
    /// Files and Git show; a session-scoped `read_only` grant opens read-only
    /// without switching the writable root picker. A path outside every root
    /// never opens in Files: one on this device is revealed instead.
    fn open_workspace_file_link(
        &mut self,
        sid: SlotId,
        link: crate::files::links::FileLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        let state = slot.state.read(cx);
        let here = state
            .selected_chat_row()
            .is_some_and(|chat| state.local_device_id.as_deref() == Some(chat.device_id.as_str()));
        let home = crate::files::chat_home(state);
        let expanded = crate::files::links::expand_tilde(&link.path, home.as_deref())
            .unwrap_or_else(|| link.path.clone());
        let engine = state.engine().cloned();
        let Ok(contexts) = crate::files::link_contexts(state) else {
            // The roots are on their way: an absolute path can still be
            // revealed.
            reveal_if_here(&expanded, here, cx);
            return;
        };
        let candidates = crate::files::roots::candidates(&contexts.roots, &expanded);
        let Some((ix, relative)) = candidates.first().cloned() else {
            reveal_if_here(&expanded, here, cx);
            return;
        };
        if contexts.roots[ix].read_only {
            if link.dir || relative.is_empty() {
                reveal_if_here(&expanded, here, cx);
                return;
            }
            let display = crate::files::roots::display(&contexts.roots[ix], &relative);
            let grant_ctx = contexts.contexts[ix].clone();
            return self
                .show_read_only_in_files(sid, grant_ctx, relative, display, &link, window, cx);
        }
        let fallback = (contexts.roots[ix].space_id.clone(), relative);
        let (Some(engine), true) = (engine, candidates.len() > 1) else {
            let (root, relative) = fallback;
            return self.show_in_files_at(sid, root, relative, &link, window, cx);
        };
        let tries: Vec<_> = candidates
            .into_iter()
            .filter(|(ix, _)| !contexts.roots[*ix].read_only)
            .map(|(ix, relative)| {
                let root = contexts.roots[ix].space_id.clone();
                (contexts.contexts[ix].clone(), root, relative)
            })
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            let mut found = None;
            for (context, root, relative) in &tries {
                if !relative.is_empty()
                    && crate::files::entry_exists(&engine, context, relative, cx).await
                {
                    found = Some((root.clone(), relative.clone()));
                    break;
                }
            }
            let (root, relative) = found.unwrap_or(fallback);
            this.update_in(cx, |this, window, cx| {
                this.show_in_files_at(sid, root, relative, &link, window, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Show `path` of root `root` in the slot's Files: that root becomes
    /// the one the workspace chat's Files and Git show.
    fn show_in_files_at(
        &mut self,
        sid: SlotId,
        root: crate::files::roots::RootId,
        path: String,
        link: &crate::files::links::FileLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.tiles.slots.get(&sid).map(|slot| slot.state.clone()) else {
            return;
        };
        state.update(cx, |state, cx| state.pick_file_root(root, cx));
        self.show_in_files(sid, path, link, window, cx);
    }

    /// Open a file inside a session-scoped read-only folder grant in the
    /// slot's Files tab without changing the writable Files/Git root picker.
    #[allow(clippy::too_many_arguments)]
    fn show_read_only_in_files(
        &mut self,
        sid: SlotId,
        context: crate::files::FilesContext,
        relative: String,
        display: String,
        link: &crate::files::links::FileLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_dock_open(sid, cx);
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        let shown = match self.resolved_dock_active(slot, cx) {
            DockSurface::Files(id) => Some(id),
            _ => slot.dock.surfaces.iter().find_map(|surface| match surface {
                DockSurface::Files(id) if slot.files.contains_key(id) => Some(*id),
                _ => None,
            }),
        };
        match shown {
            Some(id) => self.set_dock_active(sid, DockSurface::Files(id), cx),
            None => self.add_files_surface(sid, window, cx),
        }
        let panel = self
            .tiles
            .slots
            .get(&sid)
            .and_then(|slot| match slot.dock.active {
                DockSurface::Files(id) => slot.files.get(&id).cloned(),
                _ => None,
            });
        if let Some(panel) = panel {
            panel.update(cx, |panel, cx| {
                let lines = link
                    .line
                    .map(|first| (first, link.end_line.unwrap_or(first)));
                panel.open_read_only_link(context, relative, display, lines, cx)
            });
        }
    }

    /// Open `path` (relative to the Files root) in the slot's Files tab.
    fn show_in_files(
        &mut self,
        sid: SlotId,
        path: String,
        link: &crate::files::links::FileLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_dock_open(sid, cx);
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        let shown = match self.resolved_dock_active(slot, cx) {
            DockSurface::Files(id) => Some(id),
            _ => slot.dock.surfaces.iter().find_map(|surface| match surface {
                DockSurface::Files(id) if slot.files.contains_key(id) => Some(*id),
                _ => None,
            }),
        };
        match shown {
            Some(id) => self.set_dock_active(sid, DockSurface::Files(id), cx),
            None => self.add_files_surface(sid, window, cx),
        }
        let panel = self
            .tiles
            .slots
            .get(&sid)
            .and_then(|slot| match slot.dock.active {
                DockSurface::Files(id) => slot.files.get(&id).cloned(),
                _ => None,
            });
        if let Some(panel) = panel {
            panel.update(cx, |panel, cx| {
                let lines = link
                    .line
                    .map(|first| (first, link.end_line.unwrap_or(first)));
                panel.open_link(path, lines, link.dir, cx)
            });
        }
    }

    fn register_diff_surface(
        &mut self,
        sid: SlotId,
        changes: Entity<Changes>,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.insert_diff_surface(sid, changes, cx) {
            self.set_dock_active(sid, DockSurface::Diff(id), cx);
        }
    }

    /// Add a Git tab (last in the dock's order, not shown yet), with its
    /// History rows opening commit tabs and its view watched for the saved
    /// docks.
    fn insert_diff_surface(
        &mut self,
        sid: SlotId,
        changes: Entity<Changes>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let sub = cx.subscribe(&changes, move |this: &mut Self, _, event, cx| match event {
            ChangesEvent::OpenCommit(commit) => {
                this.add_commit_diff_surface(sid, commit.clone(), cx);
            }
        });
        let watch = cx.observe(&changes, move |this: &mut Self, _, cx| {
            this.remember_slot_docks(sid, cx)
        });
        let slot = self.tiles.slots.get_mut(&sid)?;
        slot.diff_seq += 1;
        let id = slot.diff_seq;
        slot.diffs.insert(id, changes);
        slot.diff_subs.insert(id, sub);
        slot.dock.surfaces.push(DockSurface::Diff(id));
        slot.surface_watches.insert(DockSurface::Diff(id), watch);
        Some(id)
    }

    /// A new slot's saved surface tabs come back
    /// ([`crate::prefs::SessionDock::surfaces`]): the root its Files and Git
    /// showed, then each Files and Git tab in its order, on the view it
    /// showed, the saved pick in front. What no longer resolves drops
    /// quietly: a file gone or on another root ([`FilesPanel::restore`]), a
    /// branch gone (the default base), a root no longer granted (the
    /// fallback root).
    pub(super) fn restore_dock_surfaces(
        &mut self,
        sid: SlotId,
        docks: &crate::prefs::SessionDock,
        cx: &mut Context<Self>,
    ) {
        use crate::prefs::SavedSurface;
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        if slot.tab.chat_id().is_none() || (docks.surfaces.is_empty() && docks.root_pick.is_none())
        {
            return;
        }
        let state = slot.state.clone();
        if let Some(root) = &docks.root_pick {
            let root = root.space_id.clone();
            state.update(cx, |state, cx| state.pick_file_root(root, cx));
        }
        let mut restored = Vec::new();
        for saved in &docks.surfaces {
            let surface = match saved {
                SavedSurface::Files { root, file, line } => {
                    let panel = cx.new(|cx| FilesPanel::new(state.clone(), cx));
                    panel.update(cx, |panel, cx| {
                        panel.restore(root.clone(), file.clone(), *line, cx)
                    });
                    self.insert_files_surface(sid, panel, cx)
                        .map(DockSurface::Files)
                }
                diff => {
                    let popup = self.comments.popup.clone().downgrade();
                    let fallback = (state.clone(), popup.clone());
                    let changes = cx.new(|cx| {
                        Changes::from_saved(state.clone(), popup, diff, cx)
                            .unwrap_or_else(|| Changes::new(fallback.0, fallback.1, cx))
                    });
                    self.insert_diff_surface(sid, changes, cx)
                        .map(DockSurface::Diff)
                }
            };
            restored.extend(surface);
        }
        let active = docks
            .active_surface
            .and_then(|ix| restored.get(ix))
            .or(restored.first())
            .copied()
            .unwrap_or_default();
        let Some(slot) = self.tiles.slots.get_mut(&sid) else {
            return;
        };
        slot.dock.active = active;
        if slot.dock.open {
            match active {
                DockSurface::Diff(id) => {
                    if let Some(changes) = slot.diffs.get(&id).cloned() {
                        changes.update(cx, |changes, cx| changes.ensure_content(cx));
                    }
                }
                DockSurface::Files(id) => {
                    if let Some(panel) = slot.files.get(&id).cloned() {
                        panel.update(cx, |panel, cx| panel.ensure_content(cx));
                    }
                }
                _ => {}
            }
        }
    }

    /// What the session's saved docks hold for `slot` now: its sizes, open
    /// flags, root pick, and the Files and Git tabs' views in the dock's
    /// order (side chats and pages are left out), with the one in front.
    pub(super) fn slot_docks(&self, slot: &SessionSlot, cx: &App) -> crate::prefs::SessionDock {
        let shown = self.resolved_dock_active(slot, cx);
        let mut surfaces = Vec::new();
        let mut active_surface = None;
        for surface in &slot.dock.surfaces {
            let saved = match surface {
                DockSurface::Files(id) => slot.files.get(id).map(|p| p.read(cx).saved_view(cx)),
                DockSurface::Diff(id) => slot.diffs.get(id).and_then(|c| c.read(cx).saved_view()),
                DockSurface::SideChat(_) | DockSurface::Artifact(_) | DockSurface::Picker => None,
            };
            if let Some(saved) = saved {
                if *surface == shown {
                    active_surface = Some(surfaces.len());
                }
                surfaces.push(saved);
            }
        }
        crate::prefs::SessionDock {
            right: slot.right_fraction,
            terminal: slot.terminal_fraction,
            right_open: slot.dock.open,
            terminal_open: slot.terminal_open,
            surfaces,
            active_surface,
            root_pick: slot.state.read(cx).file_root_pick().map(|space_id| {
                crate::prefs::SavedRoot {
                    space_id: space_id.clone(),
                }
            }),
            used_at: 0,
        }
    }

    /// A surface tab's ✕. The active fallback happens naturally through
    /// [`Self::resolved_dock_active`] on the next frame; closing the last
    /// tab shuts the dock ([`Self::close_emptied_dock`]).
    pub(super) fn close_dock_surface(
        &mut self,
        sid: SlotId,
        surface: DockSurface,
        cx: &mut Context<Self>,
    ) {
        if let DockSurface::SideChat(id) = surface {
            self.close_side_chat_by_seq(sid, id, cx);
            return;
        }
        let Some(slot) = self.tiles.slots.get_mut(&sid) else {
            return;
        };
        slot.dock.surfaces.retain(|s| *s != surface);
        match surface {
            DockSurface::Diff(id) => {
                // Dropping the entity tears down its diff watch; detach first
                // so a new pane with the same scope never inherits a stale
                // selection/comment.
                if let Some(changes) = slot.diffs.remove(&id) {
                    changes.update(cx, |changes, cx| changes.detach(cx));
                }
                slot.diff_subs.remove(&id);
            }
            DockSurface::Files(id) => {
                // Dropping the entity drops its editors — unsaved edits go
                // with them (the tab title carries the ● warning).
                slot.files.remove(&id);
                slot.files_subs.remove(&id);
            }
            DockSurface::Artifact(id) => {
                slot.artifacts.remove(&id);
            }
            DockSurface::SideChat(_) | DockSurface::Picker => {}
        }
        slot.surface_watches.remove(&surface);
        if slot.dock.active == surface {
            slot.dock.active = DockSurface::Picker;
        }
        self.close_emptied_dock(sid, cx);
        self.remember_slot_docks(sid, cx);
        cx.notify();
    }

    /// After a surface tab closed: with none left the dock has nothing to
    /// show, so it shuts and the conversation has its room back (user
    /// request — an empty picker left open after the last ✕ read as
    /// clutter). Reopening lands on the picker as before.
    pub(in crate::shell) fn close_emptied_dock(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        let emptied = self
            .tiles
            .slots
            .get(&sid)
            .is_some_and(|slot| slot.dock.open && self.dock_surface_rows(slot, cx).is_empty());
        if emptied {
            self.toggle_dock(sid, cx);
        }
    }

    pub(super) fn close_right_plus(&mut self, cx: &mut Context<Self>) {
        if self.menus.right_plus.begin_close() {
            popover::reap_popup(cx, |shell: &mut Self| &mut shell.menus.right_plus);
        }
        cx.notify();
    }

    /// The dock column: its surface tab strip row, then the ACTIVE surface
    /// — the Diff page (its options row + the lazy [`Changes`] viewer), the
    /// Files page, a side chat, or the "Open a surface" picker when no tabs
    /// exist. `None` while fully closed.
    pub(super) fn render_dock(
        &mut self,
        sid: SlotId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let slot = self.tiles.slots.get(&sid)?;
        let target = self.dock_target(sid, slot);
        let tween = slot.dock.tween;
        let width = self.eval_tween(tween, target);
        if width <= 0.0 && target <= 0.0 {
            return None;
        }
        let area_w = f32::from(slot.area.get().size.width);
        let takeover =
            slot.dock.expanded || dock_takes_over(area_w) || self.is_split_board_slot(sid);
        // The open width, even mid-close: the clipped inner keeps it so the
        // content never reflows while the container tweens.
        let open_w = self.dock_open_width(sid, slot);
        let active = self.resolved_dock_active(slot, cx);
        let theme = Theme::of(cx).clone();
        // The focused tile's rail (and both Botboard Topic cards' rails) float
        // over the dock's top-right corner; the surfaces' header buttons step
        // left of it.
        let header_right = if self.workspace.focused_tab() == Some(&slot.tab)
            || self.board.slot == Some(sid)
            || self.board.beside_slot == Some(sid)
        {
            RAIL_WIDTH
        } else {
            8.0
        };
        let content: AnyElement = if slot.dock.open {
            match active {
                DockSurface::Diff(id) if slot.diffs.contains_key(&id) => {
                    let changes = slot.diffs.get(&id).cloned().expect("checked");
                    // Idempotent — also covers a persisted-open pane on boot.
                    changes.update(cx, |changes, cx| changes.ensure_content(cx));
                    // The diff options (scope dropdown, ref selector,
                    // fold-all) sit in their own row under the dock's
                    // surface tab strip (user request).
                    let controls =
                        changes.update(cx, |changes, cx| changes.render_header_controls(cx));
                    let live = changes.read(cx).live_layer();
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex_none()
                                .h(px(36.0))
                                .pl(px(8.0))
                                .pr(px(header_right))
                                .child(controls),
                        )
                        // Full-width opaque diff-row tints must end before
                        // the rounded card's bottom arcs (GPUI clips rects,
                        // not descendant pixels to the parent's radius).
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .pb(px(PANEL_CORNER_RADIUS))
                                .child(self.cached_surface(changes.clone(), live)),
                        )
                        .into_any_element()
                }
                DockSurface::Files(id) if slot.files.contains_key(&id) => {
                    let panel = slot.files.get(&id).cloned().expect("checked");
                    panel.update(cx, |panel, cx| {
                        panel.set_header_right(header_right, cx);
                        panel.ensure_content(cx);
                    });
                    // Same two-row shape as the diff pane: the surface's own
                    // controls row under the tab strip, then the body.
                    let controls = panel.update(cx, |panel, cx| panel.render_header_controls(cx));
                    let live = panel.read(cx).live_layer();
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex_none()
                                .h(px(36.0))
                                .pl(px(8.0))
                                .pr(px(header_right))
                                .child(controls),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .pb(px(PANEL_CORNER_RADIUS))
                                .child(self.cached_surface(panel.clone(), live)),
                        )
                        .into_any_element()
                }
                DockSurface::SideChat(id) => {
                    if let Some(panel) = slot.side_chats.get(&id) {
                        panel.update(cx, |panel, cx| panel.set_header_right(header_right, cx));
                        panel.clone().into_any_element()
                    } else {
                        self.render_surface_picker(sid, cx)
                    }
                }
                DockSurface::Artifact(id) if slot.artifacts.contains_key(&id) => {
                    let panel = slot.artifacts.get(&id).cloned().expect("checked");
                    panel.update(cx, |panel, cx| panel.set_header_right(header_right, cx));
                    panel.into_any_element()
                }
                _ => self.render_surface_picker(sid, cx),
            }
        } else {
            gpui::Empty.into_any_element()
        };
        let slot = self.tiles.slots.get(&sid)?;
        let is_side_chat = slot.dock.open
            && matches!(
                active,
                DockSurface::SideChat(id) if slot.side_chats.contains_key(&id)
            );
        let panel_bg = crate::appearance::chat_style::panel_background(
            crate::appearance::chat_style::settings(cx),
            &theme,
            is_side_chat,
        );
        // The dock paints the selected surface's background; child viewports
        // stay transparent.
        let panel_bg = match active {
            DockSurface::Diff(_) => {
                let t = crate::appearance::surface_style::theme(
                    crate::appearance::surface_style::Region::Git,
                    cx,
                );
                t.regions.git_background.unwrap_or(panel_bg)
            }
            _ => panel_bg,
        };
        // Surfaces switch from the session's vertical rail in the tile's
        // top-right corner ([`Self::render_session_rail`]), which also toggles the dock.
        let panel = div()
            .size_full()
            .flex()
            .flex_row()
            .relative()
            .bg(panel_bg)
            .child(div().flex_1().min_w_0().h_full().child(content))
            // A divider line on the chat side, stopping short of the tile's
            // top and bottom edges.
            .when(!takeover, |el| {
                el.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(super::session::DIVIDER_INSET))
                        .bottom(px(super::session::DIVIDER_INSET))
                        .w(px(1.0))
                        .bg(theme.border),
                )
            });
        // The resize grabber floats over the dock's left edge (inside the
        // width-clipped container — a negative inset was clipped into
        // unreachability, user-reported dead resize). Takeover has no drag
        // width — the handle would fight the area-derived target.
        let handle = (!takeover).then(|| {
            self.resize_handle(("dock-resize", sid), move || DockResize(sid), |_, _| {}, cx)
                // Double-click: back to the default width, for this session.
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                        if event.click_count == 2
                            && let Some(slot) = this.tiles.slots.get_mut(&sid)
                        {
                            let area_w = f32::from(slot.area.get().size.width);
                            slot.dock.tween = None;
                            slot.horizontal_hold = super::session::HorizontalWidthHold::Idle;
                            slot.right_fraction = fraction_of(RIGHT_PANE_DEFAULT, area_w);
                            this.remember_slot_docks(sid, cx);
                            cx.notify();
                        }
                    }),
                )
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(0.0))
        });
        Some(
            div()
                .h_full()
                .flex_none()
                .overflow_hidden()
                .w(px(width))
                .child(
                    div()
                        .h_full()
                        .w(px(open_w.max(width)))
                        .relative()
                        .child(panel)
                        .children(handle),
                )
                .into_any_element(),
        )
    }

    /// A dock surface's body: the surface view cached, so the animation
    /// clock's ticks replay it instead of rebuilding it, with its live
    /// layer's overlay right after it painting the loaders and hover fades
    /// inside.
    fn cached_surface<V: Render>(
        &self,
        view: Entity<V>,
        live: crate::kit::live_layer::LiveLayer,
    ) -> AnyElement {
        let host = view.entity_id();
        div()
            .size_full()
            .child(view.cached(gpui::StyleRefinement::default().size_full()))
            .child(live.overlay(host, self.pulse_ticker.entity_id()))
            .into_any_element()
    }

    /// The right pane's empty state: the "Open a surface" heading over a
    /// compact vertical list of surface rows (icon + label) — the Capy
    /// arrangement (user request): the old two-card grid clipped in narrow
    /// panes and wasted short ones.
    fn render_surface_picker(&mut self, sid: SlotId, cx: &mut Context<Self>) -> AnyElement {
        let (files_available, git) = match self.tiles.slots.get(&sid) {
            Some(slot) => (
                self.files_available(slot, cx),
                self.slot_git_detected(slot, cx),
            ),
            None => (false, false),
        };
        let theme = Theme::of(cx).clone();
        let text = theme.text;
        let muted = theme.text_muted;
        let border = theme.border;
        let border_strong = theme.border_strong;
        let row = |id: &'static str, icon_path: &'static str, title: &'static str| {
            div()
                .id(id)
                .w_full()
                .h(px(44.0))
                .px(px(14.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(border)
                .bg(crate::kit::theme::ink(0.02))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .cursor_pointer()
                .hover(move |s| {
                    s.bg(crate::kit::theme::ink(0.05))
                        .border_color(border_strong)
                })
                .child(icon(icon_path).size(px(15.0)).flex_none().text_color(muted))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(text)
                        .child(SharedString::from(title)),
                )
        };
        // Centered by auto margins, which collapse when the list outgrows a
        // short dock: it then starts at the top and scrolls, never painting
        // up over the dock's header row.
        div()
            .id(("dock-picker", sid))
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p(px(16.0))
            .child(
                div()
                    .w_full()
                    .max_w(px(280.0))
                    .m_auto()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .text_center()
                            .text_size(px(13.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(text)
                            .child(SharedString::from("Open a surface")),
                    )
                    .child(
                        div()
                            .mt(px(4.0))
                            .text_center()
                            .text_size(px(11.5))
                            .text_color(muted)
                            .child(SharedString::from("Choose what to show in the side panel.")),
                    )
                    .child(
                        div()
                            .mt(px(16.0))
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            // Files needs a session with a project checkout
                            // to browse (same gate as the `+` menu row).
                            .when(files_available, |el| {
                                el.child(
                                    row("surface-card-files", icons::FOLDER_WITH_FILES, "Files")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.add_files_surface(sid, window, cx);
                                        })),
                                )
                            })
                            // Git only where there IS git — the dock itself
                            // doesn't gate on it (side chats work anywhere).
                            .when(git, |el| {
                                el.child(
                                    row("surface-card-git", icons::GIT_BRANCH, "Git").on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.add_diff_surface(sid, cx);
                                        }),
                                    ),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    /// Tabs and their toolbar sit on the active pane's background, so they
    /// must use its text colors too (e.g. a dark terminal in a light app).
    fn dock_header_theme(&self, active: DockSurface, cx: &App) -> Theme {
        match active {
            DockSurface::Diff(_) => {
                let mut theme = crate::appearance::surface_style::theme(
                    crate::appearance::surface_style::Region::Git,
                    cx,
                );
                theme.surface = theme.regions.git_background.unwrap_or(theme.surface);
                theme
            }
            DockSurface::SideChat(_) => {
                let mut theme = crate::appearance::chat_style::theme(cx);
                if theme.text != Theme::of(cx).text || theme.bg != Theme::of(cx).bg {
                    theme.text_muted = theme.bg.blend(theme.text.opacity(0.72));
                }
                theme.surface = crate::appearance::chat_style::panel_background(
                    crate::appearance::chat_style::settings(cx),
                    Theme::of(cx),
                    true,
                );
                theme
            }
            _ => Theme::of(cx).clone(),
        }
    }

    /// Open the dock if it is closed (a rail surface or `+` pick shows its
    /// surface straight away).
    pub(in crate::shell) fn ensure_dock_open(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        if self
            .tiles
            .slots
            .get(&sid)
            .is_some_and(|slot| !slot.dock.open)
        {
            self.toggle_dock(sid, cx);
        }
    }

    /// Expand the rail at once on hover; collapse it a moment after the
    /// pointer leaves (a pass over its edge does not flicker it).
    fn set_rail_hovered(&mut self, sid: SlotId, hovered: bool, cx: &mut Context<Self>) {
        let Some(slot) = self.tiles.slots.get_mut(&sid) else {
            return;
        };
        if slot.dock.rail_inside == hovered {
            return;
        }
        slot.dock.rail_inside = hovered;
        slot.dock.rail_hover_seq = slot.dock.rail_hover_seq.wrapping_add(1);
        if hovered {
            if !slot.dock.rail_hovered {
                slot.dock.rail_hovered = true;
                cx.notify();
            }
            return;
        }
        let seq = slot.dock.rail_hover_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RAIL_COLLAPSE_DELAY).await;
            this.update(cx, |this, cx| {
                if let Some(slot) = this.tiles.slots.get_mut(&sid)
                    && slot.dock.rail_hover_seq == seq
                    && slot.dock.rail_hovered
                {
                    slot.dock.rail_hovered = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The rail's phase this frame, starting its tween when `expanded`
    /// changed (from wherever a reversed tween stood). Every item reads the
    /// one wall-clock progress, and each frame of the tween asks for the
    /// next until the layout settles.
    fn rail_phase(
        &mut self,
        sid: SlotId,
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> RailPhase {
        let settled = if expanded {
            RailPhase::Expanded
        } else {
            RailPhase::Collapsed
        };
        let reduced = motion::reduced_motion(cx);
        let Some(slot) = self.tiles.slots.get_mut(&sid) else {
            return settled;
        };
        let dock = &mut slot.dock;
        let now = std::time::Instant::now();
        if dock.rail_shown != expanded {
            dock.rail_from = rail_progress(dock, now);
            dock.rail_shown = expanded;
            dock.rail_since = (!reduced).then_some(now);
        }
        match dock.rail_since {
            Some(since) if now.duration_since(since) < RAIL_MOTION.total() => {
                window.request_animation_frame();
                RailPhase::Animating(rail_progress(dock, now))
            }
            _ => settled,
        }
    }

    /// The session's vertical rail in the tile's top-right corner (user
    /// request; `top` clears native caption buttons), one
    /// raised card: the tile actions (terminal, dock, split, zoom), a divider,
    /// then the dock's surfaces (icon-only, titles on hover) and the `+`
    /// menu; the dock-expand toggle sits under the card while the dock is
    /// open. Surfaces reorder by dragging; middle-click or the hover ✕ closes.
    ///
    /// Collapsed until hovered (user request): only the side-panel toggle and
    /// what is on — an open terminal, a zoomed tile, the side panel's shown
    /// surface. It stays expanded while its `+` menu is open or a surface
    /// drags. Expanding slides the other buttons open under those, which
    /// keep their places (the button you point at never moves away — user
    /// request), and fades them in; collapsing reverses it.
    pub(super) fn render_session_rail(
        &mut self,
        sid: SlotId,
        top: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_drag = cx.has_active_drag();
        let Some(slot) = self.tiles.slots.get_mut(&sid) else {
            return Empty.into_any_element();
        };
        // Heal drag state if the pointer was released outside the rail.
        if slot.dock.tab_drag.is_some() && !has_drag {
            slot.dock.tab_drag = None;
        }
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return Empty.into_any_element();
        };
        let rows = self.dock_surface_rows(slot, cx);
        let dock_open = slot.dock.open;
        // A hidden bot thread has no folder to show and no terminal.
        let bot_chat = self.slot_is_hidden_bot_thread(sid, cx);
        // No dock on the new-session canvas (nothing to host yet).
        let has_dock = slot.tab.chat_id().is_some() && !bot_chat;
        // Single-Topic Botboard chat: its side panel button toggles the right
        // auxiliary slot (right-column Detail Panel or Dock). In 2-Topic split
        // mode, each Topic card's side button independently toggles its own
        // in-card Dock.
        let board = self.board.slot == Some(sid) && self.board.beside_topic.is_none();
        let side_open = dock_open || (board && self.right_column_panel().is_some());
        let terminal_open = slot.terminal_open;
        let group = self.workspace.find(&slot.tab).map(|(group, _)| group);
        let zoomed = group.is_some() && self.workspace.zoomed() == group;
        let can_zoom = zoomed || self.workspace.group_count() > 1;
        let active = self.resolved_dock_active(slot, cx);
        let theme = self.dock_header_theme(active, cx);
        let files_available = self.files_available(slot, cx);
        let git = self.slot_git_detected(slot, cx);
        let tab_scroll = slot.dock.tab_scroll.clone();
        let expanded = slot.dock.rail_hovered
            || slot.dock.tab_drag.is_some()
            || self.menus.right_plus.get() == Some(&sid);
        let drag = slot
            .dock
            .tab_drag
            .as_ref()
            .map(|d| (d.from, d.over, d.epoch, d.prev_over));

        let phase = self.rail_phase(sid, expanded, window, cx);
        let shows_surface = dock_open && rows.iter().any(|(surface, _)| *surface == active);
        // What the collapsed rail shows now. While it is (or is heading)
        // open, the buttons it showed when it started to open stay first,
        // where they were; the order settles once it has collapsed.
        let current = RailPins {
            terminal: terminal_open || !has_dock,
            zoom: zoomed,
            surface: shows_surface.then_some(active),
        };
        let pins = match self.tiles.slots.get_mut(&sid) {
            Some(slot) if phase != RailPhase::Collapsed => {
                *slot.dock.rail_pins.get_or_insert(current)
            }
            Some(slot) => {
                slot.dock.rail_pins = None;
                current
            }
            None => current,
        };
        let mut available = Vec::new();
        // A hidden bot thread has no terminal.
        if !bot_chat {
            available.push(RailItem::Terminal);
        }
        if has_dock {
            available.push(RailItem::Dock);
        }
        if group.is_some() {
            available.push(RailItem::Split);
            if can_zoom {
                available.push(RailItem::Zoom);
            }
        }
        // The dock's surfaces + `+` (not on a canvas — no dock there).
        if has_dock {
            available.extend(rows.iter().map(|(surface, _)| RailItem::Surface(*surface)));
            available.push(RailItem::Plus);
        }
        let surfaces: Vec<DockSurface> = rows.iter().map(|(surface, _)| *surface).collect();
        let column = rail_column(&surfaces, Some(pins));
        let title_of = |surface: DockSurface| {
            rows.iter()
                .find(|(s, _)| *s == surface)
                .map(|(_, title)| title.clone())
                .unwrap_or_default()
        };
        let raised_bg = Theme::of(cx).surface_raised;
        let (on, off) = (theme.text, theme.text_muted.opacity(0.55));
        let hover = theme.text_muted;
        let tone = RailTone { on, off, hover };
        let state = RailActions {
            terminal_open,
            dock_open: side_open,
            board,
            group,
            zoomed,
        };
        // Each button with whether it is a surface (or the `+`), how much
        // of it shows, and its height. What the rail shows collapsed is
        // always whole; the rest comes and goes with the tween. Settled and
        // expanded, the unpinned surfaces are one draggable column.
        let mut entries: Vec<(bool, AnyElement, f32, f32)> = Vec::new();
        let mut column_placed = false;
        for item in rail_order(&available, pins) {
            let shown = if item.pinned(current) {
                1.0
            } else {
                phase.shown(true)
            };
            let element = match item {
                RailItem::Surface(surface) => {
                    let in_column = column.iter().position(|s| *s == surface);
                    if phase == RailPhase::Expanded && in_column.is_some() {
                        if !column_placed {
                            column_placed = true;
                            let rows = column.iter().map(|s| (*s, title_of(*s))).collect();
                            let tabs = render_rail_tabs(
                                RailTabs {
                                    sid,
                                    rows,
                                    dock_open,
                                    active,
                                    drag,
                                    tab_scroll: tab_scroll.clone(),
                                },
                                &theme,
                                cx,
                            );
                            entries.push((true, tabs.into_any_element(), 1.0, 0.0));
                        }
                        continue;
                    }
                    let is_active = dock_open && surface == active;
                    rail_tab_button(
                        sid,
                        in_column,
                        surface,
                        title_of(surface),
                        is_active,
                        &theme,
                        cx,
                    )
                    .into_any_element()
                }
                RailItem::Plus if phase == RailPhase::Collapsed => continue,
                RailItem::Plus => self
                    .render_rail_plus(sid, files_available, git, &theme, cx)
                    .into_any_element(),
                action => rail_action_button(sid, action, state, tone, cx).into_any_element(),
            };
            entries.push((item.is_surface(), element, shown, RAIL_BUTTON));
        }
        // A divider between the actions and the surfaces wherever one kind
        // follows the other, as shown as the less shown of the two runs.
        // 5px: the 1px line and its 2px margins, as one box the reveal can
        // size.
        let divider = || {
            div()
                .flex_none()
                .h(px(5.0))
                .flex()
                .items_center()
                .child(div().w(px(RAIL_BUTTON - 10.0)).h(px(1.0)).bg(theme.border))
        };
        let mut card = RailStack::new(phase);
        let mut run: Option<(bool, f32)> = None;
        let run_shown = |entries: &[(bool, AnyElement, f32, f32)], from: usize| {
            let kind = entries[from].0;
            entries[from..]
                .iter()
                .take_while(|entry| entry.0 == kind)
                .fold(0.0_f32, |most, entry| most.max(entry.2))
        };
        let shown_runs: Vec<f32> = (0..entries.len())
            .map(|ix| run_shown(&entries, ix))
            .collect();
        for (ix, (kind, element, shown, height)) in entries.into_iter().enumerate() {
            match run {
                Some((prev_kind, prev_shown)) if prev_kind != kind => {
                    card.push(divider(), prev_shown.min(shown_runs[ix]), 5.0);
                    run = Some((kind, shown));
                }
                Some((_, prev_shown)) => run = Some((kind, prev_shown.max(shown))),
                None => run = Some((kind, shown)),
            }
            card.push(element, shown, height);
        }
        // Hover by position: the buttons occlude the card, so its own
        // hitbox never reads as hovered under them.
        let shell = cx.entity().downgrade();
        let watcher = gpui::canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Bubble {
                        let inside = bounds.contains(&event.position);
                        shell
                            .update(cx, |this, cx| this.set_rail_hovered(sid, inside, cx))
                            .ok();
                    }
                });
            },
        )
        .absolute()
        .inset_0();
        let card = card
            .into_div()
            .relative()
            .flex_none()
            .min_h_0()
            .p(px(3.0))
            .rounded(px(RIGHT_TAB_RADIUS + 5.0))
            .bg(raised_bg)
            .shadow_sm()
            .child(watcher);
        let expand = dock_open.then(|| {
            header_icon_button(
                ("dock-expand", sid),
                icons::EXPAND_ARROWS,
                &theme,
                cx.listener(move |this, _, _, cx| this.toggle_dock_expand(sid, cx)),
            )
        });
        div()
            .flex_none()
            .w(px(RAIL_WIDTH))
            .h_full()
            .pt(px(top))
            .pb(px(RAIL_MARGIN))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(RAIL_GAP))
            .child(card)
            .child(div().flex_1())
            .children(expand)
            .into_any_element()
    }

    /// The `+` — a small menu offering the two surfaces (t3 "Add panel
    /// surface"); mirrors the picker cards. Right-aligned: the rail hugs
    /// the dock's right edge.
    fn render_rail_plus(
        &self,
        sid: SlotId,
        files_available: bool,
        git: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let plus_open = self.menus.right_plus.get() == Some(&sid);
        let plus_group: SharedString = format!("right-surface-add-{sid}").into();
        let plus = div()
            .id(("right-surface-add", sid))
            .size(px(RAIL_BUTTON))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(RIGHT_TAB_RADIUS + 2.0))
            .cursor_pointer()
            .group(plus_group.clone())
            // No tooltip over its own open menu.
            .when(!plus_open, |el| {
                el.tooltip(|_, cx| {
                    cx.new(|_| super::session::FindTooltip("Open a surface".into()))
                        .into()
                })
            })
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, _| {
                    window.prevent_default();
                    this.menus.right_plus.note_trigger_press();
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if this.menus.right_plus.take_press_was_open() {
                    this.close_right_plus(cx);
                } else {
                    this.menus.right_plus.open(sid);
                    cx.notify();
                }
            }))
            .child(
                icon(icons::PLUS)
                    .size(px(15.0))
                    .text_color(if plus_open {
                        theme.text
                    } else {
                        theme.text_muted.opacity(0.55)
                    })
                    .group_hover(plus_group.clone(), |s| s.text_color(theme.text_muted)),
            );
        if !plus_open {
            return plus;
        }
        let closing = self.menus.right_plus.closing_since();
        let menu = rail_plus_menu(sid, files_available, git, cx);
        plus.relative().child(popover::anchored_menu_below_end(
            "right-plus-menu",
            menu,
            closing,
        ))
    }
}

/// The rail's uniform button slot — the drag mechanics (drop-index
/// quantisation + slide offsets) assume equal heights.
const RAIL_BUTTON: f32 = 28.0;
const RAIL_GAP: f32 = 4.0;
const RAIL_SLOT: f32 = RAIL_BUTTON + RAIL_GAP;

/// What the rail's surface column renders.
struct RailTabs {
    sid: SlotId,
    rows: Vec<(DockSurface, SharedString)>,
    dock_open: bool,
    active: DockSurface,
    /// The in-flight reorder: `(from, over, epoch, prev_over)`.
    drag: Option<(usize, usize, usize, usize)>,
    tab_scroll: gpui::ScrollHandle,
}

/// The dock's surfaces as a draggable, scrolling column of icon buttons.
fn render_rail_tabs(
    rail: RailTabs,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> gpui::Stateful<gpui::Div> {
    let RailTabs {
        sid,
        rows,
        dock_open,
        active,
        drag,
        tab_scroll,
    } = rail;
    let count = rows.len();
    // The column IS the scroller (a short tile can overflow it); drop
    // math runs in content coordinates (viewport y plus the scrolled-off
    // height).
    let scroll_for_drag = tab_scroll.clone();
    let mut tabs = div()
        .id(("dock-rail-tabs", sid))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(RAIL_GAP))
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&tab_scroll)
        .on_drag_move::<DockTabDrag>(cx.listener(
            move |this, event: &gpui::DragMoveEvent<DockTabDrag>, _, cx| {
                let payload = event.drag(cx);
                if payload.slot != sid {
                    return;
                }
                let from = payload.from;
                let rel_y = f32::from(event.event.position.y)
                    - f32::from(event.bounds.top())
                    - f32::from(scroll_for_drag.offset().y);
                let over = crate::terminal::panel::drop_index(rel_y, RAIL_SLOT, count);
                this.update_dock_tab_drag_over(sid, from, over, cx);
            },
        ))
        .on_drop::<DockTabDrag>(cx.listener(move |this, payload: &DockTabDrag, _, cx| {
            let Some(slot) = this.tiles.slots.get_mut(&sid) else {
                return;
            };
            let drag = slot.dock.tab_drag.take();
            if payload.slot != sid {
                cx.notify();
                return;
            }
            let to = drag.map(|d| d.over).unwrap_or(payload.from);
            this.reorder_dock_tabs(sid, payload.from, to, cx);
        }));
    for (ix, (surface, title)) in rows.into_iter().enumerate() {
        let is_active = dock_open && surface == active;
        let button = rail_tab_button(sid, Some(ix), surface, title, is_active, theme, cx);
        tabs = tabs.child(slide_rail_tab(button, ix, drag));
    }
    tabs
}

/// A stable per-surface key for a rail button's element ids, wherever the
/// button sits.
fn surface_key(surface: DockSurface) -> usize {
    let (tag, id) = match surface {
        DockSurface::Picker => (0, 0),
        DockSurface::Diff(id) => (1, id),
        DockSurface::Files(id) => (2, id),
        DockSurface::SideChat(id) => (3, id),
        DockSurface::Artifact(id) => (4, id),
    };
    ((id as usize) << 3) | tag
}

/// One surface's icon button: activates on click, closes on middle-click or
/// its hover ✕, and drags to reorder from its place `drag_ix` in the
/// surface column (`None`: the pinned surface, which stays put).
fn rail_tab_button(
    sid: SlotId,
    drag_ix: Option<usize>,
    surface: DockSurface,
    title: SharedString,
    is_active: bool,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> gpui::Stateful<gpui::Div> {
    let icon_path = match surface {
        DockSurface::Diff(_) => icons::GIT_BRANCH,
        DockSurface::Files(_) => icons::FOLDER_WITH_FILES,
        DockSurface::Artifact(_) => icons::CODE,
        _ => icons::CHAT_ROUND_LINE,
    };
    let key = surface_key(surface);
    let group: SharedString = format!("dock-rail-tab-{sid}-{key}").into();
    let ghost_title = title.clone();
    // A diff tab's title is its scope ("Working tree", a commit
    // subject) — name the surface too, the icon alone is ambiguous.
    let tooltip: SharedString = match surface {
        DockSurface::Diff(_) => format!("Git · {title}").into(),
        _ => title.clone(),
    };
    div()
        .id(("dock-rail-tab", key))
        .group(group.clone())
        .size(px(RAIL_BUTTON))
        .flex_none()
        .relative()
        .rounded(px(RIGHT_TAB_RADIUS + 2.0))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        // Not `.occlude()`: a BlockMouse hitbox would end the hit
        // test before the scrolling column behind the buttons.
        .block_mouse_except_scroll()
        .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
            window.prevent_default()
        })
        // No fill, active or not (user request): the icon's tone
        // marks the active surface, and hover lifts an idle one.
        .tooltip(move |_, cx| {
            cx.new(|_| super::session::FindTooltip(tooltip.clone()))
                .into()
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.ensure_dock_open(sid, cx);
            this.set_dock_active(sid, surface, cx);
        }))
        // Middle-click closes, like every tab strip.
        .on_mouse_down(
            gpui::MouseButton::Middle,
            cx.listener(move |this, _, _, cx| {
                this.close_dock_surface(sid, surface, cx);
            }),
        )
        .when_some(drag_ix, |el, ix| {
            el.on_drag(
                DockTabDrag {
                    slot: sid,
                    from: ix,
                    title: ghost_title,
                },
                |payload, _point, _, cx| {
                    let title = payload.title.clone();
                    cx.stop_propagation();
                    cx.new(|_| SurfaceTabGhost { title })
                },
            )
        })
        .child(
            icon(icon_path)
                .size(px(15.0))
                .text_color(if is_active {
                    theme.text
                } else {
                    theme.text_muted.opacity(0.55)
                })
                .when(!is_active, |el| {
                    el.group_hover(group.clone(), |s| s.text_color(theme.text_muted))
                }),
        )
        // Hover ✕ badge in the corner — closes this surface.
        .child(
            div()
                .id(("dock-rail-close", key))
                // Inside the button: the scrolling column clips
                // anything past its edge.
                .absolute()
                .top(px(1.0))
                .right(px(1.0))
                .size(px(11.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.surface_raised)
                .border_1()
                .border_color(theme.border_strong)
                .opacity(0.0)
                .group_hover(group.clone(), |s| s.opacity(1.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.close_dock_surface(sid, surface, cx);
                }))
                .child(
                    icon(icons::CLOSE)
                        .size(px(7.0))
                        .text_color(theme.text_muted),
                ),
        )
}

/// Sliding transform while a sibling drags over (the terminal drawer's
/// recipe, vertical): animate 150ms between committed offsets; the dragged
/// button leaves an invisible spacer — the ghost carries it.
fn slide_rail_tab(
    button: gpui::Stateful<gpui::Div>,
    ix: usize,
    drag: Option<(usize, usize, usize, usize)>,
) -> AnyElement {
    match drag {
        Some((from, over, epoch, prev_over)) if ix != from => {
            let target = crate::terminal::panel::slide_offset(ix, from, over) * RAIL_SLOT;
            let start = crate::terminal::panel::slide_offset(ix, from, prev_over) * RAIL_SLOT;
            div()
                .relative()
                .child(button.with_animation(
                    ("dock-rail-slide", (ix as u64) | ((epoch as u64) << 32)),
                    TAB_SLIDE.animation(),
                    move |el, t| el.top(px(motion::lerp(start, target, t))),
                ))
                .into_any_element()
        }
        Some((from, ..)) if ix == from => {
            div().size(px(RAIL_BUTTON)).flex_none().into_any_element()
        }
        _ => button.into_any_element(),
    }
}

/// The `+` menu's rows: Files, and Git where there is git.
fn rail_plus_menu(
    sid: SlotId,
    files_available: bool,
    git: bool,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let theme = Theme::of(cx).clone();
    popover::popover_card(&theme)
        .w(px(168.0))
        .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_right_plus(cx)))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .when(files_available, |el| {
                    el.child(
                        popover::menu_row(&theme, false, "right-plus-files")
                            .id("right-plus-files-row")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.ensure_dock_open(sid, cx);
                                this.add_files_surface(sid, window, cx);
                                this.close_right_plus(cx);
                            }))
                            .child(
                                icon(icons::FOLDER_WITH_FILES)
                                    .size(px(13.0))
                                    .text_color(theme.text_muted),
                            )
                            .child(SharedString::from("Files")),
                    )
                })
                // Git only where there IS git — a non-git project's
                // diff surface would open a dead pane (same gate as
                // the empty-surface picker card).
                .when(git, |el| {
                    el.child(
                        popover::menu_row(&theme, false, "right-plus-diff")
                            .id("right-plus-diff-row")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.ensure_dock_open(sid, cx);
                                this.add_diff_surface(sid, cx);
                                this.close_right_plus(cx);
                            }))
                            .child(
                                icon(icons::GIT_BRANCH)
                                    .size(px(13.0))
                                    .text_color(theme.text_muted),
                            )
                            // "Git", not "Git diff" — the surface hosts
                            // history and per-commit views too (user
                            // request; matches the picker card).
                            .child(SharedString::from("Git")),
                    )
                }),
        )
        .into_any_element()
}

/// The tile state the rail's action buttons reflect.
#[derive(Clone, Copy)]
struct RailActions {
    terminal_open: bool,
    /// The side panel button's state: the dock open (on the Botboard, or
    /// the board's detail panel).
    dock_open: bool,
    /// The Botboard's chat (its side panel button toggles the right side).
    board: bool,
    group: Option<crate::workspace::GroupId>,
    zoomed: bool,
}

/// One tile action button (terminal, side panel, split, zoom) — moved
/// here from the tab row (user request). Split and zoom need the tile's
/// group; [`Shell::render_session_rail`] offers them only with one.
fn rail_action_button(
    sid: SlotId,
    item: RailItem,
    state: RailActions,
    tone: RailTone,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let RailActions {
        terminal_open,
        dock_open,
        board,
        group,
        zoomed,
    } = state;
    match (item, group) {
        (RailItem::Terminal, _) => rail_button(
            format!("rail-terminal-{sid}").into(),
            icons::TERMINAL,
            terminal_open,
            "Terminal",
            tone,
            cx.listener(move |this, _, window, cx| this.toggle_terminal(sid, window, cx)),
        )
        .into_any_element(),
        (RailItem::Dock, _) => rail_button(
            format!("rail-dock-{sid}").into(),
            icons::SIDEBAR_MINIMALISTIC,
            dock_open,
            "Side panel",
            tone,
            cx.listener(move |this, _, _, cx| {
                if board {
                    this.toggle_board_side(sid, cx);
                } else {
                    this.toggle_dock(sid, cx);
                }
            }),
        )
        .into_any_element(),
        (RailItem::Split, Some(group)) => rail_button(
            format!("rail-split-{sid}").into(),
            icons::DIFF_SPLIT,
            false,
            "Split right",
            tone,
            cx.listener(move |this, _, _, cx| {
                this.workspace.focus(group);
                this.split_focused(crate::workspace::Edge::Right, cx);
            }),
        )
        .into_any_element(),
        (RailItem::Zoom, Some(group)) => rail_button(
            format!("rail-zoom-{sid}").into(),
            icons::EXPAND_ARROWS,
            zoomed,
            if zoomed { "Restore tiles" } else { "Zoom tile" },
            tone,
            cx.listener(move |this, _, _, cx| {
                this.workspace.toggle_zoom(group);
                this.workspace_changed(cx);
            }),
        )
        .into_any_element(),
        _ => Empty.into_any_element(),
    }
}

/// The rail's margin around its card (room for the card's shadow too).
pub(super) const RAIL_MARGIN: f32 = 6.0;

/// The rail's full width: its card (a 28px button + the card's 3px
/// padding each side) plus the margin on both sides.
pub(super) const RAIL_WIDTH: f32 = 28.0 + 6.0 + 2.0 * RAIL_MARGIN;

/// Icon tones for the rail's buttons: the active one reads in full text
/// colour, idle ones lighter, lifting on hover — no fills (user request).
#[derive(Clone, Copy)]
struct RailTone {
    on: gpui::Hsla,
    off: gpui::Hsla,
    hover: gpui::Hsla,
}

/// One rail action button (terminal / dock / split / zoom).
fn rail_button(
    id: SharedString,
    icon_path: &'static str,
    on: bool,
    tip: &'static str,
    tone: RailTone,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let debug_id = id.clone();
    div()
        .id(id.clone())
        .debug_selector(move || debug_id.to_string())
        .group(id.clone())
        .size(px(28.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(RIGHT_TAB_RADIUS + 2.0))
        .cursor_pointer()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .tooltip(move |_, cx| cx.new(|_| super::session::FindTooltip(tip.into())).into())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx)
        })
        .child(
            icon(icon_path)
                .size(px(15.0))
                .text_color(if on { tone.on } else { tone.off })
                .when(!on, |el| {
                    el.group_hover(id, move |s| s.text_color(tone.hover))
                }),
        )
}

/// A link Files can't show: an existing absolute path on this device is
/// revealed in the system file manager; anything else does nothing.
fn reveal_if_here(path: &str, here: bool, cx: &mut App) {
    let path = std::path::Path::new(path);
    if here && path.is_absolute() && path.exists() {
        cx.reveal_path(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_surface_reorder_moves_mixed_strips() {
        // The surface strip mixes diffs, files, and side chats;
        // the drag-drop reorder must move them as one ordered list.
        let mut tabs = vec![
            DockSurface::Diff(1),
            DockSurface::Files(2),
            DockSurface::SideChat(3),
            DockSurface::Diff(4),
            DockSurface::SideChat(5),
        ];
        // Drag the first side chat (index 2) to the end.
        assert!(reorder_dock_surfaces(&mut tabs, 2, 4));
        assert_eq!(
            tabs,
            vec![
                DockSurface::Diff(1),
                DockSurface::Files(2),
                DockSurface::Diff(4),
                DockSurface::SideChat(5),
                DockSurface::SideChat(3),
            ]
        );
        // Drag it back to the front.
        assert!(reorder_dock_surfaces(&mut tabs, 4, 0));
        assert_eq!(tabs[0], DockSurface::SideChat(3));
        assert_eq!(tabs[1], DockSurface::Diff(1));
        // Out-of-bounds and same-index drags are no-ops (no notify).
        let before = tabs.clone();
        assert!(!reorder_dock_surfaces(&mut tabs, 9, 1));
        assert!(!reorder_dock_surfaces(&mut tabs, 1, 1));
        assert!(!reorder_dock_surfaces(&mut tabs, 1, 9));
        assert_eq!(tabs, before);
    }

    /// What the collapsed rail shows comes first, in the same order, so
    /// expanding only adds buttons under it.
    #[test]
    fn the_rail_keeps_its_collapsed_buttons_in_place() {
        use RailItem::*;
        let (git, files) = (DockSurface::Diff(1), DockSurface::Files(2));
        let available = [
            Terminal,
            Dock,
            Split,
            Zoom,
            Surface(files),
            Surface(git),
            Plus,
        ];
        // Git open: the side panel toggle and Git stay on top.
        let pins = RailPins {
            surface: Some(git),
            ..Default::default()
        };
        let order = rail_order(&available, pins);
        assert_eq!(
            order,
            vec![
                Dock,
                Surface(git),
                Terminal,
                Split,
                Zoom,
                Surface(files),
                Plus
            ]
        );
        // Whatever is pinned, the collapsed buttons are the order's head.
        for pins in [
            RailPins::default(),
            pins,
            RailPins {
                terminal: true,
                zoom: true,
                surface: Some(files),
            },
        ] {
            let order = rail_order(&available, pins);
            let shown: Vec<_> = available
                .iter()
                .copied()
                .filter(|item| item.pinned(pins))
                .collect();
            assert_eq!(order[..shown.len()], shown[..], "{pins:?}");
            assert_eq!(order.len(), available.len());
        }
        // Nothing open: the toggle alone, then the usual order.
        assert_eq!(
            rail_order(&available, RailPins::default()),
            vec![
                Dock,
                Terminal,
                Split,
                Zoom,
                Surface(files),
                Surface(git),
                Plus
            ]
        );
    }

    /// Dragging in the surface column moves surfaces around the pinned one
    /// (and stale entries), which stays where it is.
    #[test]
    fn the_surface_column_reorders_around_the_pinned_surface() {
        let (a, b, c, d) = (
            DockSurface::Diff(1),
            DockSurface::Files(2),
            DockSurface::Artifact(3),
            DockSurface::SideChat(4),
        );
        let mut surfaces = vec![a, b, c, d];
        let pins = RailPins {
            surface: Some(b),
            ..Default::default()
        };
        let column = rail_column(&surfaces, Some(pins));
        assert_eq!(column, vec![a, c, d]);
        // d (column 2) to the front.
        assert!(reorder_dock_column(&mut surfaces, &column, 2, 0));
        assert_eq!(surfaces, vec![d, b, a, c]);
        // No-ops change nothing.
        let column = rail_column(&surfaces, Some(pins));
        assert!(!reorder_dock_column(&mut surfaces, &column, 1, 1));
        assert!(!reorder_dock_column(&mut surfaces, &column, 0, 9));
        assert_eq!(surfaces, vec![d, b, a, c]);
        // Without a pin the column is every surface.
        assert_eq!(rail_column(&surfaces, None), surfaces);
    }

    /// A rail card of three buttons, the outer two expanded-only.
    struct RailProbe(RailPhase);

    impl gpui::Render for RailProbe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let phase = self.0;
            let button = |selector: &'static str| {
                div()
                    .size(px(RAIL_BUTTON))
                    .debug_selector(move || selector.into())
            };
            let mut card = RailStack::new(phase);
            card.push(button("rail-probe-first"), phase.shown(true), RAIL_BUTTON);
            card.push(button("rail-probe-kept"), 1.0, RAIL_BUTTON);
            card.push(button("rail-probe-last"), phase.shown(true), RAIL_BUTTON);
            div().child(
                card.into_div()
                    .p(px(3.0))
                    .debug_selector(|| "rail-probe-card".into()),
            )
        }
    }

    /// The card's height and the kept button's offset in it at `phase`.
    fn rail_probe_layout(
        cx: &mut gpui::TestAppContext,
        window: gpui::WindowHandle<RailProbe>,
        phase: RailPhase,
    ) -> (f32, f32) {
        window
            .update(cx, |probe, _, cx| {
                probe.0 = phase;
                cx.notify();
            })
            .unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear();
        });
        let card = visual.debug_bounds("rail-probe-card").unwrap();
        let kept = visual.debug_bounds("rail-probe-kept").unwrap();
        (
            f32::from(card.size.height),
            f32::from(kept.top() - card.top()),
        )
    }

    /// Mid-tween the card wraps what it shows: its height and the kept
    /// button's place run straight from collapsed to expanded. (On
    /// negative margins it shrank to its padding: taffy sizes a column
    /// around them wrongly.)
    #[gpui::test]
    fn the_rail_card_grows_with_its_buttons(cx: &mut gpui::TestAppContext) {
        let window = cx.open_window(gpui::size(px(200.0), px(400.0)), |_, _| {
            RailProbe(RailPhase::Collapsed)
        });
        let near =
            |(a, b): (f32, f32), (x, y): (f32, f32)| (a - x).abs() <= 1.0 && (b - y).abs() <= 1.0;
        // Collapsed: the kept button alone. Expanded: all three, 4px apart.
        let collapsed = (3.0 + RAIL_BUTTON + 3.0, 3.0);
        let expanded = (collapsed.0 + 2.0 * RAIL_SLOT, 3.0 + RAIL_SLOT);
        let layout = rail_probe_layout(cx, window, RailPhase::Collapsed);
        assert!(near(layout, collapsed), "collapsed: {layout:?}");
        let layout = rail_probe_layout(cx, window, RailPhase::Expanded);
        assert!(near(layout, expanded), "expanded: {layout:?}");
        for p in [0.0, 0.1, 0.5, 0.9, 1.0] {
            let layout = rail_probe_layout(cx, window, RailPhase::Animating(p));
            let want = (
                motion::lerp(collapsed.0, expanded.0, p),
                motion::lerp(collapsed.1, expanded.1, p),
            );
            assert!(near(layout, want), "p = {p}: {layout:?}, want {want:?}");
        }
    }

    #[test]
    fn a_new_dock_is_closed_on_the_picker() {
        let dock = Dock::new();
        assert!(!dock.open && !dock.expanded);
        assert_eq!(dock.active, DockSurface::Picker);
        assert!(dock.surfaces.is_empty());
    }

    #[test]
    fn dock_width_keeps_the_chat_minimum() {
        let min_area = session::CHAT_MIN_WIDTH + DOCK_MIN_WIDTH;
        // Roomy: the preferred width stands.
        assert_eq!(dock_width(1400.0, 520.0, false), 520.0);
        // Narrower: capped so the chat keeps its minimum.
        assert_eq!(
            dock_width(min_area + 40.0, 520.0, false),
            DOCK_MIN_WIDTH + 40.0
        );
        // Below the absolute minimum the preference is raised.
        assert_eq!(dock_width(1400.0, 100.0, false), DOCK_MIN_WIDTH);
        // Expanded: the whole area.
        assert_eq!(dock_width(1400.0, 520.0, true), 1400.0);
    }

    #[test]
    fn dock_sizes_are_fractions_of_the_session_area() {
        // A remembered share scales with the tile…
        assert_eq!(fraction_of(500.0, 1000.0), Some(0.5));
        assert_eq!(preferred_size(Some(0.5), 520.0, 1600.0), 800.0);
        assert_eq!(
            dock_width(1600.0, preferred_size(Some(0.5), 520.0, 1600.0), false),
            800.0
        );
        // …never dragged, the legacy global width applies.
        assert_eq!(preferred_size(None, 520.0, 1600.0), 520.0);
        // Unmeasured areas remember nothing; absurd shares are clamped.
        assert_eq!(fraction_of(500.0, 0.0), None);
        assert_eq!(
            fraction_of(5000.0, 1000.0),
            Some(crate::prefs::DOCK_FRACTION_MAX)
        );
        // The chat column keeps its minimum; the dock keeps its own.
        let area = 1000.0;
        let wide = preferred_size(Some(0.9), 520.0, area);
        assert_eq!(
            dock_width(area, wide, false),
            area - session::CHAT_MIN_WIDTH
        );
        let slim = preferred_size(Some(0.1), 520.0, area);
        assert_eq!(dock_width(area, slim, false), DOCK_MIN_WIDTH);
    }

    #[test]
    fn terminal_height_is_a_clamped_fraction() {
        assert_eq!(terminal_dock_height(Some(0.4), 280.0, 1000.0), 400.0);
        assert_eq!(terminal_dock_height(None, 280.0, 1000.0), 280.0);
        // Never below the minimum, never above the viewport-relative cap.
        assert_eq!(
            terminal_dock_height(Some(0.05), 280.0, 1000.0),
            crate::prefs::TERMINAL_MIN_HEIGHT
        );
        assert_eq!(
            terminal_dock_height(Some(0.95), 280.0, 1000.0),
            1000.0 * crate::prefs::TERMINAL_MAX_VH
        );
    }

    #[test]
    fn a_short_tile_keeps_its_composer_above_the_terminal() {
        let bar = crate::terminal::panel::TAB_BAR_HEIGHT + 1.0;
        // Roomy: the terminal keeps its height; the transcript gets the rest.
        assert_eq!(fit_terminal_height(280.0, 800.0, 200.0), 280.0);
        assert_eq!(fit_terminal_height(165.0, 365.0, 200.0), 165.0);
        // Short: it shrinks to the room under the 200px composer stack (the
        // transcript is already down to nothing)…
        assert_eq!(fit_terminal_height(165.0, 330.0, 200.0), 130.0);
        assert_eq!(
            fit_terminal_height(165.0, 200.0 + bar + TERMINAL_BODY_MIN, 200.0),
            bar + TERMINAL_BODY_MIN
        );
        // …then collapses to its tab bar…
        assert_eq!(
            fit_terminal_height(165.0, 200.0 + bar + TERMINAL_BODY_MIN - 1.0, 200.0),
            bar
        );
        assert_eq!(fit_terminal_height(165.0, 200.0 + bar, 200.0), bar);
        // …then hides; the composer is never the one clipped.
        assert_eq!(fit_terminal_height(165.0, 200.0 + bar - 1.0, 200.0), 0.0);
        assert_eq!(fit_terminal_height(165.0, 150.0, 200.0), 0.0);
        for area in [120.0, 230.0, 260.0, 330.0, 500.0] {
            let terminal = fit_terminal_height(165.0, area, 200.0);
            assert!(area - terminal >= 200.0_f32.min(area), "{area}: {terminal}");
        }
    }

    #[test]
    fn a_narrow_area_hands_the_dock_the_whole_tile() {
        let min_area = session::CHAT_MIN_WIDTH + DOCK_MIN_WIDTH;
        assert!(dock_takes_over(min_area - 1.0));
        assert!(!dock_takes_over(min_area));
        assert_eq!(dock_width(min_area - 1.0, 520.0, false), min_area - 1.0);
        // A half-window tile (~700px) keeps its chat beside the dock.
        assert!(!dock_takes_over(700.0));
        assert!(dock_width(700.0, 520.0, false) <= 700.0 - session::CHAT_MIN_WIDTH);
    }
}
