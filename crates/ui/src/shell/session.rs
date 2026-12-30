//! Session slots (docs/design/workspace-layout.md): the per-session UI behind one
//! workspace tab — chat (transcript + status strip + composer), the bottom
//! terminal dock, and the right dock's surfaces ([`super::dock`]).
//!
//! Every slot renders from its own session context
//! ([`AppState::new_session_context`]): a secondary state pinned to the
//! tab's session, so `Transcript`, `Composer`, `Changes`, `FilesPanel` and
//! `TerminalPanel` keep reading `selected_chat` unchanged. A slot exists only
//! for a tab in the workspace: it is created when the tab is first ACTIVE in
//! its group (a restored layout doesn't spin up a context per background
//! tab) and dropped when the tab closes (dropping the context kills its
//! watches).
//!
//! Dock sizes are fractions of the slot's session area, remembered per
//! session in `UiSettings.session_docks` (docs/design/workspace-layout.md,
//! decision 7).

use std::cell::Cell;
use std::rc::Rc;

use super::dock::{Dock, DockSurface, terminal_dock_height};
use super::*;
use crate::prefs::SessionDock;
use crate::workspace::TabKey;

mod find;
mod fork;
mod render;
mod side_chats;
mod slots;
mod terminal;

/// Stable slot identity: survives a canvas tab becoming its session
/// (`TabKey::NewSession` → `TabKey::Session`), so async replies and element
/// listeners can hold it.
pub(super) type SlotId = u64;

/// Side chat cap: at most this many temporary side chat tabs per
/// chat (they are host-memory engine objects; a runaway count would leak
/// docs and streams). Further offers are ignored.
const MAX_SIDE_CHATS_PER_CHAT: usize = 8;

/// Below this chat-column width (beside the dock's minimum) the dock takes
/// the session area over (decision 6).
pub(super) const CHAT_MIN_WIDTH: f32 = 320.0;

/// The dividers between the chat, terminal and dock stop this far short of
/// the tile edges (user request: lines that don't run edge to edge).
pub(super) const DIVIDER_INSET: f32 = 12.0;

/// Drag marker for a slot's terminal-dock height handle.
pub(super) struct TerminalResize(pub(super) SlotId);

/// Find-bar button tooltip (the step/close glyphs carry their key equivalent
/// so the bar teaches ↵ / ⇧↵ / esc without spelling them on the chrome).
pub(super) struct FindTooltip(pub(super) SharedString);

impl Render for FindTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        motion::fade_quick(
            "find-tooltip",
            div()
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(theme.border_strong)
                .bg(theme.surface_raised)
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .child(self.0.clone()),
        )
    }
}

/// Holds a session's transcript layout width across an active horizontal
/// width tween (`panel_tween`, `dock.tween`, or `sidebar_tween`) so
/// `Transcript` never re-wraps and re-shapes visible messages across 12–24
/// intermediate widths, then releases once the tween settles and the final
/// resting bounds have been painted.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) enum HorizontalWidthHold {
    /// No active horizontal width tween; transcript lays out at `.w_full()`.
    #[default]
    Idle,
    /// A horizontal width tween is in flight; transcript lays out at `width`
    /// and defers horizontal `set_viewport_size` updates. `outer` tracks
    /// whether an ancestor width tween (`panel_tween` / `sidebar_tween`)
    /// resized `slot.area`, requiring one post-tween paint pass before
    /// reading the final resting width from `slot.area`.
    Holding { width: f32, outer: bool },
    /// An outer horizontal tween just settled (`raw >= 1.0`). Keep `width`
    /// held through this one paint pass so `slot.area` measures the exact
    /// final resting bounds, then release cleanly on the next frame with ONE
    /// `set_viewport_size` update.
    AwaitAreaPaint { width: f32 },
}

