//! The Botboard's detail panel (§13.1): one item from the sidebar's cards in
//! full. It slides in from the window's right edge while the chat narrows
//! ([`super::column`]), opens and closes with the button at the right of
//! the chat's header (Esc closes it too), and opening another row replaces
//! its content; the opened row stays highlighted in the sidebar.
//!
//! An item is one framed card under its title. The Needs you page is the
//! exception: its cards stand in the column on their own.

use super::*;

/// What the panel shows: one item in full (a row's, a card's own page).
/// Never a card's list: the sidebar holds the lists, and expands them in
/// place. Ids are record ids unless named otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::shell) enum PanelItem {
    /// One project's sessions in the bot's scope, by space id.
    Project(String),
    /// Everything that needs the owner, each item answered in place.
    NeedsYou,
    /// One single Needs you item (approval, permission/question, blocked goal,
    /// or device key), keyed by its stable NeedItem key.
    Need(String),
    /// A plan awaiting approval (work id).
    Plan(String),
    /// A peer answer drafted in Review mode (exchange id).
    Review(String),
    /// One of the workspace's sessions in a project (a session a plan
    /// started, a project routine's), live: its transcript and composer,
    /// by chat id.
    Session(String),
    /// A result notice from the chat, in full (the post's entry id).
    Post(String),
    /// One orchestration (work id).
    WorkItem(String),
    /// One of the bot's hidden threads, read-only (its chat id): an
    /// orchestration's, a routine's or a connection's.
    Thread(String),
    /// One routine.
    Routine(String),
    /// The new-routine form.
    NewRoutine,
    /// The full audit log.
    Activity,
    /// One connected workspace (connection id).
    Connection(String),
    /// Create an invite or redeem one.
    Invite,
    /// An earlier topic of the workspace chat, read-only (its topic id:
    /// a chat id, or `<chatId>:<n>` for a range of an old chat).
    Topic(String),
    /// The search over every topic of the workspace chat.
    History,
    /// What the owner decided; `Some` narrows it to one topic's.
    Decisions(Option<String>),
}

impl PanelItem {
    /// The work item whose page this is: an orchestration's, or a plan's
    /// opened from Needs you (the same page).
    pub(super) fn work_page(&self) -> Option<&str> {
        match self {
            Self::WorkItem(id) | Self::Plan(id) => Some(id),
            _ => None,
        }
    }

    /// Whether this item belongs to the Workspace Global Layer — rendered in a
    /// centered wide Workspace sheet floating above the Botboard so global
    /// views never squeeze into a narrow side column or disturb active Topic
    /// splits / per-Topic docks.
    pub(in crate::shell) fn is_global_sheet(&self) -> bool {
        matches!(
            self,
            Self::History
                | Self::Decisions(_)
                | Self::Activity
                | Self::Connection(_)
                | Self::Invite
        )
    }
}

/// The Botboard's right detail panel card behind a cached GPUI view boundary
/// (mirroring [`super::super::sidebar_pane::SidebarPane`]): idle pulse-clock
/// ticks replay the panel's paint list instead of rebuilding its markdown and
/// layout tree, while [`BoardUi::panel_live`] paints animated loaders and
/// hover fades on top.
///
/// [`PanelItem::Session`] bypasses this wrapper in [`Shell::render_panel_column`]
/// because a live session manages its own cached `Transcript` / dock surfaces
/// and inner `LiveLayer` overlays under its floating glass chrome.
pub(in crate::shell) struct BotPanelPane {
    shell: gpui::WeakEntity<Shell>,
    observation: Option<Subscription>,
    #[cfg(test)]
    renders: usize,
}

impl BotPanelPane {
    pub(in crate::shell) fn new(shell: gpui::WeakEntity<Shell>) -> Self {
        Self {
            shell,
            observation: None,
            #[cfg(test)]
            renders: 0,
        }
    }

    #[cfg(test)]
    pub(in crate::shell) fn render_count(&self) -> usize {
        self.renders
    }
}

