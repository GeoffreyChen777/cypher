//! Settings → Agents → Antigravity (beta) (docs/design/antigravity.md §Q2,
//! §Q7, §9).
//!
//! Device-scoped like the goal limits: the selected device's `agy`, which
//! Cypher runs as a third runtime over ACP. Off by default. Turning it on
//! needs agy installed there and a Runtime with the agy driver; Connect
//! installs Cypher's agy plugin (agy's own `agy plugin install`), which
//! carries Cypher's permission policy; Sign in runs agy's own
//! `agy acp --login` in a terminal (Cypher never sees a token); Sign out
//! asks agy over ACP. Every answer is the host's `AgyStatus`.

use cypher_rpc::methods;
use gpui::{
    Context, Entity, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use serde::Deserialize;

use super::device_target::DeviceTarget;
use super::widgets;
use crate::{kit::popover::Loadable, kit::theme::Theme, state::AppState};

/// The host's `AgyStatus` (`crates/engine/src/rpc/antigravity.rs`); every
/// key is always present.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyStatus {
    pub enabled: bool,
    #[serde(default)]
    pub runtime_ready: bool,
    pub installed: bool,
    #[serde(default)]
    pub agy_path: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub min_version: Option<String>,
    #[serde(default)]
    pub supported: bool,
    /// `connected` | `stale` | `missing`.
    #[serde(default)]
    pub plugin: String,
    /// `None`: not probed yet.
    #[serde(default)]
    pub signed_in: Option<bool>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub sign_in_command: Option<Vec<String>>,
    #[serde(default)]
    pub error: Option<String>,
    /// `on` | `off` | `unavailable`: whether agy chats can start here at
    /// all (the host's permission control); `None` from an older host.
    #[serde(default)]
    pub permission_control: Option<String>,
}

/// Why this device's Antigravity chats can't start yet, said before the
/// first send (the driver refuses every agy start while Cypher's permission
/// control can't enforce; fail-closed): `None` when it can, or the host
/// doesn't say. The phone says the same (HarnessCatalog.swift
/// `antigravityControlNote`).
pub fn control_line(permission_control: Option<&str>) -> Option<&'static str> {
    match permission_control {
        Some("off") => Some(
            "Antigravity chats start only while permission control is on: Cypher decides every Antigravity tool call.",
        ),
        Some("unavailable") => Some(
            "Antigravity chats can\u{2019}t start on this device: its permission control can\u{2019}t sandbox here.",
        ),
        _ => None,
    }
}

/// How the install line reads: the detected binary, or how to get it.
pub fn install_line(status: &AgyStatus) -> String {
    match (&status.version, &status.agy_path, status.installed) {
        (Some(version), Some(path), true) if status.supported => format!("{version} · {path}"),
        (Some(version), _, true) => format!(
            "{version} is older than this Cypher supports ({}). Update Antigravity.",
            status.min_version.as_deref().unwrap_or("1.5.25")
        ),
        (None, Some(path), true) => path.clone(),
        _ => "Not installed. Install it with Homebrew: brew install --cask antigravity".into(),
    }
}

/// The plugin line and the one action it offers.
pub fn plugin_line(plugin: &str) -> (&'static str, &'static str) {
    match plugin {
        "connected" => ("Connected", "Disconnect"),
        "stale" => ("Out of date", "Reconnect"),
        _ => ("Not connected", "Connect"),
    }
}

/// The account line: signed in (with the tier agy reports), signed out, or
/// not checked yet.
pub fn account_line(status: &AgyStatus) -> String {
    match status.signed_in {
        Some(true) => match status.tier.as_deref().filter(|t| !t.is_empty()) {
            Some(tier) => format!("Signed in · {tier}"),
            None => "Signed in".into(),
        },
        Some(false) => "Signed out".into(),
        None => "Not checked".into(),
    }
}

/// The Settings row for the host's permission control, always shown in the
/// Antigravity block (agy depends on it): the composer's line while chats
/// can't start, else what it does for them. `None` from an older host.
pub fn permission_control_row(permission_control: Option<&str>) -> Option<&'static str> {
    match permission_control {
        Some("on") => Some("On \u{b7} Cypher decides every Antigravity tool call"),
        other => control_line(other),
    }
}

/// The last account state each device's probe found, so a revisit shows it
/// while the page checks again instead of "Not checked" (audit A17). Keyed by
/// device id; this process only, never written anywhere.
static LAST_ACCOUNT: std::sync::LazyLock<std::sync::Mutex<LastAccounts>> =
    std::sync::LazyLock::new(Default::default);

