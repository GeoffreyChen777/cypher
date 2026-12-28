//! The boot splash.

use super::*;

impl Shell {
    /// Mirror [`AppState::attention_count`] onto the Dock icon (zero when the
    /// setting is off). Written only on change — this runs on every state
    /// notify.
    pub(super) fn sync_dock_badge(&mut self, cx: &mut Context<Self>) {
        // One Dock icon: the main window owns it (the count is app-wide).
        if self.is_project_window() {
            return;
        }
        let count = if self.settings.dock_badge_enabled {
            self.state.read(cx).attention_count(Utc::now())
        } else {
            0
        };
        if self.attention.dock_badge != Some(count) {
            self.attention.dock_badge = Some(count);
            tracing::debug!(count, "dock badge");
            crate::shell::notify::set_badge(count);
        }
    }

    pub(super) fn on_state_changed(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        self.sync_window_scope(cx);
        // App-wide flows (relaunch, runtime switches, capture knobs) are the
        // main window's; a project window only renders its project.
        let main_window = !self.is_project_window();
        if main_window && self.quit_for_relaunch(state, cx) {
            return;
        }
        self.follow_sync_lifecycle(state, main_window, cx);
        self.open_capture_dialogs(state, cx);
        self.dispatch_notifications(state, cx);
        self.sync_dock_badge(cx);
        self.restore_boot_space(state, cx);
        if main_window {
            self.persist_selected_space(state, cx);
        }
        // Boot landing: the most recent session once the first chats frame
        // syncs (manual selection wins).
        self.boot_select_chat(cx);
        // Deleted / archived sessions, and sessions whose project moved to
        // (or out of) this window's scope, leave the workspace.
        self.prune_tabs(cx);
        // The Botboard stays on a bot that exists.
        self.sync_board(cx);
        // The Needs you page's last decision landed: the panel shuts.
        self.close_needs_when_done(cx);
        self.advance_splash(state, cx);
    }

    /// A remotely applied update swapped this app's bundle; the relauncher
    /// is waiting for this process to exit. Quit through the normal path so
    /// the embedded engine flushes before the new bundle opens.
    /// Returns whether it quit.
    fn quit_for_relaunch(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) -> bool {
        if !self.updates.relaunch_quit_sent
            && state
                .read(cx)
                .update
                .as_ref()
                .is_some_and(|update| update.relaunch_pending)
        {
            self.updates.relaunch_quit_sent = true;
            tracing::info!(
                "update applied by the engine; quitting so the relauncher can open the new bundle"
            );
            cx.quit();
            return true;
        }
        false
    }

    /// Follow auth into the sync lifecycle: the next sync step, the in-place
    /// switch, and the move back to a local runtime after a synced sign-out.
    fn follow_sync_lifecycle(
        &mut self,
        state: &Entity<AppState>,
        main_window: bool,
        cx: &mut Context<Self>,
    ) {
        let next_sync_flow = {
            let state = state.read(cx);
            sync_flow_after_auth(self.sync.flow, state.workspace_scope, state.auth.as_ref())
        };
        if main_window && next_sync_flow != self.sync.flow {
            self.sync.flow = next_sync_flow;
            if matches!(
                self.sync.flow,
                SyncFlow::RestartPending { .. } | SyncFlow::SwitchOffer { .. }
            ) {
                self.sync.org = None;
            }
        }
        // The in-place local→synced switch: once the replacement runtime is
        // attached and Ready, kick the import (or finish) from here.
        if main_window {
            self.drive_sync_switch(cx);
        }
        let signed_out_synced = main_window && {
            let state = state.read(cx);
            state.workspace_scope == Some(WorkspaceScope::Synced)
                && matches!(state.auth, Some(AuthState::SignedOut))
        };
        // AuthStatus is shared by every viewport. Whichever viewport owns the
        // embedded runtime drains it; remote viewports request daemon shutdown
        // and all of them independently reattach to the new local runtime.
        if signed_out_synced && self.sync.runtime_change_task.is_none() {
            self.start_local_runtime_transition(false, cx);
        }
    }

    /// Capture knobs that open a dialog once its data has landed.
    fn open_capture_dialogs(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        // Capture knob: the add-space palette needs only the device registry.
        if self.dev.open_dialog.as_deref() == Some("add-space")
            && !state.read(cx).devices.is_empty()
        {
            self.dev.open_dialog = None;
            self.open_add_space(cx);
        }
        // Capture knob: pop the requested dialog once chats have landed.
        if let Some(which) = self.dev.open_dialog.clone()
            && let Some(first) = state.read(cx).chats.first().map(|c| c.id.clone())
        {
            self.dev.open_dialog = None;
            match which.as_str() {
                "rename" => self.open_rename_chat(first, cx),
                "delete" => {
                    self.dialogs.delete_chat = Some(first);
                }
                _ => {}
            }
        }
    }

