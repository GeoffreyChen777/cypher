//! Overlays and gate cards: user menu, sync overlay, dialogs, About, the
//! sign-in and organization gates.

use super::*;

impl Shell {
    /// Scope-aware sidebar identity and account menu. Local runtimes advertise
    /// their storage boundary and offer sync; synced runtimes offer sign-out.
    pub(super) fn render_user_menu(
        &mut self,
        user_line: SharedString,
        trigger_subline: Option<SharedString>,
        menu_identity: SharedString,
        avatar_url: Option<SharedString>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.menus.user.is_open();
        let workspace_scope = self.state.read(cx).workspace_scope;
        let action = account_menu_action(workspace_scope, self.sync.flow);
        // Local mode has no account to picture: a settings glyph, tinted like
        // the header's other icon buttons (user request).
        let glyph = if matches!(workspace_scope, Some(WorkspaceScope::Local)) {
            let tint = if open {
                theme.text
            } else {
                motion::hover_blend(
                    "user-menu-trigger",
                    theme.text_muted.opacity(0.8),
                    theme.text,
                )
            };
            icon(icons::SETTINGS_MINIMALISTIC)
                .size(px(14.0))
                .text_color(tint)
                .into_any_element()
        } else {
            let initial: SharedString = user_line
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".into())
                .into();
            user_avatar(initial, avatar_url, 20.0, theme)
        };
        // A compact account button at the end of the sidebar header's button
        // row (the identity row that used to sit at the sidebar's bottom —
        // merged up, user request). Its name and status line open the menu.
        let mut trigger = div()
            .id("user-menu")
            .size(px(28.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .cursor_pointer()
            // The header buttons' hover wash; held while the menu is open.
            .bg(if open {
                crate::kit::theme::wash(0.14)
            } else {
                motion::hover_blend(
                    "user-menu-trigger",
                    crate::kit::theme::wash(0.0),
                    crate::kit::theme::wash(0.14),
                )
            })
            .on_hover(motion::hover_listener("user-menu-trigger"))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.menus.user.note_trigger_press()),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                // A press that found the menu open closes it (the card's
                // mouse-down-out already began the close) — never reopen.
                if this.menus.user.take_press_was_open() {
                    this.close_user_menu(cx);
                } else {
                    this.menus.user.open(());
                }
                cx.notify();
            }))
            .child(glyph);
        if self.menus.user.get().is_some() {
            let closing = self.menus.user.closing_since();
            let menu =
                self.render_user_menu_card(user_line, trigger_subline, menu_identity, action, cx);
            trigger = trigger.child(popover::anchored_menu_below_end(
                "user-menu-popover",
                menu,
                closing,
            ));
        }
        trigger.into_any_element()
    }

    /// The account menu: the account label (and its status line), the
    /// identity line, the scope's account action, then Settings.
    fn render_user_menu_card(
        &self,
        user_line: SharedString,
        trigger_subline: Option<SharedString>,
        menu_identity: SharedString,
        action: Option<AccountMenuAction>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Floating menus stay on the overall palette, not the sidebar's
        // independently overridden foreground/background pair.
        let popup_theme = Theme::of(cx).clone();
        let theme = &popup_theme;
        // user-menu.tsx content: as wide as the old full-width trigger row
        // (sidebar minus its p-2 gutters), `flex-col gap-0.5`, then: the
        // account label the compact trigger no longer shows, one small muted
        // email line (`px-2 pb-1 text-[11px] text-muted-foreground/70`), the
        // action selected by the runtime scope, then "Settings".
        popover::popover_card(theme)
            .w(px(self.settings.sidebar_width - 2.0 * Theme::SPACE_SM))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.close_user_menu(cx);
            }))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .px(px(8.0))
                    .pt(px(6.0))
                    .text_size(px(13.0))
                    .line_height(px(17.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .truncate()
                    .child(user_line),
            )
            .when_some(trigger_subline, |menu, subline| {
                menu.child(
                    div()
                        .px(px(8.0))
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .text_color(theme.text_muted)
                        .truncate()
                        .child(subline),
                )
            })
            .child(
                div()
                    .px(px(8.0))
                    .pb(px(4.0))
                    .text_size(px(11.0))
                    .text_color(theme.text_muted.opacity(0.7))
                    .truncate()
                    .child(menu_identity),
            )
            .when_some(action, |menu, action| {
                let row = account_action_row(action, theme, cx);
                menu.child(row).child(popover::menu_separator())
            })
            .child(
                popover::menu_row(theme, false, "user-menu-settings")
                    .id("user-menu-settings")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_settings(SettingsSection::DEFAULT, cx)
                    }))
                    .child(
                        icon(icons::SETTINGS_MINIMALISTIC)
                            .size(px(16.0))
                            .text_color(theme.text_muted),
                    )
                    .child(SharedString::from("Settings")),
            )
            .into_any_element()
    }

    fn render_sync_overlay(
        &mut self,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let theme = Theme::of(cx).clone();
        let needs_org = matches!(
            self.state.read(cx).auth.as_ref(),
            Some(AuthState::NeedsOrganization { .. })
        );
        let remote_engine = self
            .state
            .read(cx)
            .engine()
            .is_some_and(|engine| matches!(engine.mode(), EngineMode::Remote { .. }));
        let runtime_change_label = if self.sync.runtime_change_task.is_some() {
            "Stopping engine…"
        } else if remote_engine {
            "Stop daemon and quit"
        } else {
            "Quit Cypher"
        };

        if self.sync.flow == SyncFlow::Enabling && needs_org {
            return Some(self.render_org_gate(cx));
        }

        let signed_in_email: Option<SharedString> = match self.state.read(cx).auth.as_ref() {
            Some(AuthState::SignedIn { user, .. }) => Some(SharedString::from(user.email.clone())),
            _ => None,
        };
        // Spaces count as local work too: a projects-only profile must get
        // the import choice, not a bare "Switch now".
        let (local_chats, local_spaces) = {
            let state = self.state.read(cx);
            (state.chats.len(), state.spaces.len())
        };
        let work_phrase = local_work_phrase(local_chats, local_spaces);

        let card = match self.sync.flow {
            SyncFlow::Enabling => self.sync_card_enabling(&theme, cx),
            SyncFlow::Canceling => popover::dialog_card(&theme)
                .child(popover::dialog_title(&theme, "Canceling sync setup…"))
                .child(
                    div().mt(px(6.0)).child(popover::dialog_body(
                        &theme,
                        "Removing the partial sign-in before returning to local mode.",
                    )),
                )
                .into_any_element(),
            // ── in-place switch wizard ────────────────────────────────────
            SyncFlow::SwitchOffer { notice_open: true } => {
                self.sync_card_switch_offer(&signed_in_email, &work_phrase, &theme, cx)
            }
            SyncFlow::Switching { import } => popover::dialog_card(&theme)
                .child(popover::dialog_title(
                    &theme,
                    "Switching to your synced account…",
                ))
                .child(div().mt(px(6.0)).child(popover::dialog_body(
                    &theme,
                    if import {
                        "Handing the engine over to your account. Your local sessions come along next."
                    } else {
                        "Handing the engine over to your account."
                    },
                )))
                .into_any_element(),
            SyncFlow::Importing { done, total } => {
                self.sync_card_importing(done, total, &theme)
            }
            SyncFlow::ImportDone { imported, skipped } => {
                self.sync_card_import_done(imported, skipped, &theme, cx)
            }
            SyncFlow::ImportFailed { notice_open: true } => {
                self.sync_card_import_failed(&theme, cx)
            }
            SyncFlow::RestartPending { notice_open: true } => {
                self.sync_card_restart_pending(remote_engine, runtime_change_label, &theme, cx)
            }
            SyncFlow::SignOutConfirm => self.sync_card_sign_out_confirm(&theme, cx),
            SyncFlow::SigningOut => popover::dialog_card(&theme)
                .child(popover::dialog_title(&theme, "Signing out…"))
                .child(
                    div().mt(px(6.0)).child(popover::dialog_body(
                        &theme,
                        "Removing account credentials and stopping sync.",
                    )),
                )
                .into_any_element(),
            SyncFlow::Idle
            | SyncFlow::SwitchOffer { notice_open: false }
            | SyncFlow::ImportFailed { notice_open: false }
            | SyncFlow::RestartPending { notice_open: false }
            | SyncFlow::SignedOutRestartRequired => return None,
        };

        Some(popover::modal("sync-lifecycle-dialog", viewport, card))
    }

    /// Enabling sync: the browser sign-in is under way.
    fn sync_card_enabling(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        popover::dialog_card(theme)
            .child(popover::dialog_title(theme, "Enable sync"))
            .child(
                div().mt(px(6.0)).child(popover::dialog_body(
                    theme,
                    "Finish signing in in your browser. Cypher stays in local mode until you quit and reopen.",
                )),
            )
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        popover::btn_ghost(theme, "Cancel", "sync-enable-cancel")
                            .id("sync-enable-cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cancel_auth_setup(cx)
                            })),
                    )
                    .child(
                        popover::btn_primary(theme, "Open browser again")
                            .id("sync-enable-open-browser")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_sign_in(cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    /// The in-place switch wizard: bring local work along, start fresh, or
    /// switch now when there is nothing to bring.
    fn sync_card_switch_offer(
        &self,
        signed_in_email: &Option<SharedString>,
        work_phrase: &Option<String>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_local_work = work_phrase.is_some();
        let body: SharedString = match (signed_in_email, work_phrase) {
            (Some(email), Some(phrase)) => format!(
                "You're signed in as {email}. Bring {phrase} from this device into your synced account, or start it fresh."
            )
            .into(),
            (Some(email), None) => format!(
                "You're signed in as {email}. Cypher can switch to your synced account now."
            )
            .into(),
            (None, Some(phrase)) => format!(
                "Bring {phrase} from this device into your synced account, or start it fresh."
            )
            .into(),
            (None, None) => "Cypher can switch to your synced account now.".into(),
        };
        let mut actions = div()
            .mt(px(16.0))
            .flex()
            .flex_row()
            .justify_end()
            .gap(px(8.0))
            .child(
                popover::btn_ghost(theme, "Later", "sync-switch-later")
                    .id("sync-switch-later")
                    .on_click(cx.listener(|this, _, _, cx| this.postpone_sync_restart(cx))),
            );
        if has_local_work {
            actions = actions
                .child(
                    popover::btn_ghost(theme, "Start fresh", "sync-switch-fresh")
                        .id("sync-switch-fresh")
                        .on_click(
                            cx.listener(|this, _, _, cx| this.start_synced_switch(false, cx)),
                        ),
                )
                .child(
                    popover::btn_primary(theme, "Bring my work")
                        .id("sync-switch-import")
                        .on_click(cx.listener(|this, _, _, cx| this.start_synced_switch(true, cx))),
                );
        } else {
            actions = actions.child(
                popover::btn_primary(theme, "Switch now")
                    .id("sync-switch-now")
                    .on_click(cx.listener(|this, _, _, cx| this.start_synced_switch(false, cx))),
            );
        }
        popover::dialog_card(theme)
            .child(popover::dialog_title(theme, "Sync is ready"))
            .child(div().mt(px(6.0)).child(popover::dialog_body(theme, body)))
            .child(actions)
            .into_any_element()
    }

    /// Importing local sessions: the current one and a determinate bar.
    fn sync_card_importing(&self, done: usize, total: usize, theme: &Theme) -> AnyElement {
        let fraction = if total == 0 {
            0.0
        } else {
            (done as f32 / total as f32).clamp(0.0, 1.0)
        };
        let label: SharedString = if total == 0 {
            "Looking for local sessions…".into()
        } else {
            format!("Importing session {} of {total}", (done + 1).min(total)).into()
        };
        let mut card = popover::dialog_card(theme)
            .child(popover::dialog_title(theme, "Bringing your work over"))
            .child(div().mt(px(6.0)).child(popover::dialog_body(theme, label)));
        if let Some(current) = self.sync.import_current.clone() {
            card = card.child(
                div()
                    .mt(px(4.0))
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(theme.text_muted)
                    .overflow_hidden()
                    .child(current),
            );
        }
        card.child(
            // Determinate progress: a hairline track with an accent fill.
            div()
                .mt(px(14.0))
                .h(px(4.0))
                .w_full()
                .rounded(px(2.0))
                .bg(theme.border)
                .child(
                    div()
                        .h_full()
                        .rounded(px(2.0))
                        .bg(theme.accent_strong)
                        .w(gpui::relative(fraction.max(0.04))),
                ),
        )
        .into_any_element()
    }

    /// The import finished: how many sessions moved.
    fn sync_card_import_done(
        &self,
        imported: usize,
        skipped: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body: SharedString = match (imported, skipped) {
            (0, 0) => "Your synced account is ready.".into(),
            (n, 0) => format!(
                "{n} session{} moved into your synced account.",
                if n == 1 { "" } else { "s" },
            )
            .into(),
            (n, s) => format!(
                "{n} session{} imported, {s} already present.",
                if n == 1 { "" } else { "s" },
            )
            .into(),
        };
        popover::dialog_card(theme)
            .child(popover::dialog_title(theme, "You're all set"))
            .child(div().mt(px(6.0)).child(popover::dialog_body(theme, body)))
            .child(
                div().mt(px(16.0)).flex().flex_row().justify_end().child(
                    popover::btn_primary(theme, "Continue")
                        .id("sync-switch-done")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sync.flow = SyncFlow::Idle;
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    /// The import stopped partway: retry or postpone.
    fn sync_card_import_failed(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        popover::dialog_card(theme)
            .child(popover::dialog_title(theme, "Import didn't finish"))
            .child(div().mt(px(6.0)).child(popover::dialog_body(
                theme,
                "Anything already imported is kept; retrying only copies what's missing.",
            )))
            .when_some(self.sync.runtime_change_error.clone(), |card, error| {
                card.child(
                    div()
                        .mt(px(10.0))
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(theme.danger)
                        .child(error),
                )
            })
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        popover::btn_ghost(theme, "Later", "import-failed-dismiss")
                            .id("import-failed-dismiss")
                            .on_click(cx.listener(|this, _, _, cx| this.postpone_sync_restart(cx))),
                    )
                    .child(
                        popover::btn_primary(theme, "Retry import")
                            .id("import-failed-retry")
                            .on_click(cx.listener(|this, _, _, cx| this.spawn_local_import(cx))),
                    ),
            )
            .into_any_element()
    }

    /// Sync needs a restart (of the daemon too, for a remote engine).
    fn sync_card_restart_pending(
        &self,
        remote_engine: bool,
        runtime_change_label: &'static str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        popover::dialog_card(theme)
            .child(popover::dialog_title(
                theme,
                "Sync needs a restart",
            ))
            .child(
                div().mt(px(6.0)).child(popover::dialog_body(
                    theme,
                    if remote_engine {
                        "Cypher is using a background daemon. Stop it and quit Cypher, then reopen to start syncing. Existing local sessions stay on this device and will not be uploaded."
                    } else {
                        "Quit and reopen Cypher to start syncing. Existing local sessions stay on this device and will not be uploaded."
                    },
                )),
            )
            .when_some(self.sync.runtime_change_error.clone(), |card, error| {
                card.child(
                    div()
                        .mt(px(10.0))
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(theme.danger)
                        .child(error),
                )
            })
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        popover::btn_ghost(theme, "Later", "sync-restart-later")
                            .id("sync-restart-later")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.postpone_sync_restart(cx)
                            })),
                    )
                    .child(
                        popover::btn_primary(theme, runtime_change_label)
                            .id("sync-restart-quit")
                            .when(self.sync.runtime_change_task.is_some(), |button| {
                                button.opacity(0.6)
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.quit_for_runtime_change(cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    /// Confirming sign-out.
    fn sync_card_sign_out_confirm(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        popover::dialog_card(theme)
            .child(popover::dialog_title(theme, "Sign out?"))
            .child(div().mt(px(6.0)).child(popover::dialog_body(
                theme,
                "Cypher will remove your credentials, stop syncing, and continue in local mode.",
            )))
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        popover::btn_ghost(theme, "Cancel", "signout-cancel")
                            .id("signout-cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sync.flow = SyncFlow::Idle;
                                cx.notify();
                            })),
                    )
                    .child(
                        popover::btn_danger(theme, "Sign out")
                            .id("signout-confirm")
                            .on_click(cx.listener(|this, _, _, cx| this.confirm_sign_out(cx))),
                    ),
            )
            .into_any_element()
    }

    /// Floating layers owned by the shell: context menus, edit dialogs, and
    /// the local-to-synced account lifecycle.
    pub(super) fn render_overlays(
        &mut self,
        viewport: gpui::Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = Theme::of(cx).clone();
        let mut overlays: Vec<AnyElement> = Vec::new();

        if let Some(overlay) = self.render_chat_menu_overlay(&theme, cx) {
            overlays.push(overlay);
        }

        if let Some(overlay) = self.render_rename_chat_dialog(viewport, &theme, window, cx) {
            overlays.push(overlay);
        }

        overlays.extend(self.render_space_overlays(viewport, window, cx));
        overlays.extend(self.render_bot_overlays(viewport, window, cx));
        if let Some(overlay) = self.render_add_space_overlay(viewport, window, cx) {
            overlays.push(overlay);
        }

        if let Some(overlay) = self.render_delete_chat_dialog(viewport, &theme, cx) {
            overlays.push(overlay);
        }

        if let Some(overlay) = self.render_encrypt_dialog(viewport, &theme, cx) {
            overlays.push(overlay);
        }

        if let Some(overlay) = self.render_delete_worktree_dialog(viewport, &theme, cx) {
            overlays.push(overlay);
        }

        // Every layer but the Comment pill floats over the whole window,
        // where a native HTML preview would cover it.
        let mut covering = !overlays.is_empty();

        // The shared Comment pill/editor, painted above every clipped surface
        // (transcript, diff panes, terminal).
        self.comments.popup.update(cx, |popup, cx| {
            if let Some(ui) = popup.render(window, cx) {
                overlays.push(ui);
            }
        });

        // First-run onboarding wizard sits below the sync/org dialogs so that
        // triggering "Sign in & enable sync" from Step 1 never hides the
        // sign-in, organization picker, or local-to-synced switch cards.
        if self.showing_setup() {
            overlays.push(self.render_setup_overlay(cx));
            covering = true;
        }

        if let Some(sync) = self.render_sync_overlay(viewport, cx) {
            overlays.push(sync);
            covering = true;
        }

        if let Some(overlay) = self.render_about_overlay(viewport, cx) {
            overlays.push(overlay);
            covering = true;
        }

        if let Some(overlay) = self.render_whats_new_overlay(viewport, window, cx) {
            overlays.push(overlay);
            covering = true;
        }

        crate::files::web_view::set_suppressed(covering);
        overlays
    }

    /// A chat row's context menu: pin, rename, move, archive, delete.
    fn render_chat_menu_overlay(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (chat_id, position) = self.menus.chat.get().cloned()?;
        let chat_menu_closing = self.menus.chat.closing_since();
        let rename_id = chat_id.clone();
        let archive_id = chat_id.clone();
        let delete_id = chat_id.clone();
        let pin_id = chat_id.clone();
        let move_id = chat_id.clone();
        let (pinned, in_project, encryption) = {
            let state = self.state.read(cx);
            let chat = state.chats.iter().find(|c| c.id == chat_id);
            (
                chat.is_some_and(|c| c.pinned),
                chat.is_some_and(|c| c.space_id.is_some() && !c.is_child()),
                // A workspace's chats and a session's children follow
                // their workspace or parent; only a session of its own
                // converts by itself.
                chat.filter(|c| c.bot.is_none() && !c.is_child())
                    .and_then(|c| {
                        crate::encryption::menu_action(
                            c,
                            state.encryption.as_ref(),
                            state.local_device_id.as_deref(),
                        )
                    }),
            )
        };
        let encrypt_id = chat_id.clone();
        let menu = popover::popover_card(theme)
            .w(px(190.0))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.close_chat_menu(cx);
            }))
            .flex()
            .flex_col()
            .child(
                popover::menu_row(theme, false, format!("chat-menu-pin-{chat_id}"))
                    .id("chat-menu-pin")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_chat_pinned(pin_id.clone(), !pinned, cx)
                    }))
                    .child(icon(icons::PIN).size(px(16.0)).text_color(theme.text_muted))
                    .child(SharedString::from(if pinned { "Unpin" } else { "Pin" })),
            )
            .child(
                popover::menu_row(theme, false, format!("chat-menu-rename-{chat_id}"))
                    .id("chat-menu-rename")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_rename_chat(rename_id.clone(), cx)
                    }))
                    .child(icon(icons::PEN).size(px(16.0)).text_color(theme.text_muted))
                    .child(SharedString::from("Rename…")),
            )
            // Quick chats have no project to leave.
            .when(in_project, |menu| {
                menu.child(
                    popover::menu_row(theme, false, format!("chat-menu-move-{chat_id}"))
                        .id("chat-menu-move")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_move_sessions(spaces::MoveSource::Chat(move_id.clone()), cx)
                        }))
                        .child(
                            icon(icons::FOLDER)
                                .size(px(16.0))
                                .text_color(theme.text_muted),
                        )
                        .child(SharedString::from("Move to Project…")),
                )
            })
            .when_some(encryption, |menu, action| {
                menu.child(self.encrypt_menu_row(
                    "chat-menu-encrypt",
                    crate::encryption::EncryptTarget::Chat,
                    action,
                    encrypt_id.clone(),
                    theme,
                    cx,
                ))
            })
            .child(
                popover::menu_row(theme, false, format!("chat-menu-archive-{chat_id}"))
                    .id("chat-menu-archive")
                    .on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.archive_chat(archive_id.clone(), cx)
                        }),
                    )
                    .child(
                        icon(icons::ARCHIVE_MINIMALISTIC)
                            .size(px(16.0))
                            .text_color(theme.text_muted),
                    )
                    .child(SharedString::from("Archive")),
            )
            .child(popover::menu_separator())
            .child(
                popover::menu_row(theme, false, format!("chat-menu-delete-{chat_id}"))
                    .id("chat-menu-delete")
                    .text_color(theme.danger)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_chat_menu(cx);
                        this.dialogs.delete_chat = Some(delete_id.clone());
                        cx.notify();
                    }))
                    .child(
                        icon(icons::TRASH_BIN_MINIMALISTIC)
                            .size(px(16.0))
                            .text_color(theme.danger),
                    )
                    .child(SharedString::from("Delete…")),
            )
            .into_any_element();
        Some(popover::menu_at(
            "chat-context-menu",
            position,
            menu,
            chat_menu_closing,
        ))
    }

    /// A chat's or workspace's encryption entry: "Encrypt this …" opens the
    /// confirmation; a request still waiting for its host can be taken back.
    pub(super) fn encrypt_menu_row(
        &self,
        id: &'static str,
        target: crate::encryption::EncryptTarget,
        action: crate::encryption::MenuAction,
        chat_id: String,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        use crate::encryption::{EncryptTarget, MenuAction};
        let label = match (action, target) {
            (MenuAction::Encrypt, EncryptTarget::Chat) => "Encrypt this chat\u{2026}",
            (MenuAction::Encrypt, EncryptTarget::Workspace) => "Encrypt this workspace\u{2026}",
            (MenuAction::Cancel, _) => "Cancel encryption",
        };
        popover::menu_row(theme, false, format!("{id}-{chat_id}"))
            .id(id)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.close_chat_menu(cx);
                this.close_bot_menu(cx);
                match action {
                    MenuAction::Encrypt => this.dialogs.encrypt = Some((target, chat_id.clone())),
                    MenuAction::Cancel => this.mutate(
                        serde_json::json!({ "op": "cancelEncryptChat", "chatId": chat_id }),
                        cx,
                    ),
                }
                cx.notify();
            }))
            .child(
                icon(icons::LOCK)
                    .size(px(16.0))
                    .text_color(theme.text_muted),
            )
            .child(SharedString::from(label))
    }

    /// "Encrypt this chat?" / "Encrypt this workspace?": the one-time
    /// explanation, naming the devices that can't read encrypted chats.
    fn render_encrypt_dialog(
        &self,
        viewport: gpui::Size<Pixels>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (target, chat_id) = self.dialogs.encrypt.clone()?;
        let copy = {
            let state = self.state.read(cx);
            let host = state
                .chats
                .iter()
                .find(|c| c.id == chat_id)
                .and_then(|c| state.device_name(&c.device_id))
                .unwrap_or("Its host")
                .to_string();
            let named = state
                .encryption
                .as_ref()
                .map(|e| crate::encryption::with_registry_names(e, &state.devices));
            crate::encryption::encrypt_copy(target, &host, named.as_ref())
        };
        let card = popover::dialog_card(theme)
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    this.dialogs.encrypt = None;
                    cx.notify();
                }
            }))
            .child(popover::dialog_title(
                theme,
                crate::encryption::encrypt_title(target),
            ))
            .child(div().mt(px(6.0)).child(popover::dialog_body(theme, copy)))
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        popover::btn_ghost(theme, "Cancel", "encrypt-cancel")
                            .id("encrypt-cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dialogs.encrypt = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        popover::btn_primary(theme, crate::encryption::ENCRYPT_CONFIRM)
                            .id("encrypt-confirm")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dialogs.encrypt = None;
                                this.mutate(
                                    serde_json::json!({ "op": "encryptChat", "chatId": chat_id }),
                                    cx,
                                );
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element();
        Some(popover::modal("encrypt-dialog", viewport, card))
    }

    /// The rename-session dialog.
    fn render_rename_chat_dialog(
        &mut self,
        viewport: gpui::Size<Pixels>,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.dialogs.rename_chat.as_mut()?;
        if std::mem::take(&mut dialog.focus_pending) {
            window.focus(&dialog.input.focus_handle(cx), cx);
        }
        let input = dialog.input.clone();
        let card = popover::dialog_card(theme)
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    this.dialogs.rename_chat = None;
                    cx.notify();
                }
            }))
            .child(popover::dialog_title(theme, "Rename session"))
            .child(
                div()
                    .mt(px(12.0))
                    .child(popover::dialog_field(input.into_any_element())),
            )
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        popover::btn_ghost(theme, "Cancel", "rename-chat-cancel")
                            .id("rename-chat-cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dialogs.rename_chat = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        popover::btn_primary(theme, "Rename")
                            .id("rename-chat-save")
                            .on_click(cx.listener(|this, _, _, cx| this.submit_rename_chat(cx))),
                    ),
            )
            .into_any_element();
        Some(popover::modal("rename-chat-dialog", viewport, card))
    }

    /// Confirming a session delete.
    fn render_delete_chat_dialog(
        &self,
        viewport: gpui::Size<Pixels>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let chat_id = self.dialogs.delete_chat.clone()?;
        let title = transcript::single_line(
            &self
                .state
                .read(cx)
                .chats
                .iter()
                .find(|c| c.id == chat_id)
                .and_then(|c| c.title.clone())
                .unwrap_or_else(|| "New session".into()),
        );
        let card = popover::dialog_card(theme)
            .child(popover::dialog_title(theme, "Delete session?"))
            .child(div().mt(px(6.0)).child(popover::dialog_body(
                theme,
                format!("\u{201C}{title}\u{201D} will be permanently deleted. This can\u{2019}t be undone."),
            )))
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        popover::btn_ghost(theme, "Cancel", "delete-chat-cancel")
                            .id("delete-chat-cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dialogs.delete_chat = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        popover::btn_danger(theme, "Delete")
                            .id("delete-chat-confirm")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.delete_chat(chat_id.clone(), cx)
                            })),
                    ),
            )
            .into_any_element();
        Some(popover::modal("delete-chat-dialog", viewport, card))
    }

    /// Offering to delete a worktree no other session uses.
    fn render_delete_worktree_dialog(
        &self,
        viewport: gpui::Size<Pixels>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let orphan = self.dialogs.delete_worktree.clone()?;
        let label = orphan.label.clone();
        let card = popover::dialog_card(theme)
            .child(popover::dialog_title(theme, "Delete worktree too?"))
            .child(div().mt(px(6.0)).child(popover::dialog_body(
                theme,
                format!(
                    "No other sessions are using the \u{201C}{label}\u{201D} worktree. Delete it as well? This can\u{2019}t be undone."
                ),
            )))
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        popover::btn_ghost(theme, "Keep", "delete-worktree-keep")
                            .id("delete-worktree-keep")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dialogs.delete_worktree = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        popover::btn_danger(theme, "Delete")
                            .id("delete-worktree-confirm")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.delete_worktree(orphan.clone(), cx)
                            })),
                    ),
            )
            .into_any_element();
        Some(popover::modal("delete-worktree-dialog", viewport, card))
    }

    fn render_about_overlay(
        &mut self,
        viewport: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let about = self.updates.about.as_ref()?;
        let theme = Theme::of(cx).clone();
        let version = cypher_update::current_version();
        let install = install_kind_label(&self.updates.install);
        let checking = matches!(about.check, AboutCheck::Checking);
        let runtime_line = about_runtime_line(
            self.state.read(cx).pi_update.as_ref(),
            about.runtime_checking,
        );
        let status = match &about.check {
            AboutCheck::Idle => None,
            AboutCheck::Checking => Some("Checking for updates…".to_string()),
            AboutCheck::Current => Some(format!("Cypher {version} is up to date.")),
            AboutCheck::Available { latest } => Some(format!("Update available — v{latest}")),
            AboutCheck::Failed { message } => Some(message.to_string()),
        };
        let failed = matches!(about.check, AboutCheck::Failed { .. });
        let mut card = popover::dialog_card(&theme)
            .id("about-cypher-dialog")
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    this.updates.about = None;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.0))
                    .child(cypher_app_icon().size(px(72.0)).rounded(px(16.0)))
                    .child(popover::dialog_title(&theme, "Cypher"))
                    .child(popover::dialog_body(&theme, format!("Version {version}")))
                    .child(popover::dialog_body(&theme, install).text_color(theme.text_muted)),
            );
        if let Some(status) = status {
            card = card.child(div().mt(px(12.0)).w_full().child(
                popover::dialog_body(&theme, status).when(failed, |el| el.text_color(theme.danger)),
            ));
        }
        if let Some(line) = runtime_line {
            card = card.child(
                div()
                    .mt(px(4.0))
                    .w_full()
                    .child(popover::dialog_body(&theme, line).text_color(theme.text_muted)),
            );
        }
        card = card.child(
            div()
                .mt(px(16.0))
                .w_full()
                .flex()
                .flex_row()
                .justify_end()
                .gap(px(8.0))
                .child(
                    popover::btn_ghost(&theme, "OK", "about-cypher-ok")
                        .id("about-cypher-ok")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.updates.about = None;
                            cx.notify();
                        })),
                )
                .child(
                    popover::btn_primary(
                        &theme,
                        if checking {
                            "Checking…"
                        } else {
                            "Check for Updates"
                        },
                    )
                    .id("about-cypher-check")
                    .when(!checking, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.begin_update_check(cx)))
                    }),
                ),
        );
        Some(popover::modal(
            "about-cypher-dialog",
            viewport,
            card.into_any_element(),
        ))
    }

    /// Settings route: shows either live search results (when the sidebar
    /// search input is non-empty) or the active section outlet.
    pub(super) fn render_settings_main(
        &mut self,
        section: SettingsSection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let query = self.pages.search_input.read(cx).text().trim().to_string();
        let outlet = if query.is_empty() {
            self.settings_outlet(section, cx)
        } else {
            self.render_settings_search_results(&query, cx)
        };
        let card_bg = crate::appearance::chat_style::panel_background(
            crate::appearance::chat_style::settings(cx),
            Theme::of(cx),
            false,
        );
        // The same floating card the workspace tiles sit in. Stretched by
        // the row, not `h_full` — 100% plus the margins overflowed the
        // window by the bottom inset.
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .ml(px(self.workspace_left_inset()))
            .mt(px(PANEL_EDGE_INSET))
            .mb(px(PANEL_EDGE_INSET))
            .mr(px(PANEL_EDGE_INSET))
            .rounded(px(PANEL_CORNER_RADIUS))
            .bg(card_bg)
            .shadow_sm()
            .overflow_hidden()
            // Content clears the control cluster, which rides lower once
            // the sidebar collapses and it overlays this card.
            .pt(px(
                chrome_center_y(self.traffic_light_inset()) + 17.0 - PANEL_EDGE_INSET
            ))
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().child(outlet))
            .into_any_element()
    }

    fn render_settings_search_results(&self, query: &str, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let hits = crate::settings::nav_model::search_settings(query);
        let count = hits.len();
        let body: AnyElement = if hits.is_empty() {
            crate::settings::widgets::section_card(&theme)
                .p(px(24.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(format!(
                            "No settings match \u{201c}{query}\u{201d}."
                        ))),
                )
                .child(
                    crate::settings::widgets::ghost_action(&theme)
                        .id("settings-search-empty-clear")
                        .border_1()
                        .border_color(theme.border)
                        .text_color(theme.text)
                        .hover({
                            let hover_theme = theme.clone();
                            move |s| crate::settings::widgets::ghost_hover(&hover_theme, s)
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.clear_settings_search(cx);
                            cx.notify();
                        }))
                        .child(SharedString::from("Clear search")),
                )
                .into_any_element()
        } else {
            let rows = hits
                .into_iter()
                .enumerate()
                .map(|(index, entry)| {
                    let target = entry.target;
                    let glyph = settings_section_icon(target.section);
                    crate::settings::widgets::card_row(&theme, index == 0)
                        .id(SharedString::from(format!(
                            "settings-search-hit-{}",
                            entry.id
                        )))
                        .role(gpui::Role::Button)
                        .aria_label(entry.title)
                        .tab_index(0)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_settings_target(target, cx);
                        }))
                        .child(crate::settings::widgets::row_tile(&theme, glyph))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(crate::settings::widgets::row_title(&theme, entry.title))
                                .child(
                                    div()
                                        .mt(px(3.0))
                                        .truncate()
                                        .text_size(px(12.0))
                                        .text_color(theme.text_muted)
                                        .child(SharedString::from(entry.description)),
                                ),
                        )
                        .child(crate::settings::widgets::badge(&theme, entry.breadcrumb))
                        .into_any_element()
                })
                .collect::<Vec<_>>();
            crate::settings::widgets::section_card(&theme)
                .children(rows)
                .into_any_element()
        };

        div()
            .id("settings-search-results")
            .size_full()
            .overflow_y_scroll()
            .child(
                crate::settings::widgets::page_column()
                    .child(crate::settings::widgets::page_header(
                        &theme,
                        "Search settings",
                        Some(count),
                    ))
                    .child(crate::settings::widgets::page_subtitle(
                        &theme,
                        format!("Showing matches for \u{201c}{query}\u{201d}"),
                    ))
                    .child(body),
            )
            .into_any_element()
    }

    pub(super) fn resize_handle<T>(
        &self,
        id: impl Into<gpui::ElementId>,
        marker: impl Fn() -> T,
        reset: fn(&mut Shell, &mut Context<Shell>),
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div>
    where
        T: 'static,
    {
        div()
            .id(id)
            .w(px(5.0))
            .h_full()
            .flex_none()
            .cursor_col_resize()
            .on_drag(marker(), |_, _point: Point<gpui::Pixels>, _, cx| {
                cx.stop_propagation();
                cx.new(|_| DragGhost)
            })
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, _, cx| {
                    if event.click_count == 2 {
                        reset(this, cx);
                        this.schedule_save(cx);
                        cx.notify();
                    }
                }),
            )
    }

    pub(super) fn render_signed_out_restart(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let runtime_change_label = if self.sync.runtime_change_task.is_some() {
            "Stopping engine…"
        } else {
            "Retry local mode"
        };
        let card = div()
            .w(px(380.0))
            .px(px(32.0))
            .py(px(40.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface_card)
            .shadow_lg()
            .flex()
            .flex_col()
            .items_center()
            .text_center()
            .child(
                cypher_app_icon()
                    .w(px(36.0))
                    .h(px(36.0)),
            )
            .child(
                div()
                    .mt(px(24.0))
                    .text_size(px(18.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(SharedString::from("Signed out")),
            )
            .child(
                div()
                    .mt(px(6.0))
                    .mb(px(24.0))
                    .text_size(px(13.0))
                    .line_height(px(19.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(
                        "Cypher removed your credentials but could not finish closing the previous synced account. Retry before continuing in local mode.",
                    )),
            )
            .when_some(self.sync.runtime_change_error.clone(), |card, error| {
                card.child(
                    div()
                        .mb(px(16.0))
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(theme.danger)
                        .child(error),
                )
            })
            .child(
                popover::btn_primary(&theme, runtime_change_label)
                    .id("signed-out-quit")
                    .when(self.sync.runtime_change_task.is_some(), |button| {
                        button.opacity(0.6)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.start_local_runtime_transition(false, cx)
                    })),
            );

        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(theme.bg)
            .child(grid_backdrop(&theme))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(motion::fade_in("signed-out-restart", card)),
            )
            .into_any_element()
    }

    pub(super) fn render_gate_card(
        &mut self,
        phase: &GatePhase,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let content: AnyElement = match phase {
            // Backend unreachable: quiet centered copy (zeron Gate `Failed`),
            // plus a Retry affordance (the native engine doesn't self-redial).
            GatePhase::Failed(error) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(Theme::SPACE_MD))
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(error.clone())),
                )
                .child(
                    div()
                        .id("retry-engine")
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(theme.border)
                        .text_size(px(13.0))
                        .text_color(theme.text)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.glass_hover()))
                        .on_click(cx.listener(|this, _, _, cx| this.retry_engine(cx)))
                        .child(SharedString::from("Retry")),
                )
                .into_any_element(),
            // Login card (zeron App.tsx Gate): centered card on the grid —
            // logo, "Log in to Cypher", copy, full-width white Log in button.
            _ => div()
                .w(px(360.0))
                .px(px(32.0))
                .py(px(40.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(theme.border)
                .bg(theme.surface_card)
                .shadow_lg()
                .flex()
                .flex_col()
                .items_center()
                .text_center()
                .child(
                    cypher_app_icon()
                        .w(px(36.0))
                        .h(px(36.0)),
                )
                .child(
                    div()
                        .mt(px(24.0))
                        .text_size(px(18.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child(SharedString::from("Log in to Cypher")),
                )
                .child(
                    div()
                        .mt(px(6.0))
                        .mb(px(24.0))
                        .text_size(px(13.0))
                        .line_height(px(19.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(
                            "This opens your browser to finish logging in — you'll come right back.",
                        )),
                )
                .child(
                    div()
                        .id("sign-in")
                        .w_full()
                        .h(px(36.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.0))
                        .bg(theme.text)
                        .text_size(px(14.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.on_solid)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .on_click(cx.listener(|this, _, _, cx| this.start_sign_in(cx)))
                        .child(SharedString::from("Log in")),
                )
                .into_any_element(),
        };
        div()
            .size_full()
            .relative()
            .bg(theme.bg)
            .child(grid_backdrop(&theme))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    // Keyed per phase (zeron App.tsx `<div key={phase}
                    // className="animate-in">`): every gate swap replays the
                    // 0.5s entrance instead of mutating one animated element.
                    .child(motion::fade_in(
                        match phase {
                            GatePhase::SignIn => "gate-card-signin",
                            _ => "gate-card-failed",
                        },
                        div().child(content),
                    )),
            )
            .into_any_element()
    }

    /// Organization onboarding used by the synced gate and, for a local
    /// runtime, only after the user explicitly starts the sync opt-in.
    pub(super) fn render_org_gate(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_org_ui(cx);
        let theme = Theme::of(cx).clone();
        let local_setup = self.state.read(cx).workspace_scope == Some(WorkspaceScope::Local);
        let Some(org) = self.sync.org.as_ref() else {
            return Empty.into_any_element();
        };
        let submitting = org.submitting;
        let error = org.error.clone();
        let orgs = org.orgs.clone();

        let email: Option<SharedString> = self
            .state
            .read(cx)
            .auth_user()
            .map(|u| u.email.clone().into());

        let memberships: AnyElement =
            match &orgs {
                Loadable::Idle | Loadable::Loading => div()
                    .mt(px(24.0))
                    .child(popover::skeleton_rows(
                        "org-skeleton",
                        &theme,
                        2,
                        self.pulse_ticker.entity_id(),
                        cx,
                    ))
                    .into_any_element(),
                Loadable::Error(message) => div()
                    .mt(px(24.0))
                    .child(
                        popover::error_row(&theme, message).child(
                            div()
                                .id("orgs-retry")
                                .px(px(Theme::SPACE_SM))
                                .py(px(3.0))
                                .rounded(px(Theme::CONTROL_RADIUS))
                                .border_1()
                                .border_color(theme.border)
                                .text_color(theme.text)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.glass_hover()))
                                .on_click(cx.listener(|this, _, _, cx| this.load_orgs(cx)))
                                .child(SharedString::from("Retry")),
                        ),
                    )
                    .into_any_element(),
                Loadable::Ready(rows) if rows.is_empty() => Empty.into_any_element(),
                Loadable::Ready(rows) => div()
                    .mt(px(24.0))
                    .flex()
                    .flex_col()
                    .child(div().flex().flex_col().gap(px(4.0)).children(
                        rows.iter().enumerate().map(|(ix, row)| {
                            let org_id = row.organization_id.clone();
                            div()
                                .id(("org-row", ix))
                                .px(px(12.0))
                                .py(px(8.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.bg)
                                .text_size(px(13.0))
                                .text_color(theme.text)
                                .when(submitting, |el| el.opacity(0.5))
                                .cursor_pointer()
                                .hover(|s| s.bg(crate::kit::theme::wash(0.11)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.select_org(org_id.clone(), cx);
                                }))
                                .child(SharedString::from(row.name.clone()))
                        }),
                    ))
                    .into_any_element(),
            };

        let choosing = matches!(&orgs, Loadable::Ready(rows) if !rows.is_empty());
        let title = if choosing {
            "Choose an organization"
        } else {
            "Setting up sync"
        };
        let blurb: SharedString = match (choosing, email) {
            (true, Some(email)) => {
                format!("Choose where to continue. Signed in as {email}.").into()
            }
            (true, None) => "Choose where to continue.".into(),
            (false, Some(email)) => format!("Preparing your synced account for {email}.").into(),
            (false, None) => "Preparing your synced account.".into(),
        };
        let card = div()
            .w(px(400.0))
            .px(px(32.0))
            .py(px(36.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface_card)
            .shadow_lg()
            .flex()
            .flex_col()
            .child(cypher_app_icon().w(px(28.0)).h(px(28.0)))
            .child(
                div()
                    .mt(px(20.0))
                    .text_size(px(18.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .mt(px(6.0))
                    .text_size(px(13.0))
                    .line_height(px(19.0))
                    .text_color(theme.text_muted)
                    .child(blurb),
            )
            .child(memberships)
            .when_some(error, |el, message| {
                el.child(
                    div()
                        .mt(px(16.0))
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(theme.danger_muted.opacity(0.9)) // red-300
                        .child(message),
                )
            })
            .child(
                div().mt(px(24.0)).flex().flex_row().child(
                    div()
                        .id("org-signout")
                        .text_size(px(12.0))
                        .text_color(theme.text_muted.opacity(0.6))
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme.text))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_auth_setup(cx)))
                        .child(SharedString::from(if local_setup {
                            "Cancel sync setup"
                        } else {
                            "Use a different account"
                        })),
                ),
            );

        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(theme.bg)
            .child(grid_backdrop(&theme))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(motion::fade_in("org-gate-card", card)),
            )
            .into_any_element()
    }
}