/// The per-session UI of one workspace tab.
pub(super) struct SessionSlot {
    /// The workspace tab this slot renders (re-keyed in place when a canvas
    /// sends its first message).
    pub(super) tab: TabKey,
    /// The session context (see the module docs).
    pub(super) state: Entity<AppState>,
    pub(super) transcript: Entity<Transcript>,
    pub(super) composer: Entity<Composer>,
    /// In-chat find (⌘F): the query field and the frame that owns its keys.
    /// Whether the BAR is on screen is the transcript's state
    /// ([`Transcript::find_open`]) — this pair is just the chrome, so a chat
    /// switch closing find over there closes the bar here with no second
    /// flag to keep in step.
    pub(super) find_input: Entity<TextInput>,
    pub(super) find_focus: gpui::FocusHandle,
    /// Focus lands in the field on the render after ⌘F (the element has to
    /// exist first — the palette flows do the same).
    pub(super) find_focus_pending: bool,
    /// Session-level subagents chrome (current chat's live subagent runs): a
    /// compact trigger on the status strip's right edge with an upward
    /// inspector popover. Renders Empty without records, so the fixed-height
    /// status strip (and the measured bottom stack) never shifts.
    pub(super) subagents: Entity<SubagentsPanel>,
    /// External file drag hovering the conversation column — shows the
    /// "Drop images to attach" veil over the whole chat area; a drop stages
    /// the files in the composer.
    pub(super) file_drag_active: bool,
    /// Measured height of the bottom chrome stack (status strip + composer)
    /// the full-height transcript scrolls under — written by a
    /// paint-time canvas each frame, read the NEXT frame for the fade inset,
    /// the transcript's bottom clearance, and the jump pill's anchor (the
    /// same one-frame lag every fade here rides).
    pub(super) bottom_stack: Rc<Cell<f32>>,
    /// The new-session canvas's text ripples (still until the pointer
    /// stirs them).
    pub(super) ripples: Rc<std::cell::RefCell<crate::kit::ripples::Ripples>>,
    /// The session area's window bounds (below the tile header), measured at
    /// paint like `bottom_stack`: sizes the docks and drives their drags.
    pub(super) area: Rc<Cell<gpui::Bounds<Pixels>>>,
    /// Last resting chat-column width (captured while idle) so incoming
    /// horizontal width tweens freeze the transcript at its pre-tween width.
    pub(super) resting_chat_width: f32,
    /// Horizontal width-reflow hold state across `panel_tween`, `dock.tween`,
    /// and `sidebar_tween`.
    pub(super) horizontal_hold: HorizontalWidthHold,
    /// Lazy bottom terminal dock: no entity (and no RPC) until first opened.
    pub(super) terminal: Option<Entity<TerminalPanel>>,
    /// Terminal dock open (remembered per session with the sizes below).
    pub(super) terminal_open: bool,
    /// Right dock width / terminal dock height as fractions of the session
    /// area; `None` = never dragged (the legacy global pixel size).
    pub(super) right_fraction: Option<f32>,
    pub(super) terminal_fraction: Option<f32>,
    pub(super) terminal_tween: Option<WidthTween>,
    /// Clears the height tween once it completes (so a closed panel unmounts).
    pub(super) terminal_tween_task: Option<Task<()>>,
    /// Height-drag anchor: (pointer y, height) at mouse-down on the handle.
    pub(super) terminal_drag_anchor: Option<(f32, f32)>,
    /// The right dock (surface host) of this session.
    pub(super) dock: Dock,
    /// Diff surfaces by id — each tab its own [`Changes`] viewer with its own
    /// scope/base pick and diff watch (multiple diff panels, user request).
    pub(super) diffs: std::collections::HashMap<u64, Entity<Changes>>,
    /// Event hookups for [`Self::diffs`] (History rows opening commit tabs).
    pub(super) diff_subs: std::collections::HashMap<u64, Subscription>,
    pub(super) diff_seq: u64,
    /// Files surfaces by id — each tab its own tree + editor over the
    /// chat's checkout.
    pub(super) files: std::collections::HashMap<u64, Entity<FilesPanel>>,
    /// Event hookups for [`Self::files`] ("Mention in Chat").
    pub(super) files_subs: std::collections::HashMap<u64, Subscription>,
    pub(super) files_seq: u64,
    /// Temporary Side Chat tabs: one [`SideChatPanel`] per open
    /// side chat, keyed by a slot-minted sequence id. Owned here so the
    /// shell can promote/close/dispose them and re-render their tabs.
    ///
    /// [`SideChatPanel`]: crate::side_chats::SideChatPanel
    pub(super) side_chats: std::collections::HashMap<u64, Entity<crate::side_chats::SideChatPanel>>,
    pub(super) side_chat_subs: std::collections::HashMap<u64, Subscription>,
    pub(super) side_chat_seq: u64,
    /// Artifact surfaces by id: pages opened from the chat's artifact
    /// cards, one tab per page.
    pub(super) artifacts: std::collections::HashMap<u64, Entity<crate::artifacts::ArtifactPanel>>,
    pub(super) artifact_seq: u64,
    /// Watches on the Files and Git surfaces' views: a change (a file
    /// opened, a scope picked) updates the session's saved docks
    /// ([`Shell::remember_slot_docks`]).
    pub(super) surface_watches: std::collections::HashMap<DockSurface, Subscription>,
    /// Context observation, composer / transcript / find-field events.
    _subscriptions: Vec<Subscription>,
}