impl Render for BotPanelPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            return Empty.into_any_element();
        };
        if self.observation.is_none() {
            self.observation = Some(cx.observe(&shell, |_, _, cx| cx.notify()));
        }
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let live = shell.read(cx).board.panel_live.clone();
        live.scope(|| shell.update(cx, |shell, cx| shell.render_panel_pane_content(window, cx)))
    }
}

/// The panel header's glyph and title. Item actions join it through
/// [`Shell::set_panel_actions`]; there is no subtitle (a panel says where
/// things stand in its body).
pub(super) struct PanelHead {
    pub glyph: &'static str,
    pub tint: Option<gpui::Hsla>,
    pub title: String,
}

impl Shell {
    /// Open `item`; a second click on the open row closes it.
    ///
    /// Global Workspace views (`PanelItem::is_global_sheet`) float in a
    /// centered wide sheet without disturbing active Topic splits, per-Topic
    /// docks, or an underlying right-column Detail Panel. Active companions
    /// (`WorkItem`, `Routine`, `NeedsYou`, `Session`, `Topic`, etc.) open in
    /// the single right auxiliary slot, parking any Beside Topic cleanly.
    pub(in crate::shell) fn open_panel(&mut self, item: PanelItem, cx: &mut Context<Self>) {
        if self.board.panel.as_ref() == Some(&item) {
            return self.close_panel(cx);
        }
        if item.is_global_sheet() {
            if let Some(prev) = self.board.panel.take()
                && !prev.is_global_sheet()
            {
                self.board.panel_under_sheet = Some(prev);
            }
            self.board.panel = Some(item);
            self.drop_panel_extras();
            self.sync_panel_session(cx);
            cx.notify();
            return;
        }
        // Opening a right-column companion supersedes any parked under-sheet
        // panel and takes over the single right auxiliary slot.
        let had_right_column = self.right_column_panel().is_some();
        self.board.panel_under_sheet = None;
        self.board.side = BoardSide::Panel;
        self.close_board_dock(cx);
        let replaced_beside = self.park_beside_topic(cx);
        if !had_right_column {
            if replaced_beside {
                // Right slot was already occupied by the beside topic: swap in
                // place so the primary topic doesn't bounce in width.
                self.board.panel_tween = None;
            } else {
                let from = self.eval_tween(self.board.panel_tween, 0.0);
                self.board.panel_tween = Some(WidthTween::new(from, self.panel_span()));
            }
        }
        self.board.panel = Some(item);
        self.board.panel_last = None;
        self.drop_panel_extras();
        self.sync_panel_session(cx);
        cx.notify();
    }

