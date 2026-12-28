//! Step 3: Pick Your First Project & Optional Workspace.

use chrono::Utc;
use gpui::{AnyElement, Context, SharedString, div, prelude::*, px};

use cypher_proto::{
    BOT_NAME_MAX_CHARS, Bot, BotCapabilities, BotScope, FolderListing, ProjectGrant, Space,
};
use cypher_rpc::methods;

use crate::kit::icons;
use crate::kit::popover::{self, Loadable};
use crate::kit::theme::{MonoStyled as _, Theme, ink};
use crate::pickers::{breadcrumbs, browser_rows, child_path, parent_path};
use crate::settings::widgets;

use super::runtime::tinted_icon;
use super::{SetupEvent, SetupPage};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SelectedFolder {
    pub(super) path: String,
    pub(super) name: String,
    pub(super) is_repo: bool,
}

/// Preferred code/project subfolders inside `$HOME` to auto-open on the first
/// folder browse so new users see their repositories right away.
const PREFERRED_DEV_DIRS: &[&str] = &["Developer", "Projects", "Code", "src", "workspace", "repos"];

/// Pick the first matching common developer directory inside a home listing.
pub(super) fn preferred_dev_subfolder(listing: &FolderListing) -> Option<String> {
    for wanted in PREFERRED_DEV_DIRS {
        if let Some(entry) = listing
            .entries
            .iter()
            .find(|e| e.is_dir && e.name.eq_ignore_ascii_case(wanted))
        {
            return Some(child_path(&listing.path, &entry.name));
        }
    }
    None
}

/// Turn a folder path into a valid Workspace name (`cypher_proto::validate_name`).
pub(super) fn workspace_name_for_folder(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "Workspace".into();
    }
    let clipped: String = trimmed.chars().take(BOT_NAME_MAX_CHARS).collect();
    if cypher_proto::validate_name(&clipped).is_ok() {
        clipped
    } else {
        "Workspace".into()
    }
}

/// Pure Step 3 primary CTA label.
pub(super) fn project_step_cta_label(
    finishing: bool,
    has_folder: bool,
    runtime_installed: bool,
) -> &'static str {
    if finishing {
        "Setting up…"
    } else if !has_folder {
        "Finish"
    } else if !runtime_installed {
        "Open anyway"
    } else {
        "Start coding"
    }
}

/// Abbreviate a path against `home` (`~/Developer/cypher`) for compact display.
pub(super) fn display_folder_path(path: &str, home: Option<&str>) -> String {
    if let Some(home) = home {
        if path == home {
            return "~".into();
        }
        if let Some(rest) = path.strip_prefix(home).and_then(|r| r.strip_prefix('/')) {
            return format!("~/{rest}");
        }
    }
    path.to_string()
}

fn folder_leaf_name(path: &str) -> String {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("Project")
        .to_string()
}

