//! Routes, settings sections and back/forward route history.

use super::*;

impl Shell {
    /// Close the user menu through the exit animation (no-op when closed).
    pub(super) fn close_user_menu(&mut self, cx: &mut Context<Self>) {
        if self.menus.user.begin_close() {
            popover::reap_popup(cx, |shell: &mut Self| &mut shell.menus.user);
            cx.notify();
        }
    }

    /// Close the session-row context menu through the exit animation.
    pub(super) fn close_chat_menu(&mut self, cx: &mut Context<Self>) {
        if self.menus.chat.begin_close() {
            popover::reap_popup(cx, |shell: &mut Self| &mut shell.menus.chat);
            cx.notify();
        }
    }

    pub(super) fn dismiss_comment_popup(&mut self, cx: &mut Context<Self>) {
        self.comments
            .popup
            .update(cx, |popup, cx| popup.dismiss_and_clear(cx));
    }

    pub(super) fn showing_setup(&self) -> bool {
        crate::settings::setup::setup_should_show(
            self.settings.pi_runtime_setup_version >= 1,
            self.dev.setup,
            self.pages.setup_dismissed,
        )
    }

    fn ensure_setup_page(&mut self, cx: &mut Context<Self>) {
        if self.pages.setup.is_some() {
            return;
        }
        let state = self.state.clone();
        let page = cx.new(|cx| SetupPage::new(state, cx));
        self.pages.setup_sub =
            Some(
                cx.subscribe(&page, |this, _, event: &SetupEvent, cx| match event {
                    SetupEvent::Continue => {
                        this.complete_setup(cx);
                    }
                    SetupEvent::ConfigureProviders => {
                        this.complete_setup(cx);
                        this.open_providers(ProviderIntent::List, cx);
                    }
                    SetupEvent::StartSyncSignIn => {
                        this.start_sign_in(cx);
                    }
                    SetupEvent::StepChanged => {
                        cx.notify();
                    }
                    SetupEvent::Finish { space_id, bot } => {
                        this.complete_setup(cx);
                        if let Some(bot) = bot.clone() {
                            this.show_new_bot(bot, cx);
                        } else if let Some(space_id) = space_id.clone() {
                            this.land_in_space(space_id, cx);
                        }
                    }
                }),
            );
        self.pages.setup = Some(page);
    }

    fn complete_setup(&mut self, cx: &mut Context<Self>) {
        self.skip_whats_new_for_new_install();
        self.settings.setup_completed = true;
        self.settings.pi_runtime_setup_version = 1;
        self.pages.setup_dismissed = true;
        self.pages.setup = None;
        self.pages.setup_sub = None;
        self.schedule_save(cx);
        cx.notify();
    }

