//! The Botboard's workspace column: the current bot's conversation as one
//! card, and the detail panel sliding in beside it. The card renders the
//! board slot with the session machinery a tile uses, under a header naming
//! the bot instead of a tab strip, with a tile's rail in its top-right
//! corner (no close button, no split or zoom): the terminal, and the dock
//! with Files and Git over the workspace's folder and granted projects.
//!
//! The right side is for details, one at a time: the chat's dock and the
//! detail panel never show together. Opening either shuts the other, and
//! the rail's side panel button stands for both: it shuts whichever is
//! open, else opens the one shown last ([`side_toggle`]).

use super::super::session::SlotId;
use super::super::workspace_view::TILE_HEADER_HEIGHT;
use super::*;

/// The gap between the detail panel and the chat card (the panel's resize
/// handle sits in it), and the narrowest the chat gets beside the panel.
const PANEL_GAP: f32 = 8.0;
const CHAT_MIN_W: f32 = 380.0;

/// The drag payload of the panel's resize handle.
pub(in crate::shell) struct BotPanelResize;

/// Which of the two the Botboard's right side showed last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::shell) enum BoardSide {
    /// The detail panel (Needs you, a plan, a session…).
    #[default]
    Panel,
    /// The chat's dock (Files, Git, side chats, pages).
    Dock,
}

/// What the chat's side panel button does on the Botboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::shell) enum SideToggle {
    /// Shut what is open (both, should both ever be).
    Close,
    OpenDock,
    OpenPanel,
}

/// The side panel button's press: shut what is open, else reopen what was
/// shown last; the dock only with a tab to show (an empty dock is only its
/// picker), the panel otherwise. Pure.
pub(in crate::shell) fn side_toggle(
    dock_open: bool,
    panel_open: bool,
    last: BoardSide,
    dock_has_tabs: bool,
) -> SideToggle {
    if dock_open || panel_open {
        SideToggle::Close
    } else if last == BoardSide::Dock && dock_has_tabs {
        SideToggle::OpenDock
    } else {
        SideToggle::OpenPanel
    }
}

