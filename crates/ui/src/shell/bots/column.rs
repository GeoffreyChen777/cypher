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
    /// The workspace column on the Botboard (3-layer architecture):
    /// - Shared Workspace top bar (Workspace identity + global views/controls)
    /// - 1–2 symmetric main canvas cards: Primary Topic + ONE right slot
    ///   (either a symmetric Beside Topic with its own independent Dock, or an
    ///   active companion Detail Panel). Global Workspace views float above in
    ///   a centered sheet via [`Shell::render_workspace_sheet`].
    pub(in crate::shell) fn render_botboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let top_bar = self.render_workspace_top_bar(&theme, cx);
        let chat = self.render_board_chat(window, cx);
        let beside = if self.right_column_panel().is_some() || self.board.panel_last.is_some() {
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
            // Top sits flush in the 38px titlebar band (Workspace top bar);
            // bottom, right, and sidebar seam keep the 8px inset.
            .ml(px(self.workspace_left_inset()))
            .mb(px(PANEL_EDGE_INSET))
            .mr(px(PANEL_EDGE_INSET))
            .flex()
            .flex_col()
            .child(top_bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .child(chat)
                    .children(beside)
                    .children(panel),
            )
            .into_any_element()
    }

    /// Optional clean 2-column split card for a second open topic ("Open
    /// beside"), symmetric with the primary Topic card and carrying its own
    /// floating session rail (Files, Git, Artifact, SideChat, Terminal).
    fn render_beside_topic_column(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let sid = self.board.beside_slot?;
        let chat_id = self.board_beside_chat()?.to_string();
        let theme = Theme::of(cx).clone();
        let (bot_id, title, worktree) = {
            let state = self.state.read(cx);
            let bot = current_bot(&state.bots, self.settings.botboard_bot.as_deref())?;
            let (title, worktree) = super::topics::topic_header_info(state, &bot.id, &chat_id)
                .unwrap_or_else(|| ("Topic".to_string(), None));
            (bot.id.clone(), title, worktree)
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
            .pl(px(14.0))
            .pr(px(board_header_right_inset(true, false)))
            .border_b_1()
            .border_color(crate::kit::theme::hairline(0.06))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(7.0))
            .child(
                icon(icons::CHAT_ROUND_LINE)
                    .size(px(12.0))
                    .flex_none()
                    .text_color(theme.text_muted.opacity(0.75)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text.opacity(0.9))
                    .child(SharedString::from(title)),
            )
            .children(worktree.map(|wt| topic_worktree_pill(wt, &theme)))
            .child(div().flex_1())
            .child(swap_btn)
            .child(close_btn);
        let body = self.render_session(sid, window, cx);
        let rail = div()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(px(super::super::dock::RAIL_WIDTH))
            .child(self.render_session_rail(sid, super::super::dock::RAIL_MARGIN, window, cx));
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
                        .child(div().flex_1().min_h_0().relative().flex().child(body))
                        .child(rail),
                )
                .into_any_element(),
        )
    }

    /// The primary conversation card: its own symmetric topic header over its
    /// session area and floating session rail, or the empty state with no bots.
    fn render_board_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let header = self.render_primary_topic_header(&theme, cx);
        let migration_warnings = self.render_migration_warnings(&theme, cx);
        let body = match self.board.slot {
            Some(sid) => self.render_session(sid, window, cx),
            None => self.render_board_placeholder(&theme, cx),
        };
        // Floating rail aligned to this card's own top-right header band
        // (below the shared Workspace top bar, so Windows caption buttons are
        // already cleared above).
        let rail = self.board.slot.map(|sid| {
            div()
                .absolute()
                .top_0()
                .right_0()
                .bottom_0()
                .w(px(super::super::dock::RAIL_WIDTH))
                .child(self.render_session_rail(sid, super::super::dock::RAIL_MARGIN, window, cx))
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
            .children(header)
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

    /// Shared Workspace top strip sitting above the main card row in the
    /// window's titlebar drag band: owns Workspace identity (`Atlas`) and all
    /// Workspace-global actions (`History`, `Decisions`, `Memory`, `Activity`,
    /// `Pause`, `Settings`) so neither Topic card carries asymmetric chrome.
    fn render_workspace_top_bar(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let bot = {
            let state = self.state.read(cx);
            self.settings
                .botboard_bot
                .as_deref()
                .and_then(|id| state.bots.iter().find(|b| b.id == id))
                .cloned()
        };
        let sidebar_now = self.eval_tween(self.motion.sidebar_tween, self.sidebar_target());
        let bar_left = sidebar_now + self.workspace_left_inset();
        let left = (self.title_bar_content_start() - bar_left).max(4.0);
        let right = titlebar_right_padding(cfg!(target_os = "windows"), 4.0);
        let bar = div()
            .flex_none()
            .h(px(Theme::TITLEBAR_HEIGHT))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .pl(px(left))
            .pr(px(right))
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
                        .max_w(px(200.0))
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text.opacity(0.9))
                        .child(SharedString::from(transcript::single_line(&bot.name))),
                )
                .child(div().flex_1())
                .child(self.render_board_actions(&bot, theme, cx))
            });
        self.titlebar_drag_region("botboard-header", bar, cx)
            .into_any_element()
    }

    /// Primary Topic card header: symmetric with `render_beside_topic_column`,
    /// carrying only this Topic's title, optional worktree chip, and per-topic
    /// rollover action (cleared left of this card's floating session rail).
    fn render_primary_topic_header(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (title, worktree) = {
            let state = self.state.read(cx);
            let bot = self
                .settings
                .botboard_bot
                .as_deref()
                .and_then(|id| state.bots.iter().find(|b| b.id == id))?;
            let chat_id = self
                .board_chat()
                .map(str::to_string)
                .unwrap_or_else(|| bot.chat_id.clone());
            super::topics::topic_header_info(state, &bot.id, &chat_id)
                .unwrap_or_else(|| (transcript::single_line(&bot.name), None))
        };
        let rollover_btn = self.render_topic_rollover_action(theme, cx);
        Some(
            div()
                .flex_none()
                .h(px(TILE_HEADER_HEIGHT))
                .w_full()
                .pl(px(14.0))
                .pr(px(board_header_right_inset(
                    self.board.slot.is_some(),
                    false,
                )))
                .border_b_1()
                .border_color(crate::kit::theme::hairline(0.06))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .child(
                    icon(icons::CHAT_ROUND_LINE)
                        .size(px(12.0))
                        .flex_none()
                        .text_color(theme.text_muted.opacity(0.8)),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.text.opacity(0.92))
                        .child(SharedString::from(title)),
                )
                .children(worktree.map(|wt| topic_worktree_pill(wt, theme)))
                .child(div().flex_1())
                .child(rollover_btn)
                .into_any_element(),
        )
    }

    /// Workspace-global actions in the shared top strip: History, Decisions,
    /// Memory, Activity, Pause/Resume and Settings. A press here never starts
    /// the window drag the top strip is.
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
        .when(
            matches!(self.board.panel, Some(PanelItem::Activity)),
            |el| el.bg(crate::kit::theme::ink(0.08)),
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
            .children(self.render_workspace_global_actions(&bot.id, theme, cx))
            .child(activity)
            .child(
                div()
                    .flex_none()
                    .mx(px(3.0))
                    .w(px(1.0))
                    .h(px(13.0))
                    .bg(crate::kit::theme::hairline(0.10)),
            )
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
        let column_item = self.right_column_panel().cloned();
        let span = self.panel_span_in(window);
        let target = if column_item.is_some() { span } else { 0.0 };
        let width = self.eval_tween(self.board.panel_tween, target).min(span);
        if width < 0.5 && column_item.is_none() {
            if self.board.panel_last.take().is_some() || self.board.session_slot.is_some() {
                self.sync_panel_session(cx);
            }
            self.board.panel_tween = None;
            if self.board.panel.is_none() {
                self.drop_panel_extras();
            }
            return None;
        }
        let item = column_item
            .clone()
            .or_else(|| self.board.panel_last.clone())?;
        // An item that no longer resolves (its record went away) slides the
        // panel shut, empty, instead of leaving the chat narrowed.
        let card = match self.render_panel_card(&item, window, cx) {
            Some(card) => card,
            None => {
                if self.board.panel.as_ref() == Some(&item) {
                    self.close_panel(cx);
                } else if self.board.panel_under_sheet.as_ref() == Some(&item) {
                    self.board.panel_under_sheet = None;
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
        let show_handle = column_item.is_some();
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
                        .when(show_handle, |el| el.child(handle)),
                )
                .into_any_element(),
        )
    }

    /// The panel and its gap as stored, for the open and close tweens.
    pub(super) fn panel_span(&self) -> f32 {
        self.settings.bot_panel_width + PANEL_GAP
    }

    /// The panel's own width as drawn (centered Workspace sheet width for
    /// global views, right-column width otherwise).
    pub(super) fn panel_width_in(&self, window: &Window) -> f32 {
        if self
            .board
            .panel
            .as_ref()
            .is_some_and(PanelItem::is_global_sheet)
        {
            return super::panel::workspace_sheet_width(f32::from(window.viewport_size().width));
        }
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

    /// The chat's side panel button on the Botboard ([`side_toggle`]):
    /// - In single-Topic mode, toggles the right auxiliary slot (Detail Panel
    ///   or Chat Dock, restoring any parked Beside Topic when closing a panel).
    /// - In 2-Topic split mode, toggles this Topic card's own independent Dock.
    pub(in crate::shell) fn toggle_board_side(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        let dock_open = slot.dock.open;
        let tabs = !self.dock_surface_rows(slot, cx).is_empty();
        let right_panel_open = self.right_column_panel().is_some();
        if self.board.beside_topic.is_some() && !right_panel_open {
            self.toggle_dock(sid, cx);
            return;
        }
        if right_panel_open {
            if self
                .board
                .panel
                .as_ref()
                .is_some_and(PanelItem::is_global_sheet)
            {
                self.board.panel_under_sheet = None;
                self.restore_parked_beside(cx);
                cx.notify();
            } else {
                self.close_panel(cx);
            }
            return;
        }
        if dock_open {
            self.toggle_dock(sid, cx);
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

/// Quiet neutral worktree chip in a Topic card header.
fn topic_worktree_pill(label: String, theme: &Theme) -> AnyElement {
    div()
        .flex_none()
        .px(px(6.0))
        .py(px(1.5))
        .rounded(px(999.0))
        .bg(crate::kit::theme::ink(0.055))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(3.5))
        .child(
            icon(icons::GIT_WORKTREE)
                .size(px(10.0))
                .flex_none()
                .text_color(theme.text_muted.opacity(0.75)),
        )
        .child(
            div()
                .max_w(px(140.0))
                .truncate()
                .text_size(px(10.5))
                .line_height(px(13.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(label)),
        )
        .into_any_element()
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
