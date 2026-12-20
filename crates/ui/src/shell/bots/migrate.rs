//! Workspace host migration flow inside the edit-workspace palette
//! (`MigrateBot`): destination eligibility filtering, offline-takeover gating,
//! RPC error translation, migration sub-view rendering, and post-migration
//! chat/slot switching.

use super::dialog::{BotHost, CARD_RADIUS, CARD_W, FOOTER_H, GLASS_BLUR, HEADER_H, PAD, RAIL_W};
use super::*;
use crate::kit::theme::MonoStyled as _;
use cypher_proto::{
    E2E_REQUIRES_PAIRED, MIGRATE_BOT_ALREADY_HOST, MIGRATE_BOT_BUSY, MIGRATE_BOT_E2E_CONVERTING,
    MIGRATE_BOT_E2E_LOCKED, MIGRATE_BOT_NOT_FOUND, MIGRATE_BOT_OFFLINE_HOST, MigrateBotReply,
    MigrateBotRequest,
};

/// Migration sub-view state hosted inside `BotDialog` while editing an
/// existing workspace.
pub(in crate::shell) struct MigrateFlow {
    /// Selected destination device id.
    pub(in crate::shell) destination: Option<String>,
    /// Set when the current host was offline at open or when `MigrateBot`
    /// answered `migrate_bot_offline_host`: requires explicit confirmation.
    pub(in crate::shell) offline_required: bool,
    /// Explicit owner confirmation for offline takeover (`forceOffline: true`).
    pub(in crate::shell) confirm_offline: bool,
    /// User-facing error shown inside the migration view (never truncated).
    pub(in crate::shell) error: Option<SharedString>,
}

/// Parsed outcome of a failed `MigrateBot` RPC call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MigrateError {
    /// `migrate_bot_offline_host`: prompt/require explicit offline takeover.
    OfflineHost(String),
    /// Any other migration failure (prefix stripped, or older-engine message).
    Message(String),
}

/// Build the sorted desktop-host list (excluding mobile devices, local first).
pub(super) fn build_bot_hosts(
    devices: &[cypher_proto::Device],
    local: Option<&str>,
    is_online: impl Fn(&str) -> bool,
) -> Vec<BotHost> {
    let mut hosts: Vec<BotHost> = devices
        .iter()
        .filter(|d| {
            !d.platform.eq_ignore_ascii_case("ios") && !d.platform.eq_ignore_ascii_case("android")
        })
        .map(|d| {
            let online = is_online(&d.id);
            BotHost {
                id: d.id.clone(),
                name: d.name.clone(),
                laptop: d.platform.eq_ignore_ascii_case("macos")
                    || d.platform.eq_ignore_ascii_case("darwin"),
                local: local == Some(d.id.as_str()),
                online,
                ok: can_host(d, local, online),
            }
        })
        .collect();
    hosts.sort_by_key(|h| (!h.local, h.name.to_lowercase()));
    hosts
}

/// Desktop host candidates for moving a workspace away from `current_host`.
/// Excludes `current_host` (mobile devices were already excluded by
/// [`build_bot_hosts`]).
pub(super) fn migration_targets<'a>(hosts: &'a [BotHost], current_host: &str) -> Vec<&'a BotHost> {
    hosts.iter().filter(|h| h.id != current_host).collect()
}

/// Whether `host` can receive a workspace migration right now: online,
/// desktop, and running a workspace-capable engine.
pub(super) fn is_eligible_destination(host: &BotHost) -> bool {
    host.ok && host.online
}

/// Quiet explanation when "Move to another device…" should be disabled;
/// `None` when at least one eligible online desktop destination exists.
pub(super) fn move_entry_disabled_reason(targets: &[&BotHost]) -> Option<&'static str> {
    if targets.iter().any(|h| is_eligible_destination(h)) {
        return None;
    }
    if targets.is_empty() {
        Some("No other desktop devices on your account.")
    } else if targets.iter().all(|h| !h.online) {
        Some("Other desktop devices are offline.")
    } else {
        Some("Other desktop devices need Cypher 0.4.0 or newer.")
    }
}

/// Whether `current_host` is currently known to be online. An unknown/removed
/// host not present in `hosts` is treated as offline so takeover confirmation
/// is required.
pub(super) fn current_host_online(hosts: &[BotHost], current_host: &str) -> bool {
    hosts
        .iter()
        .find(|h| h.id == current_host)
        .is_some_and(|h| h.online)
}

/// Whether explicit offline takeover confirmation is required before submitting.
pub(super) fn needs_offline_confirmation(current_online: bool, offline_required: bool) -> bool {
    !current_online || offline_required
}

/// Whether the migration submit button should be enabled.
pub(super) fn can_submit_migration(
    targets: &[&BotHost],
    destination: Option<&str>,
    current_online: bool,
    offline_required: bool,
    confirm_offline: bool,
    busy: bool,
) -> bool {
    if busy {
        return false;
    }
    let has_online_dest = destination.is_some_and(|dest| {
        targets
            .iter()
            .any(|h| h.id == dest && is_eligible_destination(h))
    });
    if !has_online_dest {
        return false;
    }
    if needs_offline_confirmation(current_online, offline_required) && !confirm_offline {
        return false;
    }
    true
}