impl Shell {
    /// Whether an ancestor horizontal width tween (`sidebar_tween` or
    /// `panel_tween`) is actively resizing `sid`'s session area right now.
    /// Pure: never mutates tween state.
    pub(super) fn is_outer_horizontal_tween_active(&self, sid: SlotId) -> bool {
        // A live session hosted inside the right detail panel sits inside the
        // panel's fixed-width inner container (`w(px(span))`), so outer panel
        // or sidebar slides do not animate its column width frame-by-frame.
        if self.board.session_slot == Some(sid) {
            return false;
        }
        if self.is_tween_in_flight(self.motion.sidebar_tween) {
            return true;
        }
        (self.board.slot == Some(sid) || self.board.beside_slot == Some(sid))
            && self.is_tween_in_flight(self.board.panel_tween)
    }

    /// Whether `(outer_active, dock_active)` horizontal width tweens affecting
    /// `sid` (`panel_tween` / `sidebar_tween` and `slot.dock.tween`) are
    /// actively mid-flight right now. Pure: never mutates tween state.
    fn active_horizontal_tweens(&self, sid: SlotId) -> (bool, bool) {
        let outer = self.is_outer_horizontal_tween_active(sid);
        let dock = self
            .tiles
            .slots
            .get(&sid)
            .is_some_and(|slot| self.is_tween_in_flight(slot.dock.tween));
        (outer, dock)
    }

    /// Whether ANY horizontal width tween affecting `sid` (`panel_tween`,
    /// `dock.tween`, or `sidebar_tween`) is actively mid-flight.
    #[cfg(test)]
    pub(super) fn is_horizontal_tween_active(&self, sid: SlotId) -> bool {
        let (outer, dock) = self.active_horizontal_tweens(sid);
        outer || dock
    }

    /// Releases any active horizontal width hold on `sid` immediately (used on
    /// manual pointer drag-resize so the transcript tracks live drags).
    pub(super) fn clear_horizontal_hold_for_slot(&mut self, sid: SlotId) {
        if let Some(slot) = self.tiles.slots.get_mut(&sid) {
            slot.horizontal_hold = HorizontalWidthHold::Idle;
        }
    }

    /// Releases active horizontal width holds across all slots (used on live
    /// sidebar drag-resize).
    pub(super) fn clear_all_horizontal_holds(&mut self) {
        for slot in self.tiles.slots.values_mut() {
            slot.horizontal_hold = HorizontalWidthHold::Idle;
        }
    }

