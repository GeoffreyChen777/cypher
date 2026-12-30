//! Session slots: one per open chat tab — creating and disposing them,
//! keeping them in step with the workspace layout, following focus, and
//! routing their state and composer events.

use super::*;

impl Shell {
    // ---- slot lookup ----

    pub(in crate::shell) fn slot_for_tab(&self, tab: &TabKey) -> Option<SlotId> {
        self.tiles
            .slots
            .iter()
            .find(|(_, slot)| slot.tab == *tab)
            .map(|(sid, _)| *sid)
    }

    /// The slot keyboard actions go to: the focused group's active tab's,
    /// or on the Botboard its focused conversation column's.
    pub(in crate::shell) fn focused_slot(&self) -> Option<SlotId> {
        if self.botboard() {
            if self.board.beside_focused {
                return self.board.beside_slot.or(self.board.slot);
            }
            return self.board.slot;
        }
        self.slot_for_tab(self.workspace.focused_tab()?)
    }

    /// The tab main's selection follows: the focused tile's, or on the
    /// Botboard its focused conversation column's.
    fn followed_tab(&self) -> Option<TabKey> {
        if self.botboard() {
            let sid = self.focused_slot()?;
            return self.tiles.slots.get(&sid).map(|slot| slot.tab.clone());
        }
        self.workspace.focused_tab().cloned()
    }

    /// The slots on screen: the visible tiles', or the Botboard's (its
    /// primary topic, optional beside topic, and any live session in its panel).
    fn shown_slots(&self) -> Vec<SlotId> {
        if self.botboard() {
            return self
                .board
                .slot
                .into_iter()
                .chain(self.board.beside_slot)
                .chain(self.board.session_slot)
                .collect();
        }
        self.workspace
            .visible_tabs()
            .into_iter()
            .filter_map(|tab| self.slot_for_tab(tab))
            .collect()
    }

    /// The chats on screen (seen-marking, the working heartbeat).
    pub(in crate::shell) fn shown_chats(&self) -> Vec<String> {
        if self.botboard() {
            let panel = self
                .board
                .session_slot
                .and_then(|sid| self.tiles.slots.get(&sid))
                .and_then(|slot| slot.tab.chat_id());
            return self
                .board_chat()
                .into_iter()
                .chain(self.board_beside_chat())
                .chain(panel)
                .map(str::to_string)
                .collect();
        }
        self.workspace
            .visible_tabs()
            .into_iter()
            .filter_map(|tab| tab.chat_id())
            .map(str::to_string)
            .collect()
    }

    /// The slot whose context shows `chat_id` (comment / side-chat routing).
    pub(in crate::shell) fn slot_for_chat(&self, chat_id: &str, cx: &App) -> Option<SlotId> {
        self.slot_for_tab(&TabKey::session(chat_id)).or_else(|| {
            self.tiles
                .slots
                .iter()
                .find(|(_, slot)| slot.state.read(cx).selected_chat.as_deref() == Some(chat_id))
                .map(|(sid, _)| *sid)
        })
    }

    /// The focused tile's chat id ("" for a canvas / empty tile) — the nav
    /// history key.
    pub(in crate::shell) fn focused_chat_key(&self) -> String {
        self.workspace
            .focused_tab()
            .and_then(|tab| tab.chat_id())
            .unwrap_or_default()
            .to_string()
    }