/// Display names of `ProjectGrant::Selected` projects hosted on `current_host`.
pub(super) fn selected_projects_on_old_host(
    scope: &BotScope,
    current_host: &str,
    spaces: &[cypher_proto::Space],
) -> Vec<String> {
    let ProjectGrant::Selected { space_ids } = &scope.projects else {
        return Vec::new();
    };
    space_ids
        .iter()
        .filter_map(|id| {
            spaces
                .iter()
                .find(|s| &s.id == id && s.device_id == current_host)
        })
        .map(|s| s.display_name().to_string())
        .collect()
}

/// Quiet reminder text when `ProjectGrant::Selected` references projects hosted
/// on the previous device.
pub(super) fn format_selected_projects_note(projects: &[String], old_host_name: &str) -> String {
    let shown = match projects {
        [] => return String::new(),
        [only] => format!("\u{201C}{only}\u{201D}"),
        [a, b] => format!("\u{201C}{a}\u{201D} and \u{201C}{b}\u{201D}"),
        [a, b, rest @ ..] => {
            format!(
                "\u{201C}{a}\u{201D}, \u{201C}{b}\u{201D} and {} more",
                rest.len()
            )
        }
    };
    format!(
        "Project access includes {shown} on {old_host_name}. Review Projects access for the new host after moving."
    )
}

/// Build the typed `MigrateBotRequest`, carrying `scope` only when the user
/// edited scope in the dialog before moving.
pub(super) fn build_migrate_request(
    bot_id: &str,
    initial_scope: &BotScope,
    edited_scope: &BotScope,
    force_offline: bool,
) -> MigrateBotRequest {
    MigrateBotRequest {
        bot_id: bot_id.to_string(),
        force_offline,
        scope: (edited_scope != initial_scope).then(|| edited_scope.clone()),
    }
}

/// Wire JSON parameters for `MigrateBot`, routed to `target_device_id`.
pub(super) fn build_migrate_params(
    target_device_id: &str,
    request: &MigrateBotRequest,
) -> serde_json::Value {
    let mut body = serde_json::to_value(request).expect("MigrateBotRequest serializes");
    body["targetDeviceId"] = target_device_id.into();
    body
}

fn capitalize_sentence(text: &str) -> String {
    let text = text.trim();
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn strip_code<'a>(text: &'a str, code: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(code)?;
    if rest.is_empty() {
        Some("")
    } else {
        rest.strip_prefix(':').map(str::trim)
    }
}

/// Translate raw `MigrateBot` RPC errors into clean user-facing errors without
/// exposing internal error-code prefixes.
pub(super) fn format_migrate_error(raw: &str, target_name: &str) -> MigrateError {
    let device = if target_name.trim().is_empty() {
        "that device"
    } else {
        target_name.trim()
    };
    let cleaned = raw
        .trim()
        .strip_prefix("bad params: ")
        .or_else(|| raw.trim().strip_prefix("transport: "))
        .unwrap_or(raw.trim())
        .trim();
    let lower = cleaned.to_ascii_lowercase();
    if lower.contains("unknown method")
        || lower.contains("method not found")
        || lower.contains("unsupported method")
    {
        return MigrateError::Message(format!(
            "Update Cypher on {device} to move this workspace there"
        ));
    }
    if let Some(msg) = strip_code(cleaned, MIGRATE_BOT_OFFLINE_HOST) {
        let text = if msg.is_empty() {
            "The current host device is offline. Confirm offline takeover to move this workspace anyway."
                .to_string()
        } else {
            capitalize_sentence(msg)
        };
        return MigrateError::OfflineHost(text);
    }
    if let Some(msg) = strip_code(cleaned, E2E_REQUIRES_PAIRED) {
        let text = if msg.is_empty()
            || msg
                .to_ascii_lowercase()
                .starts_with("this chat is end-to-end encrypted")
        {
            format!(
                "This workspace is end-to-end encrypted; pair this device with {device} to move it."
            )
        } else {
            capitalize_sentence(msg)
        };
        return MigrateError::Message(text);
    }
    let known = [
        (
            MIGRATE_BOT_BUSY,
            "Wait for active work in this workspace to finish before moving it.".to_string(),
        ),
        (
            MIGRATE_BOT_E2E_LOCKED,
            format!(
                "This workspace is end-to-end encrypted; unlock encryption on {device} before moving it there."
            ),
        ),
        (
            MIGRATE_BOT_E2E_CONVERTING,
            "This workspace is currently being encrypted; wait for encryption to finish before moving it."
                .to_string(),
        ),
        (
            MIGRATE_BOT_ALREADY_HOST,
            format!("This workspace is already hosted on {device}."),
        ),
        (MIGRATE_BOT_NOT_FOUND, "No such workspace.".to_string()),
    ];
    for (code, fallback) in known {
        if let Some(msg) = strip_code(cleaned, code) {
            let text = if msg.is_empty() {
                fallback
            } else {
                capitalize_sentence(msg)
            };
            return MigrateError::Message(text);
        }
    }
    let fallback = capitalize_sentence(cleaned);
    MigrateError::Message(if fallback.is_empty() {
        "Couldn't move this workspace.".to_string()
    } else {
        fallback
    })
}