    /// Advances `sid`'s horizontal width hold and returns
    /// `(effective_chat_width, held_layout_width)` for this frame.
    fn resolve_horizontal_hold(&mut self, sid: SlotId, raw_chat_width: f32) -> (f32, Option<f32>) {
        let (outer_active, dock_active) = self.active_horizontal_tweens(sid);
        let any_active = outer_active || dock_active;
        let reduced = self.motion.reduced_motion;
        let Some(slot) = self.tiles.slots.get_mut(&sid) else {
            return (raw_chat_width, None);
        };
        if reduced {
            slot.horizontal_hold = HorizontalWidthHold::Idle;
            if raw_chat_width > 0.0 {
                slot.resting_chat_width = raw_chat_width;
            }
            return (raw_chat_width, None);
        }
        match slot.horizontal_hold {
            HorizontalWidthHold::Idle => {
                if any_active {
                    let held = if slot.resting_chat_width > 0.0 {
                        slot.resting_chat_width
                    } else {
                        raw_chat_width
                    };
                    if held > 0.0 {
                        slot.horizontal_hold = HorizontalWidthHold::Holding {
                            width: held,
                            outer: outer_active,
                        };
                        return (held, Some(held));
                    }
                }
                if raw_chat_width > 0.0 {
                    slot.resting_chat_width = raw_chat_width;
                }
                (raw_chat_width, None)
            }
            HorizontalWidthHold::Holding { width, outer } => {
                if any_active {
                    slot.horizontal_hold = HorizontalWidthHold::Holding {
                        width,
                        outer: outer || outer_active,
                    };
                    return (width, Some(width));
                }
                if outer {
                    // Wait one paint pass for `slot.area` to measure the final
                    // resting width after an outer `panel_tween` / `sidebar_tween`.
                    slot.horizontal_hold = HorizontalWidthHold::AwaitAreaPaint { width };
                    self.motion.active.set(true);
                    return (width, Some(width));
                }
                slot.horizontal_hold = HorizontalWidthHold::Idle;
                if raw_chat_width > 0.0 {
                    slot.resting_chat_width = raw_chat_width;
                }
                (raw_chat_width, None)
            }
            HorizontalWidthHold::AwaitAreaPaint { width } => {
                if any_active {
                    slot.horizontal_hold = HorizontalWidthHold::Holding {
                        width,
                        outer: outer_active,
                    };
                    return (width, Some(width));
                }
                slot.horizontal_hold = HorizontalWidthHold::Idle;
                if raw_chat_width > 0.0 {
                    slot.resting_chat_width = raw_chat_width;
                }
                (raw_chat_width, None)
            }
        }
    }

    // ---- per-slot render ----

    /// The session area inside a tile (below its header): the chat column
    /// and the right dock side by side, over the terminal dock spanning the
    /// whole width ("Git and files always open on the right, terminal
    /// always at the bottom" — a dock takeover never hides the terminal).
    /// The area's bounds are measured at paint for the docks' sizing and
    /// drags.
    pub(super) fn render_session(
        &mut self,
        sid: SlotId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Restored Files tabs get their composer hookup on the first frame.
        self.hook_files_surfaces(sid, window, cx);
        let (area, raw_chat_width, chat_height, stack_h, transcript, composer) = {
            let Some(slot) = self.tiles.slots.get(&sid) else {
                return Empty.into_any_element();
            };
            let area = slot.area.clone();
            let size = area.get().size;
            let raw_chat_width = (f32::from(size.width) - self.dock_width_now(sid, slot)).max(0.0);
            let term_h = self.eval_tween(slot.terminal_tween, self.terminal_target(slot));
            let chat_height = (f32::from(size.height) - term_h).max(0.0);
            let stack_h = slot.bottom_stack.get();
            (
                area,
                raw_chat_width,
                chat_height,
                stack_h,
                slot.transcript.clone(),
                slot.composer.clone(),
            )
        };
        // Hold the transcript's horizontal width across active panel/dock/sidebar
        // tweens so intermediate widths never trigger 12–24 CoreText reflows;
        // vertical height changes (`terminal_tween`) still apply immediately.
        let (chat_width, held_chat_width) = self.resolve_horizontal_hold(sid, raw_chat_width);
        // MessageRail width gate (hide below 48rem of chat width), the
        // transcript's bottom clearance (the chrome stack floating over its
        // bottom — the terminal dock sits below the chat column, not over
        // it) and the chat column's size (a tile resize re-anchors the list).
        transcript.update(cx, |t, cx| {
            t.set_rail_enabled(rail::rail_visible(chat_width), cx);
            t.set_bottom_clearance(stack_h, cx);
            t.set_viewport_size(chat_width, chat_height, cx);
        });
        // The composer stack floats over the column, under the status strip
        // and below the transcript's top band: a question card never grows
        // past that. (The area is unmeasured on a tile's first frame.)
        if chat_height > 0.0 {
            let room = chat_height - Theme::STATUS_STRIP_HEIGHT - crate::transcript::TOP_CHROME_PX;
            composer.update(cx, |composer, cx| composer.set_available_height(room, cx));
        }
        let chat = self.render_session_chat(sid, chat_height, held_chat_width, window, cx);
        let dock = self.render_dock(sid, cx);
        let terminal = self.render_terminal_container(sid, cx);
        // The session rail floats over the tile's top-right corner
        // (`render_group`), outside this measured area, so it does not
        // shrink the column.
        div()
            .id(("session", sid))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(
                gpui::canvas(move |bounds, _, _| area.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .child(chat)
                    .children(dock),
            )
            .child(terminal)
            .into_any_element()
    }
}