impl Shell {
    /// The workspace column on the Botboard (see the module docs): primary
    /// topic card plus ONE right auxiliary slot — either an open Beside Topic,
    /// the Detail Panel, or the primary topic's Chat Dock (never both a Beside
    /// Topic and a Detail Panel simultaneously).
    pub(in crate::shell) fn render_botboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chat = self.render_board_chat(window, cx);
        let beside = if self.board.panel.is_some()
            || self.board.panel_last.is_some()
            || self.board_dock_open()
        {
            None
        } else {
            self.render_beside_topic_column(window, cx)
        };
        let panel = self.render_panel_column(window, cx);
        div()
            .id("botboard")
            .flex_1()
            .min_w_0()
            .min_h_0()
            // The workspace's insets: 8px on the window edges, the seam
            // gutter beside the sidebar.
            .ml(px(self.workspace_left_inset()))
            .mt(px(PANEL_EDGE_INSET))
            .mb(px(PANEL_EDGE_INSET))
            .mr(px(PANEL_EDGE_INSET))
            .flex()
            .flex_row()
            .child(chat)
            .children(beside)
            .children(panel)
            .into_any_element()
    }

    /// Optional clean 2-column split card for a second open topic ("Open
    /// beside"), reusing the exact native card surface with zero glowing
    /// borders or coloured frames.
    fn render_beside_topic_column(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let sid = self.board.beside_slot?;
        let chat_id = self.board_beside_chat()?.to_string();
        let theme = Theme::of(cx).clone();
        let (bot_id, title) = {
            let state = self.state.read(cx);
            let bot = current_bot(&state.bots, self.settings.botboard_bot.as_deref())?;
            let title = super::topics::topic_badge_for_chat(state, &bot.id, &chat_id)
                .unwrap_or_else(|| "Topic".to_string());
            (bot.id.clone(), title)
        };
        let card_bg = crate::appearance::chat_style::panel_background(
            crate::appearance::chat_style::settings(cx),
            &theme,
            true,
        );
        let promote_bot = bot_id.clone();
        let promote_chat = chat_id.clone();
        let close_btn =
            super::items::icon_button("botboard-beside-close", icons::CLOSE, "Close split", &theme)
                .debug_selector(|| "botboard-beside-close".into())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, _, cx| this.close_topic_beside(cx)));
        let swap_btn = super::items::icon_button(
            "botboard-beside-swap",
            icons::ARROW_LEFT,
            "Focus as primary topic",
            &theme,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, _, cx| {
            this.focus_workspace_topic_ui(&promote_bot, &promote_chat, cx);
        }));
        let header = div()
            .flex_none()
            .h(px(TILE_HEADER_HEIGHT))
            .w_full()
            .px(px(14.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text.opacity(0.9))
                    .child(SharedString::from(title)),
            )
            .child(swap_btn)
            .child(close_btn);
        let body = self.render_session(sid, window, cx);
        Some(
            div()
                .id("botboard-beside")
                .debug_selector(|| "botboard-beside".into())
                .flex_1()
                .min_w_0()
                .h_full()
                .pl(px(PANEL_GAP))
                .child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .rounded(px(PANEL_CORNER_RADIUS))
                        .bg(card_bg)
                        .shadow_sm()
                        .overflow_hidden()
                        .relative()
                        .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                            if !this.board.beside_focused {
                                this.board.beside_focused = true;
                                this.sync_follow(cx);
                                cx.notify();
                            }
                        }))
                        .child(header)
                        .child(div().flex_1().min_h_0().relative().flex().child(body)),
                )
                .into_any_element(),
        )
    }

    /// The conversation card: the bot's header over its session area, or the
    /// empty state with no bots.
    fn render_board_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let header = self.render_board_header(&theme, cx);
        let migration_warnings = self.render_migration_warnings(&theme, cx);
        let body = match self.board.slot {
            Some(sid) => self.render_session(sid, window, cx),
            None => self.render_board_placeholder(&theme, cx),
        };
        // A tile's rail, floating over the card's right edge like a
        // focused tile's (Windows: under the caption buttons).
        let rail = self.board.slot.map(|sid| {
            let top = if cfg!(target_os = "windows") {
                Theme::TITLEBAR_HEIGHT
            } else {
                super::super::dock::RAIL_MARGIN
            };
            div()
                .absolute()
                .top_0()
                .right_0()
                .bottom_0()
                .w(px(super::super::dock::RAIL_WIDTH))
                .child(self.render_session_rail(sid, top, window, cx))
        });
        let card_bg = crate::appearance::chat_style::panel_background(
            crate::appearance::chat_style::settings(cx),
            Theme::of(cx),
            true,
        );
        div()
            .id("botboard-chat")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .rounded(px(PANEL_CORNER_RADIUS))
            .bg(card_bg)
            .shadow_sm()
            .overflow_hidden()
            .relative()
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                if this.board.beside_focused {
                    this.board.beside_focused = false;
                    this.sync_follow(cx);
                    cx.notify();
                }
            }))
            .child(header)
            .children(migration_warnings)
            .child(div().flex_1().min_h_0().relative().flex().child(body))
            .children(rail)
            .into_any_element()
    }

    /// Quiet, dismissible strip for non-fatal warnings returned by `MigrateBot`
    /// for the currently displayed workspace.
    fn render_migration_warnings(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let current = self.settings.botboard_bot.as_deref()?;
        let (bot_id, warnings) = self.board.migration_warnings.as_ref()?;
        if bot_id != current || warnings.is_empty() {
            return None;
        }
        let right =
            board_header_right_inset(self.board.slot.is_some(), cfg!(target_os = "windows"));
        Some(
            div()
                .id("bot-migration-warnings")
                .flex_none()
                .w_full()
                .pl(px(14.0))
                .pr(px(right))
                .py(px(8.0))
                .border_b_1()
                .border_color(crate::kit::theme::hairline(0.06))
                .bg(crate::kit::theme::ink(0.025))
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .child(
                    div().flex_none().mt(px(5.0)).child(
                        div()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(theme.warning.opacity(0.9)),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(warnings.iter().map(|warning| {
                            div()
                                .text_size(px(12.0))
                                .line_height(px(17.0))
                                .text_color(theme.text_muted)
                                .child(SharedString::from(warning.clone()))
                        })),
                )
                .child(
                    div()
                        .id("bot-migration-warnings-dismiss")
                        .role(gpui::Role::Button)
                        .aria_label("Dismiss")
                        .flex_none()
                        .size(px(22.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(crate::kit::theme::ink(0.07)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.board.migration_warnings = None;
                            cx.notify();
                        }))
                        .child(
                            icon(icons::CLOSE)
                                .size(px(12.0))
                                .text_color(theme.text_muted),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The card's header: the bot's avatar and name where a tile has its
    /// tabs, and the window's drag region like any top-row tile header. It
    /// clears the window controls while the sidebar is collapsed.
    fn render_board_header(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (bot, topic_badge) = {
            let state = self.state.read(cx);
            let bot = self
                .settings
                .botboard_bot
                .as_deref()
                .and_then(|id| state.bots.iter().find(|b| b.id == id))
                .cloned();
            let badge = bot.as_ref().and_then(|bot| {
                let open_count =
                    cypher_proto::all_open_topics(&state.bot_records.segments, &bot.id).len();
                let chat_id = self
                    .board_chat()
                    .map(str::to_string)
                    .unwrap_or_else(|| bot.chat_id.clone());
                (open_count > 0)
                    .then(|| super::topics::topic_badge_for_chat(state, &bot.id, &chat_id))
                    .flatten()
            });
            (bot, badge)
        };
        let sidebar_now = self.eval_tween(self.motion.sidebar_tween, self.sidebar_target());
        let card_left = sidebar_now + self.workspace_left_inset();
        let left = (self.title_bar_content_start() - card_left).max(14.0);
        let header = div()
            .flex_none()
            .h(px(TILE_HEADER_HEIGHT))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .pl(px(left))
            .pr(px(board_header_right_inset(
                self.board.slot.is_some(),
                cfg!(target_os = "windows"),
            )))
            .when_some(bot, |el, bot| {
                el.child(crate::appearance::bot_style::bot_avatar(
                    &bot.name,
                    bot.icon.as_deref(),
                    bot.color.as_deref(),
                    18.0,
                    theme,
                ))
                .child(
                    div()
                        .flex_none()
                        .max_w(px(180.0))
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text.opacity(0.9))
                        .child(SharedString::from(transcript::single_line(&bot.name))),
                )
                .when_some(topic_badge, |el, title| {
                    el.child(
                        div()
                            .flex_none()
                            .text_size(px(12.0))
                            .text_color(theme.text_faint)
                            .child("·"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(title)),
                    )
                })
                .child(div().flex_1())
                .child(self.render_board_actions(&bot, theme, cx))
            });
        self.titlebar_drag_region("botboard-header", header, cx)
            .into_any_element()
    }

    /// The bot's own actions where a tile keeps its own: the activity log,
    /// pause (or resume) and settings. The detail panel opens and closes
    /// from the rail's side panel button beside them. A press here never
    /// starts the window drag the header is.
    fn render_board_actions(&self, bot: &Bot, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let edit_id = bot.id.clone();
        let settings = super::items::icon_button(
            "bot-header-settings",
            icons::TUNING,
            "Workspace settings",
            theme,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(
            cx.listener(move |this, _, _, cx| this.open_bot_dialog(Some(edit_id.clone()), cx)),
        );
        let activity = super::items::icon_button(
            "bot-header-activity",
            icons::PULSE,
            "Activity: everything it did",
            theme,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, _, cx| this.open_panel(PanelItem::Activity, cx)));
        let (glyph, tip) = if bot.paused {
            (icons::PLAY, "Resume: let it run routines and start work")
        } else {
            (icons::PAUSE, "Pause: no routines run and no work starts")
        };
        let (pause_id, paused) = (bot.id.clone(), bot.paused);
        let pause = super::items::icon_button("bot-header-pause", glyph, tip, theme)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.mutate(
                    serde_json::json!({
                        "op": "setBotPaused", "botId": pause_id, "paused": !paused,
                    }),
                    cx,
                )
            }));
        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .children(self.render_topic_actions(&bot.id, theme, cx))
            .child(activity)
            .child(pause)
            .child(settings)
            .into_any_element()
    }

    /// No conversation to show: the empty state once the bots frame says
    /// there are none, else nothing while it loads.
    fn render_board_placeholder(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let empty = {
            let state = self.state.read(cx);
            state.bots_synced && state.bots.is_empty()
        };
        if !empty {
            return div().size_full().into_any_element();
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .child(
                div()
                    .size(px(56.0))
                    .rounded(px(15.0))
                    .bg(crate::kit::theme::ink(0.06))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        icon(icons::BOT)
                            .size(px(26.0))
                            .text_color(theme.text_muted),
                    ),
            )
            .child(
                div()
                    .mt(px(4.0))
                    .text_size(px(15.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(SharedString::from("No workspaces yet")),
            )
            .child(
                div()
                    .max_w(px(340.0))
                    .text_center()
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(
                        "A workspace looks after the projects you give it: it answers questions, plans work and runs it.",
                    )),
            )
            .child(
                popover::btn_primary(theme, "New workspace")
                    .id("botboard-empty-new-bot")
                    .mt(px(6.0))
                    .on_click(cx.listener(|this, _, _, cx| this.open_bot_dialog(None, cx))),
            )
            .into_any_element()
    }

    /// The panel's animated container: it grows from the column's right
    /// edge as the chat narrows, and clips a fixed-width card so the content
    /// never reflows mid-slide. `None` once shut.
    fn render_panel_column(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let span = self.panel_span_in(window);
        let target = if self.board.panel.is_some() {
            span
        } else {
            0.0
        };
        let width = self.eval_tween(self.board.panel_tween, target).min(span);
        if width < 0.5 && self.board.panel.is_none() {
            if self.board.panel_last.take().is_some() || self.board.session_slot.is_some() {
                self.sync_panel_session(cx);
            }
            self.board.panel_tween = None;
            self.drop_panel_extras();
            return None;
        }
        let item = self
            .board
            .panel
            .clone()
            .or_else(|| self.board.panel_last.clone())?;
        // An item that no longer resolves (its record went away) slides the
        // panel shut, empty, instead of leaving the chat narrowed.
        let card = match self.render_panel_card(&item, window, cx) {
            Some(card) => card,
            None => {
                if self.board.panel.as_ref() == Some(&item) {
                    self.close_panel(cx);
                }
                // Gone: the header's button opens the page instead.
                if self.board.panel_recent.as_ref() == Some(&item) {
                    self.board.panel_recent = None;
                }
                let card_bg = crate::appearance::chat_style::panel_background(
                    crate::appearance::chat_style::settings(cx),
                    Theme::of(cx),
                    true,
                );
                div()
                    .size_full()
                    .rounded(px(PANEL_CORNER_RADIUS))
                    .bg(card_bg)
                    .shadow_sm()
                    .into_any_element()
            }
        };
        // The handle is the gap itself, drawn like the gap between split
        // tiles: a faint wash on hover. A drag resizes, a double click
        // resets.
        let wash = Theme::of(cx).border_strong.opacity(0.5);
        let handle = self
            .resize_handle(
                "bot-panel-resize",
                || BotPanelResize,
                |shell, _| {
                    shell.settings.bot_panel_width = crate::prefs::BOT_PANEL_DEFAULT;
                    shell.board.panel_tween = None;
                },
                cx,
            )
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(PANEL_GAP))
            .child(
                div()
                    .size_full()
                    .rounded(px(2.0))
                    .hover(move |s| s.bg(wash)),
            );
        // Clipped only while it slides: at rest the cards' shadows fall
        // around them like the chat card's, into the gap and the window's
        // inset.
        let sliding = width < span - 0.5;
        Some(
            div()
                .h_full()
                .flex_none()
                .when(sliding, |el| el.overflow_hidden())
                .w(px(width))
                .child(
                    div()
                        .relative()
                        .w(px(span))
                        .h_full()
                        .pl(px(PANEL_GAP))
                        .child(card)
                        .when(self.board.panel.is_some(), |el| el.child(handle)),
                )
                .into_any_element(),
        )
    }

    /// The panel and its gap as stored, for the open and close tweens.
    pub(super) fn panel_span(&self) -> f32 {
        self.settings.bot_panel_width + PANEL_GAP
    }

    /// The panel's own width as drawn.
    pub(super) fn panel_width_in(&self, window: &Window) -> f32 {
        self.panel_span_in(window) - PANEL_GAP
    }

    /// The panel and its gap as drawn: the stored width, less what the chat
    /// needs to keep its minimum in this window.
    fn panel_span_in(&self, window: &Window) -> f32 {
        let sidebar = if self.settings.sidebar_collapsed {
            0.0
        } else {
            self.settings.sidebar_width
        };
        let room = f32::from(window.viewport_size().width)
            - sidebar
            - self.workspace_left_inset()
            - PANEL_EDGE_INSET
            - CHAT_MIN_W;
        self.panel_span()
            .min(room.max(crate::prefs::BOT_PANEL_MIN + PANEL_GAP))
    }

    /// The chat's side panel button on the Botboard ([`side_toggle`]): shuts
    /// whichever occupant currently holds the right auxiliary slot (Detail
    /// Panel, Chat Dock, or Beside Topic — popping back to a parked Beside
    /// Topic when closing Panel/Dock), else reopens the last right view.
    pub(in crate::shell) fn toggle_board_side(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        let dock_open = slot.dock.open;
        let tabs = !self.dock_surface_rows(slot, cx).is_empty();
        let panel_open = self.board.panel.is_some();
        let beside_open = self.board.beside_topic.is_some();
        if panel_open {
            self.close_panel(cx);
            return;
        }
        if dock_open {
            self.toggle_dock(sid, cx);
            return;
        }
        if beside_open {
            self.close_topic_beside(cx);
            return;
        }
        match side_toggle(false, false, self.board.side, tabs) {
            SideToggle::Close => {}
            SideToggle::OpenDock => self.toggle_dock(sid, cx),
            SideToggle::OpenPanel => self.toggle_panel(cx),
        }
    }

    /// Shut the Botboard chat's dock while another right-slot occupant (Detail
    /// Panel or Beside Topic) is taking over, without restoring a parked beside
    /// topic.
    pub(super) fn close_board_dock(&mut self, cx: &mut Context<Self>) {
        let Some(sid) = self.board.slot else {
            return;
        };
        if self
            .tiles
            .slots
            .get(&sid)
            .is_some_and(|slot| slot.dock.open)
        {
            self.toggle_dock_inner(sid, false, cx);
        }
    }

    /// Dragging the handle: the panel's left edge follows the pointer.
    pub(in crate::shell) fn on_bot_panel_drag(
        &mut self,
        event: &gpui::DragMoveEvent<BotPanelResize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let right = f32::from(window.viewport_size().width) - PANEL_EDGE_INSET;
        let width = right - f32::from(event.event.position.x) - PANEL_GAP / 2.0;
        self.settings.bot_panel_width =
            width.clamp(crate::prefs::BOT_PANEL_MIN, crate::prefs::BOT_PANEL_MAX);
        self.board.panel_tween = None;
        self.schedule_save(cx);
        cx.notify();
    }
}