/// The sidebar avatar (falls back to the initial-letter circle).
fn user_avatar(
    initial: SharedString,
    avatar_url: Option<SharedString>,
    size: f32,
    theme: &Theme,
) -> AnyElement {
    // Avatar: the GitHub/WorkOS profile picture when one is on the
    // account, else (and on any load failure) the white circle with the
    // initial in near-black (zeron user-menu.tsx).
    let fallback_avatar = {
        let initial = initial.clone();
        let theme = theme.clone();
        move || {
            div()
                .size(px(size))
                .flex_none()
                .rounded_full()
                .bg(theme.text)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(size * 0.46))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.bg)
                .child(initial.clone())
                .into_any_element()
        }
    };
    // Final UI-side guard: only a bounded HTTPS URL may reach gpui's
    // `img` — anything else renders the initial-letter avatar instead and
    // can never be interpreted as a local file.
    match safe_avatar_url(avatar_url) {
        Some(url) => {
            let loading = fallback_avatar.clone();
            gpui::img(url)
                .size(px(size))
                .flex_none()
                .rounded_full()
                .object_fit(gpui::ObjectFit::Cover)
                .with_loading(loading)
                .with_fallback(fallback_avatar)
                .into_any_element()
        }
        None => fallback_avatar(),
    }
}

