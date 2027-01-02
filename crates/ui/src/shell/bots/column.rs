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

/// Workspace-global toolbar actions hosted in the left sidebar header beside
/// New workspace (`+`), unfolding inline as the sidebar widens and folding
/// overflowing entries into the `…` menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::shell) enum WorkspaceToolbarAction {
    History,
    Memory,
    Activity,
    Pause,
    Settings,
}

const WORKSPACE_TOOLBAR_ACTIONS: [WorkspaceToolbarAction; 5] = [
    WorkspaceToolbarAction::History,
    WorkspaceToolbarAction::Memory,
    WorkspaceToolbarAction::Activity,
    WorkspaceToolbarAction::Pause,
    WorkspaceToolbarAction::Settings,
];

impl WorkspaceToolbarAction {
    fn button_id(self) -> &'static str {
        match self {
            Self::History => "bot-header-history",
            Self::Memory => "bot-header-memory",
            Self::Activity => "bot-header-activity",
            Self::Pause => "bot-header-pause",
            Self::Settings => "bot-header-settings",
        }
    }

    fn menu_id(self) -> &'static str {
        match self {
            Self::History => "bot-toolbar-menu-history",
            Self::Memory => "bot-toolbar-menu-memory",
            Self::Activity => "bot-toolbar-menu-activity",
            Self::Pause => "bot-toolbar-menu-pause",
            Self::Settings => "bot-toolbar-menu-settings",
        }
    }

    fn glyph(self, paused: bool) -> &'static str {
        match self {
            Self::History => icons::MAGNIFER,
            Self::Memory => icons::BOOK,
            Self::Activity => icons::PULSE,
            Self::Pause => {
                if paused {
                    icons::PLAY
                } else {
                    icons::PAUSE
                }
            }
            Self::Settings => icons::TUNING,
        }
    }

    fn tooltip(self, paused: bool) -> &'static str {
        match self {
            Self::History => "Search this workspace's history (⇧⌘F)",
            Self::Memory => "Workspace memory",
            Self::Activity => "Activity: everything it did",
            Self::Pause => {
                if paused {
                    "Resume: let it run routines and start work"
                } else {
                    "Pause: no routines run and no work starts"
                }
            }
            Self::Settings => "Workspace settings",
        }
    }

    fn menu_label(self, paused: bool) -> &'static str {
        match self {
            Self::History => "History",
            Self::Memory => "Memory",
            Self::Activity => "Activity",
            Self::Pause => {
                if paused {
                    "Resume workspace"
                } else {
                    "Pause workspace"
                }
            }
            Self::Settings => "Workspace settings",
        }
    }

    fn is_active(self, panel: Option<&PanelItem>, paused: bool) -> bool {
        match self {
            Self::History => matches!(panel, Some(PanelItem::History)),
            Self::Memory => false,
            Self::Activity => matches!(panel, Some(PanelItem::Activity)),
            Self::Pause => paused,
            Self::Settings => false,
        }
    }
}

/// How many Workspace toolbar actions fit inline in the sidebar header beside
/// `+` and the optional account button at `sidebar_width` without squeezing
/// the `Cypher [Workspace] ↕` switcher. When fewer than `total` fit, one slot
/// is reserved for the `…` overflow button so all actions remain reachable
/// even at `SIDEBAR_MIN`. Pure.
pub(in crate::shell) fn workspace_toolbar_inline_count(
    sidebar_width: f32,
    workspace_name_chars: usize,
    has_account: bool,
    total: usize,
) -> usize {
    if total == 0 {
        return 0;
    }
    // Sidebar header padding + `Cypher` wordmark + tag chrome + chevron +
    // breathing gap, plus an estimate for the workspace name (capped so a very
    // long name truncates cleanly while normal names stay legible), plus fixed
    // right-side buttons (`+` = 28px, optional gap + account = 30px).
    const FIXED_LEFT_CHROME: f32 = 143.0;
    const CHAR_WIDTH_PX: f32 = 7.0;
    const SLOT_PX: f32 = 30.0;
    let name_px = workspace_name_chars.clamp(4, 10) as f32 * CHAR_WIDTH_PX;
    let fixed_right = if has_account { 58.0 } else { 28.0 };
    let available = (sidebar_width - FIXED_LEFT_CHROME - name_px - fixed_right).max(0.0);
    let slots = (available / SLOT_PX).floor() as usize;
    if slots >= total {
        total
    } else {
        slots.saturating_sub(1)
    }
}