/// The board header's right inset: room for the rail where its card shares
/// the header band (on Windows the rail starts under the caption buttons,
/// which the titlebar padding already clears).
fn board_header_right_inset(rail: bool, is_windows: bool) -> f32 {
    if rail && !is_windows {
        4.0 + super::super::dock::RAIL_WIDTH
    } else {
        titlebar_right_padding(is_windows, 12.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_side_button_shuts_what_is_open_and_reopens_the_last() {
        use BoardSide::{Dock, Panel};
        // Whatever is open shuts — both, should both ever be.
        for last in [Panel, Dock] {
            assert_eq!(side_toggle(true, false, last, true), SideToggle::Close);
            assert_eq!(side_toggle(false, true, last, true), SideToggle::Close);
            assert_eq!(side_toggle(true, true, last, true), SideToggle::Close);
        }
        // Shut: what was shown last comes back.
        assert_eq!(
            side_toggle(false, false, Panel, true),
            SideToggle::OpenPanel
        );
        assert_eq!(side_toggle(false, false, Dock, true), SideToggle::OpenDock);
        // A dock with no tab left has only its picker: the panel instead.
        assert_eq!(
            side_toggle(false, false, Dock, false),
            SideToggle::OpenPanel
        );
    }

    #[test]
    fn the_board_header_clears_the_rail() {
        let rail = super::super::super::dock::RAIL_WIDTH;
        assert_eq!(board_header_right_inset(true, false), 4.0 + rail);
        assert_eq!(
            board_header_right_inset(false, false),
            titlebar_right_padding(false, 12.0)
        );
        assert_eq!(
            board_header_right_inset(true, true),
            titlebar_right_padding(true, 12.0)
        );
    }
}
