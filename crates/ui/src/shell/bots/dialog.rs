//! The bot palette: create a bot, or edit one. It holds the whole definition
//! (name, avatar, host, permissions, instructions) and writes it in one go:
//! `CreateBot` on the chosen host, or a `Mutate updateBot` from here.
//!
//! It is drawn like the Quick Chat and Add project palettes: a glass card
//! with a header band and a key-hint footer, and the host device as a
//! devices rail on the right. The form scrolls under the header and footer,
//! which are frosted so rows read through them.

use super::*;
use crate::kit::theme::MonoStyled as _;

/// The form's inset, and the heights of the glass header and footer bands.
pub(super) const PAD: f32 = 18.0;
pub(super) const HEADER_H: f32 = 46.0;
pub(super) const FOOTER_H: f32 = 48.0;
/// Backdrop blur under the glass bands.
pub(super) const GLASS_BLUR: f32 = 20.0;
/// The palette card's rounding (the Quick Chat palette's), which the glass
/// bands follow.
pub(super) const CARD_RADIUS: f32 = 14.0;
pub(super) const CARD_W: f32 = 760.0;
pub(super) const RAIL_W: f32 = 228.0;

/// Which projects the bot is granted (the dialog's three-way pick).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grant {
    None,
    All,
    Selected,
}

pub(in crate::shell) struct BotDialog {
    /// `None` creates a bot; `Some` edits that bot.
    pub(super) bot_id: Option<String>,
    pub(super) name: Entity<TextInput>,
    instructions: Entity<TextInput>,
    pub(super) icon: Option<String>,
    pub(super) color: Option<String>,
    /// The host to create on, or the current host when editing.
    pub(super) host: Option<String>,
    /// Snapshot of the existing workspace's scope at dialog open, used to
    /// detect whether scope edits should ride along on `MigrateBot`.
    pub(super) initial_scope: BotScope,
    grant: Grant,
    selected: Vec<String>,
    /// Kept as they were: the dialog does not edit single-session overrides.
    include_sessions: Vec<String>,
    exclude_sessions: Vec<String>,
    include_archived: bool,
    transcripts: bool,
    /// What it may do beyond reading (§4.2).
    capabilities: cypher_proto::BotCapabilities,
    /// How its plans run: time limit, plans at once, sessions per plan.
    plans: cypher_proto::PlanSettings,
    /// The model, thinking and Fast mode of the sessions it starts.
    pub(super) choice: super::choice::ChoicePicker,
    /// When its chat starts a new topic (an existing workspace's only).
    topics: cypher_proto::TopicSettings,
    /// Active host-transfer sub-view while editing an existing workspace.
    pub(in crate::shell) migrate: Option<super::migrate::MigrateFlow>,
    pub(super) error: Option<SharedString>,
    pub(in crate::shell) busy: bool,
    focus_pending: bool,
    _events: Vec<Subscription>,
}

/// One device the dialog offers as a host.
#[derive(Debug, Clone)]
pub(super) struct BotHost {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) laptop: bool,
    pub(super) local: bool,
    pub(super) online: bool,
    /// Online, a desktop engine, and new enough (see [`can_host`]).
    pub(super) ok: bool,
}

impl BotDialog {
    pub(super) fn scope(&self) -> BotScope {
        BotScope {
            projects: match self.grant {
                Grant::None => ProjectGrant::None,
                Grant::All => ProjectGrant::All,
                Grant::Selected => ProjectGrant::Selected {
                    space_ids: self.selected.clone(),
                },
            },
            include_sessions: self.include_sessions.clone(),
            exclude_sessions: self.exclude_sessions.clone(),
            include_archived: self.include_archived,
            transcripts: self.transcripts,
        }
    }
}

impl Shell {
    /// Devices that can host a bot, local first.
    pub(super) fn bot_hosts(&self, cx: &App) -> Vec<BotHost> {
        let now = Utc::now();
        let state = self.state.read(cx);
        super::migrate::build_bot_hosts(&state.devices, state.local_device_id.as_deref(), |id| {
            state.device_online(id, now)
        })
    }