impl Shell {
    /// The workspace column on the Botboard (3-layer architecture):
    /// - Full-height symmetric main canvas cards flush to the top edge:
    ///   Primary Topic + ONE right slot (either a symmetric Beside Topic with
    ///   its own independent Dock, or an active companion Detail Panel).
    /// - Global Workspace toolbar lives in the left sidebar header beside `+`,
    ///   and global views float in a centered sheet via
    ///   [`Shell::render_workspace_sheet`].
    pub(in crate::shell) fn render_botboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
        let is_windows = cfg!(target_os = "windows");
        // Match the floating rail button's vertical centerline: the collapsed
        // rail sits at `RAIL_MARGIN` (6px) with 3px card padding around a 28px
        // button (center 23px). Giving the 40px header `pt(6px)` places its
        // inner 34px band at y = 6..40 (center 23px, 0px offset).
        let header = div()
            .flex_none()
            .h(px(TILE_HEADER_HEIGHT))
            .w_full()
            .when(!is_windows, |el| el.pt(px(super::super::dock::RAIL_MARGIN)))
            .pl(px(14.0))
            .pr(px(board_header_right_inset(true, is_windows)))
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
        let header = self.titlebar_drag_region("botboard-beside-header", header, cx);
        let body = self.render_session(sid, window, cx);
        let rail_top = if is_windows {
            Theme::TITLEBAR_HEIGHT
        } else {
            super::super::dock::RAIL_MARGIN
        };
        let rail = div()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(px(super::super::dock::RAIL_WIDTH))
            .child(self.render_session_rail(sid, rail_top, window, cx));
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
        let primary_at_right_edge = cfg!(target_os = "windows")
            && self.board.beside_slot.is_none()
            && self.right_column_panel().is_none()
            && self.board.panel_last.is_none();
        let header = self.render_primary_topic_header(primary_at_right_edge, &theme, cx);
        let migration_warnings = self.render_migration_warnings(&theme, cx);
        let body = match self.board.slot {
            Some(sid) => self.render_session(sid, window, cx),
            None => self.render_board_placeholder(&theme, cx),
        };
        // A tile's rail, floating over the card's right edge (Windows: under
        // the caption buttons when this card reaches the window's right edge).
        let rail_top = if primary_at_right_edge {
            Theme::TITLEBAR_HEIGHT
        } else {
            super::super::dock::RAIL_MARGIN
        };
        let rail = self.board.slot.map(|sid| {
            div()
                .absolute()
                .top_0()
                .right_0()
                .bottom_0()
                .w(px(super::super::dock::RAIL_WIDTH))
                .child(self.render_session_rail(sid, rail_top, window, cx))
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

    /// Primary Topic card header: flush to the top of the card (also the
    /// window's drag region, clearing traffic lights when the sidebar is
    /// collapsed), carrying this Topic's title, optional worktree chip, and
    /// per-topic rollover action vertically centered with the floating rail.
    fn render_primary_topic_header(
        &mut self,
        at_windows_right_edge: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let topic = {
            let state = self.state.read(cx);
            self.settings
                .botboard_bot
                .as_deref()
                .and_then(|id| state.bots.iter().find(|b| b.id == id))
                .map(|bot| {
                    let chat_id = self
                        .board_chat()
                        .map(str::to_string)
                        .unwrap_or_else(|| bot.chat_id.clone());
                    super::topics::topic_header_info(state, &bot.id, &chat_id)
                        .unwrap_or_else(|| (transcript::single_line(&bot.name), None))
                })
        };
        let sidebar_now = self.eval_tween(self.motion.sidebar_tween, self.sidebar_target());
        let card_left = sidebar_now + self.workspace_left_inset();
        let left = (self.title_bar_content_start() - card_left).max(14.0);
        let rollover_btn = topic
            .is_some()
            .then(|| self.render_topic_rollover_action(theme, cx));
        let header = div()
            .flex_none()
            .h(px(TILE_HEADER_HEIGHT))
            .w_full()
            .when(!at_windows_right_edge, |el| {
                el.pt(px(super::super::dock::RAIL_MARGIN))
            })
            .pl(px(left))
            .pr(px(board_header_right_inset(
                self.board.slot.is_some(),
                at_windows_right_edge,
            )))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(7.0))
            .when_some(topic, |el, (title, worktree)| {
                el.child(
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
            })
            .child(div().flex_1())
            .children(rollover_btn);
        self.titlebar_drag_region("botboard-header", header, cx)
            .into_any_element()
    }

    /// Workspace-global toolbar placed in the left sidebar header beside New
    /// workspace (`+`): unfolds inline icons as the sidebar widens, and folds
    /// overflowing actions into an anchored `…` menu.
    pub(in crate::shell) fn render_sidebar_workspace_toolbar(
        &self,
        has_account: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.botboard() {
            return None;
        }
        let bot = {
            let state = self.state.read(cx);
            current_bot(&state.bots, self.settings.botboard_bot.as_deref())?.clone()
        };
        let inline = workspace_toolbar_inline_count(
            self.settings.sidebar_width,
            transcript::single_line(&bot.name).chars().count(),
            has_account,
            WORKSPACE_TOOLBAR_ACTIONS.len(),
        );
        let inline_buttons: Vec<AnyElement> = WORKSPACE_TOOLBAR_ACTIONS[..inline]
            .iter()
            .map(|&action| self.render_workspace_toolbar_button(action, &bot, theme, cx))
            .collect();
        let overflow = &WORKSPACE_TOOLBAR_ACTIONS[inline..];
        let more = (!overflow.is_empty()).then(|| {
            let menu_open = self.menus.bot_toolbar.get().is_some();
            let panel = self.board.panel.as_ref();
            let any_active = overflow
                .iter()
                .any(|action| action.is_active(panel, bot.paused));
            let paused_hidden = bot.paused && overflow.contains(&WorkspaceToolbarAction::Pause);
            let key = "bot-toolbar-more";
            let dot_color = if paused_hidden {
                theme.warning
            } else if menu_open || any_active {
                theme.text
            } else {
                crate::kit::motion::hover_blend(key, theme.text_muted.opacity(0.8), theme.text)
            };
            let bg = if menu_open {
                crate::kit::theme::wash(0.14)
            } else if any_active {
                crate::kit::theme::ink(0.08)
            } else {
                crate::kit::motion::hover_blend(
                    key,
                    crate::kit::theme::wash(0.0),
                    crate::kit::theme::wash(0.14),
                )
            };
            let btn = div()
                .id(key)
                .debug_selector(|| "bot-toolbar-more".into())
                .size(px(28.0))
                .flex_none()
                .rounded(px(8.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .bg(bg)
                .on_hover(crate::kit::motion::hover_listener(key))
                .when(!menu_open, |el| {
                    el.tooltip(|_, cx| {
                        cx.new(|_| super::super::session::FindTooltip("Workspace tools".into()))
                            .into()
                    })
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, _| this.menus.bot_toolbar.note_trigger_press()),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.menus.bot_toolbar.take_press_was_open() {
                        this.close_bot_toolbar_menu(cx);
                    } else {
                        this.open_bot_toolbar_menu(cx);
                    }
                }))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(2.5))
                        .child(div().size(px(2.5)).rounded_full().bg(dot_color))
                        .child(div().size(px(2.5)).rounded_full().bg(dot_color))
                        .child(div().size(px(2.5)).rounded_full().bg(dot_color)),
                );
            let menu = menu_open
                .then(|| self.render_bot_toolbar_menu(overflow, &bot, theme, cx))
                .map(|menu| {
                    popover::anchored_menu_below_end(
                        "bot-toolbar-menu",
                        menu,
                        self.menus.bot_toolbar.closing_since(),
                    )
                });
            div()
                .relative()
                .flex_none()
                .child(btn)
                .children(menu)
                .into_any_element()
        });
        Some(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .children(inline_buttons)
                .children(more)
                .into_any_element(),
        )
    }