impl SetupPage {
    pub(super) fn project_cta_label(&self) -> &'static str {
        project_step_cta_label(
            self.finish_busy,
            self.selected_folder.is_some(),
            self.runtime_installed(),
        )
    }

    pub(super) fn load_folders(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let went_home = path.is_none();
        self.folder_listing = Loadable::Loading;
        self.folder_scroll.set_offset(gpui::Point::default());
        self.folder_task = Some(cx.spawn(async move |this, cx| {
            let mut params = serde_json::Map::new();
            if let Some(p) = &path {
                params.insert("path".into(), serde_json::Value::String(p.clone()));
            }
            let result = engine
                .client()
                .call(methods::LIST_FOLDERS, serde_json::Value::Object(params))
                .await;
            this.update(cx, |page, cx| {
                match result {
                    Ok(value) => match serde_json::from_value::<FolderListing>(value) {
                        Ok(listing) => {
                            if went_home {
                                page.folder_home = Some(listing.path.clone());
                            }
                            if !page.folder_initial_done && went_home {
                                page.folder_initial_done = true;
                                if let Some(dev_dir) = preferred_dev_subfolder(&listing) {
                                    page.folder_listing = Loadable::Ready(listing);
                                    page.load_folders(Some(dev_dir), cx);
                                    return;
                                }
                            }
                            page.folder_listing = Loadable::Ready(listing);
                        }
                        Err(err) => page.folder_listing = Loadable::Error(err.to_string()),
                    },
                    Err(err) => page.folder_listing = Loadable::Error(err.to_string()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn go_up_folder(&mut self, cx: &mut Context<Self>) {
        let parent = self
            .folder_listing
            .ready()
            .and_then(|l| parent_path(&l.path));
        if let Some(parent) = parent {
            self.load_folders(Some(parent), cx);
        }
    }

    fn select_current_folder(&mut self, cx: &mut Context<Self>) {
        let Some(listing) = self.folder_listing.ready() else {
            return;
        };
        let path = listing.path.clone();
        let name = folder_leaf_name(&path);
        self.selected_folder = Some(SelectedFolder {
            path,
            name,
            is_repo: false,
        });
        self.finish_error = None;
        cx.notify();
    }

    pub(super) fn finish_setup(&mut self, cx: &mut Context<Self>) {
        if self.finish_busy {
            return;
        }
        let Some(folder) = self.selected_folder.clone() else {
            cx.emit(SetupEvent::Continue);
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.finish_error = Some("Engine not connected.".into());
            cx.notify();
            return;
        };
        let (device_id, existing_space_id, bot_count) = {
            let state = self.state.read(cx);
            let device_id = state
                .local_device_id
                .clone()
                .or_else(|| state.devices.first().map(|d| d.id.clone()));
            let existing = device_id.as_deref().and_then(|did| {
                state
                    .spaces
                    .iter()
                    .find(|s| s.device_id == did && s.path == folder.path)
                    .map(|s| s.id.clone())
            });
            (device_id, existing, state.bots.len())
        };
        let Some(device_id) = device_id else {
            self.finish_error = Some("No local device is ready yet.".into());
            cx.notify();
            return;
        };
        let reuse_space_id = existing_space_id.or_else(|| {
            self.created_space
                .as_ref()
                .filter(|(p, _)| *p == folder.path)
                .map(|(_, id)| id.clone())
        });
        let create_workspace = self.create_workspace;
        self.finish_busy = true;
        self.finish_error = None;

        let (space_id, needs_create_space) = match reuse_space_id {
            Some(id) => (id, false),
            None => {
                let space_id = uuid::Uuid::new_v4().to_string();
                let optimistic = Space {
                    icon: None,
                    color: None,
                    pinned: false,
                    id: space_id.clone(),
                    device_id: device_id.clone(),
                    path: folder.path.clone(),
                    name: None,
                    git_detected: folder.is_repo,
                    git_checked_at: None,
                    checkout_id: None,
                    created_at: Utc::now(),
                };
                self.state.update(cx, |s, cx| {
                    if !s.spaces.iter().any(|existing| existing.id == optimistic.id) {
                        s.spaces.push(optimistic);
                    }
                    cx.notify();
                });
                (space_id, true)
            }
        };

        let ws_name = workspace_name_for_folder(&folder.name);
        let palette = crate::appearance::space_style::SPACE_COLORS;
        let faces = crate::appearance::bot_style::BOT_FACES;
        let fresh_color = palette[bot_count % palette.len()].0.to_string();
        let fresh_face = faces[bot_count % faces.len()].0.to_string();

        self.finish_task = Some(cx.spawn(async move |this, cx| {
            if needs_create_space {
                let params = serde_json::json!({
                    "op": "createSpace",
                    "spaceId": space_id,
                    "deviceId": device_id,
                    "path": folder.path,
                    "gitDetected": folder.is_repo,
                });
                if let Err(err) = engine.client().call(methods::MUTATE, params).await {
                    this.update(cx, |page, cx| {
                        page.state.update(cx, |s, cx| {
                            s.spaces.retain(|space| space.id != space_id);
                            cx.notify();
                        });
                        page.finish_busy = false;
                        page.finish_error = Some(format!("Could not add project: {err}"));
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                this.update(cx, |page, _| {
                    page.created_space = Some((folder.path.clone(), space_id.clone()));
                })
                .ok();
            }

            let created_bot = if create_workspace {
                let scope = BotScope {
                    projects: ProjectGrant::Selected {
                        space_ids: vec![space_id.clone()],
                    },
                    ..Default::default()
                };
                let body = serde_json::json!({
                    "name": ws_name,
                    "icon": fresh_face,
                    "color": fresh_color,
                    "scope": scope,
                    "capabilities": BotCapabilities::new_bot(),
                    "targetDeviceId": device_id,
                });
                match engine.client().call(methods::CREATE_BOT, body).await {
                    Ok(value) => match serde_json::from_value::<Bot>(value) {
                        Ok(bot) => Some(bot),
                        Err(err) => {
                            tracing::warn!(%err, "onboarding CreateBot response decode failed; falling back to project");
                            None
                        }
                    },
                    Err(err) => {
                        tracing::warn!(%err, "onboarding CreateBot failed; falling back to project");
                        None
                    }
                }
            } else {
                None
            };

            this.update(cx, |page, cx| {
                page.finish_busy = false;
                cx.emit(SetupEvent::Finish {
                    space_id: Some(space_id),
                    bot: created_bot,
                });
            })
            .ok();
        }));
        cx.notify();
    }

    // ---- rendering ----

    pub(super) fn render_step_project(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let picker_card = self.render_folder_picker_card(theme, cx);
        let workspace_card = self.render_workspace_toggle_card(theme, cx);

        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .text_size(px(21.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(SharedString::from("Pick your first project")),
            )
            .child(
                div()
                    .mt(px(6.0))
                    .text_size(px(13.5))
                    .line_height(px(20.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(
                        "A project is a local folder where Cypher runs coding sessions. You can add more folders or remote devices anytime.",
                    )),
            )
            .when_some(self.finish_error.clone(), |el, err| {
                el.child(widgets::error_strip(theme, err).mt(px(14.0)))
            })
            .child(picker_card)
            .child(workspace_card)
            .into_any_element()
    }

    fn render_folder_picker_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let listing = self.folder_listing.ready().cloned();
        let can_up = listing
            .as_ref()
            .and_then(|l| parent_path(&l.path))
            .is_some();
        let hover_theme_up = theme.clone();
        let hover_theme_cur = theme.clone();

        // Header bar: breadcrumbs + Up + Use current folder.
        let crumbs = self.render_breadcrumbs(listing.as_ref(), theme, cx);
        let top_bar = div()
            .px(px(12.0))
            .py(px(9.0))
            .border_b_1()
            .border_color(theme.border)
            .bg(ink(0.02))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(crumbs)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        widgets::ghost_action(theme)
                            .id("setup-folder-up")
                            .px(px(7.0))
                            .py(px(4.0))
                            .text_size(px(11.5))
                            .when(!can_up, |el| el.opacity(0.35))
                            .when(can_up, |el| {
                                el.hover(move |s| widgets::ghost_hover(&hover_theme_up, s))
                                    .on_click(cx.listener(|page, _, _, cx| page.go_up_folder(cx)))
                            })
                            .child(tinted_icon(icons::ARROW_UP, 12.0, theme.text_muted))
                            .child(SharedString::from("Up")),
                    )
                    .when(listing.is_some(), |el| {
                        el.child(
                            widgets::ghost_action(theme)
                                .id("setup-folder-use-current")
                                .px(px(8.0))
                                .py(px(4.0))
                                .text_size(px(11.5))
                                .hover(move |s| widgets::ghost_hover(&hover_theme_cur, s))
                                .on_click(
                                    cx.listener(|page, _, _, cx| page.select_current_folder(cx)),
                                )
                                .child(SharedString::from("Select this folder")),
                        )
                    }),
            );

        // Body: scrollable folder rows.
        let list_body: AnyElement = match &self.folder_listing {
            Loadable::Idle | Loadable::Loading => div()
                .p(px(14.0))
                .child(popover::skeleton_rows(
                    "setup-folders-skeleton",
                    theme,
                    4,
                    cx.entity_id(),
                    cx,
                ))
                .into_any_element(),
            Loadable::Error(message) => {
                let hover_retry = theme.clone();
                div()
                    .p(px(14.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(widgets::error_strip(theme, message.clone()).mt_0())
                    .child(
                        div().flex().child(
                            widgets::ghost_action(theme)
                                .id("setup-folders-retry")
                                .text_color(theme.text)
                                .hover(move |s| widgets::ghost_hover(&hover_retry, s))
                                .on_click(cx.listener(|page, _, _, cx| page.load_folders(None, cx)))
                                .child(SharedString::from("Retry")),
                        ),
                    )
                    .into_any_element()
            }
            Loadable::Ready(listing) => {
                let rows = browser_rows(listing);
                if rows.is_empty() {
                    div()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(theme.text_faint)
                        .child(SharedString::from(
                            "No subfolders here — click “Select this folder” above.",
                        ))
                        .into_any_element()
                } else {
                    let base_path = listing.path.clone();
                    div()
                        .id("setup-folder-list")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.folder_scroll)
                        .p(px(6.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(rows.into_iter().enumerate().map(|(ix, entry)| {
                            let full_path = child_path(&base_path, &entry.name);
                            let selected = self
                                .selected_folder
                                .as_ref()
                                .is_some_and(|sel| sel.path == full_path);
                            let name = entry.name.clone();
                            let is_repo = entry.is_repo;
                            let select_path = full_path.clone();
                            let select_name = name.clone();
                            let open_path = full_path.clone();
                            let dbl_path = full_path;
                            let hover_open = theme.clone();

                            div()
                                .id(("setup-folder-row", ix))
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .cursor_pointer()
                                .bg(if selected {
                                    ink(0.08)
                                } else {
                                    gpui::transparent_black()
                                })
                                .hover(|s| s.bg(ink(if selected { 0.09 } else { 0.04 })))
                                .on_click(cx.listener(
                                    move |page, event: &gpui::ClickEvent, _, cx| {
                                        if event.click_count() >= 2 {
                                            page.load_folders(Some(dbl_path.clone()), cx);
                                            return;
                                        }
                                        page.selected_folder = Some(SelectedFolder {
                                            path: select_path.clone(),
                                            name: select_name.clone(),
                                            is_repo,
                                        });
                                        page.finish_error = None;
                                        cx.notify();
                                    },
                                ))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(9.0))
                                .child(tinted_icon(
                                    icons::FOLDER,
                                    15.0,
                                    if selected {
                                        theme.text
                                    } else {
                                        theme.text_muted
                                    },
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(if selected {
                                            gpui::FontWeight::MEDIUM
                                        } else {
                                            gpui::FontWeight::NORMAL
                                        })
                                        .text_color(theme.text)
                                        .child(SharedString::from(name)),
                                )
                                .when(is_repo, |el| {
                                    el.child(
                                        div()
                                            .flex_none()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(4.0))
                                            .bg(ink(0.05))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(4.0))
                                            .text_size(px(10.5))
                                            .text_color(theme.text_muted)
                                            .child(tinted_icon(
                                                icons::GIT_BRANCH,
                                                10.5,
                                                theme.text_muted,
                                            ))
                                            .child(SharedString::from("git")),
                                    )
                                })
                                .when(selected, |el| {
                                    el.child(tinted_icon(icons::CHECK, 13.0, theme.text))
                                })
                                .child(
                                    div()
                                        .id(("setup-folder-open", ix))
                                        .flex_none()
                                        .size(px(22.0))
                                        .rounded(px(5.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(ink(0.08)).text_color(hover_open.text))
                                        .on_click(cx.listener(move |page, _, _, cx| {
                                            cx.stop_propagation();
                                            page.load_folders(Some(open_path.clone()), cx);
                                        }))
                                        .child(tinted_icon(
                                            icons::ALT_ARROW_RIGHT,
                                            13.0,
                                            theme.text_faint,
                                        )),
                                )
                        }))
                        .into_any_element()
                }
            }
        };

        // Bottom strip inside card showing the selected folder path.
        let selected_strip = {
            let hover_clear = theme.clone();
            div()
                .px(px(12.0))
                .py(px(8.0))
                .border_t_1()
                .border_color(theme.border)
                .bg(ink(0.015))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(match &self.selected_folder {
                    Some(sel) => div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(tinted_icon(icons::CHECK, 12.5, theme.success))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .mono(theme)
                                .text_size(px(11.5))
                                .text_color(theme.text)
                                .child(SharedString::from(display_folder_path(
                                    &sel.path,
                                    self.folder_home.as_deref(),
                                ))),
                        )
                        .into_any_element(),
                    None => div()
                        .text_size(px(11.5))
                        .text_color(theme.text_faint)
                        .child(SharedString::from(
                            "Click a folder to select it, or double-click to browse inside.",
                        ))
                        .into_any_element(),
                })
                .when(self.selected_folder.is_some(), |el| {
                    el.child(
                        widgets::ghost_action(theme)
                            .id("setup-folder-clear")
                            .px(px(7.0))
                            .py(px(3.0))
                            .text_size(px(11.0))
                            .hover(move |s| widgets::ghost_hover(&hover_clear, s))
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.selected_folder = None;
                                cx.notify();
                            }))
                            .child(SharedString::from("Clear")),
                    )
                })
        };

        widgets::section_card(theme)
            .mt(px(18.0))
            .child(top_bar)
            .child(div().h(px(196.0)).w_full().child(list_body))
            .child(selected_strip)
            .into_any_element()
    }

    fn render_breadcrumbs(
        &self,
        listing: Option<&FolderListing>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(listing) = listing else {
            return div()
                .flex_1()
                .min_w_0()
                .mono(theme)
                .text_size(px(11.5))
                .text_color(theme.text_faint)
                .child(SharedString::from("~"))
                .into_any_element();
        };
        let segments = breadcrumbs(&listing.path);
        let last = segments.len().saturating_sub(1);
        let home = self.folder_home.as_deref();
        let at_home = home == Some(listing.path.as_str());
        let folded = 1 + home
            .filter(|h| listing.path == *h || listing.path.starts_with(&format!("{h}/")))
            .map(|h| h.split('/').filter(|s| !s.is_empty()).count())
            .unwrap_or(0);

        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .mono(theme)
            .text_size(px(11.5))
            .child({
                let crumb = div()
                    .id("setup-crumb-home")
                    .px(px(3.0))
                    .rounded(px(4.0))
                    .child(SharedString::from("~"));
                if at_home {
                    crumb.text_color(theme.text).into_any_element()
                } else {
                    crumb
                        .text_color(theme.text_muted)
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme.text))
                        .on_click(cx.listener(|page, _, _, cx| page.load_folders(None, cx)))
                        .into_any_element()
                }
            })
            .children(
                segments
                    .into_iter()
                    .enumerate()
                    .skip(folded)
                    .map(|(ix, (label, full))| {
                        let is_last = ix == last;
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .child(
                                div()
                                    .px(px(2.0))
                                    .text_color(theme.text_faint)
                                    .child(SharedString::from("/")),
                            )
                            .child({
                                let item = div()
                                    .id(("setup-crumb", ix))
                                    .px(px(3.0))
                                    .rounded(px(4.0))
                                    .child(SharedString::from(label));
                                if is_last {
                                    item.text_color(theme.text).into_any_element()
                                } else {
                                    item.text_color(theme.text_muted)
                                        .cursor_pointer()
                                        .hover(|s| s.text_color(theme.text))
                                        .on_click(cx.listener(move |page, _, _, cx| {
                                            page.load_folders(Some(full.clone()), cx);
                                        }))
                                        .into_any_element()
                                }
                            })
                    }),
            )
            .into_any_element()
    }

    fn render_workspace_toggle_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let has_folder = self.selected_folder.is_some();
        let on = self.create_workspace;
        div()
            .id("setup-workspace-toggle")
            .debug_selector(|| "setup-workspace-toggle".into())
            .mt(px(12.0))
            .px(px(16.0))
            .py(px(14.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(if has_folder && on {
                theme.border_strong
            } else {
                theme.border
            })
            .bg(theme.card_glass_bg())
            .when(!has_folder, |el| el.opacity(0.6))
            .cursor_pointer()
            .hover(|s| s.bg(ink(0.03)))
            .on_click(cx.listener(|page, _, _, cx| {
                page.create_workspace = !page.create_workspace;
                cx.notify();
            }))
            .flex()
            .flex_row()
            .items_start()
            .gap(px(14.0))
            .child(widgets::row_tile(theme, icons::BOT).mt(px(1.0)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(widgets::row_title(
                                theme,
                                "Create a Workspace for this project",
                            ))
                            .child(widgets::badge(theme, "Recommended")),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .line_height(px(17.5))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(
                                "Organize parallel topics, worktree delegation, and routines in one place. Switch between Projects and Workspaces anytime from the top-left Cypher logo.",
                            )),
                    ),
            )
            .child(widgets::toggle_switch(theme, on && has_folder).mt(px(3.0)))
            .into_any_element()
    }
}