    pub(in crate::shell) fn open_bot_dialog(
        &mut self,
        bot_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let existing = bot_id.as_deref().and_then(|id| self.bot_row(id, cx));
        if bot_id.is_some() && existing.is_none() {
            return;
        }
        let name = cx.new(|cx| TextInput::new("Workspace name", cx));
        let instructions =
            cx.new(|cx| TextInput::new("Anything it should always keep in mind (optional)", cx));
        let (grant, selected) = match existing.as_ref().map(|b| &b.scope.projects) {
            Some(ProjectGrant::All) => (Grant::All, Vec::new()),
            Some(ProjectGrant::Selected { space_ids }) => (Grant::Selected, space_ids.clone()),
            Some(ProjectGrant::None) => (Grant::None, Vec::new()),
            // A new bot starts on "choose", with nothing chosen yet.
            None => (Grant::Selected, Vec::new()),
        };
        if let Some(bot) = &existing {
            name.update(cx, |input, cx| input.set_text(bot.name.clone(), cx));
            let text = bot.instructions.clone().unwrap_or_default();
            instructions.update(cx, |input, cx| input.set_text(text, cx));
        }
        // Enter in either field creates (or saves), like the palette footer
        // says.
        let submit = |this: &mut Shell,
                      _: Entity<TextInput>,
                      event: &TextInputEvent,
                      cx: &mut Context<Shell>| {
            if matches!(event, TextInputEvent::Submitted) {
                this.submit_bot_dialog(cx);
            }
        };
        let events = vec![
            cx.subscribe(&name, submit),
            cx.subscribe(&instructions, submit),
        ];
        // A new bot starts on the next robot face and colour, so a few bots
        // in a row tell apart without any picking.
        let count = self.state.read(cx).bots.len();
        let palette = crate::appearance::space_style::SPACE_COLORS;
        let faces = crate::appearance::bot_style::BOT_FACES;
        let fresh_color = palette[count % palette.len()].0;
        let fresh_face = faces[count % faces.len()].0;
        let host = match &existing {
            Some(bot) => Some(bot.host_device_id.clone()),
            None => self
                .bot_hosts(cx)
                .into_iter()
                .find(|host| host.ok)
                .map(|host| host.id),
        };
        let scope = existing
            .as_ref()
            .map(|b| b.scope.clone())
            .unwrap_or_default();
        let choice = super::choice::ChoicePicker::new(
            existing
                .as_ref()
                .map(|b| b.session_choice.clone())
                .unwrap_or_default(),
            cx,
        );
        let initial_scope = scope.clone();
        self.dialogs.bot = Some(BotDialog {
            bot_id,
            name,
            instructions,
            icon: match &existing {
                Some(bot) => bot.icon.clone(),
                None => Some(fresh_face.to_string()),
            },
            color: match &existing {
                Some(bot) => bot.color.clone(),
                None => Some(fresh_color.to_string()),
            },
            host,
            initial_scope,
            grant,
            selected,
            include_sessions: scope.include_sessions,
            exclude_sessions: scope.exclude_sessions,
            include_archived: scope.include_archived,
            transcripts: scope.transcripts,
            // A new bot may work in its local projects; it coordinates only
            // once the owner turns that on.
            capabilities: existing
                .as_ref()
                .map_or_else(cypher_proto::BotCapabilities::new_bot, |b| b.capabilities),
            plans: existing.as_ref().map(|b| b.plans).unwrap_or_default(),
            topics: existing.as_ref().map(|b| b.topics).unwrap_or_default(),
            choice,
            migrate: None,
            error: None,
            busy: false,
            focus_pending: true,
            _events: events,
        });
        cx.notify();
    }