    /// Shut the right-column panel, or open it on what it last showed (the
    /// Needs you page when that is nothing); the chat's side panel button
    /// ([`Shell::toggle_board_side`]).
    pub(in crate::shell) fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        if self.right_column_panel().is_some() {
            return self.close_panel(cx);
        }
        let item = self
            .board
            .panel_recent
            .clone()
            .filter(|i| !i.is_global_sheet())
            .unwrap_or(PanelItem::NeedsYou);
        self.open_panel(item, cx);
    }

    /// What an item kept while it was open (the sessions it looked into, a
    /// draft being edited) goes with it.
    pub(super) fn drop_panel_extras(&mut self) {
        match self.board.panel.as_ref() {
            // The Needs you page (or single need card) prunes its own peeks.
            Some(PanelItem::NeedsYou | PanelItem::Need(_)) => {}
            Some(PanelItem::Thread(chat_id)) => {
                let keep = chat_id.clone();
                self.board.peeks.retain(|id, _| *id == keep);
            }
            Some(PanelItem::Topic(segment_id)) => {
                let keep = super::topics::topic_doc(segment_id).to_string();
                self.board.peeks.retain(|id, _| *id == keep);
            }
            _ => self.board.peeks.clear(),
        }
        self.prune_topic_peeks();
        if !matches!(self.board.panel, Some(PanelItem::Decisions(_))) {
            self.board.topics.decisions.editing = None;
        }
        if !matches!(self.board.panel, Some(PanelItem::Review(_))) {
            self.board.review = None;
        }
        let shown = self.board.panel.as_ref().and_then(PanelItem::work_page);
        if self
            .board
            .plan_body
            .as_ref()
            .is_some_and(|watch| Some(watch.work_id()) != shown)
        {
            self.board.plan_body = None;
        }
        if self
            .board
            .work_steer
            .as_ref()
            .is_some_and(|steer| Some(steer.work_id()) != shown)
        {
            self.board.work_steer = None;
        }
        if !matches!(
            self.board.panel,
            Some(PanelItem::NeedsYou | PanelItem::Need(_))
        ) {
            self.board.needs_focus = None;
            self.board.needs_decided = false;
            self.board.needs_follow_up = None;
        }
    }

    /// Keep the live session slot on the session the panel shows, or showed
    /// while it slides shut: made when a session opens, dropped once the
    /// panel shows something else or is shut. Its docks start closed: the
    /// panel has room for the conversation only.
    pub(super) fn sync_panel_session(&mut self, cx: &mut Context<Self>) {
        let wanted = match self.right_column_panel().or(self.board.panel_last.as_ref()) {
            Some(PanelItem::Session(chat_id)) => Some(chat_id.clone()),
            _ => None,
        };
        let bound = self
            .board
            .session_slot
            .and_then(|sid| self.tiles.slots.get(&sid))
            .and_then(|slot| slot.tab.chat_id().map(str::to_string));
        if bound == wanted && (wanted.is_none() || self.board.session_slot.is_some()) {
            return;
        }
        if let Some(sid) = self.board.session_slot.take() {
            self.dispose_slot(sid, cx);
        }
        if let Some(chat_id) = wanted {
            let sid = self.create_slot(crate::workspace::TabKey::Session(chat_id), cx);
            if let Some(slot) = self.tiles.slots.get_mut(&sid) {
                slot.dock.open = false;
                slot.terminal_open = false;
            }
            self.board.session_slot = Some(sid);
        }
        self.dismiss_hidden_comment_ui(cx);
    }

    /// Slide the panel shut, restoring any parked beside topic cleanly when
    /// one was temporarily covered by the panel.
    pub(in crate::shell) fn close_panel(&mut self, cx: &mut Context<Self>) {
        self.close_panel_inner(true, false, cx);
    }

    /// Close the panel while another occupant (Chat Dock or Beside Topic) is
    /// taking over the right auxiliary slot, without popping `beside_parked`.
    pub(in crate::shell) fn close_panel_for_right_handoff(
        &mut self,
        immediate: bool,
        cx: &mut Context<Self>,
    ) {
        self.close_panel_inner(false, immediate, cx);
    }

    fn close_panel_inner(&mut self, restore_beside: bool, immediate: bool, cx: &mut Context<Self>) {
        let Some(item) = self.board.panel.take() else {
            return;
        };
        if item.is_global_sheet() {
            if restore_beside {
                if let Some(under) = self.board.panel_under_sheet.take() {
                    self.board.panel = Some(under);
                }
            } else {
                self.board.panel_under_sheet = None;
            }
            self.drop_panel_extras();
            self.sync_panel_session(cx);
            cx.notify();
            return;
        }
        self.board.panel_under_sheet = None;
        self.board.needs_decided = false;
        self.board.needs_follow_up = None;
        // A form shut is a form dropped: the button does not bring it back.
        self.board.panel_recent =
            (!matches!(item, PanelItem::NewRoutine | PanelItem::Invite)).then(|| item.clone());
        // The page keeps the text it has for the slide; nothing follows it.
        if let Some(watch) = self.board.plan_body.as_mut() {
            watch.stop();
        }
        let restored_beside = restore_beside && self.restore_parked_beside(cx);
        if immediate || restored_beside {
            // Direct swap in the single right slot: avoid a 3-column flash
            // while the panel would otherwise slide out.
            self.board.panel_tween = None;
            self.board.panel_last = None;
            self.drop_panel_extras();
        } else {
            let from = self.eval_tween(self.board.panel_tween, self.panel_span());
            self.board.panel_tween = Some(WidthTween::new(from, 0.0));
            self.board.panel_last = Some(item);
        }
        // A live session's slot stays for the slide; the rest goes now.
        self.sync_panel_session(cx);
        cx.notify();
    }

    /// Esc anywhere in the window closes an open panel, unless a bot dialog
    /// over it takes the key (or a shortcut's menu, which it closes
    /// instead). Returns whether it did.
    pub(in crate::shell) fn close_panel_on_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.menus.bot_toolbar.is_open() {
            self.close_bot_toolbar_menu(cx);
            return true;
        }
        if self.close_shortcut_menu_on_escape(cx) {
            return true;
        }
        // A confirm modal takes Esc before panels or routes.
        if self.board.confirm.take().is_some() {
            cx.notify();
            return true;
        }
        let shown = self.botboard() && matches!(self.route, Route::Chat);
        if !shown
            || self.board.panel.is_none()
            || self.dialogs.bot.is_some()
            || self.dialogs.delete_bot.is_some()
        {
            return false;
        }
        self.close_panel(cx);
        true
    }

    /// Shut at once (the bot changed under it).
    pub(in crate::shell) fn close_panel_now(&mut self, cx: &mut Context<Self>) {
        self.board.panel = None;
        self.board.panel_under_sheet = None;
        self.board.panel_last = None;
        self.board.panel_recent = None;
        self.board.panel_tween = None;
        self.drop_panel_extras();
        self.sync_panel_session(cx);
    }

    /// Centered wide Workspace sheet for global views (`History`, `Decisions`,
    /// `Activity`, `Connections` / `Invite`), floating cleanly above the
    /// Botboard without disturbing open Topic splits or per-Topic docks.
    pub(super) fn render_workspace_sheet(
        &mut self,
        viewport: gpui::Size<Pixels>,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.botboard() || !matches!(self.route, Route::Chat) {
            return None;
        }
        let item = self
            .board
            .panel
            .clone()
            .filter(PanelItem::is_global_sheet)?;
        let (bot_id, bot_name, first_connection) = {
            let state = self.state.read(cx);
            let bot = current_bot(&state.bots, self.settings.botboard_bot.as_deref())?;
            let conn_id = super::network::live_connections(&state.bot_records.connections, &bot.id)
                .into_iter()
                .next()
                .map(|c| c.id.clone());
            (bot.id.clone(), transcript::single_line(&bot.name), conn_id)
        };
        let content = match self.render_panel_card_inner(&item, false, window, cx) {
            Some(card) => card,
            None => {
                self.close_panel(cx);
                return None;
            }
        };
        let card_bg = crate::appearance::chat_style::panel_background(
            crate::appearance::chat_style::settings(cx),
            theme,
            true,
        );
        let sheet_w = workspace_sheet_width(f32::from(viewport.width));
        let sheet_h = (f32::from(viewport.height) - 96.0).clamp(400.0, 680.0);

        let tab_btn = |key: &'static str,
                       glyph: &'static str,
                       label: &'static str,
                       active: bool,
                       theme: &Theme| {
            let rest_bg = if active {
                crate::kit::theme::ink(0.08)
            } else {
                crate::kit::theme::wash(0.0)
            };
            let hover_bg = if active {
                crate::kit::theme::ink(0.08)
            } else {
                crate::kit::theme::ink(0.05)
            };
            let rest_text = if active { theme.text } else { theme.text_muted };
            div()
                .id(SharedString::from(key))
                .debug_selector(move || key.into())
                .h(px(28.0))
                .px(px(9.0))
                .rounded(px(7.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .cursor_pointer()
                .text_size(px(12.0))
                .when(active, |el| el.font_weight(gpui::FontWeight::MEDIUM))
                .text_color(motion::hover_blend(key, rest_text, theme.text))
                .bg(motion::hover_blend(key, rest_bg, hover_bg))
                .on_hover(motion::hover_listener(key.to_string()))
                .child(
                    icon(glyph)
                        .size(px(12.5))
                        .flex_none()
                        .text_color(if active { theme.text } else { theme.text_muted }),
                )
                .child(SharedString::from(label))
        };

        let history_tab = tab_btn(
            "bot-sheet-tab-history",
            icons::MAGNIFER,
            "History",
            matches!(item, PanelItem::History),
            theme,
        )
        .on_click(cx.listener(|this, _, _, cx| this.open_history(cx)));

        let decisions_tab = tab_btn(
            "bot-sheet-tab-decisions",
            icons::FLAG,
            "Decisions",
            matches!(item, PanelItem::Decisions(_)),
            theme,
        )
        .on_click(cx.listener(|this, _, _, cx| this.show_panel(PanelItem::Decisions(None), cx)));

        let activity_tab = tab_btn(
            "bot-sheet-tab-activity",
            icons::PULSE,
            "Activity",
            matches!(item, PanelItem::Activity),
            theme,
        )
        .on_click(cx.listener(|this, _, _, cx| this.show_panel(PanelItem::Activity, cx)));

        let conn_target = first_connection
            .map(PanelItem::Connection)
            .unwrap_or(PanelItem::Invite);
        let connections_tab = tab_btn(
            "bot-sheet-tab-connections",
            icons::USERS_GROUP_ROUNDED,
            "Connections",
            matches!(item, PanelItem::Connection(_) | PanelItem::Invite),
            theme,
        )
        .on_click(cx.listener(move |this, _, _, cx| this.show_panel(conn_target.clone(), cx)));

        let memory_bot = bot_id.clone();
        let memory_tab = tab_btn("bot-sheet-tab-memory", icons::BOOK, "Memory", false, theme)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.close_panel(cx);
                this.open_memory_settings(
                    cypher_proto::MemoryScope::Workspace {
                        bot_id: memory_bot.clone(),
                    },
                    cx,
                );
            }));

        let close_btn =
            super::items::icon_button("bot-sheet-close", icons::CLOSE, "Close (Esc)", theme)
                .debug_selector(|| "bot-sheet-close".into())
                .on_click(cx.listener(|this, _, _, cx| this.close_panel(cx)));

        let top_bar = div()
            .flex_none()
            .h(px(46.0))
            .w_full()
            .px(px(14.0))
            .border_b_1()
            .border_color(crate::kit::theme::hairline(0.08))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(3.0))
            .child(history_tab)
            .child(decisions_tab)
            .child(activity_tab)
            .child(connections_tab)
            .child(
                div()
                    .flex_none()
                    .mx(px(4.0))
                    .w(px(1.0))
                    .h(px(14.0))
                    .bg(crate::kit::theme::hairline(0.10)),
            )
            .child(memory_tab)
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .mr(px(4.0))
                    .text_size(px(11.5))
                    .text_color(theme.text_faint)
                    .child(SharedString::from(bot_name)),
            )
            .child(close_btn);

        let modal = div()
            .id("bot-workspace-sheet-card")
            .debug_selector(|| "bot-workspace-sheet".into())
            .w(px(sheet_w))
            .h(px(sheet_h))
            .rounded(px(16.0))
            .bg(card_bg)
            .border_1()
            .border_color(theme.border_strong.opacity(0.55))
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(top_bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(content),
            );

        let backdrop = div()
            .id("bot-workspace-sheet-backdrop")
            .absolute()
            .inset_0()
            .bg(gpui::black().opacity(if theme.appearance.is_dark() {
                0.50
            } else {
                0.24
            }))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_panel(cx);
                }),
            )
            .child(modal);

        Some(motion::fade_quick("bot-workspace-sheet-fade", backdrop).into_any_element())
    }

    /// Renders the right-column panel card (inside the cached [`BotPanelPane`]
    /// boundary for markdown/detail pages, or directly for live
    /// [`PanelItem::Session`] cards that manage their own inner caches). If the
    /// displayed item no longer resolves, closes the panel cleanly and renders
    /// an empty card shell so the chat never stays narrowed.
    pub(super) fn render_panel_pane_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(item) = self
            .right_column_panel()
            .cloned()
            .or_else(|| self.board.panel_last.clone())
        else {
            return Empty.into_any_element();
        };
        match self.render_panel_card(&item, window, cx) {
            Some(card) => card,
            None => {
                if self.board.panel.as_ref() == Some(&item) {
                    self.close_panel(cx);
                } else if self.board.panel_under_sheet.as_ref() == Some(&item) {
                    self.board.panel_under_sheet = None;
                }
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
        }
    }

    /// The panel card for `item`, `None` when it no longer resolves (the
    /// project went away, or the bot).
    pub(super) fn render_panel_card(
        &mut self,
        item: &PanelItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.render_panel_card_inner(item, true, window, cx)
    }

    fn render_panel_card_inner(
        &mut self,
        item: &PanelItem,
        framed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Right-column cards enter via `panel_tween` (and, except for live
        // `PanelItem::Session` cards, render inside the cached `BotPanelPane`
        // boundary), so inner `with_animation` fades are reserved for uncached
        // centered global sheets (`!framed`) — an `AnimationElement` starting
        // at opacity 0 inside a cached view would capture invisible frame 0
        // until an unrelated notify arrived.
        let animate_inner = !framed;
        let theme = Theme::of(cx).clone();
        let bot = {
            let state = self.state.read(cx);
            current_bot(&state.bots, self.settings.botboard_bot.as_deref()).cloned()
        }?;
        self.board.panel_footer = None;
        self.board.panel_actions = None;
        self.board.panel_mark = None;
        self.board.panel_title_note = None;
        self.board.panel_empty = None;
        self.board.panel_header = None;
        let (head, body) = match item {
            PanelItem::Project(space_id) => {
                self.render_project_panel(&bot, space_id, &theme, window, cx)?
            }
            // The Needs you page: its cards alone, no frame or title.
            PanelItem::NeedsYou => {
                let page = self.render_needs_page(&bot, &theme, window, cx);
                return Some(if animate_inner {
                    motion::fade_quick("bot-panel-needs", page).into_any_element()
                } else {
                    page.into_any_element()
                });
            }
            // A single Needs you item card in the Right Detail Panel.
            PanelItem::Need(key) => {
                let page = self.render_single_need_panel(&bot, key, &theme, window, cx)?;
                return Some(if animate_inner {
                    motion::fade_quick(SharedString::from(format!("bot-panel-need-{key}")), page)
                        .into_any_element()
                } else {
                    page.into_any_element()
                });
            }
            // A plan is a work item waiting on its approval: one page.
            PanelItem::Plan(id) => self.render_work_item(id, &theme, window, cx)?,
            PanelItem::Review(id) => self.render_review_panel(&bot, id, &theme, window, cx)?,
            PanelItem::WorkItem(_) | PanelItem::Thread(_) => {
                self.render_work_panel(item, &theme, window, cx)?
            }
            PanelItem::Session(chat_id) => {
                self.render_session_panel(&bot, chat_id, &theme, window, cx)?
            }
            PanelItem::Post(entry_id) => self.render_post_panel(entry_id, &theme, window, cx)?,
            PanelItem::Routine(_) | PanelItem::NewRoutine => {
                self.render_schedule_panel(&bot, item, &theme, window, cx)?
            }
            PanelItem::Activity => self.render_activity_panel(&bot, item, &theme, cx)?,
            PanelItem::Connection(_) | PanelItem::Invite => {
                self.render_network_panel(&bot, item, &theme, window, cx)?
            }
            PanelItem::Topic(segment_id) => {
                self.render_topic_panel(&bot, segment_id, &theme, cx)?
            }
            PanelItem::History => self.render_history_panel(&bot, &theme, window, cx)?,
            PanelItem::Decisions(segment) => {
                self.render_decisions_panel(&bot, segment.as_deref(), &theme, window, cx)?
            }
        };
        let card_bg = crate::appearance::chat_style::panel_background(
            crate::appearance::chat_style::settings(cx),
            Theme::of(cx),
            true,
        );
        let glyph = div()
            .flex_none()
            .size(px(30.0))
            .rounded(px(8.0))
            .bg(match head.tint {
                Some(tint) => tint.opacity(0.14),
                None => crate::kit::theme::ink(0.06),
            })
            .flex()
            .items_center()
            .justify_center()
            .child(
                icon(head.glyph)
                    .size(px(15.0))
                    .text_color(head.tint.unwrap_or(theme.text_muted)),
            );
        let header = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            // Inset from the card's sides, so the divider under the title
            // stops where the content does instead of running edge to edge.
            .mx(px(16.0))
            // One height for every item, whatever sits left of its title
            // (a 30px tile or a bare status mark): 14px over a tile, 12px
            // under.
            .h(px(56.0))
            .pt(px(2.0))
            .border_b_1()
            .border_color(theme.border)
            .child(match self.board.panel_mark.take() {
                Some(mark) => mark,
                None => glyph.into_any_element(),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .gap(px(8.0))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(15.0))
                            .line_height(px(20.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child(SharedString::from(head.title)),
                    )
                    .children(self.board.panel_title_note.take()),
            )
            .children(self.board.panel_actions.take());
        // An item with a header of its own: inset and ruled like the rest.
        let header = match self.board.panel_header.take() {
            Some(own) => div()
                .flex_none()
                .mx(px(16.0))
                .border_b_1()
                .border_color(theme.border)
                .child(own),
            None => header,
        };
        // Replacing the content fades the new item in. A thread's
        // transcript scrolls itself, so its body fills the card unscrolled.
        let content_key = SharedString::from(format!("bot-panel-{item:?}"));
        // An empty item: what its body still shows (a filter, say) on top,
        // the message centred in the rest.
        let body = if let Some(empty) = self.board.panel_empty.take() {
            let empty_view: AnyElement = if animate_inner {
                motion::fade_quick(content_key, div().child(empty)).into_any_element()
            } else {
                div().child(empty).into_any_element()
            };
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(div().flex_none().child(body))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px(px(32.0))
                        .pb(px(56.0))
                        .child(empty_view),
                )
                .into_any_element()
        } else if matches!(
            item,
            PanelItem::Thread(_) | PanelItem::Session(_) | PanelItem::Topic(_)
        ) {
            let content: AnyElement = if animate_inner {
                motion::fade_quick(content_key, body.size_full()).into_any_element()
            } else {
                body.size_full().into_any_element()
            };
            div().flex_1().min_h_0().child(content).into_any_element()
        } else {
            let content: AnyElement = if animate_inner {
                motion::fade_quick(content_key, body).into_any_element()
            } else {
                body.into_any_element()
            };
            div()
                .id("bot-panel-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(content)
                .into_any_element()
        };
        // A form's buttons stay put at the foot while its fields scroll.
        let footer = self.board.panel_footer.take().map(|footer| {
            div()
                .flex_none()
                .border_t_1()
                .border_color(crate::kit::theme::hairline(0.06))
                .px(px(8.0))
                .py(px(10.0))
                .child(footer)
        });
        let base = div()
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(header)
            .child(body)
            .children(footer);
        Some(
            if framed {
                base.rounded(px(PANEL_CORNER_RADIUS))
                    .bg(card_bg)
                    .shadow_sm()
            } else {
                base
            }
            .into_any_element(),
        )
    }
}

/// Centered Workspace global sheet width for `viewport_width`.
pub(super) fn workspace_sheet_width(viewport_width: f32) -> f32 {
    (viewport_width - 96.0).clamp(520.0, 860.0)
}