impl Shell {
    /// Enter the host-transfer sub-view from the edit-workspace dialog.
    pub(in crate::shell) fn open_bot_migrate(&mut self, cx: &mut Context<Self>) {
        let hosts = self.bot_hosts(cx);
        let Some(dialog) = self.dialogs.bot.as_mut() else {
            return;
        };
        if dialog.bot_id.is_none() || dialog.busy {
            return;
        }
        let current_host = dialog.host.as_deref().unwrap_or_default();
        let targets = migration_targets(&hosts, current_host);
        if move_entry_disabled_reason(&targets).is_some() {
            return;
        }
        let destination = targets
            .iter()
            .find(|h| is_eligible_destination(h))
            .map(|h| h.id.clone());
        let online = current_host_online(&hosts, current_host);
        dialog.error = None;
        dialog.migrate = Some(MigrateFlow {
            destination,
            offline_required: !online,
            confirm_offline: false,
            error: None,
        });
        cx.notify();
    }

    /// Return from the host-transfer sub-view to workspace settings.
    pub(in crate::shell) fn close_bot_migrate(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialogs.bot.as_mut() else {
            return;
        };
        if dialog.busy {
            return;
        }
        dialog.migrate = None;
        cx.notify();
    }

    /// Invoke `MigrateBot` on the chosen destination host.
    pub(in crate::shell) fn submit_bot_migrate(&mut self, cx: &mut Context<Self>) {
        let hosts = self.bot_hosts(cx);
        let (bot_id, target_id, target_name, request) = {
            let Some(dialog) = self.dialogs.bot.as_ref() else {
                return;
            };
            let Some(bot_id) = dialog.bot_id.clone() else {
                return;
            };
            let Some(flow) = dialog.migrate.as_ref() else {
                return;
            };
            let current_host = dialog.host.as_deref().unwrap_or_default();
            let targets = migration_targets(&hosts, current_host);
            let current_online = current_host_online(&hosts, current_host);
            if !can_submit_migration(
                &targets,
                flow.destination.as_deref(),
                current_online,
                flow.offline_required,
                flow.confirm_offline,
                dialog.busy,
            ) {
                return;
            }
            let Some(target) = flow
                .destination
                .as_deref()
                .and_then(|id| targets.iter().copied().find(|h| h.id == id))
            else {
                return;
            };
            let edited_scope = dialog.scope();
            if let Err(msg) = edited_scope.validate() {
                if let Some(flow) = self.dialogs.bot.as_mut().and_then(|d| d.migrate.as_mut()) {
                    flow.error = Some(msg.into());
                }
                cx.notify();
                return;
            }
            let force_offline = needs_offline_confirmation(current_online, flow.offline_required)
                && flow.confirm_offline;
            let request =
                build_migrate_request(&bot_id, &dialog.initial_scope, &edited_scope, force_offline);
            (bot_id, target.id.clone(), target.name.clone(), request)
        };

        let Some(engine) = self.state.read(cx).engine().cloned() else {
            if let Some(flow) = self.dialogs.bot.as_mut().and_then(|d| d.migrate.as_mut()) {
                flow.error = Some("Engine not connected.".into());
            }
            cx.notify();
            return;
        };

        let body = build_migrate_params(&target_id, &request);
        if let Some(dialog) = self.dialogs.bot.as_mut() {
            dialog.busy = true;
            if let Some(flow) = dialog.migrate.as_mut() {
                flow.error = None;
            }
        }
        cx.notify();

        self.bot_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(methods::MIGRATE_BOT, body).await;
            this.update(cx, |this, cx| {
                let parsed = result.map_err(|err| err.to_string()).and_then(|value| {
                    serde_json::from_value::<MigrateBotReply>(value).map_err(|e| e.to_string())
                });
                match parsed {
                    Ok(reply) => {
                        this.close_bot_dialog(cx);
                        this.apply_bot_migration(reply, cx);
                    }
                    Err(raw) => {
                        if let Some(dialog) = this.dialogs.bot.as_mut() {
                            dialog.busy = false;
                            if dialog.bot_id.as_deref() == Some(bot_id.as_str())
                                && let Some(flow) = dialog.migrate.as_mut()
                            {
                                match format_migrate_error(&raw, &target_name) {
                                    MigrateError::OfflineHost(message) => {
                                        flow.offline_required = true;
                                        flow.confirm_offline = false;
                                        flow.error = Some(message.into());
                                    }
                                    MigrateError::Message(message) => {
                                        flow.error = Some(message.into());
                                    }
                                }
                            }
                        }
                        cx.notify();
                    }
                }
            })
            .ok();
        }));
    }

    /// Apply a completed `MigrateBot` reply: update local workspace/chat state
    /// optimistically, dispose any stale slot/terminal bound to `previous_chat_id`,
    /// switch the active workspace chat view to `new_chat_id` (carrying over any
    /// unsent composer draft), and surface returned non-fatal warnings.
    pub(in crate::shell) fn apply_bot_migration(
        &mut self,
        reply: MigrateBotReply,
        cx: &mut Context<Self>,
    ) {
        let bot_id = reply.bot.id.clone();
        let prev_chat = reply.previous_chat_id.clone();
        let new_chat = reply.new_chat_id.clone();

        self.expect_chat(&new_chat);
        self.state.update(cx, |state, cx| {
            state.apply_bot_migration_optimistic(&reply);
            cx.notify();
        });

        self.settings.botboard_bot = Some(bot_id.clone());
        self.route = Route::Chat;
        self.close_panel_now(cx);
        // Drop cached History panel state so searches target the new host.
        self.board.topics.history = None;

        let already_on_new = self
            .board
            .slot
            .and_then(|sid| self.tiles.slots.get(&sid))
            .and_then(|slot| slot.tab.chat_id())
            == Some(new_chat.as_str());
        if !already_on_new && let Some(sid) = self.board.slot.take() {
            let is_prev = self
                .tiles
                .slots
                .get(&sid)
                .and_then(|slot| slot.tab.chat_id())
                == Some(prev_chat.as_str());
            if is_prev {
                self.dispose_slot(sid, cx);
            } else {
                self.stash_board_slot(sid, cx);
            }
        }
        // Dispose any hidden kept slot still bound to the closed previous topic.
        if let Some((kept_sid, _)) = self.board.kept.take(&prev_chat) {
            self.dispose_slot(kept_sid, cx);
        }
        // Close any parked terminal from the old host; carry any unsent draft
        // forward to the new topic chat.
        if let Some(terminal) = self.closed_tabs.terminals.remove(&prev_chat) {
            terminal.update(cx, |terminal, cx| terminal.close_all(cx));
        }
        if let Some(draft) = self.closed_tabs.drafts.remove(&prev_chat) {
            self.closed_tabs.drafts.insert(new_chat.clone(), draft);
        }

        self.board.migration_warnings =
            (!reply.warnings.is_empty()).then_some((bot_id, reply.warnings));

        if !already_on_new {
            self.show_board_slot(new_chat, cx);
        }
        if self.botboard() {
            self.schedule_save(cx);
            self.workspace_changed(cx);
        } else {
            self.set_window_mode(WindowMode::Botboard, cx);
        }
    }

    /// Render the host-transfer confirmation sub-view inside the workspace
    /// palette card.
    pub(super) fn render_bot_migrate_dialog(
        &mut self,
        viewport: gpui::Size<Pixels>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let hosts = self.bot_hosts(cx);
        let (
            shown_name,
            icon_key,
            color_key,
            current_host_id,
            current_host_name,
            current_online,
            old_host_projects,
            destination,
            offline_required,
            confirm_offline,
            error,
            busy,
        ) = {
            let dialog = self.dialogs.bot.as_ref()?;
            let flow = dialog.migrate.as_ref()?;
            let name_text = dialog.name.read(cx).text().trim().to_string();
            let shown_name = if name_text.is_empty() {
                "Workspace".to_string()
            } else {
                name_text
            };
            let current_host_id = dialog.host.clone().unwrap_or_default();
            let state = self.state.read(cx);
            let current_host_name = hosts
                .iter()
                .find(|h| h.id == current_host_id)
                .map(|h| h.name.clone())
                .or_else(|| state.device_name(&current_host_id).map(str::to_string))
                .unwrap_or_else(|| "Unknown device".to_string());
            let current_online = current_host_online(&hosts, &current_host_id);
            let old_host_projects =
                selected_projects_on_old_host(&dialog.scope(), &current_host_id, &state.spaces);
            (
                shown_name,
                dialog.icon.clone(),
                dialog.color.clone(),
                current_host_id,
                current_host_name,
                current_online,
                old_host_projects,
                flow.destination.clone(),
                flow.offline_required,
                flow.confirm_offline,
                flow.error.clone(),
                dialog.busy,
            )
        };

        let targets = migration_targets(&hosts, &current_host_id);
        let selected_target = destination.as_deref().and_then(|id| {
            targets
                .iter()
                .copied()
                .find(|h| h.id == id && is_eligible_destination(h))
        });
        let needs_offline = needs_offline_confirmation(current_online, offline_required);
        let can_submit = can_submit_migration(
            &targets,
            destination.as_deref(),
            current_online,
            offline_required,
            confirm_offline,
            busy,
        );

        let hairline = crate::kit::theme::hairline(0.06);
        let band = popover::band();
        let label = |text: &str| {
            div()
                .text_size(px(11.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.text_muted.opacity(0.6))
                .child(SharedString::from(text.to_string()))
        };
        let section = |text: &str| div().mt(px(16.0)).mb(px(8.0)).child(label(text));

        // ── Transfer route summary card ─────────────────────────────────────
        let avatar = crate::appearance::bot_style::bot_avatar(
            &shown_name,
            icon_key.as_deref(),
            color_key.as_deref(),
            32.0,
            theme,
        );
        let status_dot = |online: bool| {
            div().size(px(5.0)).rounded_full().bg(if online {
                theme.success.opacity(0.9)
            } else {
                theme.text_faint.opacity(0.45)
            })
        };
        let dest_label = selected_target
            .map(|h| h.name.clone())
            .unwrap_or_else(|| "Choose a destination".to_string());
        let route_card = div()
            .rounded(px(10.0))
            .border_1()
            .border_color(hairline)
            .bg(crate::kit::theme::ink(0.02))
            .px(px(12.0))
            .py(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .child(avatar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.5))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(SharedString::from(shown_name)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(status_dot(current_online))
                            .child(SharedString::from(if current_online {
                                current_host_name.clone()
                            } else {
                                format!("{current_host_name} (offline)")
                            }))
                            .child(
                                icon(icons::ARROW_RIGHT)
                                    .size(px(12.0))
                                    .text_color(theme.text_faint),
                            )
                            .when(selected_target.is_some(), |el| el.child(status_dot(true)))
                            .child(
                                div()
                                    .text_color(if selected_target.is_some() {
                                        theme.text
                                    } else {
                                        theme.text_faint
                                    })
                                    .child(SharedString::from(dest_label)),
                            ),
                    ),
            );

        // ── What transfers vs what starts fresh or stays behind ─────────────
        let summary_row = |first: bool, title: &str, detail: String| {
            div()
                .when(!first, |el| el.border_t_1().border_color(hairline))
                .px(px(12.0))
                .py(px(10.0))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(SharedString::from(title.to_string())),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(detail)),
                )
        };
        let changes_box = div()
            .rounded(px(10.0))
            .border_1()
            .border_color(hairline)
            .bg(crate::kit::theme::ink(0.02))
            .flex()
            .flex_col()
            .child(summary_row(
                true,
                "Transfers automatically",
                "Memory, topic history, decisions, shortcuts, routines, and external connections."
                    .to_string(),
            ))
            .child(summary_row(
                false,
                "Starts fresh or stays behind",
                format!(
                    "Opens a new topic on the new host. Files in the private workspace folder and \
                     host-local permission rules stay on {current_host_name}. Work directly only \
                     covers projects hosted on the new device."
                ),
            ));

        // ── Quiet note for ProjectGrant::Selected on old host ───────────────
        let scope_note = (!old_host_projects.is_empty()).then(|| {
            div()
                .mt(px(12.0))
                .px(px(12.0))
                .py(px(9.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(hairline)
                .bg(crate::kit::theme::ink(0.02))
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .child(
                    div().flex_none().mt(px(2.0)).child(
                        icon(icons::INFO_CIRCLE)
                            .size(px(14.0))
                            .text_color(theme.text_muted),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(format_selected_projects_note(
                            &old_host_projects,
                            &current_host_name,
                        ))),
                )
        });

        // ── Explicit offline-takeover confirmation toggle ───────────────────
        let offline_box = needs_offline.then(|| {
            div()
                .mt(px(12.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(crate::kit::theme::hairline(0.08))
                .bg(crate::kit::theme::ink(0.025))
                .child(
                    div()
                        .id("bot-migrate-offline-toggle")
                        .px(px(12.0))
                        .py(px(10.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .when(!busy, |el| {
                            el.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                if let Some(flow) =
                                    this.dialogs.bot.as_mut().and_then(|d| d.migrate.as_mut())
                                {
                                    flow.confirm_offline = !flow.confirm_offline;
                                    if flow.confirm_offline {
                                        flow.error = None;
                                    }
                                }
                                cx.notify();
                            }))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .flex_none()
                                                .size(px(6.0))
                                                .rounded_full()
                                                .bg(theme.warning.opacity(0.9)),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(theme.text)
                                                .child(SharedString::from(format!(
                                                    "Take over while {current_host_name} is offline"
                                                ))),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .line_height(px(16.0))
                                        .text_color(theme.text_muted)
                                        .child(SharedString::from(format!(
                                            "Unsynced local turns or files on {current_host_name} \
                                             will not carry over. Confirm to move anyway."
                                        ))),
                                ),
                        )
                        .child(crate::settings::widgets::toggle_switch(
                            theme,
                            confirm_offline,
                        )),
                )
        });

        // ── Inline error box (wraps cleanly, never truncated) ───────────────
        let error_box = error.map(|message| {
            div()
                .mt(px(12.0))
                .px(px(12.0))
                .py(px(9.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(theme.danger.opacity(0.25))
                .bg(theme.danger.opacity(0.05))
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .child(
                    div().flex_none().mt(px(2.0)).child(
                        icon(icons::DANGER_TRIANGLE)
                            .size(px(14.0))
                            .text_color(theme.danger),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(theme.danger)
                        .child(message),
                )
        });

        let body = div()
            .id("bot-migrate-body")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .pt(px(HEADER_H + 14.0))
            .pb(px(FOOTER_H + 18.0))
            .px(px(PAD))
            .flex()
            .flex_col()
            .child(route_card)
            .child(section("What changes"))
            .child(changes_box)
            .children(scope_note)
            .children(offline_box)
            .children(error_box);

        // ── Right rail: destination device picker ───────────────────────────
        let target_row = |ix: usize, host: &BotHost| {
            let eligible = is_eligible_destination(host);
            let active = destination.as_deref() == Some(host.id.as_str()) && eligible;
            let pick = host.id.clone();
            let caption = match (host.local, host.online, host.ok) {
                (true, true, _) => "This device",
                (_, false, _) => "Offline",
                (false, true, false) => "Needs Cypher 0.4.0 or newer",
                (false, true, true) => "Online",
            };
            div()
                .id(("bot-migrate-target", ix))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .when(!eligible, |el| el.opacity(0.55))
                .when(active, |el| {
                    el.bg(crate::kit::theme::card_selected_bg())
                        .shadow(crate::kit::theme::card_selected_shadows())
                })
                .when(eligible && !active && !busy, |el| {
                    el.hover(|s| s.bg(theme.element_hover))
                })
                .when(eligible && !busy, |el| {
                    el.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(flow) =
                                this.dialogs.bot.as_mut().and_then(|d| d.migrate.as_mut())
                            {
                                flow.destination = Some(pick.clone());
                                flow.error = None;
                            }
                            cx.notify();
                        }))
                })
                .child(
                    icon(if host.laptop {
                        icons::LAPTOP
                    } else {
                        icons::MONITOR
                    })
                    .size(px(15.0))
                    .flex_none()
                    .text_color(if active {
                        theme.text
                    } else {
                        theme.text_muted
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .text_color(if active { theme.text } else { theme.text_muted })
                                .child(SharedString::from(host.name.clone())),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(11.0))
                                .text_color(theme.text_faint)
                                .when(host.online, |el| el.child(status_dot(true)))
                                .child(SharedString::from(caption)),
                        ),
                )
        };
        let has_online_target = targets.iter().any(|h| is_eligible_destination(h));
        let rail = div()
            .id("bot-migrate-rail")
            .w(px(RAIL_W))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(hairline)
            .pt(px(HEADER_H + 8.0))
            .pb(px(FOOTER_H + 8.0))
            .px(px(8.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .px(px(8.0))
                    .pt(px(2.0))
                    .pb(px(4.0))
                    .child(label("Move to device")),
            )
            .children(
                targets
                    .iter()
                    .enumerate()
                    .map(|(ix, host)| target_row(ix, host)),
            )
            .when(targets.is_empty(), |el| {
                el.child(
                    div()
                        .px(px(8.0))
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from("No other desktop devices.")),
                )
            })
            .child(
                div()
                    .mt(px(6.0))
                    .px(px(8.0))
                    .text_size(px(11.0))
                    .line_height(px(15.0))
                    .text_color(theme.text_faint)
                    .child(SharedString::from(if has_online_target {
                        "Choose an online Mac or Linux device."
                    } else {
                        "Bring another desktop device online to move this workspace."
                    })),
            );

        // ── Frosted header and footer bands ─────────────────────────────────
        let card_fill = if theme.is_glass() {
            theme.glass_overlay()
        } else {
            theme.surface_overlay
        };
        let glass = card_fill.opacity(0.4);
        let glass_band = |top: bool, content: AnyElement| {
            let r = px(CARD_RADIUS);
            let corners = if top {
                gpui::Corners {
                    top_left: r,
                    top_right: r,
                    bottom_left: px(0.0),
                    bottom_right: px(0.0),
                }
            } else {
                gpui::Corners {
                    top_left: px(0.0),
                    top_right: px(0.0),
                    bottom_left: r,
                    bottom_right: r,
                }
            };
            div()
                .absolute()
                .left_0()
                .right_0()
                .when(top, |el| el.top_0().h(px(HEADER_H)))
                .when(!top, |el| el.bottom_0().h(px(FOOTER_H)))
                .child(crate::kit::frost::frosted_bar(
                    corners,
                    GLASS_BLUR,
                    div()
                        .size_full()
                        .occlude()
                        .bg(glass)
                        .when(top, |el| el.rounded_t(r).border_b_1())
                        .when(!top, |el| el.rounded_b(r).border_t_1())
                        .border_color(hairline)
                        .child(div().size_full().bg(band).child(content)),
                ))
        };

        let header = div()
            .size_full()
            .pl(px(10.0))
            .pr(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .id("bot-migrate-back")
                    .size(px(26.0))
                    .rounded(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(busy, |el| el.opacity(0.4))
                    .when(!busy, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.bg(crate::kit::theme::ink(0.07)))
                            .on_click(cx.listener(|this, _, _, cx| this.close_bot_migrate(cx)))
                    })
                    .child(
                        icon(icons::ALT_ARROW_LEFT)
                            .size(px(15.0))
                            .text_color(theme.text_muted),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(14.0))
                    .text_color(theme.text)
                    .child(SharedString::from("Move workspace")),
            )
            .child(div().flex_1())
            .child(
                popover::key_cap(theme)
                    .mono(theme)
                    .id("bot-migrate-esc")
                    .px(px(6.0))
                    .text_size(px(11.0))
                    .text_color(theme.text_muted.opacity(0.7))
                    .when(!busy, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.bg(crate::kit::theme::ink(0.09)))
                            .on_click(cx.listener(|this, _, _, cx| this.close_bot_migrate(cx)))
                    })
                    .child(SharedString::from("esc")),
            );

        let submit_btn = popover::btn_primary(
            theme,
            if busy {
                "Moving\u{2026}"
            } else {
                "Move workspace"
            },
        )
        .id("bot-migrate-submit")
        .py(px(5.0))
        .when(!can_submit, |el| el.opacity(0.45).cursor_default())
        .when(can_submit, |el| {
            el.on_click(cx.listener(|this, _, _, cx| this.submit_bot_migrate(cx)))
        });

        let back_btn = popover::btn_ghost(theme, "Back", "bot-migrate-cancel")
            .id("bot-migrate-cancel")
            .when(busy, |el| el.opacity(0.45).cursor_default())
            .when(!busy, |el| {
                el.on_click(cx.listener(|this, _, _, cx| this.close_bot_migrate(cx)))
            });

        let footer = div()
            .size_full()
            .px(px(12.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(theme.text_muted)
                    .when(busy, |el| {
                        el.child(SharedString::from("Moving workspace\u{2026}"))
                    }),
            )
            .child(back_btn)
            .child(submit_btn);

        let card_h = (f32::from(viewport.height) - 120.0).clamp(420.0, 620.0);
        let card = div()
            .id("bot-palette")
            .relative()
            .w(px(CARD_W))
            .h(px(card_h))
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(crate::kit::theme::hairline(0.10))
            .bg(card_fill)
            .shadow_lg()
            .overflow_hidden()
            .text_color(theme.text)
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    this.close_bot_migrate(cx);
                }
            }))
            .child(div().size_full().flex().flex_row().child(body).child(rail))
            .child(glass_band(true, header.into_any_element()))
            .child(glass_band(false, footer.into_any_element()))
            .into_any_element();
        Some(popover::modal_glass(
            "bot-dialog",
            viewport,
            card,
            CARD_RADIUS,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: &str, platform: &str, version: Option<&str>) -> cypher_proto::Device {
        cypher_proto::Device {
            id: id.into(),
            name: name.into(),
            platform: platform.into(),
            last_seen_at: None,
            created_at: None,
            version: version.map(Into::into),
        }
    }

    fn space(id: &str, name: &str, device_id: &str) -> cypher_proto::Space {
        cypher_proto::Space {
            id: id.into(),
            name: Some(name.into()),
            device_id: device_id.into(),
            ..crate::test_fixtures::space()
        }
    }

    #[test]
    fn host_eligibility_excludes_current_host_and_mobile_and_requires_online() {
        let devices = vec![
            device("mac-a", "MacBook Pro", "macos", Some("0.4.16")),
            device("linux-b", "Linux Box", "linux", Some("0.4.16")),
            device("mac-off", "Mac Studio", "macos", Some("0.4.16")),
            device("linux-old", "Old Box", "linux", Some("0.3.70")),
            device("phone", "iPhone", "ios", Some("0.4.16")),
            device("tablet", "Android Tab", "android", Some("0.4.16")),
        ];
        let hosts = build_bot_hosts(&devices, Some("mac-a"), |id| {
            matches!(id, "mac-a" | "linux-b" | "linux-old" | "phone" | "tablet")
        });
        // Mobile devices are excluded from desktop hosts.
        assert!(hosts.iter().all(|h| h.id != "phone" && h.id != "tablet"));

        // Migration targets exclude current host as well.
        let targets = migration_targets(&hosts, "mac-a");
        let ids: Vec<&str> = targets.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, vec!["linux-b", "mac-off", "linux-old"]);

        // Only online, version-capable desktop destinations are eligible.
        assert!(is_eligible_destination(targets[0])); // linux-b (online, 0.4.16)
        assert!(!is_eligible_destination(targets[1])); // mac-off (offline)
        assert!(!is_eligible_destination(targets[2])); // linux-old (0.3.70)
        assert_eq!(move_entry_disabled_reason(&targets), None);

        // Submitting requires an online destination.
        assert!(can_submit_migration(
            &targets,
            Some("linux-b"),
            true,
            false,
            false,
            false
        ));
        assert!(!can_submit_migration(
            &targets,
            Some("mac-off"),
            true,
            false,
            false,
            false
        ));
        assert!(!can_submit_migration(
            &targets,
            Some("linux-old"),
            true,
            false,
            false,
            false
        ));
        assert!(!can_submit_migration(
            &targets,
            Some("mac-a"),
            true,
            false,
            false,
            false
        ));

        // Only current host + mobile => disabled with quiet explanation.
        let single_hosts = build_bot_hosts(
            &[
                device("mac-a", "MacBook Pro", "macos", Some("0.4.16")),
                device("phone", "iPhone", "ios", Some("0.4.16")),
            ],
            Some("mac-a"),
            |_| true,
        );
        let single_targets = migration_targets(&single_hosts, "mac-a");
        assert!(single_targets.is_empty());
        assert_eq!(
            move_entry_disabled_reason(&single_targets),
            Some("No other desktop devices on your account.")
        );

        // Other desktop exists but is offline => disabled with offline note.
        let offline_only = build_bot_hosts(
            &[
                device("mac-a", "MacBook Pro", "macos", Some("0.4.16")),
                device("linux-b", "Linux Box", "linux", Some("0.4.16")),
            ],
            Some("mac-a"),
            |id| id == "mac-a",
        );
        let offline_targets = migration_targets(&offline_only, "mac-a");
        assert_eq!(
            move_entry_disabled_reason(&offline_targets),
            Some("Other desktop devices are offline.")
        );
    }

    #[test]
    fn offline_takeover_gating_and_force_offline_request_wiring() {
        let devices = vec![
            device("mac-a", "MacBook Pro", "macos", Some("0.4.16")),
            device("linux-b", "Linux Box", "linux", Some("0.4.16")),
        ];
        // Current host mac-a is offline; local linux-b is online.
        let hosts = build_bot_hosts(&devices, Some("linux-b"), |id| id == "linux-b");
        let targets = migration_targets(&hosts, "mac-a");
        let online = current_host_online(&hosts, "mac-a");
        assert!(!online);
        assert!(needs_offline_confirmation(online, false));

        // Blocked until owner explicitly confirms offline takeover.
        assert!(!can_submit_migration(
            &targets,
            Some("linux-b"),
            online,
            false,
            false,
            false
        ));
        assert!(can_submit_migration(
            &targets,
            Some("linux-b"),
            online,
            false,
            true,
            false
        ));
        // Busy blocks submit even when confirmed.
        assert!(!can_submit_migration(
            &targets,
            Some("linux-b"),
            online,
            false,
            true,
            true
        ));

        // Server-triggered offline refusal also gates submission when local
        // presence thought the old host was online.
        assert!(needs_offline_confirmation(true, true));
        assert!(!can_submit_migration(
            &targets,
            Some("linux-b"),
            true,
            true,
            false,
            false
        ));
        assert!(can_submit_migration(
            &targets,
            Some("linux-b"),
            true,
            true,
            true,
            false
        ));

        // Request serialization omits forceOffline when false and scope when unchanged.
        let base_scope = BotScope::default();
        let req_online = build_migrate_request("bot-1", &base_scope, &base_scope, false);
        let json_online = build_migrate_params("linux-b", &req_online);
        assert_eq!(
            json_online,
            serde_json::json!({
                "targetDeviceId": "linux-b",
                "botId": "bot-1",
            })
        );

        // Request serialization includes forceOffline: true and updated scope when changed.
        let edited_scope = BotScope {
            projects: ProjectGrant::All,
            ..Default::default()
        };
        let req_offline = build_migrate_request("bot-1", &base_scope, &edited_scope, true);
        let json_offline = build_migrate_params("linux-b", &req_offline);
        assert_eq!(json_offline["targetDeviceId"], "linux-b");
        assert_eq!(json_offline["botId"], "bot-1");
        assert_eq!(json_offline["forceOffline"], true);
        assert!(json_offline.get("scope").is_some());
    }

    #[test]
    fn selected_projects_note_flags_projects_on_old_host() {
        let spaces = vec![
            space("s1", "Billing", "mac-a"),
            space("s2", "Web", "mac-a"),
            space("s3", "Infra", "linux-b"),
        ];
        let scope = BotScope {
            projects: ProjectGrant::Selected {
                space_ids: vec!["s1".into(), "s2".into(), "s3".into()],
            },
            ..Default::default()
        };
        let old = selected_projects_on_old_host(&scope, "mac-a", &spaces);
        assert_eq!(old, vec!["Billing", "Web"]);
        let note = format_selected_projects_note(&old, "MacBook Pro");
        assert!(note.contains("Billing"));
        assert!(note.contains("Web"));
        assert!(note.contains("MacBook Pro"));
        assert!(note.contains("Review Projects access"));

        // Grant::All produces no selected-projects note.
        let all_scope = BotScope {
            projects: ProjectGrant::All,
            ..Default::default()
        };
        assert!(selected_projects_on_old_host(&all_scope, "mac-a", &spaces).is_empty());
    }

    #[test]
    fn error_formatting_handles_older_engine_and_strips_internal_prefixes() {
        // Older target engine: unknown method / method not found.
        assert_eq!(
            format_migrate_error("unknown method: MigrateBot", "Mac Studio"),
            MigrateError::Message(
                "Update Cypher on Mac Studio to move this workspace there".into()
            )
        );
        assert_eq!(
            format_migrate_error("method not found: MigrateBot", "Linux Box"),
            MigrateError::Message("Update Cypher on Linux Box to move this workspace there".into())
        );
        assert_eq!(
            format_migrate_error("RPC error: Method Not Found", "Linux Box"),
            MigrateError::Message("Update Cypher on Linux Box to move this workspace there".into())
        );
        assert_eq!(
            format_migrate_error("unsupported method", "Linux Box"),
            MigrateError::Message("Update Cypher on Linux Box to move this workspace there".into())
        );

        // Offline host refusal activates offline takeover mode and strips prefix.
        assert_eq!(
            format_migrate_error(
                "migrate_bot_offline_host: The current host device is offline. Confirm offline takeover to move this workspace here anyway.",
                "Linux Box"
            ),
            MigrateError::OfflineHost(
                "The current host device is offline. Confirm offline takeover to move this workspace here anyway."
                    .into()
            )
        );

        // Busy refusal strips prefix.
        let busy = format_migrate_error(
            "migrate_bot_busy: Wait for the running plan to finish or stop it before moving this workspace.",
            "Linux Box",
        );
        assert_eq!(
            busy,
            MigrateError::Message(
                "Wait for the running plan to finish or stop it before moving this workspace."
                    .into()
            )
        );

        // E2E lock, converting, and unpaired relay link strip internal prefixes.
        let locked = format_migrate_error(
            "migrate_bot_e2e_locked: This workspace is end-to-end encrypted; unlock encryption on this device before moving it here.",
            "Linux Box",
        );
        assert_eq!(
            locked,
            MigrateError::Message(
                "This workspace is end-to-end encrypted; unlock encryption on this device before moving it here."
                    .into()
            )
        );
        let converting = format_migrate_error(
            "migrate_bot_e2e_converting: This workspace is currently being encrypted; wait for encryption to finish before moving it.",
            "Linux Box",
        );
        assert_eq!(
            converting,
            MigrateError::Message(
                "This workspace is currently being encrypted; wait for encryption to finish before moving it."
                    .into()
            )
        );
        let unpaired = format_migrate_error(
            "e2e_requires_paired: this chat is end-to-end encrypted; pair this device to open it.",
            "Linux Box",
        );
        assert_eq!(
            unpaired,
            MigrateError::Message(
                "This workspace is end-to-end encrypted; pair this device with Linux Box to move it."
                    .into()
            )
        );
        assert_eq!(
            format_migrate_error(
                "migrate_bot_already_host: This workspace is already hosted on this device.",
                "Linux Box",
            ),
            MigrateError::Message("This workspace is already hosted on this device.".into())
        );
        assert_eq!(
            format_migrate_error("migrate_bot_not_found: No such workspace.", "Linux Box"),
            MigrateError::Message("No such workspace.".into())
        );
    }
}