    /// Land keyboard focus in the focused tile's composer — or on the root
    /// when that tile is empty, so window shortcuts keep dispatching.
    pub(in crate::shell) fn focus_landing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self
            .focused_slot()
            .and_then(|sid| self.tiles.slots.get(&sid))
        {
            Some(slot) => window.focus(&slot.composer.focus_handle(cx), cx),
            None => window.focus(&self.focus.root, cx),
        }
    }

    // ---- slot lifecycle ----

    pub(in crate::shell) fn create_slot(&mut self, tab: TabKey, cx: &mut Context<Self>) -> SlotId {
        let sid = self.tiles.next_slot_id;
        self.tiles.next_slot_id += 1;
        let chat_id = tab.chat_id().map(str::to_string);
        let state = AppState::new_session_context(&self.state, chat_id.clone(), cx);
        let popup = self.comments.popup.clone().downgrade();
        let transcript = cx.new(|cx| Transcript::new(state.clone(), popup, cx));
        // A reply's file links open in this tile's Files tab; other links
        // go to the system.
        let shell = cx.weak_entity();
        transcript.update(cx, |transcript, _| {
            transcript.set_link_handler(std::rc::Rc::new(move |url, window, cx| {
                let Some(link) = crate::files::links::parse(url) else {
                    return false;
                };
                shell
                    .update(cx, |shell, cx| shell.open_file_link(sid, link, window, cx))
                    .is_ok()
            }));
        });
        // Commits its replies mention open in this tile's Git view, as a
        // click in the Git history does.
        let shell = cx.weak_entity();
        transcript.update(cx, |transcript, _| {
            transcript.set_commit_opener(std::rc::Rc::new(move |commit, _, cx| {
                shell
                    .update(cx, |shell, cx| {
                        shell.ensure_dock_open(sid, cx);
                        shell.add_commit_diff_surface(sid, commit, cx);
                    })
                    .ok();
            }));
        });
        // Its artifacts open in this tile's side panel.
        let (shell, revise) = (cx.weak_entity(), cx.weak_entity());
        transcript.update(cx, |transcript, _| {
            transcript.set_artifact_handler(
                std::rc::Rc::new(move |artifact, _, cx| {
                    shell
                        .update(cx, |shell, cx| shell.open_artifact(sid, artifact, cx))
                        .ok();
                }),
                std::rc::Rc::new(move |artifact, cx| {
                    revise
                        .update(cx, |shell, cx| shell.refresh_artifact(sid, artifact, cx))
                        .ok();
                }),
            );
        });
        let composer = cx.new(|cx| Composer::new(state.clone(), cx));
        // Tab after the history's last topic card goes on to this composer.
        transcript.update(cx, |transcript, _| {
            let composer = composer.downgrade();
            transcript.set_tab_out(std::rc::Rc::new(move |window, cx| {
                if let Some(composer) = composer.upgrade() {
                    let handle = gpui::Focusable::focus_handle(composer.read(cx), cx);
                    window.focus(&handle, cx);
                }
            }));
        });
        let subagents = cx.new(|cx| SubagentsPanel::new(state.clone(), cx));
        // "PaletteSearch" context: ↵ / ⇧↵ / esc stay unbound so they bubble
        // to the bar's frame (`find_key`) as match navigation instead of
        // editing text.
        let find_input = cx.new(|cx| TextInput::with_context("Find in chat…", "PaletteSearch", cx));
        let subscriptions = vec![
            // A tile's sends change the shared pending-send overlay without
            // notifying main, so the shell observes each context itself
            // (never main → contexts: that loops through the mirror).
            cx.observe(&state, move |this: &mut Shell, _, cx| {
                this.on_slot_state_changed(sid, cx);
                cx.notify();
            }),
            cx.subscribe(
                &composer,
                move |this: &mut Shell, _, event: &ComposerEvent, cx| {
                    this.on_composer_event(sid, event, cx);
                },
            ),
            // Session Fork (v1): a settled entry's fork affordance → the shell
            // owns the ForkSession RPC (target host when remote) and the
            // created chat's tab/prefill.
            cx.subscribe(
                &transcript,
                move |this: &mut Shell, source, event: &crate::transcript::TranscriptEvent, cx| {
                    match event {
                        crate::transcript::TranscriptEvent::ForkRequested {
                            chat_id,
                            anchor_message_id,
                        } => {
                            // `fork_session` arms the loading guard itself.
                            this.fork_session(sid, chat_id.clone(), anchor_message_id.clone(), cx);
                        }
                        crate::transcript::TranscriptEvent::RewindRequested {
                            chat_id,
                            anchor_message_id,
                        } => {
                            // Session Rewind: the transcript already took the
                            // user's confirming click; the shell owns the
                            // RewindSession RPC.
                            this.rewind_session(
                                sid,
                                chat_id.clone(),
                                anchor_message_id.clone(),
                                cx,
                            );
                        }
                        crate::transcript::TranscriptEvent::OpenTurnDiff { changes, path } => {
                            this.open_turn_diff(sid, changes.clone(), path.clone(), cx);
                        }
                        crate::transcript::TranscriptEvent::OpenBotWork { work_id } => {
                            this.open_bot_work(work_id, cx);
                        }
                        crate::transcript::TranscriptEvent::OpenBotSession { chat_id } => {
                            this.open_chat(chat_id.clone(), cx);
                        }
                        crate::transcript::TranscriptEvent::OpenBotPost { entry_id } => {
                            this.open_bot_post(entry_id, cx);
                        }
                        crate::transcript::TranscriptEvent::OpenBotRoutine { routine_id } => {
                            this.open_bot_routine(routine_id, false, cx);
                        }
                        crate::transcript::TranscriptEvent::OpenTopic { .. }
                        | crate::transcript::TranscriptEvent::RetryTopicSummary { .. }
                        | crate::transcript::TranscriptEvent::TopicDigest { .. } => {
                            this.on_topic_event(source.clone(), event, cx);
                        }
                    }
                },
            ),
            // An inspector row opens the child chat in its own tab (the
            // context stays on this tile's session).
            cx.subscribe(
                &subagents,
                |this: &mut Shell, _, event: &crate::subagents::SubagentsEvent, cx| match event {
                    crate::subagents::SubagentsEvent::OpenChat(chat_id) => {
                        this.open_chat(chat_id.clone(), cx);
                    }
                },
            ),
            cx.subscribe(&find_input, {
                let transcript = transcript.clone();
                move |_: &mut Shell, input, event: &TextInputEvent, cx| {
                    if matches!(event, TextInputEvent::Edited) {
                        let query = input.read(cx).text().to_owned();
                        transcript.update(cx, |t, cx| t.set_find_query(&query, cx));
                    }
                }
            }),
        ];
        // This session's remembered docks (sizes, open flags, surface
        // tabs), else the most recently used sizes.
        let docks = {
            let settings = self.live_settings(cx);
            chat_id
                .as_ref()
                .and_then(|id| settings.session_docks.get(id).cloned())
                .unwrap_or_else(|| SessionDock::seeded_from(settings.latest_session_dock()))
        };
        let mut dock = Dock::new();
        // Never open on the canvas (nothing to host yet).
        dock.open = docks.right_open && chat_id.is_some();
        // A session without a saved draft of its own (never opened, or a
        // fork's prefill landing on a background tab) gets back the one
        // stashed for it.
        if let Some(chat_id) = &chat_id
            && let Some((draft, staged)) = self.closed_tabs.drafts.remove(chat_id)
        {
            composer.update(cx, |composer, cx| {
                composer.seed_draft(chat_id, draft, cx);
                composer.seed_attachments(chat_id, staged, cx);
            });
        }
        // The session's terminals outlived its last tab: re-bind them here.
        let terminal = chat_id
            .as_ref()
            .and_then(|id| self.closed_tabs.terminals.remove(id));
        if let Some(panel) = &terminal {
            let open = docks.terminal_open;
            panel.update(cx, |panel, cx| {
                panel.rebind(state.clone(), cx);
                panel.set_open(open, cx);
            });
        }
        self.tiles.slots.insert(
            sid,
            SessionSlot {
                tab,
                state,
                transcript,
                composer,
                find_input,
                find_focus: cx.focus_handle(),
                find_focus_pending: false,
                subagents,
                file_drag_active: false,
                // Seed with the compact composer stack's rough height so the
                // first frame's clearance isn't zero (the measure corrects it).
                bottom_stack: Rc::new(Cell::new(120.0)),
                ripples: Rc::default(),
                // A roomy guess until the first paint measures it, so the
                // first frame never reads as "too narrow for the dock".
                area: Rc::new(Cell::new(gpui::Bounds::new(
                    gpui::point(px(0.0), px(0.0)),
                    gpui::size(px(1000.0), px(800.0)),
                ))),
                resting_chat_width: 0.0,
                horizontal_hold: HorizontalWidthHold::Idle,
                terminal,
                // Opened on first render (`render_terminal_container`).
                terminal_open: docks.terminal_open,
                right_fraction: docks.right,
                terminal_fraction: docks.terminal,
                terminal_tween: None,
                terminal_tween_task: None,
                terminal_drag_anchor: None,
                dock,
                diffs: std::collections::HashMap::new(),
                diff_subs: std::collections::HashMap::new(),
                diff_seq: 0,
                files: std::collections::HashMap::new(),
                files_subs: std::collections::HashMap::new(),
                files_seq: 0,
                side_chats: std::collections::HashMap::new(),
                side_chat_subs: std::collections::HashMap::new(),
                side_chat_seq: 0,
                artifacts: std::collections::HashMap::new(),
                artifact_seq: 0,
                surface_watches: std::collections::HashMap::new(),
                _subscriptions: subscriptions,
            },
        );
        self.restore_dock_surfaces(sid, &docks, cx);
        sid
    }

    /// Drop a slot whose tab closed: stash its unsent draft, dispose its
    /// temporary side chats (engine objects), detach its surfaces' floating
    /// comment state before the entities go, and park its terminals (their
    /// PTYs outlive the tab) — or close them when the chat is gone.
    pub(in crate::shell) fn dispose_slot(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        self.remember_slot_surfaces(sid, cx);
        let Some(slot) = self.tiles.slots.remove(&sid) else {
            return;
        };
        if let Some(chat_id) = slot.tab.chat_id() {
            let composer = slot.composer.read(cx);
            let draft = composer.current_draft(cx);
            let staged = composer.staged_attachments();
            if !draft.trim().is_empty() || !staged.is_empty() {
                self.closed_tabs
                    .drafts
                    .insert(chat_id.to_string(), (draft, staged));
            }
        }
        for panel in slot.side_chats.values() {
            panel.update(cx, |panel, cx| panel.dispose(cx));
        }
        for changes in slot.diffs.values() {
            changes.update(cx, |changes, cx| changes.detach(cx));
        }
        slot.transcript
            .update(cx, |t, cx| t.dismiss_comment_ui_and_selection(cx));
        if let Some(terminal) = slot.terminal {
            terminal.update(cx, |terminal, cx| terminal.detach_comment_selection(cx));
            let live_chat = slot
                .tab
                .chat_id()
                .filter(|id| self.state.read(cx).chats.iter().any(|c| c.id == *id));
            match live_chat {
                Some(chat_id) => {
                    // Only the panel keeps the context alive now: stop its
                    // mirror and transcript watches.
                    slot.state.update(cx, |s, _| s.park_session_context());
                    terminal.update(cx, |terminal, cx| terminal.set_open(false, cx));
                    self.closed_tabs
                        .terminals
                        .insert(chat_id.to_string(), terminal);
                }
                None => terminal.update(cx, |terminal, cx| terminal.close_all(cx)),
            }
        }
        if self.menus.right_plus.get() == Some(&sid) {
            self.close_right_plus(cx);
        }
    }

    /// A slot leaving the screen but staying alive (a kept Workspaces
    /// conversation): what floats over it goes — its transcript's comment
    /// pill and selection, its diffs' and terminal's selections, the shared
    /// comment popup, its `+` menu.
    pub(in crate::shell) fn hide_slot(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        slot.transcript
            .update(cx, |t, cx| t.dismiss_comment_ui_and_selection(cx));
        for changes in slot.diffs.values() {
            changes.update(cx, |changes, cx| changes.detach(cx));
        }
        if let Some(terminal) = &slot.terminal {
            terminal.update(cx, |terminal, cx| terminal.detach_comment_selection(cx));
        }
        if self.menus.right_plus.get() == Some(&sid) {
            self.close_right_plus(cx);
        }
        self.dismiss_comment_popup(cx);
    }

    /// Make the slot set match the workspace: drop the slots of closed
    /// tabs, create one for every visible tab (and the focused one) that has
    /// none yet — background tabs and the tiles hidden behind a zoom get
    /// theirs when first shown, then keep it. The Botboard's slots (its
    /// conversation, the session in its panel) are not tabs' and stay (see
    /// `Shell::sync_board`, `Shell::sync_panel_session`).
    pub(in crate::shell) fn sync_slots(&mut self, cx: &mut Context<Self>) {
        let tabs: std::collections::HashSet<TabKey> = self.workspace.tabs().cloned().collect();
        let stale: Vec<SlotId> = self
            .tiles
            .slots
            .iter()
            .filter(|(sid, slot)| !self.board.holds(**sid) && !tabs.contains(&slot.tab))
            .map(|(sid, _)| *sid)
            .collect();
        for sid in stale {
            self.dispose_slot(sid, cx);
        }
        let shown: Vec<TabKey> = self
            .workspace
            .visible_tabs()
            .into_iter()
            .chain(self.workspace.focused_tab())
            .cloned()
            .collect();
        for tab in shown {
            if self.slot_for_tab(&tab).is_none() {
                self.create_slot(tab, cx);
            }
        }
    }

    /// Persist a slot's docks under its session (sizes, open flags and
    /// surface tabs, [`Self::slot_docks`]; a canvas has no session to key
    /// them by yet). Written only when
    /// they changed: the surfaces' views call this on every notify.
    pub(in crate::shell) fn remember_slot_docks(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        let Some(chat_id) = slot.tab.chat_id().map(str::to_string) else {
            return;
        };
        let docks = self.slot_docks(slot, cx).clamped();
        if self
            .live_settings(cx)
            .session_docks
            .get(&chat_id)
            .is_some_and(|saved| saved.same_as(&docks))
        {
            return;
        }
        let now = Utc::now().timestamp_millis();
        self.persist_settings(cx, move |settings| {
            settings.remember_session_dock(&chat_id, docks.clone(), now);
        });
    }

    /// A slot leaving: its surface tabs as they are now (a caret moved
    /// since their last change) are what a new slot brings back. Only a
    /// live chat's, and only with tabs to remember (a dock never used adds
    /// no entry).
    pub(in crate::shell) fn remember_slot_surfaces(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        let remember = self.tiles.slots.get(&sid).is_some_and(|slot| {
            !slot.dock.surfaces.is_empty()
                && slot
                    .tab
                    .chat_id()
                    .is_some_and(|id| self.state.read(cx).chats.iter().any(|c| c.id == id))
        });
        if remember {
            self.remember_slot_docks(sid, cx);
        }
    }

    /// Persist the workspace layout (every mutation lands here through
    /// [`Self::workspace_changed`]; split drags call it directly); held until
    /// boot restored the saved one.
    pub(in crate::shell) fn save_layout(&mut self, cx: &mut Context<Self>) {
        if !self.tiles.boot_landed {
            return;
        }
        match self.project_window.clone() {
            // The main window's layout is stamped into the save snapshot.
            None => self.schedule_save(cx),
            Some(project) => {
                let workspace = self.workspace.clone();
                self.persist_settings(cx, move |settings| {
                    settings
                        .project_workspaces
                        .insert(project.clone(), workspace.clone());
                });
            }
        }
    }

    /// Main's selection FOLLOWS the focused tile's session: the sidebar
    /// highlight, nav history, cycle order, space implication and
    /// notification activity all read it. Only runs on a focus change, so
    /// main's own notifies never feed back into the workspace.
    pub(in crate::shell) fn sync_follow(&mut self, cx: &mut Context<Self>) {
        let focused = self.followed_tab();
        if focused == self.tiles.followed {
            return;
        }
        self.tiles.followed = focused;
        let chat = self
            .tiles
            .followed
            .as_ref()
            .and_then(|tab| tab.chat_id())
            .map(str::to_string);
        if self.state.read(cx).selected_chat != chat {
            self.state
                .update(cx, |s, cx| s.select_chat(chat.clone(), cx));
        }
        // Route history: a session switch is a navigation. The very first
        // landing off the untouched boot canvas REPLACES that entry —
        // zeron's `/` route redirected into the last-used chat, leaving no
        // dead Back target. Walking history lands here too, but the
        // destination already equals `current()`, so the push dedups. The
        // Botboard's conversation is not a history entry: coming back to
        // Projects mode dedups against the tab left there.
        if matches!(self.route, Route::Chat) && !self.botboard() {
            let entry = NavEntry::Chat(chat.unwrap_or_default());
            if self.nav.len() == 1 && *self.nav.current() == NavEntry::Chat(String::new()) {
                self.nav.replace(entry);
            } else {
                self.nav.push(entry);
            }
        }
    }

    /// After any workspace mutation: slots match the tabs, sessions that
    /// left the screen drop their comment UI, main follows the focused
    /// tile, the layout is saved, and the window re-renders.
    pub(in crate::shell) fn workspace_changed(&mut self, cx: &mut Context<Self>) {
        self.sync_slots(cx);
        self.dismiss_hidden_comment_ui(cx);
        self.sync_follow(cx);
        self.save_layout(cx);
        cx.notify();
    }

    /// The slots on screen now vs at the last workspace change: a
    /// transcript that went to the background (tab switch, sidebar pick,
    /// nav, drop, preset, zoom…) takes its comment pill/editor and selection
    /// with it, and the shared popup closes — it must not float at a stale
    /// anchor over the incoming session. Closed slots did this on disposal.
    pub(in crate::shell) fn dismiss_hidden_comment_ui(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown_slots();
        let before = std::mem::replace(&mut self.tiles.shown_slots, shown);
        let hidden: Vec<SlotId> = before
            .into_iter()
            .filter(|sid| !self.tiles.shown_slots.contains(sid))
            .collect();
        if hidden.is_empty() {
            return;
        }
        for sid in hidden {
            if let Some(slot) = self.tiles.slots.get(&sid) {
                slot.transcript
                    .update(cx, |t, cx| t.dismiss_comment_ui_and_selection(cx));
            }
        }
        self.dismiss_comment_popup(cx);
    }

    /// A slot's context changed (its own notify — the shell does not observe
    /// main's contexts through main):
    /// - a canvas whose first send selected a chat becomes that session's
    ///   tab in place (same entities — the send is in flight);
    /// - a session tile whose context moved to ANOTHER chat goes back to its
    ///   own chat, and the other chat opens like a sidebar click (a
    ///   fallback: the subagents inspector asks the shell directly,
    ///   [`crate::subagents::SubagentsEvent`]);
    /// - a session whose chat vanished closes its tab — unless its row is
    ///   still on the way ([`Self::chat_awaited`]): the context re-selects
    ///   it and waits.
    fn on_slot_state_changed(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        let Some(slot) = self.tiles.slots.get(&sid) else {
            return;
        };
        let selected = slot.state.read(cx).selected_chat.clone();
        let slot_state = slot.state.clone();
        match (slot.tab.clone(), selected) {
            (tab @ TabKey::NewSession(_), Some(chat_id)) => {
                let session = TabKey::Session(chat_id);
                let open_elsewhere = self.workspace.contains(&session);
                self.workspace.replace_tab(&tab, session.clone());
                if !open_elsewhere && let Some(slot) = self.tiles.slots.get_mut(&sid) {
                    slot.tab = session;
                }
                self.workspace_changed(cx);
            }
            (TabKey::NewSession(_), None) => {
                // The canvas's project pick is the new-session fallback the
                // next boot restores (main window only; live projects only).
                if !self.is_project_window() {
                    let live = slot_state.read(cx).selected_space_if_live();
                    if live.is_some() && live != self.settings.last_space_id {
                        self.settings.last_space_id = live;
                        self.schedule_save(cx);
                    }
                }
            }
            (TabKey::Session(bound), Some(chat_id)) if bound != chat_id => {
                slot_state.update(cx, |s, cx| s.select_chat(Some(bound), cx));
                self.open_chat(chat_id, cx);
            }
            (TabKey::Session(bound), None) if self.chat_awaited(&bound, cx) => {
                slot_state.update(cx, |s, cx| s.select_chat(Some(bound), cx));
            }
            // The Botboard's conversation went (its bot or topic was deleted):
            // the board moves to another open topic or bot. A kept one is let go.
            (TabKey::Session(_), None)
                if self.board.slot == Some(sid) || self.board.beside_slot == Some(sid) =>
            {
                self.sync_board(cx)
            }
            (TabKey::Session(_), None) if self.board.kept.holds(sid) => {
                self.board.kept.forget(sid);
                self.dispose_slot(sid, cx);
            }
            // The session the Botboard's panel shows went: the panel shuts.
            (TabKey::Session(_), None) if self.board.session_slot == Some(sid) => {
                self.close_panel(cx)
            }
            (tab @ TabKey::Session(_), None) => {
                self.workspace.close(&tab);
                self.workspace_changed(cx);
            }
            (TabKey::Session(_), Some(_)) => {}
        }
    }

    fn on_composer_event(&mut self, sid: SlotId, event: &ComposerEvent, cx: &mut Context<Self>) {
        let Some((composer, transcript)) = self
            .tiles
            .slots
            .get(&sid)
            .map(|slot| (slot.composer.clone(), slot.transcript.clone()))
        else {
            return;
        };
        match event {
            ComposerEvent::OpenAgentSettings { target_device } => {
                let result = self.pages.target.update(cx, |target, cx| {
                    target.select(Some(target_device.clone()), cx)
                });
                match result {
                    Ok(()) => self.open_settings(SettingsSection::Providers, cx),
                    Err(error) => {
                        composer.update(cx, |composer, cx| composer.report_error(error, cx))
                    }
                }
            }
            ComposerEvent::OpenPermissionSettings { target_device } => {
                let result = self.pages.target.update(cx, |target, cx| {
                    target.select(Some(target_device.clone()), cx)
                });
                match result {
                    Ok(()) => self.open_settings(SettingsSection::Permissions, cx),
                    Err(error) => {
                        composer.update(cx, |composer, cx| composer.report_error(error, cx))
                    }
                }
            }
            ComposerEvent::OpenComputerUseSettings => {
                let result = self
                    .pages
                    .target
                    .update(cx, |target, cx| target.select(None, cx));
                match result {
                    Ok(()) => self.open_settings(SettingsSection::ComputerUse, cx),
                    Err(error) => {
                        composer.update(cx, |composer, cx| composer.report_error(error, cx))
                    }
                }
            }
            ComposerEvent::OpenGithubSettings { target_device } => {
                let result = self.pages.target.update(cx, |target, cx| {
                    target.select(Some(target_device.clone()), cx)
                });
                match result {
                    Ok(()) => self.open_settings_target(
                        SettingsTarget::integrations(IntegrationsTab::Github),
                        cx,
                    ),
                    Err(error) => {
                        composer.update(cx, |composer, cx| composer.report_error(error, cx))
                    }
                }
            }
            ComposerEvent::OpenProviders {
                intent,
                target_device,
            } => {
                let result = self
                    .pages
                    .target
                    .update(cx, |target, cx| target.select(target_device.clone(), cx));
                match result {
                    Ok(()) => self.open_providers(intent.clone(), cx),
                    Err(error) => {
                        composer.update(cx, |composer, cx| composer.report_error(error, cx))
                    }
                }
            }
            ComposerEvent::OpenMemory { scope } => self.open_memory_settings(scope.clone(), cx),
            ComposerEvent::OpenNewTopic {
                bot_id,
                prompt,
                source_chat_id,
            } => self.confirm_open_workspace_topic(
                bot_id.clone(),
                prompt.clone(),
                source_chat_id.clone(),
                cx,
            ),
            // Every send glides the prompt to the viewport top and reserves
            // the reply's space below it (notes-app parity).
            ComposerEvent::Sent {
                chat_id,
                message_id,
            } => {
                transcript.update(cx, |t, cx| {
                    t.on_own_send(chat_id.clone(), message_id.clone(), cx)
                });
            }
        }
    }
}