    fn render_workspace_toolbar_button(
        &self,
        action: WorkspaceToolbarAction,
        bot: &Bot,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = action.button_id();
        let active = action.is_active(self.board.panel.as_ref(), bot.paused);
        let bot_id = bot.id.clone();
        let paused = bot.paused;
        let btn = if action == WorkspaceToolbarAction::Pause && paused {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex_none()
                .size(px(28.0))
                .rounded(px(8.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .bg(crate::kit::theme::ink(0.08))
                .tooltip(move |_, cx| {
                    cx.new(|_| super::super::session::FindTooltip(action.tooltip(paused).into()))
                        .into()
                })
                .child(
                    icon(action.glyph(paused))
                        .size(px(14.0))
                        .text_color(theme.warning),
                )
        } else {
            super::items::icon_button(id, action.glyph(paused), action.tooltip(paused), theme)
                .debug_selector(move || id.into())
                .when(active, |el| el.bg(crate::kit::theme::ink(0.08)))
        };
        btn.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.run_workspace_toolbar_action(action, &bot_id, paused, cx);
            }))
            .into_any_element()
    }

    fn render_bot_toolbar_menu(
        &self,
        actions: &[WorkspaceToolbarAction],
        bot: &Bot,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = self.board.panel.as_ref();
        let paused = bot.paused;
        let has_views = actions.iter().any(|a| {
            matches!(
                a,
                WorkspaceToolbarAction::History
                    | WorkspaceToolbarAction::Memory
                    | WorkspaceToolbarAction::Activity
            )
        });
        let mut card = popover::popover_card(theme)
            .w(px(196.0))
            .debug_selector(|| "bot-toolbar-menu".into())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_bot_toolbar_menu(cx)))
            .flex()
            .flex_col();
        for &action in actions {
            if action == WorkspaceToolbarAction::Pause && has_views {
                card = card.child(popover::menu_separator());
            }
            let active = action.is_active(panel, paused);
            let menu_id = action.menu_id();
            let bot_id = bot.id.clone();
            let glyph_color = if action == WorkspaceToolbarAction::Pause && paused {
                theme.warning
            } else if active {
                theme.text
            } else {
                theme.text_muted
            };
            let trailing = match action {
                WorkspaceToolbarAction::History => Some(
                    div()
                        .flex_none()
                        .text_size(px(11.0))
                        .text_color(theme.text_faint)
                        .child(SharedString::from("⇧⌘F"))
                        .into_any_element(),
                ),
                WorkspaceToolbarAction::Pause if paused => Some(
                    div()
                        .flex_none()
                        .text_size(px(11.0))
                        .text_color(theme.warning)
                        .child(SharedString::from("Paused"))
                        .into_any_element(),
                ),
                _ => None,
            };
            card = card.child(
                popover::menu_row(theme, active, menu_id)
                    .id(menu_id)
                    .debug_selector(move || menu_id.into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_bot_toolbar_menu(cx);
                        this.run_workspace_toolbar_action(action, &bot_id, paused, cx);
                    }))
                    .child(
                        icon(action.glyph(paused))
                            .size(px(14.0))
                            .flex_none()
                            .text_color(glyph_color),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(action.menu_label(paused))),
                    )
                    .children(trailing),
            );
        }
        card.into_any_element()
    }

    fn run_workspace_toolbar_action(
        &mut self,
        action: WorkspaceToolbarAction,
        bot_id: &str,
        paused: bool,
        cx: &mut Context<Self>,
    ) {
        match action {
            WorkspaceToolbarAction::History => self.open_history(cx),
            WorkspaceToolbarAction::Memory => self.open_memory_settings(
                cypher_proto::MemoryScope::Workspace {
                    bot_id: bot_id.to_string(),
                },
                cx,
            ),
            WorkspaceToolbarAction::Activity => self.open_panel(PanelItem::Activity, cx),
            WorkspaceToolbarAction::Pause => self.mutate(
                serde_json::json!({
                    "op": "setBotPaused",
                    "botId": bot_id,
                    "paused": !paused,
                }),
                cx,
            ),
            WorkspaceToolbarAction::Settings => {
                self.open_bot_dialog(Some(bot_id.to_string()), cx);
            }
        }
    }

    /// No conversation to show: the empty state once the bots frame says
    /// there are none, a quiet transition when archiving the last open topic,
    /// else nothing while it loads.
    fn render_board_placeholder(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (empty, archiving_last) = {
            let state = self.state.read(cx);
            let current = current_bot(&state.bots, self.settings.botboard_bot.as_deref());
            let archiving_last = current.is_some_and(|bot| self.is_archiving_last_topic(&bot.id));
            (state.bots_synced && state.bots.is_empty(), archiving_last)
        };
        if archiving_last {
            return div()
                .id("botboard-archiving-last-topic")
                .debug_selector(|| "botboard-archiving-last-topic".into())
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.text_muted)
                        .child(SharedString::from("Starting a new topic…")),
                )
                .into_any_element();
        }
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
            self.board.panel_live.clear();
            if self.board.panel.is_none() {
                self.drop_panel_extras();
            }
            return None;
        }
        let item = column_item.as_ref().or(self.board.panel_last.as_ref())?;
        let card = if matches!(item, PanelItem::Session(_)) {
            // A live session already caches its own `Transcript` (and any dock
            // surfaces) with inner `LiveLayer` overlays painted underneath the
            // floating glass chrome. Rendering it directly avoids double
            // `.cached()` penetration from unrelated `Shell` notifies and
            // prevents outer-cache baking of its animated loaders.
            self.board.panel_live.clear();
            self.render_panel_pane_content(window, cx)
        } else {
            // Render the panel card behind the cached `BotPanelPane` boundary
            // with its live loader/hover overlay painted outside the cache so
            // 20Hz pulse ticks never rebuild heavy markdown cards.
            let live = self.board.panel_live.clone();
            let pane = self.panel_pane.clone();
            div()
                .relative()
                .size_full()
                .child(
                    pane.clone()
                        .cached(gpui::StyleRefinement::default().size_full()),
                )
                .child(live.overlay(pane.entity_id(), self.pulse_ticker.entity_id()))
                .into_any_element()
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
                    if let Some(sid) = shell.board.slot {
                        shell.clear_horizontal_hold_for_slot(sid);
                    }
                    if let Some(sid) = shell.board.beside_slot {
                        shell.clear_horizontal_hold_for_slot(sid);
                    }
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
        if let Some(sid) = self.board.slot {
            self.clear_horizontal_hold_for_slot(sid);
        }
        if let Some(sid) = self.board.beside_slot {
            self.clear_horizontal_hold_for_slot(sid);
        }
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

    #[test]
    fn workspace_toolbar_folds_progressively_with_sidebar_width() {
        // Default / narrow sidebar folds all 6 into `…` so `Cypher [Atlas] ↕`
        // and `+`/account keep clean breathing room without truncating `Atlas`.
        assert_eq!(workspace_toolbar_inline_count(208.0, 5, true, 6), 0);
        assert_eq!(workspace_toolbar_inline_count(256.0, 5, true, 6), 0);
        // Widening the sidebar unfolds inline buttons one by one while keeping
        // 1 slot for `…` until all 6 fit natively.
        assert_eq!(workspace_toolbar_inline_count(303.0, 5, true, 6), 1);
        assert_eq!(workspace_toolbar_inline_count(330.0, 5, true, 6), 2);
        assert_eq!(workspace_toolbar_inline_count(360.0, 5, true, 6), 3);
        assert_eq!(workspace_toolbar_inline_count(390.0, 5, true, 6), 4);
        // Longer workspace names fold earlier so the switcher tag stays legible.
        assert_eq!(workspace_toolbar_inline_count(303.0, 10, true, 6), 0);
        assert_eq!(workspace_toolbar_inline_count(340.0, 10, true, 6), 1);
        // Without the account button (or with a short name at wider width), all
        // 6 fit inline and `…` disappears.
        assert_eq!(workspace_toolbar_inline_count(400.0, 4, false, 6), 6);
        assert_eq!(workspace_toolbar_inline_count(420.0, 5, true, 6), 6);
        assert_eq!(workspace_toolbar_inline_count(400.0, 5, true, 0), 0);
    }
}