    /// Unified Desktop chimes and banners (`shell::notifications`): one
    /// detector covers user-facing sessions, open workspace topics, hidden
    /// workspace asking threads, plan-started workers, Needs-you records
    /// (`BotWork` proposed, `BotApproval`, `BotExchange`), and plan/routine
    /// outcomes, with baseline seeding on boot/hydration so startup never
    /// floods.
    fn dispatch_notifications(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        let now = Utc::now();
        let settings = self.notification_settings(cx);
        let notifications = {
            let state = state.read(cx);
            self.attention
                .notifications
                .observe(state, now, settings.standing_routines)
        };
        // Background-only banners: `active_window()` is app-level (any Cypher
        // window being key), so a ping for a *background chat* in a focused app
        // still stays a chime — you're already looking at Cypher; the sidebar
        // dot carries the rest.
        let app_focused = cx.active_window().is_some();
        for notice in notifications {
            let delivery =
                crate::shell::notifications::delivery_for(&notice, settings, app_focused);
            if let Some(sound) = delivery.sound {
                tracing::debug!(
                    chat_id = ?notice.chat_id,
                    event_kind = notice.event_kind.as_str(),
                    source_kind = notice.source_kind.as_str(),
                    ?sound,
                    "desktop notification sound requested"
                );
                crate::kit::sound::play(sound);
            }
            if let Some((title, body)) = delivery.banner {
                tracing::debug!(
                    chat_id = ?notice.chat_id,
                    event_kind = notice.event_kind.as_str(),
                    source_kind = notice.source_kind.as_str(),
                    "desktop notification banner requested"
                );
                crate::shell::notify::post(&title, &body);
            }
        }
    }

    /// Boot: restore the last selected space once the first spaces frame
    /// lands (a still-existing row wins over the auto-selected first one;
    /// the boot-auto-selected chat's own space wins over both — selecting a
    /// chat implies its space, which `select_chat` already applied).
    fn restore_boot_space(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        if !self.space_boot_applied && !state.read(cx).spaces.is_empty() {
            self.space_boot_applied = true;
            if state.read(cx).selected_chat.is_none() {
                // Restore the last selected project (unless the user opted
                // out of projects); a still-existing row wins over the
                // auto-selected first one. The sidebar never filters — the
                // canvas defaults are the only target.
                let exists = |id: &String| state.read(cx).space_row(id).is_some();
                let target = if !state.read(cx).no_project {
                    self.settings.last_space_id.clone().filter(&exists)
                } else {
                    None
                };
                if target.is_some() {
                    state.update(cx, |s, cx| s.select_space(target.clone(), cx));
                    // A boot canvas tile opened before the spaces frame
                    // copied main's then-empty pick: aim it too.
                    let canvases: Vec<Entity<AppState>> = self
                        .tiles
                        .slots
                        .values()
                        .filter(|slot| matches!(slot.tab, crate::workspace::TabKey::NewSession(_)))
                        .map(|slot| slot.state.clone())
                        .collect();
                    for canvas in canvases {
                        canvas.update(cx, |s, cx| s.select_space(target.clone(), cx));
                    }
                }
            }
        }
    }

    /// Persist the selected space (the new-tab fallback) — only when it
    /// resolves to a LIVE Space. A dangling id (space deleted elsewhere)
    /// must never overwrite the remembered one, or the next boot would
    /// restore a dead project.
    fn persist_selected_space(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        let state = state.read(cx);
        let live = state.selected_space_if_live();
        if live.is_some() && live != self.settings.last_space_id {
            self.settings.last_space_id = live;
            self.schedule_save(cx);
        }
    }

    /// Fade the boot splash out once connected AND the ASCII decode animation
    /// has finished (or immediately under reduced motion). A failed connection
    /// drops the splash at once so the error gate shows without delay.
    pub(super) fn advance_splash(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        let connection = &state.read(cx).connection;
        match connection {
            ConnectionStatus::Ready => {
                if should_begin_splash_fade(
                    self.splash.phase,
                    connection,
                    self.splash.clock.finished(),
                    motion::reduced_motion(cx),
                ) {
                    self.splash.phase = SplashPhase::FadingOut;
                    self.splash.task = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(SPLASH_OUT.total() + Duration::from_millis(30))
                            .await;
                        this.update(cx, |shell, cx| {
                            shell.splash.phase = SplashPhase::Gone;
                            cx.notify();
                        })
                        .ok();
                    }));
                }
            }
            // Reveal the gate card immediately; the splash never returns mid-session.
            ConnectionStatus::Failed(_) => {
                self.splash.phase = SplashPhase::Gone;
                self.splash.task = None;
            }
            ConnectionStatus::Connecting => {}
        }
    }
}

/// Pure gate deciding whether a `SplashPhase::Visible` splash may begin its
/// exit fade. Requires both a Ready engine and either a finished decode or
/// reduced motion.
pub(super) fn should_begin_splash_fade(
    phase: SplashPhase,
    connection: &ConnectionStatus,
    decoded: bool,
    reduced_motion: bool,
) -> bool {
    phase == SplashPhase::Visible
        && matches!(connection, ConnectionStatus::Ready)
        && (decoded || reduced_motion)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splash_holds_until_decoded_and_ready_unless_reduced_motion() {
        assert!(!should_begin_splash_fade(
            SplashPhase::Visible,
            &ConnectionStatus::Connecting,
            false,
            false
        ));
        assert!(!should_begin_splash_fade(
            SplashPhase::Visible,
            &ConnectionStatus::Connecting,
            true,
            false
        ));
        assert!(!should_begin_splash_fade(
            SplashPhase::Visible,
            &ConnectionStatus::Ready,
            false,
            false
        ));
        assert!(should_begin_splash_fade(
            SplashPhase::Visible,
            &ConnectionStatus::Ready,
            true,
            false
        ));
        assert!(should_begin_splash_fade(
            SplashPhase::Visible,
            &ConnectionStatus::Ready,
            false,
            true
        ));
        assert!(!should_begin_splash_fade(
            SplashPhase::FadingOut,
            &ConnectionStatus::Ready,
            true,
            true
        ));
        assert!(!should_begin_splash_fade(
            SplashPhase::Gone,
            &ConnectionStatus::Ready,
            true,
            true
        ));
        assert!(!should_begin_splash_fade(
            SplashPhase::Visible,
            &ConnectionStatus::Failed("boom".into()),
            true,
            true
        ));
    }
}
