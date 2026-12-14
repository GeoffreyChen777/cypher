//! Slash commands.

use super::*;

use crate::slash_command::{CommandNames, KnownCommands};

/// Runtime commands a bot chat refuses (`cypher_engine::bots::REFUSED_COMMANDS`).
const BOT_REFUSED_COMMANDS: [&str; 3] = ["scripts", "orchestrate", "goal"];
/// The ones the workspace's own chat with its owner runs after all
/// (`cypher_engine::bots::OWNER_CHAT_COMMANDS`).
const OWNER_CHAT_COMMANDS: [&str; 1] = ["scripts"];

/// Whether a composer offers its own `/fast` (`Action::FastMode`): the main
/// composer of a native Claude chat, whose host switches Fast mode with
/// `SetChatFastMode`; a Pi chat's `/fast` is its plugin's command.
pub(crate) fn offers_native_fast_mode(main: bool, chat: Option<&cypher_proto::Chat>) -> bool {
    main && chat.is_some_and(cypher_proto::Chat::is_claude_native)
}

/// `SetChatFastMode`'s params (crates/rpc `SET_CHAT_FAST_MODE`), relayed to
/// the chat's host like `PiSessionModes`.
pub(crate) fn fast_mode_params(
    chat_id: &str,
    enabled: bool,
    target: Option<&str>,
) -> serde_json::Value {
    let mut params = serde_json::json!({ "chatId": chat_id, "enabled": enabled });
    if let (Some(target), Some(object)) = (target, params.as_object_mut()) {
        object.insert("targetDeviceId".into(), target.into());
    }
    params
}

/// `ListCommands`' params: the whole command table (docs/design/commands.md
/// §2.4; an older host ignores `table` and sends its harness's list), for
/// the chat the composer writes to when it has one, so the host greys what
/// that chat refuses and offers what only it allows (`/topic` in a
/// workspace's own chat, docs/design/workspace-segments.md §8.4).
pub(crate) fn list_commands_params(
    harness: HarnessId,
    target: Option<&str>,
    chat_id: Option<&str>,
) -> serde_json::Value {
    let mut params = serde_json::json!({ "harness": harness, "table": 1 });
    if let Some(object) = params.as_object_mut() {
        if let Some(target) = target {
            object.insert("targetDeviceId".into(), target.into());
        }
        if let Some(chat_id) = chat_id {
            object.insert("chatId".into(), chat_id.into());
        }
    }
    params
}

impl Composer {
    /// The chat this composer's `/` menu is asked for: the selected chat of
    /// the main composer (a side chat's listing names none).
    fn command_chat(&self, cx: &App) -> Option<String> {
        matches!(self.transport, ComposerTransport::Main)
            .then(|| self.state.read(cx).selected_chat.clone())
            .flatten()
    }

    /// [`offers_native_fast_mode`] for this composer.
    fn offers_fast_mode(&self, cx: &App) -> bool {
        offers_native_fast_mode(
            matches!(self.transport, ComposerTransport::Main),
            self.state.read(cx).selected_chat_row(),
        )
    }