    pub(super) fn close_bot_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialogs.bot = None;
        self.bot_task = None;
        cx.notify();
    }

    fn submit_bot_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialogs.bot.as_ref() else {
            return;
        };
        if dialog.busy || dialog.migrate.is_some() {
            return;
        }
        let name = dialog.name.read(cx).text().trim().to_string();
        let instructions = dialog.instructions.read(cx).text().trim().to_string();
        let scope = dialog.scope();
        let fail = |this: &mut Shell, message: String, cx: &mut Context<Shell>| {
            if let Some(dialog) = this.dialogs.bot.as_mut() {
                dialog.error = Some(message.into());
                dialog.busy = false;
            }
            cx.notify();
        };
        if let Err(message) = cypher_proto::validate_name(&name) {
            return fail(self, message, cx);
        }
        if let Err(message) = dialog.plans.validate() {
            return fail(self, message, cx);
        }
        let mut body = serde_json::json!({
            "name": name,
            "icon": dialog.icon,
            "color": dialog.color,
            "instructions": (!instructions.is_empty()).then_some(instructions),
            "scope": scope,
            "capabilities": dialog.capabilities,
        });
        let plans = dialog.plans;
        let choice = dialog.choice.choice.clone();
        if let Some(bot_id) = dialog.bot_id.clone() {
            body["op"] = "updateBot".into();
            body["botId"] = bot_id.into();
            body["plans"] = serde_json::json!(plans);
            body["sessionChoice"] = serde_json::json!(choice);
            body["topics"] = serde_json::json!(dialog.topics);
            self.mutate(body, cx);
            return self.close_bot_dialog(cx);
        }
        // Sent only when set: a host from before them refuses the fields.
        if !plans.is_default() {
            body["plans"] = serde_json::json!(plans);
        }
        if !choice.is_empty() {
            body["sessionChoice"] = serde_json::json!(choice);
        }
        let Some(host) = dialog.host.clone() else {
            return fail(self, "Pick the device the workspace runs on.".into(), cx);
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return fail(self, "Engine not connected".into(), cx);
        };
        body["targetDeviceId"] = host.into();
        if let Some(dialog) = self.dialogs.bot.as_mut() {
            dialog.busy = true;
            dialog.error = None;
        }
        cx.notify();
        self.bot_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(methods::CREATE_BOT, body).await;
            this.update(cx, |this, cx| {
                match result.map_err(|err| err.to_string()).and_then(|value| {
                    serde_json::from_value::<Bot>(value).map_err(|e| e.to_string())
                }) {
                    Ok(bot) => {
                        this.close_bot_dialog(cx);
                        this.show_new_bot(bot, cx);
                    }
                    Err(message) => fail(this, message, cx),
                }
            })
            .ok();
        }));
    }

    pub(super) fn render_bot_dialog(
        &mut self,
        viewport: gpui::Size<Pixels>,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.dialogs.bot.as_ref()?.migrate.is_some() {
            return self.render_bot_migrate_dialog(viewport, theme, cx);
        }
        let hosts = self.bot_hosts(cx);
        // Drawn first: it needs the shell, the rest of the form the dialog.
        let host_device = self.dialogs.bot.as_ref().and_then(|d| d.host.clone());
        let session_choice = self.render_choice(
            super::choice::ChoiceSlot::BotDialog,
            host_device.clone(),
            "Default: the workspace chat's.",
            theme,
            cx,
        );
        let (projects, access, fallback_host_name) = {
            let state = self.state.read(cx);
            let projects: Vec<(String, String, String)> = state
                .spaces_sorted()
                .into_iter()
                .map(|s| {
                    let device = state
                        .devices
                        .iter()
                        .find(|d| d.id == s.device_id)
                        .map_or_else(String::new, |d| d.name.clone());
                    (s.id.clone(), s.display_name().to_string(), device)
                })
                .collect();
            let access = self.dialogs.bot.as_ref().map(|dialog| {
                let scope = dialog.scope();
                let sessions = scope
                    .visible_chats(&state.chats)
                    .iter()
                    .filter(|c| !c.is_child() && !c.is_memory_pass())
                    .count();
                let spaces = state
                    .spaces
                    .iter()
                    .filter(|s| scope.sees_space(&s.id))
                    .count();
                (sessions, spaces)
            });
            let fallback_host_name = host_device
                .as_deref()
                .and_then(|id| state.device_name(id))
                .map(str::to_string);
            (projects, access, fallback_host_name)
        };
        let dialog = self.dialogs.bot.as_mut()?;
        if std::mem::take(&mut dialog.focus_pending) {
            window.focus(&dialog.name.focus_handle(cx), cx);
        }
        let editing = dialog.bot_id.is_some();
        let name_text = dialog.name.read(cx).text().trim().to_string();
        let shown_name = if name_text.is_empty() {
            "Workspace".to_string()
        } else {
            name_text
        };
        let tint = crate::appearance::space_style::space_color(dialog.color.as_deref(), theme)
            .unwrap_or(theme.text);
        let hairline = crate::kit::theme::hairline(0.06);
        let band = popover::band();
        // The palette's small section label ("Run on device", "Devices").
        let label = |text: &str| {
            div()
                .text_size(px(11.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.text_muted.opacity(0.6))
                .child(SharedString::from(text.to_string()))
        };
        let section = |text: &str| div().mt(px(18.0)).mb(px(8.0)).child(label(text));

        // ── Avatar: robot faces, then symbols and the initial; colours ──────
        // Glyphs rest neutral; the pick wears the bot's colour, as the
        // avatar will.
        let cell = |id: String, on: bool| {
            div()
                .id(SharedString::from(id))
                .size(px(32.0))
                .rounded(px(8.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(on, |el| el.bg(tint.opacity(0.16)))
                .when(!on, |el| el.hover(|s| s.bg(theme.element_hover)))
        };
        let glyph_tint = |on: bool| if on { tint } else { theme.text_muted };
        let pick_icon = |key: Option<&'static str>| {
            move |this: &mut Shell,
                  _: &gpui::ClickEvent,
                  _: &mut Window,
                  cx: &mut Context<Shell>| {
                if let Some(d) = this.dialogs.bot.as_mut() {
                    d.icon = key.map(str::to_string);
                }
                cx.notify();
            }
        };
        let faces = div().flex().flex_row().flex_wrap().gap(px(4.0)).children(
            crate::appearance::bot_style::BOT_FACES
                .iter()
                .map(|(key, asset)| {
                    let on = dialog.icon.as_deref() == Some(*key);
                    cell(format!("bot-face-{key}"), on)
                        .on_click(cx.listener(pick_icon(Some(key))))
                        .child(icon(asset).size(px(19.0)).text_color(glyph_tint(on)))
                }),
        );
        let symbols = div()
            .mt(px(4.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(4.0))
            .child(
                cell("bot-symbol-initial".into(), dialog.icon.is_none())
                    .text_size(px(13.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(glyph_tint(dialog.icon.is_none()))
                    .on_click(cx.listener(pick_icon(None)))
                    .child(SharedString::from(crate::appearance::bot_style::initial(
                        &shown_name,
                    ))),
            )
            .children(
                crate::appearance::bot_style::BOT_SYMBOLS
                    .iter()
                    .map(|(key, asset)| {
                        let on = dialog.icon.as_deref() == Some(*key);
                        cell(format!("bot-symbol-{key}"), on)
                            .on_click(cx.listener(pick_icon(Some(key))))
                            .child(icon(asset).size(px(15.0)).text_color(glyph_tint(on)))
                    }),
            );
        let swatch = |id: String, on: bool| {
            div()
                .id(SharedString::from(id))
                .size(px(22.0))
                .rounded_full()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .border_2()
                .border_color(if on {
                    theme.text
                } else {
                    gpui::transparent_black()
                })
        };
        let pick_color = |key: Option<&'static str>| {
            move |this: &mut Shell,
                  _: &gpui::ClickEvent,
                  _: &mut Window,
                  cx: &mut Context<Shell>| {
                if let Some(d) = this.dialogs.bot.as_mut() {
                    d.color = key.map(str::to_string);
                }
                cx.notify();
            }
        };
        let colors = div()
            .mt(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(
                swatch("bot-color-none".into(), dialog.color.is_none())
                    .on_click(cx.listener(pick_color(None)))
                    .child(
                        div()
                            .size(px(16.0))
                            .rounded_full()
                            .bg(crate::kit::theme::ink(0.10)),
                    ),
            )
            .children(
                crate::appearance::space_style::SPACE_COLORS
                    .iter()
                    .map(|(key, hue)| {
                        swatch(
                            format!("bot-color-{key}"),
                            dialog.color.as_deref() == Some(*key),
                        )
                        .on_click(cx.listener(pick_color(Some(key))))
                        .child(
                            div()
                                .size(px(16.0))
                                .rounded_full()
                                .bg(crate::appearance::space_style::swatch(*hue, theme)),
                        )
                    }),
            );

        // ── Permissions ─────────────────────────────────────────────────────
        let grant_option = |grant: Grant, text: &str| {
            let on = dialog.grant == grant;
            div()
                .id(SharedString::from(format!("bot-grant-{text}")))
                .flex_1()
                .py(px(4.0))
                .rounded(px(6.0))
                .flex()
                .justify_center()
                .text_size(px(12.0))
                .cursor_pointer()
                .text_color(if on { theme.text } else { theme.text_muted })
                .when(on, |el| {
                    el.bg(crate::kit::theme::card_selected_bg())
                        .shadow(crate::kit::theme::card_selected_shadows())
                        .font_weight(gpui::FontWeight::MEDIUM)
                })
                .when(!on, |el| el.hover(|s| s.text_color(theme.text)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(d) = this.dialogs.bot.as_mut() {
                        d.grant = grant;
                    }
                    cx.notify();
                }))
                .child(SharedString::from(text.to_string()))
        };
        let permission_text = |title: &str, detail: &str| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(theme.text)
                        .child(SharedString::from(title.to_string())),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(detail.to_string())),
                )
        };
        let projects_row = div()
            .px(px(12.0))
            .py(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .child(permission_text(
                "Project access",
                "Which projects' sessions it may read.",
            ))
            .child(
                div()
                    .w(px(204.0))
                    .flex_none()
                    .p(px(2.0))
                    .rounded(px(8.0))
                    .bg(crate::kit::theme::ink(0.05))
                    .flex()
                    .flex_row()
                    .gap(px(2.0))
                    .child(grant_option(Grant::Selected, "Selected"))
                    .child(grant_option(Grant::All, "All"))
                    .child(grant_option(Grant::None, "None")),
            );
        let project_list = (dialog.grant == Grant::Selected).then(|| {
            let rows = projects.iter().map(|(id, name, device)| {
                let on = dialog.selected.iter().any(|s| s == id);
                let pick = id.clone();
                div()
                    .id(SharedString::from(format!("bot-project-{id}")))
                    .h(px(28.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(9.0))
                    .px(px(8.0))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.element_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialogs.bot.as_mut() {
                            if let Some(ix) = d.selected.iter().position(|s| *s == pick) {
                                d.selected.remove(ix);
                            } else {
                                d.selected.push(pick.clone());
                            }
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .size(px(15.0))
                            .flex_none()
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(if on {
                                theme.text
                            } else {
                                theme.text_muted.opacity(0.45)
                            })
                            .when(on, |el| el.bg(theme.text))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(on, |el| {
                                el.child(
                                    icon(icons::CHECK).size(px(11.0)).text_color(theme.on_solid),
                                )
                            }),
                    )
                    .child(
                        icon(icons::FOLDER)
                            .size(px(14.0))
                            .text_color(theme.text_muted.opacity(0.8)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .child(SharedString::from(name.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.0))
                            .text_color(theme.text_faint)
                            .child(SharedString::from(device.clone())),
                    )
            });
            div()
                .border_t_1()
                .border_color(hairline)
                .p(px(4.0))
                .flex()
                .flex_col()
                .gap(px(1.0))
                .when(projects.is_empty(), |el| {
                    el.child(
                        div()
                            .px(px(8.0))
                            .py(px(6.0))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(
                                "No projects yet. Add one from the sidebar.",
                            )),
                    )
                })
                .children(rows)
        });
        let toggle = |id: &str, title: &str, detail: &str, on: bool, flip: fn(&mut BotDialog)| {
            div()
                .id(SharedString::from(id.to_string()))
                .border_t_1()
                .border_color(hairline)
                .px(px(12.0))
                .py(px(10.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(d) = this.dialogs.bot.as_mut() {
                        flip(d);
                    }
                    cx.notify();
                }))
                .child(permission_text(title, detail))
                .child(crate::settings::widgets::toggle_switch(theme, on))
        };
        // Reading first, then what it may do beyond reading, in one box.
        let caps = dialog.capabilities;
        let permissions = div()
            .rounded(px(10.0))
            .border_1()
            .border_color(hairline)
            .bg(crate::kit::theme::ink(0.02))
            .flex()
            .flex_col()
            .child(projects_row)
            .children(project_list)
            .child(toggle(
                "bot-toggle-text",
                "Read conversations",
                "Message text, not only titles and status.",
                dialog.transcripts,
                |d| d.transcripts = !d.transcripts,
            ))
            .child(toggle(
                "bot-toggle-archived",
                "Archived sessions",
                "Include sessions you have archived.",
                dialog.include_archived,
                |d| d.include_archived = !d.include_archived,
            ))
            .child(toggle(
                "bot-cap-direct",
                "Work directly",
                "Run commands and edit files in its projects on this device, under your \
                 permission rules.",
                caps.work_directly,
                |d| d.capabilities.work_directly = !d.capabilities.work_directly,
            ))
            .child(toggle(
                "bot-cap-coordinate",
                "Coordinate",
                "Plan work and start sessions in its projects, after you approve.",
                caps.coordinate,
                |d| d.capabilities.coordinate = !d.capabilities.coordinate,
            ))
            .child(toggle(
                "bot-cap-steer",
                "Steer others' sessions",
                "Steer, answer or stop sessions it didn't start, each after you confirm.",
                caps.steer,
                |d| d.capabilities.steer = !d.capabilities.steer,
            ));
        // ── Plans: how long one may run, how many at once, their sessions ──
        let plans = dialog.plans;
        let limit = plans.time_limit_minutes();
        let mut limits: Vec<u32> = vec![60, 120, 240, 480, 720, 1440];
        if !limits.contains(&limit) {
            limits.push(limit);
            limits.sort_unstable();
        }
        let short = |minutes: u32| match (minutes / 60, minutes % 60) {
            (0, m) => format!("{m}m"),
            (h, 0) => format!("{h}h"),
            (h, m) => format!("{h}h{m}"),
        };
        let limit_pick = div()
            .flex_none()
            .p(px(2.0))
            .rounded(px(8.0))
            .bg(crate::kit::theme::ink(0.05))
            .flex()
            .flex_row()
            .gap(px(2.0))
            .children(limits.into_iter().map(|minutes| {
                let on = minutes == limit;
                div()
                    .id(SharedString::from(format!("bot-plan-limit-{minutes}")))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .text_size(px(12.0))
                    .cursor_pointer()
                    .text_color(if on { theme.text } else { theme.text_muted })
                    .when(on, |el| {
                        el.bg(crate::kit::theme::card_selected_bg())
                            .shadow(crate::kit::theme::card_selected_shadows())
                            .font_weight(gpui::FontWeight::MEDIUM)
                    })
                    .when(!on, |el| el.hover(|s| s.text_color(theme.text)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialogs.bot.as_mut() {
                            // The default is stored as none, so it follows
                            // a later default.
                            d.plans.time_limit_minutes = (minutes
                                != (cypher_proto::WORK_TIME_BUDGET_MS / 60_000) as u32)
                                .then_some(minutes);
                        }
                        cx.notify();
                    }))
                    .child(SharedString::from(short(minutes)))
            }));
        // The level new plans run at, as `/permissions` names it; amber
        // only for Full access.
        let level = plans.level();
        let level_pick = div()
            .flex_none()
            .p(px(2.0))
            .rounded(px(8.0))
            .bg(crate::kit::theme::ink(0.05))
            .flex()
            .flex_row()
            .gap(px(2.0))
            .children(crate::pickers::PERMISSION_LEVELS.iter().map(|entry| {
                let on = entry.level == level;
                let pick = entry.level;
                let badge = crate::plan_level::badge(pick);
                let color = match badge.tone {
                    crate::composer::slash_menu::Tone::Warning => theme.warning,
                    _ if on => theme.text,
                    _ => theme.text_muted,
                };
                div()
                    .id(SharedString::from(format!(
                        "bot-plan-level-{}",
                        entry.value
                    )))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .text_size(px(12.0))
                    .cursor_pointer()
                    .text_color(color)
                    .when(on, |el| {
                        el.bg(crate::kit::theme::card_selected_bg())
                            .shadow(crate::kit::theme::card_selected_shadows())
                            .font_weight(gpui::FontWeight::MEDIUM)
                    })
                    .when(!on, |el| el.hover(|s| s.text_color(theme.text)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.dialogs.bot.as_mut() {
                            d.plans.level = crate::plan_level::default_setting(pick);
                        }
                        cx.notify();
                    }))
                    .child(SharedString::from(badge.label))
            }));
        let stepper =
            |id: &str, value: usize, max: u32, set: fn(&mut cypher_proto::PlanSettings, u32)| {
                let button = |suffix: &str, glyph: &'static str, enabled: bool, next: u32| {
                    div()
                        .id(SharedString::from(format!("{id}-{suffix}")))
                        .size(px(22.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(!enabled, |el| el.opacity(0.35))
                        .when(enabled, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(theme.element_hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(d) = this.dialogs.bot.as_mut() {
                                        set(&mut d.plans, next);
                                    }
                                    cx.notify();
                                }))
                        })
                        .child(
                            div()
                                .text_size(px(14.0))
                                .text_color(theme.text_muted)
                                .child(SharedString::from(glyph)),
                        )
                };
                let value = value as u32;
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(button(
                        "less",
                        "−",
                        value > 1,
                        value.saturating_sub(1).max(1),
                    ))
                    .child(
                        div()
                            .w(px(26.0))
                            .flex()
                            .justify_center()
                            .text_size(px(13.0))
                            .text_color(theme.text)
                            .child(SharedString::from(value.to_string())),
                    )
                    .child(button("more", "+", value < max, (value + 1).min(max)))
            };
        let plan_row = |first: bool, title: &str, detail: &str, control: AnyElement| {
            div()
                .when(!first, |el| el.border_t_1().border_color(hairline))
                .px(px(12.0))
                .py(px(10.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .child(permission_text(title, detail))
                .child(control)
        };
        let plans_box = div()
            .rounded(px(10.0))
            .border_1()
            .border_color(hairline)
            .bg(crate::kit::theme::ink(0.02))
            .flex()
            .flex_col()
            .child(plan_row(
                true,
                "Time limit",
                "How long a plan may run before it stops. A plan can ask for its own, and you \
                 can add time while it runs.",
                limit_pick.into_any_element(),
            ))
            .child(plan_row(
                false,
                "Permissions",
                "What a new plan's sessions may do. You can change a plan's own on its card.",
                level_pick.into_any_element(),
            ))
            .child(plan_row(
                false,
                "Plans at once",
                "Approved plans wait for a free slot.",
                stepper(
                    "bot-plan-running",
                    plans.running_max(),
                    cypher_proto::RUNNING_WORK_CAP,
                    |p, n| {
                        p.running_max = (n as usize != cypher_proto::MAX_RUNNING_WORK).then_some(n)
                    },
                )
                .into_any_element(),
            ))
            .child(plan_row(
                false,
                "Sessions per plan",
                "The most sessions one plan may start.",
                stepper(
                    "bot-plan-sessions",
                    plans.sessions_max(),
                    cypher_proto::SESSIONS_PER_WORK_CAP,
                    |p, n| {
                        p.sessions_max =
                            (n as usize != cypher_proto::MAX_SESSIONS_PER_WORK).then_some(n)
                    },
                )
                .into_any_element(),
            ));
        // ── Conversation: optional auto-archive of idle topics ────────────
        // Parallel topics stay open by default (0 = Off); an existing
        // workspace can opt into a longer idle period (or retain a legacy
        // saved custom value until changed).
        let topics_box = dialog.bot_id.is_some().then(|| {
            let idle = dialog.topics.idle_minutes;
            let mut choices: Vec<(u32, String)> = super::topics::IDLE_CHOICES
                .iter()
                .map(|&(minutes, label)| (minutes, label.to_string()))
                .collect();
            if !choices.iter().any(|(minutes, _)| *minutes == idle) {
                choices.push((idle, super::topics::format_idle_choice(idle)));
            }
            let pick = div()
                .flex_none()
                .p(px(2.0))
                .rounded(px(8.0))
                .bg(crate::kit::theme::ink(0.05))
                .flex()
                .flex_row()
                .gap(px(2.0))
                .children(choices.into_iter().map(|(minutes, label)| {
                    let on = minutes == idle;
                    div()
                        .id(SharedString::from(format!("bot-topic-idle-{minutes}")))
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .text_size(px(12.0))
                        .cursor_pointer()
                        .text_color(if on { theme.text } else { theme.text_muted })
                        .when(on, |el| {
                            el.bg(crate::kit::theme::card_selected_bg())
                                .shadow(crate::kit::theme::card_selected_shadows())
                                .font_weight(gpui::FontWeight::MEDIUM)
                        })
                        .when(!on, |el| el.hover(|s| s.text_color(theme.text)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.dialogs.bot.as_mut() {
                                d.topics.idle_minutes = minutes;
                            }
                            cx.notify();
                        }))
                        .child(SharedString::from(label))
                }));
            div()
                .rounded(px(10.0))
                .border_1()
                .border_color(hairline)
                .bg(crate::kit::theme::ink(0.02))
                .flex()
                .flex_col()
                .child(plan_row(
                    true,
                    "Auto-archive idle topics",
                    "Idle topics stay open by default so you can pick up later. Choose a quiet \
                     period to auto-archive inactive topics without live work or routines. Very \
                     long topics still roll over with recent context.",
                    pick.into_any_element(),
                ))
        });
        let read_only = !(caps.work_directly || caps.coordinate || caps.steer);
        let summary = access.map(|(sessions, spaces)| {
            let text = match (sessions, spaces) {
                (0, 0) => "No access to any sessions yet.".to_string(),
                (sessions, spaces) => format!(
                    "Access to {sessions} session{} in {spaces} project{}.{}",
                    if sessions == 1 { "" } else { "s" },
                    if spaces == 1 { "" } else { "s" },
                    if read_only { " Read-only." } else { "" }
                ),
            };
            div()
                .mt(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .text_size(px(11.5))
                .text_color(theme.text_muted)
                .child(
                    icon(icons::SHIELD_CHECK)
                        .size(px(13.0))
                        .text_color(theme.text_muted),
                )
                .child(SharedString::from(text))
        });

        // ── The form column: scrolls the card's full height, under both
        //    glass bands; its padding keeps every row clear of them at rest.
        let avatar = crate::appearance::bot_style::bot_avatar(
            &shown_name,
            dialog.icon.as_deref(),
            dialog.color.as_deref(),
            48.0,
            theme,
        );
        let form = div()
            .id("bot-dialog-form")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .pt(px(HEADER_H + 14.0))
            .pb(px(FOOTER_H + 18.0))
            .px(px(PAD))
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(14.0))
                    .child(avatar)
                    .child(div().flex_1().min_w_0().child(popover::dialog_field(
                        dialog.name.clone().into_any_element(),
                    ))),
            )
            .child(section("Avatar"))
            .child(faces)
            .child(symbols)
            .child(colors)
            .child(section("Permissions"))
            .child(permissions)
            .children(summary)
            .child(section("Plans"))
            .child(plans_box)
            .when_some(topics_box, |el, topics| {
                el.child(section("Conversation")).child(topics)
            })
            .child(section("Sessions it starts"))
            .child(div().mx(px(-8.0)).child(session_choice))
            .child(
                div()
                    .mt(px(6.0))
                    .text_size(px(11.5))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(
                        "For plan steps and project routines. A plan step or a routine can \
                         choose its own.",
                    )),
            )
            .child(section("Instructions"))
            .child(popover::dialog_field(
                dialog.instructions.clone().into_any_element(),
            ));

        // ── The devices rail: host selection on create, host & move on edit ─
        let host_row = |ix: usize, host: &BotHost, active: bool, pickable: bool| {
            let pick = host.id.clone();
            let caption = match (host.local, host.online, host.ok) {
                (true, _, _) => "This device",
                (false, false, _) => "Offline",
                (false, true, false) => "Needs Cypher 0.4.0 or newer",
                (false, true, true) => "Online",
            };
            div()
                .id(("bot-host", ix))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .when(!host.ok && !active, |el| el.opacity(0.55))
                .when(active, |el| {
                    el.bg(crate::kit::theme::card_selected_bg())
                        .shadow(crate::kit::theme::card_selected_shadows())
                })
                .when(pickable && !active, |el| {
                    el.hover(|s| s.bg(theme.element_hover))
                })
                .when(pickable, |el| {
                    el.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.dialogs.bot.as_mut() {
                                d.host = Some(pick.clone());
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
                                .when(host.online, |el| {
                                    el.child(
                                        div()
                                            .size(px(5.0))
                                            .rounded_full()
                                            .bg(theme.success.opacity(0.9)),
                                    )
                                })
                                .child(SharedString::from(caption)),
                        ),
                )
        };
        let mut rail = div()
            .id("bot-dialog-rail")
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
                    .child(label("Run on device")),
            );
        if editing {
            let current_host_id = dialog.host.as_deref().unwrap_or_default();
            let current_host = hosts
                .iter()
                .find(|h| h.id == current_host_id)
                .cloned()
                .unwrap_or_else(|| BotHost {
                    id: current_host_id.to_string(),
                    name: fallback_host_name.unwrap_or_else(|| "Unknown device".to_string()),
                    laptop: false,
                    local: false,
                    online: false,
                    ok: false,
                });
            let targets = super::migrate::migration_targets(&hosts, current_host_id);
            let disabled_reason = super::migrate::move_entry_disabled_reason(&targets);
            let can_move = disabled_reason.is_none() && !dialog.busy;
            rail = rail
                .child(host_row(0, &current_host, true, false))
                .child(
                    div()
                        .id("bot-dialog-move")
                        .mt(px(10.0))
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(hairline)
                        .bg(crate::kit::theme::ink(0.035))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(if can_move {
                            theme.text
                        } else {
                            theme.text_muted
                        })
                        .when(!can_move, |el| el.opacity(0.5))
                        .when(can_move, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(crate::kit::theme::ink(0.07)))
                                .on_click(cx.listener(|this, _, _, cx| this.open_bot_migrate(cx)))
                        })
                        .child(SharedString::from("Move to another device\u{2026}")),
                )
                .when_some(disabled_reason, |el, reason| {
                    el.child(
                        div()
                            .mt(px(6.0))
                            .px(px(6.0))
                            .text_size(px(11.0))
                            .line_height(px(15.0))
                            .text_color(theme.text_faint)
                            .child(SharedString::from(reason)),
                    )
                });
        } else {
            rail = rail
                .children(hosts.iter().enumerate().map(|(ix, host)| {
                    let active = dialog.host.as_deref() == Some(host.id.as_str());
                    host_row(ix, host, active, host.ok)
                }))
                .when(hosts.is_empty(), |el| {
                    el.child(
                        div()
                            .px(px(8.0))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from("No device can host a workspace.")),
                    )
                })
                .child(
                    div()
                        .mt(px(6.0))
                        .px(px(8.0))
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .text_color(theme.text_faint)
                        .child(SharedString::from("Mac and Linux devices that are online.")),
                );
        }

        // ── Glass bands: the header and footer over the scrolling form ──────
        // A thin tint of the card's own fill under the palette band, so the
        // form reads through them, blurred.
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
            .pl(px(14.0))
            .pr(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(
                icon(icons::BOT)
                    .size(px(15.0))
                    .flex_none()
                    .text_color(theme.text_muted.opacity(0.8)),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(14.0))
                    .text_color(theme.text)
                    .child(SharedString::from(if editing {
                        "Workspace settings"
                    } else {
                        "New workspace"
                    })),
            )
            .child(div().flex_1())
            .child(
                popover::key_cap(theme)
                    .mono(theme)
                    .id("bot-dialog-esc")
                    .px(px(6.0))
                    .text_size(px(11.0))
                    .text_color(theme.text_muted.opacity(0.7))
                    .cursor_pointer()
                    .hover(|s| s.bg(crate::kit::theme::ink(0.09)))
                    .on_click(cx.listener(|this, _, _, cx| this.close_bot_dialog(cx)))
                    .child(SharedString::from("esc")),
            );
        let busy = dialog.busy;
        let mut footer = div()
            .size_full()
            .px(px(12.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0));
        if let Some(bot_id) = dialog.bot_id.clone() {
            footer = footer.child(
                div()
                    .id("bot-dialog-delete")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .text_size(px(12.5))
                    .text_color(theme.danger)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.danger.opacity(0.08)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_bot_dialog(cx);
                        this.dialogs.delete_bot = Some(bot_id.clone());
                        cx.notify();
                    }))
                    .child(
                        icon(icons::TRASH_BIN_MINIMALISTIC)
                            .size(px(13.0))
                            .text_color(theme.danger),
                    )
                    .child(SharedString::from("Delete")),
            );
        }
        footer = footer
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(theme.danger)
                    .children(dialog.error.clone()),
            )
            .child(
                popover::btn_ghost(theme, "Cancel", "bot-dialog-cancel")
                    .id("bot-dialog-cancel")
                    .on_click(cx.listener(|this, _, _, cx| this.close_bot_dialog(cx))),
            )
            .child(
                popover::btn_primary(
                    theme,
                    match (editing, busy) {
                        (true, _) => "Save",
                        (false, false) => "Create workspace",
                        (false, true) => "Creating…",
                    },
                )
                .id("bot-dialog-submit")
                .py(px(5.0))
                .when(busy, |el| el.opacity(0.6))
                .on_click(cx.listener(|this, _, _, cx| this.submit_bot_dialog(cx))),
            );

        // FIXED height, like the palettes: a longer project list scrolls
        // instead of growing the card.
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
                    this.close_bot_dialog(cx);
                }
            }))
            .child(div().size_full().flex().flex_row().child(form).child(rail))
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