/// The account menu's scope action row.
fn account_action_row(
    action: AccountMenuAction,
    theme: &Theme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    match action {
        AccountMenuAction::EnableSync => popover::menu_row(theme, false, "user-menu-enable-sync")
            .id("user-menu-enable-sync")
            .on_click(cx.listener(|this, _, _, cx| this.start_sign_in(cx)))
            .child(
                icon(icons::GLOBAL)
                    .size(px(16.0))
                    .text_color(theme.text_muted),
            )
            .child(SharedString::from("Enable sync"))
            .into_any_element(),
        AccountMenuAction::SyncInProgress => {
            popover::menu_row(theme, false, "user-menu-sync-progress")
                .id("user-menu-sync-progress")
                .opacity(0.6)
                .child(
                    icon(icons::GLOBAL)
                        .size(px(16.0))
                        .text_color(theme.text_muted),
                )
                .child(SharedString::from("Sync setup in progress"))
                .into_any_element()
        }
        AccountMenuAction::RestartPending => {
            popover::menu_row(theme, false, "user-menu-sync-restart")
                .id("user-menu-sync-restart")
                .on_click(cx.listener(|this, _, _, cx| this.reopen_sync_notice(cx)))
                .child(
                    icon(icons::RESTART)
                        .size(px(16.0))
                        .text_color(theme.text_muted),
                )
                .child(SharedString::from("Finish sync setup"))
                .into_any_element()
        }
        AccountMenuAction::SignOut => popover::menu_row(theme, false, "user-menu-signout")
            .id("user-menu-signout")
            .on_click(cx.listener(|this, _, _, cx| this.request_sign_out(cx)))
            .child(
                icon(icons::LOGOUT_2)
                    .size(px(16.0))
                    .text_color(theme.text_muted),
            )
            .child(SharedString::from("Sign out"))
            .into_any_element(),
    }
}
