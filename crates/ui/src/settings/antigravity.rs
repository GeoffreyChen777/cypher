//! Settings → Providers → Antigravity (docs/design/antigravity.md §Q2,
//! §Q7, §9): the Antigravity row of the Providers page and its Manage
//! dialog.
//!
//! Device-scoped like the goal limits: the selected device's `agy`, which
//! Cypher runs as a third runtime over ACP. Off until the owner connects it:
//! Connect turns Antigravity on for that device (`SetAntigravityEnabled`)
//! and installs Cypher's agy plugin (agy's own `agy plugin install`), which
//! carries Cypher's permission policy; Disconnect removes the plugin and
//! turns it off again. Sign in runs agy's own `agy acp --login` in a
//! terminal (Cypher never sees a token); Sign out asks agy over ACP. Every
//! answer is the host's `AgyStatus`.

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
    /// The owner explicitly clicked Disconnect: suppresses auto-connect until
    /// they click Connect again.
    #[serde(default)]
    pub auto_connect_disabled: bool,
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
        _ => "Not installed. Install it with Homebrew: brew install --cask antigravity-cli".into(),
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

/// The dialog's Cypher plugin line: [`plugin_line`] while Antigravity is on
/// for this device, and "Not connected" while it is off (Connect turns it on
/// and installs the plugin; a plugin left installed while off is inert).
pub fn connection_line(status: &AgyStatus) -> (&'static str, &'static str) {
    if status.enabled {
        plugin_line(&status.plugin)
    } else {
        plugin_line("missing")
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
/// Antigravity dialog (agy depends on it): the composer's line while chats
/// can't start, else what it does for them. `None` from an older host.
pub fn permission_control_row(permission_control: Option<&str>) -> Option<&'static str> {
    match permission_control {
        Some("on") => Some("On \u{b7} Cypher decides every Antigravity tool call"),
        other => control_line(other),
    }
}

/// The Providers row's status pill: its colour key (the provider rows' own
/// `connected` | `signed_out` | `error` | `unverified`) and label. One
/// step at a time, the first that is missing: the app, a supported
/// version, the Runtime's driver, the connection (on + plugin), the
/// sign-in. iOS reads the same (`AntigravityStatus.rowStatus`).
pub fn row_status(status: &AgyStatus) -> (&'static str, &'static str) {
    if !status.installed {
        ("signed_out", "Not installed")
    } else if status.version.is_some() && !status.supported {
        ("error", "Update needed")
    } else if !status.runtime_ready {
        ("signed_out", "Needs Runtime update")
    } else if !status.enabled || status.plugin == "missing" {
        ("unverified", "Not connected")
    } else if status.plugin == "stale" {
        ("signed_out", "Reconnect needed")
    } else {
        match status.signed_in {
            Some(true) => ("connected", "Signed in"),
            Some(false) => ("signed_out", "Needs sign-in"),
            None => ("unverified", "Connected"),
        }
    }
}

/// The Providers row's caption: "Antigravity · <tier>" once a signed-in
/// probe named the account's tier, else what the row is.
pub fn row_detail(status: &AgyStatus) -> String {
    match status.tier.as_deref().filter(|t| !t.is_empty()) {
        Some(tier) if status.signed_in == Some(true) => format!("Antigravity \u{b7} {tier}"),
        _ => "Antigravity app".into(),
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

/// What the dialog's buttons do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyAction {
    /// Turn Antigravity on for the device and install (or update) Cypher's
    /// plugin.
    Connect,
    /// Remove the plugin and turn Antigravity off.
    Disconnect,
    SignIn,
    SignOut,
    /// Probe the sign-in (a short-lived agy, no prompt, no quota).
    Check,
}

impl AgyAction {
    /// The RPCs this action runs, in order, against `status`.
    pub fn steps(self, status: &AgyStatus) -> Vec<(&'static str, serde_json::Value)> {
        let none = serde_json::json!({});
        match self {
            Self::Connect => {
                let mut steps = Vec::new();
                if !status.enabled {
                    steps.push((
                        methods::SET_ANTIGRAVITY_ENABLED,
                        serde_json::json!({ "enabled": true }),
                    ));
                }
                if status.plugin != "connected" {
                    steps.push((methods::CONNECT_ANTIGRAVITY, none));
                }
                steps
            }
            Self::Disconnect => vec![
                (methods::DISCONNECT_ANTIGRAVITY, none),
                (
                    methods::SET_ANTIGRAVITY_ENABLED,
                    serde_json::json!({ "enabled": false }),
                ),
            ],
            Self::SignIn => vec![(methods::ANTIGRAVITY_SIGN_IN, none)],
            Self::SignOut => vec![(methods::ANTIGRAVITY_SIGN_OUT, none)],
            Self::Check => vec![(
                methods::GET_ANTIGRAVITY_STATUS,
                serde_json::json!({ "probe": true }),
            )],
        }
    }
}

/// The status an answer carries: the value itself, or `status` of an
/// `AntigravitySignIn` answer (`{signInCommand, status}`).
fn answer_status(value: &serde_json::Value) -> &serde_json::Value {
    value.get("status").unwrap_or(value)
}

/// The terminal sign-in command to launch from an RPC reply: ONLY an explicit
/// `AgyAction::SignIn` (`AntigravitySignIn`) `{signInCommand, status}` wrapper
/// may open Terminal. Every other RPC returns `AgyStatus` directly, whose own
/// top-level `signInCommand` is passive metadata and must never open Terminal.
fn sign_in_command_for(
    action: Option<AgyAction>,
    value: &serde_json::Value,
) -> Option<Vec<String>> {
    if action != Some(AgyAction::SignIn) || value.get("status").is_none() {
        return None;
    }
    value
        .get("signInCommand")
        .and_then(|c| serde_json::from_value::<Vec<String>>(c.clone()).ok())
}

/// Whether `AntigravityControl` should follow a status load/Connect with a
/// live sign-in probe (`GetAntigravityStatus { probe: true }`). Runs both
/// when Antigravity is already on and when the host is untouched (not
/// explicitly disconnected), so a locally signed-in `agy` CLI is detected
/// and connected automatically.
pub fn should_auto_probe(
    status: &AgyStatus,
    load: bool,
    enabling: bool,
    auto_probed: bool,
) -> bool {
    let already = auto_probed && !enabling;
    (load || enabling)
        && !already
        && status.installed
        && status.supported
        && status.runtime_ready
        && status.signed_in.is_none()
        && (status.enabled || !status.auto_connect_disabled)
}

pub struct AntigravityControl {
    state: Entity<AppState>,
    target: Entity<DeviceTarget>,
    generation: u64,
    status: Loadable<AgyStatus>,
    busy: Option<AgyAction>,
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
                page.load(cx);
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
        page.load(cx);
        page
    }

    /// The host's status once read; `None` while loading or when the host
    /// has no Antigravity (an older engine).
    pub fn status(&self) -> Option<&AgyStatus> {
        self.status.ready()
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    pub(crate) fn is_waiting_sign_in(&self) -> bool {
        self.waiting_sign_in
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(crate) fn connect(&mut self, cx: &mut Context<Self>) {
        self.act(AgyAction::Connect, cx);
    }

    pub(crate) fn sign_in(&mut self, cx: &mut Context<Self>) {
        self.act(AgyAction::SignIn, cx);
    }

    pub(crate) fn check(&mut self, cx: &mut Context<Self>) {
        self.act(AgyAction::Check, cx);
    }

    #[cfg(test)]
    pub(crate) fn waiting_sign_in(&self) -> bool {
        self.waiting_sign_in
    }

    #[cfg(test)]
    pub(crate) fn sign_in_hint(&self) -> Option<&str> {
        self.sign_in_hint.as_deref()
    }

    /// Read the status again (no probe).
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.run(None, cx);
    }

    /// Run `action` (or, with `None`, read the status), then fold the last
    /// answer in. Steps stop at the first that fails or reports an error.
    fn run(&mut self, action: Option<AgyAction>, cx: &mut Context<Self>) {
        let Ok(ticket) = self.target.read(cx).ticket(cx) else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let load = action.is_none();
        let steps = match (action, self.status.ready()) {
            (None, _) => vec![(methods::GET_ANTIGRAVITY_STATUS, serde_json::json!({}))],
            (Some(action), Some(status)) => action.steps(status),
            (Some(AgyAction::Check), None) => AgyAction::Check.steps(&placeholder()),
            (Some(_), None) => return,
        };
        if steps.is_empty() {
            return;
        }
        if load && !matches!(self.status, Loadable::Ready(_)) {
            self.status = Loadable::Loading;
        }
        self.busy = action;
        self.error = None;
        let enabling = action == Some(AgyAction::Connect);
        self.task = Some(cx.spawn(async move |this, cx| {
            let mut result = Err(String::new());
            for (method, params) in steps {
                result = engine
                    .client()
                    .call(method, ticket.params(params))
                    .await
                    .map_err(|e| e.to_string());
                let stop = match &result {
                    Ok(value) => answer_status(value)
                        .get("error")
                        .is_some_and(|e| !e.is_null()),
                    Err(_) => true,
                };
                if stop {
                    break;
                }
            }
            this.update(cx, |page, cx| {
                if !page.target.read(cx).matches(&ticket) {
                    return;
                }
                page.busy = None;
                let command = result
                    .as_ref()
                    .ok()
                    .and_then(|value| sign_in_command_for(action, value));
                let status = result.map(|value| {
                    serde_json::from_value::<AgyStatus>(answer_status(&value).clone())
                });
                match status {
                    Ok(Ok(status)) => page.apply(status, load, enabling, &ticket.id, cx),
                    Ok(Err(error)) => page.error = Some(error.to_string()),
                    Err(error) if load && !matches!(page.status, Loadable::Ready(_)) => {
                        page.status = Loadable::Error(format!("{}: {error}", ticket.label))
                    }
                    Err(error) => page.error = Some(error),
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

    /// Fold a fresh status in: remember the account, tell the composers and
    /// the picker, and probe the sign-in once Antigravity is found on.
    fn apply(
        &mut self,
        status: AgyStatus,
        load: bool,
        enabling: bool,
        device: &str,
        cx: &mut Context<Self>,
    ) {
        let changed = !matches!(&self.status, Loadable::Ready(old) if old == &status);
        if status.signed_in == Some(true) && self.waiting_sign_in {
            self.waiting_sign_in = false;
            self.sign_in_hint = None;
        }
        // The sign-in state is only known from a probe: run it once when the
        // page finds an installed, supported agy (either already on or
        // untouched so a signed-in local CLI connects automatically).
        let probe = should_auto_probe(&status, load, enabling, self.auto_probed);
        let status = {
            let mut last = LAST_ACCOUNT.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(signed_in) = status.signed_in {
                last.insert(device.to_owned(), (signed_in, status.tier.clone()));
            }
            with_last_account(status, last.get(device).cloned())
        };
        self.status = Loadable::Ready(status);
        // A fresh status (or an action's): composers re-read theirs when it
        // changed (round 6 N3).
        if changed {
            crate::pickers::bump_agy_control(cx);
        }
        if probe {
            self.auto_probed = true;
            cx.spawn(async move |this, cx| {
                this.update(cx, |page, cx| page.run(Some(AgyAction::Check), cx))
                    .ok();
            })
            .detach();
        }
        if changed && !load {
            // The picker's Antigravity group follows the host.
            crate::pickers::bump_harness_catalog(cx);
        }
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

    fn act(&mut self, action: AgyAction, cx: &mut Context<Self>) {
        if self.busy.is_some() || !self.target.read(cx).can_write(cx) {
            return;
        }
        self.run(Some(action), cx);
    }

    fn action(
        &self,
        theme: &Theme,
        id: &'static str,
        label: &'static str,
        action: AgyAction,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let busy = self.busy == Some(action);
        widgets::ghost_action(theme)
            .id(id)
            .debug_selector(move || format!("agy-{id}"))
            .text_color(theme.text)
            .hover(|s| widgets::ghost_hover(theme, s))
            .when(self.busy.is_some() && !busy, |el| el.opacity(0.45))
            .child(SharedString::from(if busy { "Working…" } else { label }))
            .on_click(cx.listener(move |page, _, _, cx| page.act(action, cx)))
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
            .px(px(16.0))
            .py(px(12.0))
            .border_t_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .gap(px(12.0))
    }
}

/// A status to plan a probe against before the first answer.
fn placeholder() -> AgyStatus {
    AgyStatus {
        enabled: false,
        runtime_ready: false,
        installed: false,
        agy_path: None,
        version: None,
        min_version: None,
        supported: false,
        plugin: String::new(),
        signed_in: None,
        tier: None,
        sign_in_command: None,
        error: None,
        permission_control: None,
        auto_connect_disabled: false,
    }
}

/// The Manage dialog's body (Settings → Providers → Antigravity): App,
/// Cypher plugin (Connect = on), Account, Permission control.
impl Render for AntigravityControl {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let Loadable::Ready(status) = self.status.clone() else {
            return div()
                .id("agy-dialog-body")
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(match &self.status {
                    Loadable::Error(error) => SharedString::from(error.clone()),
                    _ => "Checking Antigravity…".into(),
                })
                .into_any_element();
        };
        let install = div()
            .px(px(16.0))
            .py(px(12.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(Self::line(&theme, "App", install_line(&status)));
        let mut card = widgets::section_card(&theme)
            .id("agy-dialog-body")
            .mt_0()
            .child(install);
        if status.installed {
            let (plugin_state, plugin_action) = connection_line(&status);
            let action = if plugin_action == "Disconnect" {
                AgyAction::Disconnect
            } else {
                AgyAction::Connect
            };
            card = card.child(
                Self::row(&theme)
                    .child(Self::line(
                        &theme,
                        "Cypher plugin",
                        format!("{plugin_state} \u{b7} applies Cypher\u{2019}s permissions to Antigravity\u{2019}s tools"),
                    ))
                    .child(self.action(&theme, "plugin", plugin_action, action, cx)),
            );
        }
        if status.enabled && status.installed {
            let mut account =
                Self::row(&theme).child(Self::line(&theme, "Account", account_line(&status)));
            account = match status.signed_in {
                Some(true) => account.child(self.action(
                    &theme,
                    "sign-out",
                    "Sign out",
                    AgyAction::SignOut,
                    cx,
                )),
                Some(false) if !self.waiting_sign_in => {
                    account.child(self.action(&theme, "sign-in", "Sign in", AgyAction::SignIn, cx))
                }
                _ => account.child(self.action(
                    &theme,
                    "check",
                    if self.waiting_sign_in {
                        "Check again"
                    } else {
                        "Check"
                    },
                    AgyAction::Check,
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
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(card)
            .children(self.sign_in_hint.clone().map(|hint| {
                div()
                    .text_size(px(11.5))
                    .text_color(theme.text_muted)
                    .child(hint)
            }))
            .children(
                self.error
                    .clone()
                    .or_else(|| status.error.clone())
                    .map(|error| widgets::error_strip(&theme, error).mt_0()),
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
        assert!(install_line(&s).contains("brew install --cask antigravity-cli"));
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

    /// The Providers row: one state at a time, the first step missing, and
    /// the account's tier in its caption once signed in.
    #[test]
    fn the_provider_row_names_the_first_missing_step() {
        let row = |v: serde_json::Value| row_status(&status(v)).1;
        assert_eq!(
            row(serde_json::json!({"installed": false, "agyPath": null, "version": null})),
            "Not installed"
        );
        assert_eq!(
            row(serde_json::json!({"version": "1.4.0", "supported": false})),
            "Update needed"
        );
        assert_eq!(
            row(serde_json::json!({"runtimeReady": false})),
            "Needs Runtime update"
        );
        // Off reads as not connected, whatever plugin agy has (Connect is
        // what turns it on).
        assert_eq!(
            row(serde_json::json!({"enabled": false, "plugin": "connected"})),
            "Not connected"
        );
        assert_eq!(row(serde_json::json!({})), "Not connected");
        assert_eq!(
            row(serde_json::json!({"plugin": "stale"})),
            "Reconnect needed"
        );
        assert_eq!(row(serde_json::json!({"plugin": "connected"})), "Connected");
        assert_eq!(
            row(serde_json::json!({"plugin": "connected", "signedIn": false})),
            "Needs sign-in"
        );
        let signed_in = status(serde_json::json!({
            "plugin": "connected", "signedIn": true, "tier": "Google AI Ultra"
        }));
        assert_eq!(row_status(&signed_in), ("connected", "Signed in"));
        assert_eq!(row_detail(&signed_in), "Antigravity \u{b7} Google AI Ultra");
        assert_eq!(
            row_detail(&status(serde_json::json!({"signedIn": false, "tier": "x"}))),
            "Antigravity app"
        );
        assert_eq!(
            connection_line(&status(
                serde_json::json!({"enabled": false, "plugin": "connected"})
            )),
            ("Not connected", "Connect")
        );
    }

    /// Connect is the on switch: it turns Antigravity on (when off) and
    /// installs the plugin (when not connected); Disconnect undoes both.
    #[test]
    fn connect_turns_antigravity_on_and_disconnect_turns_it_off() {
        let names = |steps: Vec<(&'static str, serde_json::Value)>| {
            steps
                .into_iter()
                .map(|(m, p)| format!("{m} {p}"))
                .collect::<Vec<_>>()
        };
        let off = status(serde_json::json!({"enabled": false}));
        assert_eq!(
            names(AgyAction::Connect.steps(&off)),
            [
                "SetAntigravityEnabled {\"enabled\":true}",
                "ConnectAntigravity {}"
            ]
        );
        let legacy = status(serde_json::json!({"enabled": false, "plugin": "connected"}));
        assert_eq!(
            names(AgyAction::Connect.steps(&legacy)),
            ["SetAntigravityEnabled {\"enabled\":true}"]
        );
        let stale = status(serde_json::json!({"plugin": "stale"}));
        assert_eq!(
            names(AgyAction::Connect.steps(&stale)),
            ["ConnectAntigravity {}"]
        );
        assert_eq!(
            names(AgyAction::Disconnect.steps(&stale)),
            [
                "DisconnectAntigravity {}",
                "SetAntigravityEnabled {\"enabled\":false}"
            ]
        );
        assert_eq!(
            names(AgyAction::Check.steps(&stale)),
            ["GetAntigravityStatus {\"probe\":true}"]
        );
        // A sign-in answer carries its status under `status`.
        let answer = serde_json::json!({"signInCommand": ["agy"], "status": {"enabled": true}});
        assert_eq!(answer_status(&answer)["enabled"], true);
        let plain = serde_json::json!({"enabled": false});
        assert_eq!(answer_status(&plain)["enabled"], false);
    }

    /// Regression test: `GetAntigravityStatus` (and Connect/Disconnect/Check/
    /// SignOut) always carry `AgyStatus.signInCommand` at top level. Only an
    /// explicit `AgyAction::SignIn` wrapped `{signInCommand, status}` reply
    /// may launch Terminal.
    #[test]
    fn sign_in_command_only_fires_on_sign_in_action() {
        let bare_status = serde_json::json!({
            "enabled": true,
            "installed": true,
            "signInCommand": ["/opt/homebrew/bin/agy", "acp", "--login"],
        });
        for action in [
            None,
            Some(AgyAction::Check),
            Some(AgyAction::Connect),
            Some(AgyAction::Disconnect),
            Some(AgyAction::SignOut),
            Some(AgyAction::SignIn),
        ] {
            assert_eq!(
                sign_in_command_for(action, &bare_status),
                None,
                "bare AgyStatus must never launch Terminal for {action:?}"
            );
        }
        let wrapped = serde_json::json!({
            "signInCommand": ["/opt/homebrew/bin/agy", "acp", "--login"],
            "status": bare_status,
        });
        for action in [
            None,
            Some(AgyAction::Check),
            Some(AgyAction::Connect),
            Some(AgyAction::Disconnect),
            Some(AgyAction::SignOut),
        ] {
            assert_eq!(sign_in_command_for(action, &wrapped), None);
        }
        assert_eq!(
            sign_in_command_for(Some(AgyAction::SignIn), &wrapped),
            Some(vec![
                "/opt/homebrew/bin/agy".into(),
                "acp".into(),
                "--login".into()
            ])
        );
        // ACP authenticate path returns `{status}` with no signInCommand.
        let acp_only = serde_json::json!({ "status": bare_status });
        assert_eq!(
            sign_in_command_for(Some(AgyAction::SignIn), &acp_only),
            None
        );
    }

    #[test]
    fn auto_probe_runs_for_untouched_hosts_and_skips_disconnected() {
        let untouched = status(serde_json::json!({
            "enabled": false,
            "autoConnectDisabled": false,
        }));
        assert!(should_auto_probe(&untouched, true, false, false));
        assert!(!should_auto_probe(&untouched, true, false, true));

        let disconnected = status(serde_json::json!({
            "enabled": false,
            "autoConnectDisabled": true,
        }));
        assert!(!should_auto_probe(&disconnected, true, false, false));
        // Clicking Connect re-enables and probes even if an earlier load probed.
        let enabled = status(serde_json::json!({ "enabled": true }));
        assert!(should_auto_probe(&enabled, false, true, true));

        let unsupported = status(serde_json::json!({
            "enabled": false,
            "supported": false,
        }));
        assert!(!should_auto_probe(&unsupported, true, false, false));

        let old_rt = status(serde_json::json!({
            "enabled": false,
            "runtimeReady": false,
        }));
        assert!(!should_auto_probe(&old_rt, true, false, false));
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
            assert_eq!(row_status(&s).1, case["row"].as_str().unwrap(), "{name}");
            assert_eq!(
                row_detail(&s),
                case["rowDetail"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(
                connection_line(&s).0,
                case["connection"].as_str().unwrap(),
                "{name}"
            );
        }
    }
}