/// Device id → (signed in, tier), as the last probe found them.
type LastAccounts = std::collections::HashMap<String, (bool, Option<String>)>;

/// The host's status with the account filled from `last` when the host
/// hasn't probed yet (`signed_in: None`); a probed answer always wins.
pub fn with_last_account(mut status: AgyStatus, last: Option<(bool, Option<String>)>) -> AgyStatus {
    if status.signed_in.is_none()
        && let Some((signed_in, tier)) = last
    {
        status.signed_in = Some(signed_in);
        if status.tier.is_none() {
            status.tier = tier;
        }
    }
    status
}

/// The shell line that runs agy's own sign-in in a terminal.
pub fn shell_line(command: &[String]) -> String {
    command
        .iter()
        .map(|part| {
            if part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "/._-+=:@".contains(c))
            {
                part.clone()
            } else {
                format!("'{}'", part.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Open a terminal on this computer running `line`. macOS opens a
/// `.command` file in Terminal; elsewhere the desktop's terminal emulator.
fn open_terminal(line: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let path = std::env::temp_dir().join(format!(
            "cypher-antigravity-sign-in-{}.command",
            std::process::id()
        ));
        let script = format!(
            "#!/bin/sh\n{line}\necho\necho 'Done. Return to Cypher and choose Check again.'\n"
        );
        std::fs::write(&path, script).map_err(|e| e.to_string())?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        std::process::Command::new("open")
            .arg(&path)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::process::Command::new("x-terminal-emulator")
            .args(["-e", "sh", "-c", line])
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

pub struct AntigravityControl {
    state: Entity<AppState>,
    target: Entity<DeviceTarget>,
    generation: u64,
    status: Loadable<AgyStatus>,
    busy: Option<&'static str>,
    error: Option<String>,
    /// The sign-in line for a device this computer can't open a terminal
    /// on (another device), or after a terminal failed to open.
    sign_in_hint: Option<String>,
    waiting_sign_in: bool,
    auto_probed: bool,
    task: Option<Task<()>>,
    _target_observer: Subscription,
}

impl AntigravityControl {
    pub fn new(
        state: Entity<AppState>,
        target: Entity<DeviceTarget>,
        cx: &mut Context<Self>,
    ) -> Self {
        let generation = target.read(cx).generation();
        let target_observer = cx.observe(&target, |page: &mut Self, target, cx| {
            let generation = target.read(cx).generation();
            if generation != page.generation {
                page.generation = generation;
                page.status = Loadable::Idle;
                page.busy = None;
                page.error = None;
                page.sign_in_hint = None;
                page.waiting_sign_in = false;
                page.auto_probed = false;
                page.task = None;
                page.call(methods::GET_ANTIGRAVITY_STATUS, serde_json::json!({}), cx);
            }
            cx.notify();
        });
        let mut page = Self {
            state,
            target,
            generation,
            status: Loadable::Idle,
            busy: None,
            error: None,
            sign_in_hint: None,
            waiting_sign_in: false,
            auto_probed: false,
            task: None,
            _target_observer: target_observer,
        };
        page.call(methods::GET_ANTIGRAVITY_STATUS, serde_json::json!({}), cx);
        page
    }

    fn call(&mut self, method: &'static str, params: serde_json::Value, cx: &mut Context<Self>) {
        let Ok(ticket) = self.target.read(cx).ticket(cx) else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let load = method == methods::GET_ANTIGRAVITY_STATUS;
        if load && !matches!(self.status, Loadable::Ready(_)) {
            self.status = Loadable::Loading;
        }
        if !load || params.get("probe").is_some() {
            self.busy = Some(method);
        }
        self.error = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(method, ticket.params(params)).await;
            this.update(cx, |page, cx| {
                if !page.target.read(cx).matches(&ticket) {
                    return;
                }
                page.busy = None;
                // AntigravitySignIn answers `{signInCommand, status}`.
                let (status, command) = match result {
                    Ok(value) if value.get("status").is_some() => (
                        Ok(value["status"].clone()),
                        value
                            .get("signInCommand")
                            .and_then(|c| serde_json::from_value::<Vec<String>>(c.clone()).ok()),
                    ),
                    other => (other, None),
                };
                match status.map(serde_json::from_value::<AgyStatus>) {
                    Ok(Ok(status)) => {
                        let changed = !matches!(
                            &page.status,
                            Loadable::Ready(old) if old == &status
                        );
                        // The sign-in state is only known from a probe (a
                        // short-lived agy, no prompt, no quota): run it once
                        // when the page first finds Antigravity on.
                        let probe = (load || method == methods::SET_ANTIGRAVITY_ENABLED)
                            && !page.auto_probed
                            && status.enabled
                            && status.installed
                            && status.signed_in.is_none();
                        let status = {
                            let mut last = LAST_ACCOUNT.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(signed_in) = status.signed_in {
                                last.insert(ticket.id.clone(), (signed_in, status.tier.clone()));
                            }
                            with_last_account(status, last.get(&ticket.id).cloned())
                        };
                        page.status = Loadable::Ready(status);
                        // A fresh status (or an action's): composers re-read
                        // theirs when it changed (round 6 N3).
                        if changed {
                            crate::pickers::bump_agy_control(cx);
                        }
                        if probe {
                            page.auto_probed = true;
                            cx.spawn(async move |this, cx| {
                                this.update(cx, |page, cx| {
                                    page.call(
                                        methods::GET_ANTIGRAVITY_STATUS,
                                        serde_json::json!({ "probe": true }),
                                        cx,
                                    )
                                })
                                .ok();
                            })
                            .detach();
                        }
                        if changed && !load {
                            // The picker's Antigravity group follows the host.
                            crate::pickers::bump_harness_catalog(cx);
                        }
                    }
                    Ok(Err(error)) => page.error = Some(error.to_string()),
                    Err(error) if load && !matches!(page.status, Loadable::Ready(_)) => {
                        page.status = Loadable::Error(format!("{}: {error}", ticket.label))
                    }
                    Err(error) => page.error = Some(error.to_string()),
                }
                if load && page.waiting_sign_in {
                    page.waiting_sign_in = false;
                    crate::pickers::bump_harness_catalog(cx);
                }
                if let Some(command) = command {
                    page.start_sign_in(&command, ticket.local);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn start_sign_in(&mut self, command: &[String], local: bool) {
        let line = shell_line(command);
        self.waiting_sign_in = true;
        if !local {
            self.sign_in_hint = Some(format!("Run this on that device, then Check again: {line}"));
            return;
        }
        match open_terminal(&line) {
            Ok(()) => self.sign_in_hint = None,
            Err(error) => {
                tracing::warn!(%error, "could not open a terminal for agy sign-in");
                self.sign_in_hint =
                    Some(format!("Run this in a terminal, then Check again: {line}"));
            }
        }
    }

    fn act(&mut self, method: &'static str, params: serde_json::Value, cx: &mut Context<Self>) {
        if self.busy.is_some() || !self.target.read(cx).can_write(cx) {
            return;
        }
        self.call(method, params, cx);
    }

    fn action(
        &self,
        theme: &Theme,
        id: &'static str,
        label: &'static str,
        method: &'static str,
        params: serde_json::Value,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let busy = self.busy == Some(method);
        widgets::ghost_action(theme)
            .id(id)
            .debug_selector(move || format!("agy-{id}"))
            .text_color(theme.text)
            .hover(|s| widgets::ghost_hover(theme, s))
            .when(self.busy.is_some() && !busy, |el| el.opacity(0.45))
            .child(SharedString::from(if busy { "Working…" } else { label }))
            .on_click(cx.listener(move |page, _, _, cx| page.act(method, params.clone(), cx)))
    }

    fn line(theme: &Theme, title: &'static str, value: String) -> gpui::Div {
        div()
            .flex_1()
            .min_w_0()
            .child(widgets::row_title(theme, title))
            .child(
                div()
                    .mt(px(3.0))
                    .text_size(px(11.5))
                    .line_height(px(16.0))
                    .text_color(theme.text_muted)
                    .child(value),
            )
    }

    fn row(theme: &Theme) -> gpui::Div {
        div()
            .px(px(20.0))
            .py(px(14.0))
            .border_t_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .gap(px(12.0))
    }
}

impl Render for AntigravityControl {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let Loadable::Ready(status) = self.status.clone() else {
            return widgets::section_card(&theme)
                .mt(px(24.0))
                .p(px(16.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child(match &self.status {
                            Loadable::Error(error) => SharedString::from(error.clone()),
                            _ => "Checking Antigravity…".into(),
                        }),
                )
                .into_any_element();
        };
        let enabled = status.enabled;
        let header = div()
            .id("agy-enabled")
            .debug_selector(|| "agy-enabled".into())
            .px(px(20.0))
            .py(px(18.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .cursor_pointer()
            .on_click(cx.listener(move |page, _, _, cx| {
                page.act(
                    methods::SET_ANTIGRAVITY_ENABLED,
                    serde_json::json!({ "enabled": !enabled }),
                    cx,
                )
            }))
            .child(widgets::row_tile(&theme, crate::kit::icons::ANTIGRAVITY_MARK))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(widgets::row_title(&theme, "Antigravity"))
                            .child(widgets::badge(&theme, "Beta")),
                    )
                    .child(
                        div()
                            .mt(px(3.0))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child("Run chats on this device\u{2019}s Antigravity, with your own sign-in"),
                    ),
            )
            .child(widgets::toggle_switch(&theme, enabled));
        let install = Self::row(&theme).child(Self::line(&theme, "App", install_line(&status)));
        let mut card = widgets::section_card(&theme)
            .mt(px(24.0))
            .child(header)
            .child(install);
        if enabled && status.installed {
            let (plugin_state, plugin_action) = plugin_line(&status.plugin);
            let plugin_method = if plugin_action == "Disconnect" {
                methods::DISCONNECT_ANTIGRAVITY
            } else {
                methods::CONNECT_ANTIGRAVITY
            };
            card = card.child(
                Self::row(&theme)
                    .child(Self::line(
                        &theme,
                        "Cypher plugin",
                        format!("{plugin_state} \u{b7} applies Cypher\u{2019}s permissions to Antigravity\u{2019}s tools"),
                    ))
                    .child(self.action(
                        &theme,
                        "plugin",
                        plugin_action,
                        plugin_method,
                        serde_json::json!({}),
                        cx,
                    )),
            );
            let mut account =
                Self::row(&theme).child(Self::line(&theme, "Account", account_line(&status)));
            account = match status.signed_in {
                Some(true) => account.child(self.action(
                    &theme,
                    "sign-out",
                    "Sign out",
                    methods::ANTIGRAVITY_SIGN_OUT,
                    serde_json::json!({}),
                    cx,
                )),
                Some(false) if !self.waiting_sign_in => account.child(self.action(
                    &theme,
                    "sign-in",
                    "Sign in",
                    methods::ANTIGRAVITY_SIGN_IN,
                    serde_json::json!({}),
                    cx,
                )),
                _ => account.child(self.action(
                    &theme,
                    "check",
                    if self.waiting_sign_in {
                        "Check again"
                    } else {
                        "Check"
                    },
                    methods::GET_ANTIGRAVITY_STATUS,
                    serde_json::json!({ "probe": true }),
                    cx,
                )),
            };
            card = card.child(account);
            // Said once, here, before any send: the way to turn it on is
            // Settings → Permissions for this same device.
            if let Some(line) = permission_control_row(status.permission_control.as_deref()) {
                card = card.child(
                    Self::row(&theme)
                        .id("agy-permission-control")
                        .debug_selector(|| "agy-permission-control".into())
                        .child(Self::line(&theme, "Permission control", line.into()))
                        .child(
                            widgets::ghost_action(&theme)
                                .id("agy-open-permissions")
                                .debug_selector(|| "agy-open-permissions".into())
                                .text_color(theme.text)
                                .hover(|s| widgets::ghost_hover(&theme, s))
                                .child("Open Permissions")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(
                                        Box::new(crate::shell::menus::OpenPermissionSettings),
                                        cx,
                                    )
                                }),
                        ),
                );
            }
        }
        card.children(self.sign_in_hint.clone().map(|hint| {
            div()
                .px(px(20.0))
                .pb(px(14.0))
                .text_size(px(11.5))
                .text_color(theme.text_muted)
                .child(hint)
        }))
        .children(
            self.error
                .clone()
                .or_else(|| status.error.clone())
                .map(|error| {
                    div()
                        .px(px(20.0))
                        .pb(px(14.0))
                        .child(widgets::error_strip(&theme, error))
                }),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(value: serde_json::Value) -> AgyStatus {
        let mut base = serde_json::json!({
            "enabled": true, "runtimeReady": true, "installed": true,
            "agyPath": "/opt/homebrew/bin/agy", "version": "1.5.25", "minVersion": "1.5.25",
            "supported": true, "plugin": "missing", "pluginInstalled": null,
            "pluginWant": "1.5.2.8", "signedIn": null, "tier": null, "methods": [],
            "signInCommand": null, "error": null
        });
        for (key, v) in value.as_object().unwrap() {
            base[key] = v.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn the_hosts_status_reads_as_three_lines() {
        let s = status(serde_json::json!({}));
        assert_eq!(install_line(&s), "1.5.25 · /opt/homebrew/bin/agy");
        assert_eq!(plugin_line(&s.plugin), ("Not connected", "Connect"));
        assert_eq!(account_line(&s), "Not checked");
        let s = status(
            serde_json::json!({"signedIn": true, "tier": "free-tier", "plugin": "connected"}),
        );
        assert_eq!(account_line(&s), "Signed in · free-tier");
        assert_eq!(plugin_line(&s.plugin), ("Connected", "Disconnect"));
        assert_eq!(plugin_line("stale").1, "Reconnect");
        let s = status(serde_json::json!({"signedIn": false}));
        assert_eq!(account_line(&s), "Signed out");
        let s = status(serde_json::json!({"installed": false, "agyPath": null, "version": null}));
        assert!(install_line(&s).contains("brew install --cask antigravity"));
        let s = status(serde_json::json!({"version": "1.4.0", "supported": false}));
        assert!(install_line(&s).starts_with("1.4.0 is older"));
    }

    /// agy chats can't start while permission control is off or can't
    /// sandbox: the page says so (once) before any send; nothing when it is
    /// on or an older host doesn't say.
    #[test]
    fn the_permission_control_line_shows_only_when_agy_cant_start() {
        let s = status(serde_json::json!({"permissionControl": "off"}));
        assert_eq!(
            control_line(s.permission_control.as_deref()),
            Some(
                "Antigravity chats start only while permission control is on: Cypher decides every Antigravity tool call."
            )
        );
        assert!(
            control_line(Some("unavailable"))
                .is_some_and(|line| line.contains("can\u{2019}t sandbox here"))
        );
        assert_eq!(control_line(Some("on")), None);
        let old_host = status(serde_json::json!({}));
        assert_eq!(old_host.permission_control, None);
        assert_eq!(control_line(old_host.permission_control.as_deref()), None);
        // The tier as the host now reports it (its name).
        let s = status(serde_json::json!({"signedIn": true, "tier": "Antigravity Starter Quota"}));
        assert_eq!(account_line(&s), "Signed in · Antigravity Starter Quota");
    }

    #[test]
    fn the_sign_in_line_quotes_only_what_needs_it() {
        let line = shell_line(&[
            "/Users/a b/.local/bin/agy".into(),
            "acp".into(),
            "--login".into(),
        ]);
        assert_eq!(line, "'/Users/a b/.local/bin/agy' acp --login");
    }

    /// Audit A17: the Antigravity block always has a permission-control row
    /// (agy depends on it), and a revisit shows the last account state while
    /// the page checks again, never "Not checked".
    #[test]
    fn the_block_keeps_the_last_account_and_a_permission_control_row() {
        assert_eq!(
            permission_control_row(Some("on")),
            Some("On \u{b7} Cypher decides every Antigravity tool call")
        );
        assert_eq!(
            permission_control_row(Some("off")),
            control_line(Some("off"))
        );
        assert_eq!(permission_control_row(None), None);

        let unprobed = status(serde_json::json!({"signedIn": null, "tier": null}));
        assert_eq!(account_line(&unprobed), "Not checked");
        let shown = with_last_account(unprobed, Some((true, Some("Google AI Ultra".into()))));
        assert_eq!(account_line(&shown), "Signed in \u{b7} Google AI Ultra");
        // A probed answer wins over the remembered one.
        let probed = status(serde_json::json!({"signedIn": false}));
        let shown = with_last_account(probed, Some((true, None)));
        assert_eq!(account_line(&shown), "Signed out");
    }

    /// protocol/vectors/agy-status-lines-v1.json: the rows read the same on
    /// the desktop and the phone (iOS `AntigravitySettingsTests`).
    #[test]
    fn agy_status_line_vectors() {
        let v: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../protocol/vectors/agy-status-lines-v1.json"
        ))
        .unwrap();
        let cases = v["cases"].as_array().unwrap();
        assert!(cases.len() >= 5);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let mut json = v["base"].clone();
            for (key, value) in case["status"].as_object().unwrap() {
                json[key] = value.clone();
            }
            let s: AgyStatus = serde_json::from_value(json).unwrap();
            assert_eq!(
                install_line(&s),
                case["install"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(
                plugin_line(&s.plugin).0,
                case["plugin"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(
                account_line(&s),
                case["account"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(
                permission_control_row(s.permission_control.as_deref()),
                case["permissionControl"].as_str(),
                "{name}"
            );
        }
    }
}