    /// Switch the native chat's Fast mode to `enabled` on its host. The
    /// menu's badge shows the value at once and is read back from the host
    /// the next time the menu opens.
    fn set_native_fast_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let Some(chat) = self.state.read(cx).selected_chat.clone() else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let params = fast_mode_params(&chat, enabled, self.command_target(cx).as_deref());
        if let Some((Some(id), modes)) = &mut self.slash_modes
            && *id == chat
        {
            modes.fast = enabled;
        }
        cx.spawn(async move |_, _| {
            if let Err(err) = engine
                .client()
                .call(methods::SET_CHAT_FAST_MODE, params)
                .await
            {
                tracing::warn!(%err, "SetChatFastMode failed");
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn command_target(&self, cx: &App) -> Option<String> {
        if let ComposerTransport::SideChat(side) = &self.transport {
            return Some(side.target_device_id.clone());
        }
        let state = self.state.read(cx);
        state
            .selected_chat_row()
            .map(|chat| chat.device_id.clone())
            .or_else(|| {
                state
                    .selected_space_row()
                    .map(|space| space.device_id.clone())
            })
            .or_else(|| state.local_device_id.clone())
    }

    fn sync_slash_owner(&mut self, cx: &App) {
        // The host and the chat: another chat's list may grey other rows.
        let owner = self
            .command_target(cx)
            .map(|target| match self.command_chat(cx) {
                Some(chat) => format!("{target}/{chat}"),
                None => target,
            });
        if self.slash_owner == owner {
            return;
        }
        self.slash_owner = owner;
        self.slash_generation = self.slash_generation.wrapping_add(1);
        self.slash_cache.clear();
        self.slash_prefetch = None;
        self.slash_task = None;
        self.slash.request = self.slash.request.wrapping_add(1);
        self.slash.harness = None;
        self.slash.menu = Default::default();
        self.slash.loading = false;
        self.slash.error = None;
    }

    /// Warm [`Self::slash_cache`] without opening the popup, so the first `/`
    /// is not a cold `pi --mode rpc` spawn.
    pub(super) fn prefetch_slash_commands(&mut self, cx: &mut Context<Self>) {
        if !crate::prefs::slash_commands::any_shown_in_app(cx) {
            return;
        }
        self.sync_slash_owner(cx);
        let Some(harness) = self.pickers.read(cx).resolved(cx).harness else {
            return;
        };
        if self.slash_cache.contains_key(&harness) || self.slash_prefetch.is_some() {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let target = self.command_target(cx);
        let params =
            list_commands_params(harness, target.as_deref(), self.command_chat(cx).as_deref());
        let generation = self.slash_generation;
        self.slash_prefetch = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(methods::LIST_COMMANDS, params).await;
            this.update(cx, |composer, cx| {
                if composer.command_target(cx) != target || composer.slash_generation != generation
                {
                    return;
                }
                composer.slash_prefetch = None;
                if let Ok(value) = result
                    && let Ok(commands) = serde_json::from_value::<Vec<SlashCommand>>(value)
                {
                    if let Some(target) = &target {
                        KnownCommands::record(cx, target, harness, &commands);
                    }
                    composer.slash_cache.insert(harness, commands);
                    if composer.slash.token.is_some() {
                        composer.slash.loading = false;
                        composer.refilter_slash(cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// The host catalog this composer's sends are read with (which of them
    /// run as slash commands): its target device's, for the resolved harness.
    pub(super) fn known_commands(&self, cx: &App) -> Option<Arc<CommandNames>> {
        let harness = self.pickers.read(cx).resolved(cx).harness?;
        KnownCommands::of(cx, &self.command_target(cx)?, harness)
    }

    /// Whether this composer offers `/permissions`: a Pi, native Claude or
    /// Antigravity chat's own composer (a side chat runs with its parent's
    /// level). The policy is shared, so every runtime has levels
    /// (docs/design/commands.md §2.2, docs/design/antigravity.md §Q3).
    pub(super) fn offers_permissions(&self, harness: Option<HarnessId>) -> bool {
        matches!(self.transport, ComposerTransport::Main)
            && matches!(
                harness.unwrap_or(HarnessId::Pi),
                HarnessId::Pi | HarnessId::ClaudeCode | HarnessId::Antigravity
            )
    }

    /// The host's command list for `harness`, as cached.
    fn cached_commands(&self, harness: Option<HarnessId>) -> &[SlashCommand] {
        harness
            .and_then(|harness| self.slash_cache.get(&harness))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// The composer's own `/` actions this composer offers. A bot reads
    /// sessions, not files, and runs read-only: it gets neither.
    fn slash_actions(
        &self,
        harness: Option<HarnessId>,
        cx: &App,
    ) -> Vec<crate::composer::slash_menu::Action> {
        use crate::composer::slash_menu::Action;
        if self.in_bot_chat(cx) {
            return Vec::new();
        }
        // The command table has `/permissions`, `/memory` and `/fast` as
        // rows; only Attach files stays the composer's own.
        if crate::composer::slash_menu::is_table(self.cached_commands(harness)) {
            return vec![Action::Attach];
        }
        Action::ALL
            .into_iter()
            .filter(|action| match action {
                Action::Attach => true,
                Action::Permissions => self.offers_permissions(harness),
                Action::Memory => matches!(self.transport, ComposerTransport::Main),
                Action::FastMode => {
                    self.offers_fast_mode(cx)
                        && crate::prefs::slash_commands::shows_in_app(cx, "fast")
                }
            })
            .collect()
    }

    /// `/memory` typed in full: the store it opens — the session's project
    /// (or the project picked on the new-session canvas), else yours. Never
    /// sent to the agent; `None` for anything else, and in a side chat or a
    /// workspace's conversation (its memory is in Settings → Memory).
    pub(super) fn typed_memory(&self, text: &str, cx: &App) -> Option<cypher_proto::MemoryScope> {
        if text.trim() != "/memory"
            || !matches!(self.transport, ComposerTransport::Main)
            || self.in_bot_chat(cx)
        {
            return None;
        }
        Some(self.memory_scope(cx))
    }

    fn memory_scope(&self, cx: &App) -> cypher_proto::MemoryScope {
        let state = self.state.read(cx);
        let space = match state.selected_chat_row() {
            Some(chat) => chat.space_id.clone(),
            None => state.selected_space_row().map(|space| space.id.clone()),
        };
        match space {
            Some(space_id) => cypher_proto::MemoryScope::Project { space_id },
            None => cypher_proto::MemoryScope::You,
        }
    }

    /// Whether this composer writes into a workspace's own chat with its
    /// owner, not one of its hidden threads.
    fn in_owner_chat(&self, cx: &App) -> bool {
        matches!(self.transport, ComposerTransport::Main)
            && self
                .state
                .read(cx)
                .selected_chat_row()
                .and_then(|chat| chat.bot.as_ref())
                .is_some_and(|marker| marker.is_owner_chat())
    }

    /// Whether this composer writes into a bot's conversation.
    /// The project of the chat this composer sends to (the selected chat's,
    /// or the new-session canvas's pick): its custom commands are offered
    /// (docs/design/commands.md §5.3).
    pub(super) fn chat_space(&self, cx: &App) -> Option<String> {
        let state = self.state.read(cx);
        match state.selected_chat_row() {
            Some(chat) => chat.space_id.clone(),
            None => state.selected_space_row().map(|space| space.id.clone()),
        }
    }

    pub(super) fn in_bot_chat(&self, cx: &App) -> bool {
        matches!(self.transport, ComposerTransport::Main)
            && self
                .state
                .read(cx)
                .selected_chat_row()
                .and_then(|chat| chat.bot.as_ref())
                .is_some_and(|marker| marker.is_bot_thread())
    }

    /// `/permissions <level>` typed in full: apply it here, never send it.
    /// `Some(false)` names no level.
    pub(super) fn typed_permission(&self, text: &str, cx: &App) -> Option<Option<SandboxLevel>> {
        use crate::composer::slash_menu::{PERMISSIONS, permission_for};
        let rest = text.trim().strip_prefix('/')?.strip_prefix(PERMISSIONS)?;
        if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
            return None;
        }
        let harness = self.pickers.read(cx).resolved(cx).harness;
        if !self.offers_permissions(harness) {
            return None;
        }
        Some(permission_for(rest))
    }

    /// The `/` token under the cursor, and the command whose choices it picks
    /// from: the command list while a name is typed, a command's choices
    /// once a command that has them is followed by a space. The command list
    /// always offers the composer's own actions (Attach files), so `/` opens
    /// it even with no command turned on in Settings.
    fn slash_target(
        &self,
        text: &str,
        cursor: usize,
        harness: Option<HarnessId>,
        cx: &App,
    ) -> (Option<MentionToken>, Option<String>) {
        if let Some(token) = slash_token(text, cursor) {
            return (Some(token), None);
        }
        let Some(choice) = crate::composer::slash_menu::choice_token(text, cursor) else {
            return (None, None);
        };
        // The composer's own `/permissions` needs no agent command list.
        if choice.command == crate::composer::slash_menu::PERMISSIONS {
            if !self.offers_permissions(harness) {
                return (None, None);
            }
            return (
                Some(MentionToken {
                    range: choice.range,
                    query: choice.query,
                }),
                Some(choice.command),
            );
        }
        let commands = self.cached_commands(harness);
        let table = crate::composer::slash_menu::is_table(commands);
        // Offered, and runnable here (a greyed row has no choices to pick).
        let offered = commands
            .iter()
            .any(|c| c.name == choice.command && crate::composer::slash_menu::row_enabled(c));
        // A table host's rows open their choices when typed whether or not
        // they are turned on; an older host's only when shown.
        if !offered
            || crate::composer::slash_menu::choices(&choice.command, commands).is_empty()
            || (!table && !crate::prefs::slash_commands::shows_in_app(cx, &choice.command))
        {
            return (None, None);
        }
        (
            Some(MentionToken {
                range: choice.range,
                query: choice.query,
            }),
            Some(choice.command),
        )
    }

    /// Ask the chat's host what the Pi plugins' switches are, for the menu's
    /// badges. Only worth asking when a command they belong to is shown; a
    /// host too old to answer just leaves the badges off.
    fn fetch_slash_modes(&mut self, cx: &mut Context<Self>) {
        let pi = self
            .pickers
            .read(cx)
            .resolved(cx)
            .harness
            .unwrap_or(HarnessId::Pi)
            == HarnessId::Pi;
        let relevant = ["fast", "scripts", "orchestrate", "goal", "explain"]
            .iter()
            .any(|name| crate::prefs::slash_commands::shows_in_app(cx, name));
        // A native Claude chat's host answers with its Fast mode.
        let pi = pi || self.offers_fast_mode(cx);
        if !pi || !relevant || !matches!(self.transport, ComposerTransport::Main) {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let chat = self.state.read(cx).selected_chat.clone();
        let target = self.command_target(cx);
        self.slash_modes_request = self.slash_modes_request.wrapping_add(1);
        let request = self.slash_modes_request;
        self.slash_modes_task = Some(cx.spawn(async move |this, cx| {
            let mut params = serde_json::json!({ "chatId": chat });
            if let (Some(target), Some(object)) = (&target, params.as_object_mut()) {
                object.insert("targetDeviceId".into(), target.clone().into());
            }
            let result = engine
                .client()
                .call(methods::PI_SESSION_MODES, params)
                .await;
            this.update(cx, |composer, cx| {
                if composer.slash_modes_request != request {
                    return;
                }
                match result.map(serde_json::from_value::<PiSessionModes>) {
                    Ok(Ok(modes)) => composer.slash_modes = Some((chat, modes)),
                    Ok(Err(err)) => tracing::debug!(%err, "Pi session modes decode failed"),
                    Err(err) => tracing::debug!(%err, "Pi session modes unavailable"),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Track the `/` token on every edit: open/refresh the popup, fetch the
    /// harness's command list on first open, filter locally per keystroke.
    pub(super) fn update_slash(&mut self, text: &str, cursor: usize, cx: &mut Context<Self>) {
        self.sync_slash_owner(cx);
        let harness = self.pickers.read(cx).resolved(cx).harness;
        let (token, parent) = self.slash_target(text, cursor, harness, cx);
        let still_dismissed = token.as_ref().is_some_and(|token| {
            self.slash.dismissed.as_ref().is_some_and(|(range, value)| {
                token.range == *range && text.get(range.clone()) == Some(value.as_str())
            })
        });
        if still_dismissed {
            self.slash.token = None;
            self.sync_mention_controls(cx);
            return;
        }
        self.slash.dismissed = None;
        let harness_changed = self.slash.harness != harness;
        if token == self.slash.token && parent == self.slash.parent && !harness_changed {
            self.refilter_slash(cx);
            return;
        }
        let opened = self.slash.token.is_none() && token.is_some();
        self.slash.token = token.clone();
        self.slash.parent = parent;
        self.slash_scroll.set_offset(Point::default());
        self.slash.harness = harness;
        self.slash.error = None;
        if token.is_none() {
            self.slash.active = None;
            self.sync_mention_controls(cx);
            return;
        }
        if opened {
            self.fetch_slash_modes(cx);
        }
        // No resolved harness (catalog still loading): the actions only, no
        // fetch. Nor is the agent's list worth a fetch (a cold Pi spawn) when
        // none of its commands is turned on: the menu has only the actions.
        let Some(harness) = harness.filter(|_| crate::prefs::slash_commands::any_shown_in_app(cx))
        else {
            self.slash.loading = false;
            self.refilter_slash(cx);
            return;
        };
        let cached = self.slash_cache.contains_key(&harness);
        // A kept list serves the menu at once; each time the menu opens it is
        // asked for again in the background, so commands the owner made on
        // another device (docs/design/commands.md §5) show up.
        if cached && !opened {
            self.slash.loading = false;
            self.refilter_slash(cx);
            return;
        }
        if !cached && self.slash_prefetch.is_some() {
            self.slash.loading = true;
            self.refilter_slash(cx);
            return;
        }
        // First open for this harness (or a refresh of the kept list): one
        // ListCommands, targeted like file search (the chat/space host
        // device owns the agent binary).
        self.slash.request = self.slash.request.wrapping_add(1);
        self.slash.loading = !cached;
        self.refilter_slash(cx);
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.slash.loading = false;
            return;
        };
        let target = self.command_target(cx);
        let params =
            list_commands_params(harness, target.as_deref(), self.command_chat(cx).as_deref());
        let request = self.slash.request;
        self.slash_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(methods::LIST_COMMANDS, params).await;
            this.update(cx, |composer, cx| {
                if composer.slash.request != request || composer.command_target(cx) != target {
                    return;
                }
                composer.slash.loading = false;
                match result {
                    Ok(value) => match serde_json::from_value::<Vec<SlashCommand>>(value) {
                        Ok(commands) => {
                            if let Some(target) = &target {
                                KnownCommands::record(cx, target, harness, &commands);
                            }
                            composer.slash_cache.insert(harness, commands);
                        }
                        Err(err) => tracing::warn!(%err, "slash command decode failed"),
                    },
                    Err(err) => {
                        tracing::debug!(%err, "slash command discovery failed");
                        // A refresh that fails keeps the list it had.
                        if !composer.slash_cache.contains_key(&harness) {
                            composer.slash.error = Some(slash_error_message(&err));
                        }
                    }
                }
                composer.refilter_slash(cx);
            })
            .ok();
        }));
        cx.notify();
    }

    /// Re-rank the cached list for the current query (pure local filter).
    fn refilter_slash(&mut self, cx: &mut Context<Self>) {
        let query = self
            .slash
            .token
            .as_ref()
            .map(|t| t.query.clone())
            .unwrap_or_default();
        let commands = self.cached_commands(self.slash.harness);
        let menu = match &self.slash.parent {
            Some(parent) => crate::composer::slash_menu::choice_level(parent, commands, &query),
            None => {
                // A bot chat refuses the commands that would widen its
                // tools (the engine says so too), so they are not offered.
                let bot = self.in_bot_chat(cx);
                let owner_chat = self.in_owner_chat(cx);
                let shown = |name: &str| {
                    !(bot
                        && BOT_REFUSED_COMMANDS.contains(&name)
                        && !(owner_chat && OWNER_CHAT_COMMANDS.contains(&name)))
                        && crate::prefs::slash_commands::shows_in_app(cx, name)
                };
                let actions = self.slash_actions(self.slash.harness, cx);
                if crate::composer::slash_menu::is_table(commands) {
                    let space = self.chat_space(cx);
                    crate::composer::slash_menu::table_level(
                        &actions,
                        commands,
                        shown,
                        &query,
                        space.as_deref(),
                    )
                } else {
                    crate::composer::slash_menu::command_level(&actions, commands, shown, &query)
                }
            }
        };
        if self.slash.parent.is_some() && menu.selectable.is_empty() {
            // Typing an argument no choice starts with (a goal's text): the
            // menu gets out of the way until the word matches one again.
            self.slash.token = None;
            self.slash.parent = None;
            self.slash.menu = Default::default();
            self.slash.active = None;
        } else {
            self.slash.active = menu.preferred;
            self.slash.menu = menu;
        }
        self.sync_mention_controls(cx);
        cx.notify();
    }

    pub(super) fn move_slash(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.slash.active = crate::kit::popover::menu_step(
            self.slash.active,
            self.slash.menu.selectable.len(),
            delta,
        );
        // Keep the keyboard-highlighted row in view. Every menu row, group
        // headings included, is a direct child of the scroll container.
        if let Some(row) = self
            .slash
            .active
            .and_then(|active| self.slash.menu.selectable.get(active))
        {
            self.slash_scroll.scroll_to_item(*row);
        }
        self.sync_mention_controls(cx);
        cx.notify();
    }

    pub(super) fn dismiss_slash(&mut self, cx: &mut Context<Self>) {
        let dismissed = self.slash.token.as_ref().and_then(|token| {
            self.input
                .read(cx)
                .text()
                .get(token.range.clone())
                .map(|text| (token.range.clone(), text.to_string()))
        });
        self.reset_slash(dismissed, cx);
        cx.notify();
    }

    /// Type the highlighted row into the prompt. The input adds a space after
    /// it, so a command with choices opens them on the edit that follows
    /// ([`Self::update_slash`]), and a typed choice closes the menu.
    pub(super) fn accept_slash(&mut self, cx: &mut Context<Self>) {
        use crate::composer::slash_menu::Row;
        let Some(token) = self.slash.token.clone() else {
            return;
        };
        let Some(row) = self
            .slash
            .active
            .and_then(|active| self.slash.menu.selectable.get(active))
            .and_then(|&row| self.slash.menu.rows.get(row))
            .cloned()
        else {
            return;
        };
        // A `/permissions` choice sets the level here and types nothing:
        // the whole `/permissions …` goes.
        if let (Row::Choice(choice), Some(parent)) = (&row, self.slash.parent.as_deref())
            && parent == crate::composer::slash_menu::PERMISSIONS
        {
            if let Some(level) = crate::composer::slash_menu::permission_for(&choice.value) {
                self.input.update(cx, |input, cx| {
                    input.remove_plain_token(0..token.range.end, cx)
                });
                self.reset_slash(None, cx);
                self.pickers
                    .update(cx, |pickers, cx| pickers.pick_permission(level, cx));
                cx.notify();
            }
            return;
        }
        let replacement = match row {
            Row::Action(crate::composer::slash_menu::Action::Permissions) => {
                // Types `/permissions`; the space after it opens the choices.
                format!("/{}", crate::composer::slash_menu::PERMISSIONS)
            }
            Row::Action(crate::composer::slash_menu::Action::Memory) => {
                // Like Attach: opens, types nothing.
                self.input
                    .update(cx, |input, cx| input.remove_plain_token(token.range, cx));
                self.reset_slash(None, cx);
                let scope = self.memory_scope(cx);
                cx.emit(ComposerEvent::OpenMemory { scope });
                cx.notify();
                return;
            }
            Row::Action(crate::composer::slash_menu::Action::FastMode) => {
                // Switches at once, to the opposite of the host's reading
                // (on when it hasn't answered); types nothing.
                self.input
                    .update(cx, |input, cx| input.remove_plain_token(token.range, cx));
                self.reset_slash(None, cx);
                let chat = self.state.read(cx).selected_chat.clone();
                let on = self
                    .slash_modes
                    .as_ref()
                    .filter(|(id, _)| *id == chat)
                    .is_some_and(|(_, modes)| modes.fast);
                self.set_native_fast_mode(!on, cx);
                return;
            }
            Row::Action(crate::composer::slash_menu::Action::Attach) => {
                // The action types nothing: drop the `/…` that summoned it.
                self.input
                    .update(cx, |input, cx| input.remove_plain_token(token.range, cx));
                self.reset_slash(None, cx);
                self.open_file_picker(cx);
                cx.notify();
                return;
            }
            Row::Command(ix) => {
                let Some(command) = self.cached_commands(self.slash.harness).get(ix) else {
                    return;
                };
                // A greyed row says why on its line; choosing it sends nothing.
                if !crate::composer::slash_menu::row_enabled(command) {
                    return;
                }
                // The table's `/memory` row opens memory as the action does.
                if command.name == "memory" {
                    self.input
                        .update(cx, |input, cx| input.remove_plain_token(token.range, cx));
                    self.reset_slash(None, cx);
                    let scope = self.memory_scope(cx);
                    cx.emit(ComposerEvent::OpenMemory { scope });
                    cx.notify();
                    return;
                }
                format!("/{}", command.name)
            }
            Row::Choice(choice) => choice.value.clone(),
            Row::Header(_) => return,
        };
        self.input.update(cx, |input, cx| {
            input.replace_plain_token(token.range, &replacement, cx)
        });
        self.reset_slash(None, cx);
        cx.notify();
    }

    /// Tear down the slash completion (mirrors [`Self::reset_mention`]).
    pub(super) fn reset_slash(
        &mut self,
        dismissed: Option<(Range<usize>, String)>,
        cx: &mut Context<Self>,
    ) {
        let request = self.slash.request.wrapping_add(1);
        self.slash_task = None;
        self.slash = SlashState {
            request,
            dismissed,
            harness: self.slash.harness,
            ..SlashState::default()
        };
        self.sync_mention_controls(cx);
    }

    pub(super) fn render_slash_popup(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        use crate::composer::slash_menu::{self, Row};
        let token = self.slash.token.as_ref()?;
        let commands = self.cached_commands(self.slash.harness);
        // What the badges can say about the chat this prompt goes to. A Side
        // Chat's composer has no Pi session switches of its own here.
        let main = matches!(self.transport, ComposerTransport::Main);
        let (chat, context, running_subagents) = {
            let state = self.state.read(cx);
            let chat = state.selected_chat.clone();
            let session = chat
                .as_deref()
                .and_then(|id| state.session_for(id))
                .filter(|_| main);
            let running = session.map_or(0, |session| {
                session
                    .subagents
                    .iter()
                    .filter(|run| run.status == cypher_proto::SubagentRunStatus::Running)
                    .count()
            });
            (
                chat,
                session.and_then(|session| session.context_usage),
                running,
            )
        };
        let modes = self
            .slash_modes
            .as_ref()
            .filter(|(for_chat, _)| main && *for_chat == chat)
            .map(|(_, modes)| modes);
        let facts = slash_menu::Facts {
            modes,
            context,
            running_subagents,
            permission: main.then(|| self.pickers.read(cx).effective_sandbox(cx)),
        };
        let mut card = crate::kit::popover::popover_card(theme)
            .w(px(420.0))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.dismiss_slash(cx)));
        // The rows come first (the composer's actions are there even while
        // the agent's list loads or fails), then a line for that list.
        let status = self.slash_status_line(commands.is_empty(), theme, cx);
        if !self.slash.menu.rows.is_empty() {
            let parent = self.slash.parent.clone();
            let chevron_column = self.slash.menu.rows.iter().any(|row| match row {
                Row::Command(ix) => commands.get(*ix).is_some_and(|command| {
                    !slash_menu::choices(&command.name, commands).is_empty()
                }),
                Row::Action(action) => action.choices_command().is_some(),
                _ => false,
            });
            // A command's choices: which command, and what is in effect now.
            if let Some(parent) = &parent {
                card = card
                    .child(slash_choice_header(parent, &facts, theme))
                    .child(crate::kit::popover::menu_separator());
            }
            let mut rows: Vec<gpui::AnyElement> = Vec::with_capacity(self.slash.menu.rows.len());
            for (row_ix, row) in self.slash.menu.rows.iter().enumerate() {
                let position = self
                    .slash
                    .menu
                    .selectable
                    .iter()
                    .position(|&selectable| selectable == row_ix);
                let selected = position.is_some() && self.slash.active == position;
                let accept = position.map(|position| {
                    cx.listener(move |this, _, _, cx| {
                        this.slash.active = Some(position);
                        this.accept_slash(cx);
                    })
                });
                let line = div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.0));
                let row = match row {
                    Row::Header(title) => {
                        rows.push(
                            crate::kit::popover::menu_heading(theme, title).into_any_element(),
                        );
                        continue;
                    }
                    Row::Action(action) => {
                        slash_action_line(line, *action, &facts, chevron_column, theme)
                    }
                    Row::Command(ix) => {
                        let Some(command) = commands.get(*ix) else {
                            continue;
                        };
                        slash_command_line(line, command, commands, &facts, chevron_column, theme)
                    }
                    Row::Choice(choice) => {
                        slash_choice_line(line, choice, parent.as_deref(), &facts, theme)
                    }
                };
                rows.push(
                    crate::kit::popover::menu_row(
                        theme,
                        selected,
                        format!("slash-result-{row_ix}"),
                    )
                    .id(("slash-result", row_ix))
                    .when_some(accept, |el, accept| el.on_click(accept))
                    .child(row)
                    .into_any_element(),
                );
            }
            // The scroll container owns the height cap; every row (headings
            // included) is its direct child so `scroll_to_item` maps 1:1 to
            // `menu.rows` (the pickers' model-menu pattern). Without it the
            // list hard-clips at the card's max height and neither wheel nor
            // keys can scroll.
            card = card.child(
                div()
                    .id("slash-menu-scroll")
                    .max_h(px(320.0))
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(&self.slash_scroll)
                    .children(rows),
            );
        }
        card = card.children(status);
        let anchor = self
            .input
            .read(cx)
            .visible_point_for_index(token.range.start)?;
        Some(crate::kit::popover::anchored_menu_above_at(
            "slash-popup",
            anchor,
            card.into_any_element(),
            None,
        ))
    }
}

impl Composer {
    /// The line under the rows for the agent's list: loading, its error, or
    /// no matches.
    fn slash_status_line(
        &self,
        commands_empty: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if self.slash.loading && commands_empty {
            Some(
                crate::kit::popover::skeleton_rows("slash-loading", theme, 2, cx.entity_id(), cx)
                    .into_any_element(),
            )
        } else if let Some(error) = self.slash.error.clone() {
            Some(
                div()
                    .px(px(12.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(theme.danger_muted)
                    .child(error)
                    .into_any_element(),
            )
        } else if self.slash.menu.selectable.is_empty() {
            Some(
                div()
                    .px(px(12.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child("No matching commands")
                    .into_any_element(),
            )
        } else {
            None
        }
    }
}

/// The open choices' heading: the command, and what is in effect now.
fn slash_choice_header(
    parent: &str,
    facts: &crate::composer::slash_menu::Facts<'_>,
    theme: &Theme,
) -> gpui::Div {
    let summary = crate::composer::slash_menu::choice_summary(parent, facts);
    div()
        .px(px(8.0))
        .pt(px(4.0))
        .pb(px(2.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .text_size(px(12.0))
        .child(
            div()
                .flex_none()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.text)
                .child(SharedString::from(format!("/{parent}"))),
        )
        .children(summary.map(|summary| {
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_color(theme.text_muted)
                .child(SharedString::from(summary))
        }))
}

/// One of the composer's own actions: icon, label, description, and for
/// `/permissions` the level in effect and the chevron to its choices.
fn slash_action_line(
    line: gpui::Div,
    action: crate::composer::slash_menu::Action,
    facts: &crate::composer::slash_menu::Facts<'_>,
    chevron_column: bool,
    theme: &Theme,
) -> gpui::Div {
    let badge = crate::composer::slash_menu::action_badge(action, facts);
    let has_choices = action.choices_command().is_some();
    line.child(
        crate::kit::icons::icon(action.icon())
            .size(px(14.0))
            .text_color(theme.text_muted),
    )
    .child(
        div()
            .flex_none()
            .text_size(px(12.5))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(theme.text)
            .child(SharedString::from(action.label())),
    )
    .child(
        div()
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .truncate()
            .text_size(px(12.0))
            .text_color(theme.text_muted.opacity(0.65))
            .child(SharedString::from(action.description())),
    )
    .children(badge.map(|badge| slash_badge(theme, badge)))
    .when(chevron_column, |line| {
        line.child(
            div()
                .size(px(12.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(has_choices, |slot| {
                    slot.child(
                        crate::kit::icons::icon(crate::kit::icons::ALT_ARROW_RIGHT)
                            .size(px(12.0))
                            .text_color(theme.text_muted.opacity(0.7)),
                    )
                }),
        )
    })
}

/// One agent command: icon, `/name`, description (with its input hint), the
/// badge, and the chevron when it has choices. A row the chat's runtime
/// can't run is greyed, its reason in place of the description.
fn slash_command_line(
    line: gpui::Div,
    command: &SlashCommand,
    commands: &[SlashCommand],
    facts: &crate::composer::slash_menu::Facts<'_>,
    chevron_column: bool,
    theme: &Theme,
) -> gpui::Div {
    use crate::composer::slash_menu;
    let enabled = slash_menu::row_enabled(command);
    let description = slash_menu::row_detail(command);
    let badge = slash_menu::command_badge(&command.name, facts).filter(|_| enabled);
    let has_choices = enabled && !slash_menu::choices(&command.name, commands).is_empty();
    let title = if enabled {
        theme.text
    } else {
        theme.text_muted.opacity(0.6)
    };
    line.child(
        crate::kit::icons::icon(slash_menu::command_icon(command))
            .size(px(14.0))
            .text_color(if enabled {
                theme.text_muted
            } else {
                theme.text_muted.opacity(0.5)
            }),
    )
    .child(
        div()
            .flex_none()
            .text_size(px(12.5))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(title)
            .child(SharedString::from(format!("/{}", command.name))),
    )
    .child(
        div()
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .truncate()
            .text_size(px(12.0))
            // A shade under the menu's other muted text: the tone Settings →
            // Commands gives the same descriptions.
            .text_color(theme.text_muted.opacity(0.65))
            .child(SharedString::from(description)),
    )
    .children(badge.map(|badge| slash_badge(theme, badge)))
    // The chevron has a column of its own on every row
    // once any command has choices, so the badges end at
    // one edge whether a chevron follows them or not.
    .when(chevron_column, |line| {
        line.child(
            div()
                .size(px(12.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(has_choices, |slot| {
                    slot.child(
                        crate::kit::icons::icon(crate::kit::icons::ALT_ARROW_RIGHT)
                            .size(px(12.0))
                            .text_color(theme.text_muted.opacity(0.7)),
                    )
                }),
        )
    })
}

/// One choice of the open command, checked when it is in effect.
fn slash_choice_line(
    line: gpui::Div,
    choice: &crate::composer::slash_menu::Choice,
    parent: Option<&str>,
    facts: &crate::composer::slash_menu::Facts<'_>,
    theme: &Theme,
) -> gpui::Div {
    let in_effect = parent
        .is_some_and(|parent| crate::composer::slash_menu::choice_in_effect(parent, choice, facts));
    line.child(
        // The check marks the choice in effect; the slot
        // keeps every value aligned either way.
        div()
            .size(px(14.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .when(in_effect, |slot| {
                slot.child(
                    crate::kit::icons::icon(crate::kit::icons::CHECK)
                        .size(px(12.0))
                        .text_color(theme.success),
                )
            }),
    )
    .child(
        div()
            .flex_none()
            .text_size(px(12.5))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(theme.text)
            .child(SharedString::from(choice.title().to_string())),
    )
    .child(
        div()
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .truncate()
            .text_size(px(12.0))
            .text_color(theme.text_muted.opacity(0.65))
            .child(SharedString::from(choice.description.clone())),
    )
}

#[cfg(test)]
mod native_fast_mode_tests {
    use super::*;

    /// Only a native Claude chat's own composer offers `/fast` as an action;
    /// a Pi chat keeps its plugin's command, a side chat neither.
    #[test]
    fn only_a_native_chats_main_composer_offers_its_fast_mode() {
        let native = cypher_proto::Chat {
            runtime: Some(cypher_proto::CLAUDE_SDK_RUNTIME.into()),
            ..crate::test_fixtures::chat()
        };
        let pi = crate::test_fixtures::chat();
        assert!(offers_native_fast_mode(true, Some(&native)));
        assert!(!offers_native_fast_mode(false, Some(&native)));
        assert!(!offers_native_fast_mode(true, Some(&pi)));
        assert!(!offers_native_fast_mode(true, None));
    }

    /// `ListCommands` names the composer's chat, so the host can grey what
    /// that chat refuses (`/topic` outside a workspace's own chat).
    #[test]
    fn list_commands_params_name_the_chat() {
        assert_eq!(
            list_commands_params(HarnessId::ClaudeCode, Some("mac-1"), Some("c-1")),
            serde_json::json!({ "harness": "claude-code", "table": 1,
                "targetDeviceId": "mac-1", "chatId": "c-1" })
        );
        assert_eq!(
            list_commands_params(HarnessId::Pi, None, None),
            serde_json::json!({ "harness": "pi", "table": 1 })
        );
    }

    /// The RPC's shape (`SetChatFastMode {chatId, enabled}`), relayed to the
    /// chat's host.
    #[test]
    fn fast_mode_params_name_the_chat_value_and_host() {
        assert_eq!(
            fast_mode_params("c-1", true, Some("mac-1")),
            serde_json::json!({ "chatId": "c-1", "enabled": true, "targetDeviceId": "mac-1" })
        );
        assert_eq!(
            fast_mode_params("c-1", false, None),
            serde_json::json!({ "chatId": "c-1", "enabled": false })
        );
    }
}