    pub(super) fn render_setup_overlay(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_setup_page(cx);
        let theme = Theme::of(cx).clone();
        let step_label = self
            .pages
            .setup
            .as_ref()
            .map(|page| page.read(cx).step().header_label())
            .unwrap_or_default();
        let inner = match &self.pages.setup {
            Some(page) => page.clone().into_any_element(),
            None => Empty.into_any_element(),
        };
        let fullscreen = self.titlebar.fullscreen.unwrap_or(false);
        let left_inset: f32 = if cfg!(target_os = "macos") && !fullscreen {
            84.0
        } else {
            16.0
        };
        let right_inset = titlebar_right_padding(cfg!(target_os = "windows"), 16.0);
        let side_inset = left_inset.max(right_inset);
        let titlebar = self.titlebar_drag_region(
            "setup-titlebar",
            div()
                .flex_none()
                .w_full()
                .h(px(42.0))
                .px(px(side_inset))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.text_muted.opacity(0.75))
                        .child(SharedString::from(step_label)),
                ),
            cx,
        );
        div()
            .id("setup-overlay")
            .absolute()
            .inset_0()
            .size_full()
            .occlude()
            .bg(theme.bg)
            .child(grid_backdrop(&theme))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(titlebar)
                    .child(
                        div()
                            .id("setup-overlay-body")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(inner),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn open_providers(&mut self, intent: ProviderIntent, cx: &mut Context<Self>) {
        if self.is_project_window() {
            let target = self.pages.target.read(cx).id().map(str::to_string);
            self.forward_to_main(cx, move |main, cx| {
                main.aim_settings_target(target, cx);
                main.open_providers(intent, cx);
            });
            return;
        }
        self.open_settings(SettingsSection::Providers, cx);
        let state = self.state.clone();
        let target = self.pages.target.clone();
        self.pages.providers = Some(cx.new(|cx| ProvidersPage::new(state, target, intent, cx)));
    }

    /// Settings → Memory on `scope`'s store (`/memory` in a session).
    pub(super) fn open_memory_settings(
        &mut self,
        scope: cypher_proto::MemoryScope,
        cx: &mut Context<Self>,
    ) {
        if self.is_project_window() {
            self.forward_to_main(cx, move |main, cx| main.open_memory_settings(scope, cx));
            return;
        }
        self.open_settings(SettingsSection::Memory, cx);
        match &self.pages.memory {
            Some(page) => page.update(cx, |page, cx| page.open(scope, cx)),
            None => {
                let state = self.state.clone();
                self.pages.memory =
                    Some(cx.new(|cx| {
                        crate::settings::memory::MemorySettingsPage::new(state, scope, cx)
                    }));
            }
        }
    }

    pub(super) fn clear_settings_search(&mut self, cx: &mut Context<Self>) {
        if !self.pages.search_input.read(cx).text().is_empty() {
            self.pages
                .search_input
                .update(cx, |input, cx| input.set_text("", cx));
        }
    }

    pub(super) fn open_settings_target(&mut self, target: SettingsTarget, cx: &mut Context<Self>) {
        if self.is_project_window() {
            let device = self.pages.target.read(cx).id().map(str::to_string);
            self.forward_to_main(cx, move |main, cx| {
                main.aim_settings_target(device, cx);
                main.open_settings_target(target, cx);
            });
            return;
        }
        self.clear_settings_search(cx);
        self.pages.pending_behavior_card = target.behavior_card;
        self.pages.pending_workflows_tab = target.workflows_tab;
        self.pages.pending_integrations_tab = target.integrations_tab;
        self.open_settings(target.section, cx);
    }

    pub(super) fn open_settings(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        // Settings are app-wide: a project window opens them in the main
        // window, carrying over the device its composer aimed them at.
        if self.is_project_window() {
            let target = self.pages.target.read(cx).id().map(str::to_string);
            self.forward_to_main(cx, move |main, cx| {
                main.aim_settings_target(target, cx);
                main.open_settings(section, cx);
            });
            return;
        }
        self.clear_settings_search(cx);
        if let Some(page) = &self.pages.providers {
            page.update(cx, |page, cx| page.dismiss(cx));
        }
        if section == SettingsSection::Providers {
            self.pages.providers = None;
        }
        // Persisted chat preferences live in the global, not in this editor.
        // Re-enter without a stale font popup or an unfinished HEX draft.
        if section == SettingsSection::Appearance {
            self.pages.appearance = None;
        }
        // Recreate host-scoped pages on each visit so freshly installed CLIs,
        // updated profiles, sandbox status, or `gh auth login` changes appear
        // without restarting.
        if section == SettingsSection::Behavior {
            self.pages.behavior = None;
        }
        if section == SettingsSection::Workflows {
            self.pages.workflows = None;
            self.pages.workflows_sub = None;
        }
        if section == SettingsSection::Integrations {
            self.pages.integrations = None;
        }
        if section == SettingsSection::Permissions {
            self.pages.permissions = None;
        }
        // Re-read live TCC permissions, blocklist, and active lock status on
        // every visit.
        if section == SettingsSection::ComputerUse {
            self.pages.computer_use = None;
        }
        self.dismiss_comment_popup(cx);
        self.route = Route::Settings(section);
        self.nav.push(NavEntry::Settings(section));
        self.close_user_menu(cx);
        self.close_chat_menu(cx);
        cx.notify();
    }

    /// Point the settings device selector at `device` (a forwarded request
    /// from a project window). `None` keeps the current pick.
    fn aim_settings_target(&mut self, device: Option<String>, cx: &mut Context<Self>) {
        if device.is_some() {
            let result = self
                .pages
                .target
                .update(cx, |target, cx| target.select(device, cx));
            if let Err(error) = result {
                tracing::debug!(%error, "settings target unchanged");
            }
        }
    }

    pub(super) fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.clear_settings_search(cx);
        if let Some(page) = &self.pages.providers {
            page.update(cx, |page, cx| page.dismiss(cx));
        }
        self.route = Route::Chat;
        self.nav.push(NavEntry::Chat(self.focused_chat_key()));
        cx.notify();
    }

    // ---- back/forward (route history) ----

    /// The Botboard records no history of its own: it sits over the
    /// current entry, so Back from it lands in Projects mode on that entry.
    pub(super) fn navigate_back(&mut self, cx: &mut Context<Self>) {
        if self.botboard() && matches!(self.route, Route::Chat) {
            return self.set_window_mode(crate::prefs::WindowMode::Projects, cx);
        }
        if let Some(entry) = self.nav.back() {
            self.apply_nav(entry, cx);
        }
    }

    pub(super) fn navigate_forward(&mut self, cx: &mut Context<Self>) {
        if self.nav.can_forward() && matches!(self.route, Route::Chat) {
            self.set_window_mode(crate::prefs::WindowMode::Projects, cx);
        }
        if let Some(entry) = self.nav.forward() {
            self.apply_nav(entry, cx);
        }
    }

    /// Whether Back goes anywhere (the Botboard always has Projects
    /// behind it).
    pub(super) fn can_navigate_back(&self) -> bool {
        self.nav.can_back() || (self.botboard() && matches!(self.route, Route::Chat))
    }

    /// Land on a history entry WITHOUT recording a new one: the stack already
    /// points at `entry` (back/forward moved the index); the selection change
    /// this triggers dedups against `current()` in [`Self::on_state_changed`].
    fn apply_nav(&mut self, entry: NavEntry, cx: &mut Context<Self>) {
        if let Some(page) = &self.pages.providers {
            page.update(cx, |page, cx| page.dismiss(cx));
        }
        match entry {
            NavEntry::Chat(chat_id) => {
                self.route = Route::Chat;
                // Land on the entry's tab (reopening it if it was closed);
                // the follow push then dedups against `current()`. Leaving
                // Settings for a Botboard comes back to the board.
                if !self.botboard() {
                    self.open_nav_target(chat_id, cx);
                }
            }
            NavEntry::Settings(section) => {
                self.dismiss_comment_popup(cx);
                self.route = Route::Settings(section);
            }
        }
        self.close_user_menu(cx);
        self.close_chat_menu(cx);
        cx.notify();
    }

    /// Lazily create the entity for a settings section and return it renderable.
    pub(super) fn settings_outlet(
        &mut self,
        section: SettingsSection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match section {
            SettingsSection::Providers => {
                if self.pages.providers.is_none() {
                    let state = self.state.clone();
                    let target = self.pages.target.clone();
                    self.pages.providers = Some(
                        cx.new(|cx| ProvidersPage::new(state, target, ProviderIntent::List, cx)),
                    );
                }
                self.pages
                    .providers
                    .as_ref()
                    .unwrap()
                    .clone()
                    .into_any_element()
            }
            SettingsSection::Permissions => {
                if self.pages.permissions.is_none() {
                    let state = self.state.clone();
                    let target = self.pages.target.clone();
                    self.pages.permissions = Some(cx.new(|cx| {
                        crate::settings::permissions::PermissionsPage::new(state, target, cx)
                    }));
                }
                match &self.pages.permissions {
                    Some(page) => page.clone().into_any_element(),
                    None => Empty.into_any_element(),
                }
            }
            SettingsSection::ComputerUse => {
                if self.pages.computer_use.is_none() {
                    let state = self.state.clone();
                    let target = self.pages.target.clone();
                    self.pages.computer_use = Some(cx.new(|cx| {
                        crate::settings::computer_use::ComputerUsePage::new(state, target, cx)
                    }));
                }
                match &self.pages.computer_use {
                    Some(page) => page.clone().into_any_element(),
                    None => Empty.into_any_element(),
                }
            }
            SettingsSection::Behavior => {
                if self.pages.behavior.is_none() {
                    let state = self.state.clone();
                    let target = self.pages.target.clone();
                    self.pages.behavior = Some(cx.new(|cx| BehaviorPage::new(state, target, cx)));
                }
                if let (Some(page), Some(card)) = (
                    &self.pages.behavior,
                    self.pages.pending_behavior_card.take(),
                ) {
                    page.update(cx, |page, cx| page.expand(card, cx));
                }
                match &self.pages.behavior {
                    Some(page) => page.clone().into_any_element(),
                    None => Empty.into_any_element(),
                }
            }
            SettingsSection::Workflows => {
                let pending_tab = self.pages.pending_workflows_tab.take();
                if self.pages.workflows.is_none() {
                    let state = self.state.clone();
                    let shown = self.settings.shown_slash_commands.clone();
                    let target = self.pages.target.clone();
                    let initial = pending_tab.unwrap_or(WorkflowsTab::Commands);
                    let page = cx.new(|cx| WorkflowsPage::new(state, target, shown, initial, cx));
                    self.pages.workflows_sub = Some(cx.subscribe(
                        &page,
                        |this: &mut Shell, _, event: &CommandsEvent, cx| {
                            let CommandsEvent::Changed(shown) = event;
                            this.settings.shown_slash_commands = shown.clone();
                            crate::prefs::slash_commands::publish_shown(shown.clone(), cx);
                            this.schedule_save(cx);
                            cx.notify();
                        },
                    ));
                    self.pages.workflows = Some(page);
                } else if let (Some(page), Some(tab)) = (&self.pages.workflows, pending_tab) {
                    page.update(cx, |page, cx| page.set_tab(tab, cx));
                }
                match &self.pages.workflows {
                    Some(page) => page.clone().into_any_element(),
                    None => Empty.into_any_element(),
                }
            }
            SettingsSection::Integrations => {
                let pending_tab = self.pages.pending_integrations_tab.take();
                if self.pages.integrations.is_none() {
                    let state = self.state.clone();
                    let target = self.pages.target.clone();
                    let initial = pending_tab.unwrap_or(IntegrationsTab::Mcp);
                    self.pages.integrations =
                        Some(cx.new(|cx| IntegrationsPage::new(state, target, initial, cx)));
                } else if let (Some(page), Some(tab)) = (&self.pages.integrations, pending_tab) {
                    page.update(cx, |page, cx| page.set_tab(tab, cx));
                }
                match &self.pages.integrations {
                    Some(page) => page.clone().into_any_element(),
                    None => Empty.into_any_element(),
                }
            }
            SettingsSection::AccountDevices => {
                if self.pages.devices.is_none() {
                    let state = self.state.clone();
                    let page = cx.new(|cx| DevicesPage::new(state, cx));
                    self.pages.devices_sub = Some(cx.subscribe(
                        &page,
                        |this: &mut Shell, _, event: &DevicesEvent, cx| match event {
                            DevicesEvent::EnableSync => this.start_sign_in(cx),
                            DevicesEvent::ReopenSyncNotice => this.reopen_sync_notice(cx),
                            DevicesEvent::SignOut => this.request_sign_out(cx),
                        },
                    ));
                    self.pages.devices = Some(page);
                }
                let sync_action =
                    account_menu_action(self.state.read(cx).workspace_scope, self.sync.flow).map(
                        |action| match action {
                            AccountMenuAction::EnableSync => AccountSyncAction::EnableSync,
                            AccountMenuAction::SyncInProgress => AccountSyncAction::SyncInProgress,
                            AccountMenuAction::RestartPending => AccountSyncAction::FinishSyncSetup,
                            AccountMenuAction::SignOut => AccountSyncAction::SignOut,
                        },
                    );
                if let Some(page) = &self.pages.devices {
                    page.update(cx, |page, _| page.set_sync_action(sync_action));
                }
                match &self.pages.devices {
                    Some(page) => page.clone().into_any_element(),
                    None => Empty.into_any_element(),
                }
            }
            SettingsSection::Encryption => {
                let page = match &self.pages.encryption {
                    Some(page) => page.clone(),
                    None => {
                        let state = self.state.clone();
                        let page = cx
                            .new(|cx| crate::settings::encryption::EncryptionPage::new(state, cx));
                        self.pages.encryption = Some(page.clone());
                        page
                    }
                };
                page.into_any_element()
            }
            SettingsSection::Appearance => {
                if self.pages.appearance.is_none() {
                    self.pages.appearance = Some(cx.new(AppearancePage::new));
                }
                match &self.pages.appearance {
                    Some(page) => page.clone().into_any_element(),
                    None => Empty.into_any_element(),
                }
            }
            SettingsSection::Notifications => {
                if self.pages.notifications.is_none() {
                    let page = cx.new(|cx| {
                        NotificationsPage::new(
                            self.settings.sound_enabled,
                            self.settings.notifications_enabled,
                            self.settings.notifications_background_only,
                            self.settings.standing_routine_notifications,
                            self.settings.dock_badge_enabled,
                            cx,
                        )
                    });
                    // Persist the flags whenever the page flips one.
                    self.pages.notifications_sub = Some(cx.subscribe(
                        &page,
                        |this: &mut Shell, _, event: &NotificationsEvent, cx| {
                            let NotificationsEvent::Changed {
                                sound,
                                desktop,
                                background_only,
                                standing_routines,
                                dock_badge,
                            } = *event;
                            this.settings.sound_enabled = sound;
                            this.settings.notifications_enabled = desktop;
                            this.settings.notifications_background_only = background_only;
                            this.settings.standing_routine_notifications = standing_routines;
                            this.settings.dock_badge_enabled = dock_badge;
                            this.sync_dock_badge(cx);
                            this.schedule_save(cx);
                            cx.notify();
                        },
                    ));
                    self.pages.notifications = Some(page);
                }
                match &self.pages.notifications {
                    Some(page) => page.clone().into_any_element(),
                    None => Empty.into_any_element(),
                }
            }
            SettingsSection::Shortcuts => {
                if self.pages.shortcuts.is_none() {
                    let state = self.state.clone();
                    let keymap = self.settings.keymap.clone();
                    let page = cx.new(|cx| ShortcutsPage::new(state, keymap, cx));
                    // Persist + re-apply the keymap whenever the page changes it.
                    self.pages.shortcuts_sub = Some(cx.subscribe(
                        &page,
                        |this: &mut Shell, _, event: &ShortcutsEvent, cx| {
                            let ShortcutsEvent::Changed(keymap) = event;
                            this.settings.keymap = keymap.clone();
                            apply_keymap(cx, keymap);
                            this.schedule_save(cx);
                            cx.notify();
                        },
                    ));
                    self.pages.shortcuts = Some(page);
                }
                match &self.pages.shortcuts {
                    Some(page) => page.clone().into_any_element(),
                    None => Empty.into_any_element(),
                }
            }
            SettingsSection::Memory => {
                let page = match &self.pages.memory {
                    Some(page) => page.clone(),
                    None => {
                        let state = self.state.clone();
                        let page = cx.new(|cx| {
                            crate::settings::memory::MemorySettingsPage::new(
                                state,
                                cypher_proto::MemoryScope::You,
                                cx,
                            )
                        });
                        self.pages.memory = Some(page.clone());
                        page
                    }
                };
                page.into_any_element()
            }
            SettingsSection::Archived => {
                if self.pages.archived.is_none() {
                    let state = self.state.clone();
                    self.pages.archived = Some(cx.new(|cx| ArchivedPage::new(state, cx)));
                }
                match &self.pages.archived {
                    Some(page) => page.clone().into_any_element(),
                    None => Empty.into_any_element(),
                }
            }
        }
    }
}
