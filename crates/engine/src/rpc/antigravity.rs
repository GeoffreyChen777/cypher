//! Settings → Providers → Antigravity (beta) (docs/design/antigravity.md §Q2,
//! §Q7): status, the off-by-default switch (the desktop's Connect turns it
//! on, Disconnect off), Cypher's agy plugin
//! (Connect/Disconnect) and agy's own sign-in. Cypher never sees a
//! credential: sign-in is `agy acp --login` in a terminal, or ACP
//! `authenticate` through the driver, where agy opens the browser itself.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use cypher_harness::agy::detect;
use cypher_harness::agy::probe::ProbeReply;

use super::*;

/// What `GetAntigravityStatus` (and every other Antigravity RPC) answers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyStatus {
    /// Antigravity is on for this device (Settings → Providers →
    /// Antigravity: connected).
    pub enabled: bool,
    /// This device's Runtime carries the agy driver.
    pub runtime_ready: bool,
    /// The owner's agy was found.
    pub installed: bool,
    pub agy_path: Option<String>,
    /// `agy --version`.
    pub version: Option<String>,
    /// The oldest agy this release supports.
    pub min_version: String,
    /// `version` is at least `min_version`.
    pub supported: bool,
    /// Cypher's plugin in agy: `connected`, `stale` or `missing`.
    pub plugin: String,
    pub plugin_installed: Option<String>,
    pub plugin_want: Option<String>,
    /// agy's sign-in state; `None` until a probe asked.
    pub signed_in: Option<bool>,
    /// agy's account tier from a probe: its name ("Antigravity Starter
    /// Quota") or, when agy gives none, its id (`free-tier`).
    pub tier: Option<String>,
    /// The sign-in methods agy offers (ACP `authenticate` ids) when signed
    /// out.
    #[serde(default)]
    pub methods: Vec<String>,
    /// The command the desktop runs in a terminal to sign in.
    pub sign_in_command: Option<Vec<String>>,
    /// What the last action or probe reported, if it failed.
    pub error: Option<String>,
    /// Whether agy chats can start here at all ([`permission_control`]):
    /// `on`, `off` or `unavailable`; `None` when this device has no Pi
    /// Runtime to ask. Clients say so before the first send.
    #[serde(default)]
    pub permission_control: Option<String>,
    /// The owner explicitly clicked Disconnect (`harness-prefs.json`
    /// `"antigravity": false`): suppresses auto-connect until they click
    /// Connect again.
    #[serde(default)]
    pub auto_connect_disabled: bool,
}

/// The precondition the agy driver enforces before it starts agy
/// (pi-runtime/agy-driver/driver.ts `start`: `permissions.status.available`):
/// Cypher's permission control must be on (`permissions.json` `enabled`)
/// and able to sandbox here (`landstrip doctor`). `off` when it is off,
/// `unavailable` when it is on but can't enforce, else `on`.
pub fn permission_control(snapshot: &crate::pi::permissions::PiPermissionSnapshot) -> &'static str {
    if !snapshot.settings.enabled {
        "off"
    } else if !(snapshot.status.installed && snapshot.status.sandbox_available) {
        "unavailable"
    } else {
        "on"
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusParams {
    #[serde(default)]
    probe: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnabledParams {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignInParams {
    #[serde(default)]
    method: Option<String>,
}

/// The status as files and the setting say (no spawn but `agy --version`).
async fn status(rpc: &EngineRpc) -> AgyStatus {
    let registry = &rpc.registry;
    let harness = registry.agy();
    let agy = harness.as_ref().and_then(|h| h.agy_path());
    let version = match &agy {
        Some(path) => detect::agy_version(path).await,
        None => None,
    };
    // `landstrip doctor` spawns a process: off the runtime threads.
    let control = match rpc.pi_runtime() {
        Ok(runtime) => {
            let paths = runtime.paths().clone();
            crate::util::off_runtime(move || crate::pi::permissions::load(&paths))
                .await
                .ok()
                .map(|snapshot| permission_control(&snapshot).to_owned())
        }
        Err(_) => None,
    };
    let plugin = harness
        .as_ref()
        .and_then(|h| h.plugins_home())
        .or_else(detect::home_dir)
        .map(|home| {
            detect::plugin_status(
                &home,
                harness.as_ref().and_then(|h| h.plugin_bundle()).as_deref(),
            )
        });
    AgyStatus {
        enabled: registry.agy_enabled(),
        runtime_ready: harness.as_ref().is_some_and(|h| h.driver_present()),
        installed: agy.is_some(),
        agy_path: agy.as_ref().map(|p| p.display().to_string()),
        supported: version
            .as_deref()
            .is_some_and(|v| detect::version_at_least(v, detect::MIN_AGY_VERSION)),
        version,
        min_version: detect::MIN_AGY_VERSION.into(),
        plugin: plugin
            .as_ref()
            .map_or_else(|| "missing".to_owned(), |p| p.state.clone()),
        plugin_installed: plugin.as_ref().and_then(|p| p.installed.clone()),
        plugin_want: plugin.and_then(|p| p.want),
        signed_in: None,
        tier: None,
        methods: Vec::new(),
        sign_in_command: agy
            .as_ref()
            .map(|p| vec![p.display().to_string(), "acp".into(), "--login".into()]),
        error: None,
        permission_control: control,
        auto_connect_disabled: registry.agy_explicitly_disabled(),
    }
}

/// Fold a probe driver's answer into `status`.
fn apply(status: &mut AgyStatus, reply: Result<ProbeReply, cypher_harness::HarnessError>) {
    match reply {
        Ok(ProbeReply::Models(frame)) => {
            status.signed_in = Some(true);
            // Settings shows the tier's name when agy gives one.
            status.tier =
                cypher_harness::agy::agy_tier(&frame).map(|tier| tier.name.unwrap_or(tier.id));
        }
        Ok(ProbeReply::Auth { signed_in, methods }) => {
            status.signed_in = Some(signed_in);
            status.methods = methods;
        }
        Ok(ProbeReply::Plugin { state, want }) => {
            status.plugin = state;
            status.plugin_want = want.or(status.plugin_want.take());
        }
        Err(err) => status.error = Some(err.to_string()),
    }
}

pub(super) async fn get_status(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: StatusParams = parse_params(params)?;
    let mut out = status(rpc).await;
    if p.probe
        && out.runtime_ready
        && out.installed
        && let Some(outcome) = rpc.registry.probe_and_auto_connect_agy(false).await
    {
        // Re-read status after the probe so auto-connect's plugin install and
        // enabled flip are reflected in this very response.
        out = status(rpc).await;
        apply(&mut out, outcome.reply);
        if out.error.is_none() {
            out.error = outcome.plugin_error;
        }
    }
    RpcReply::value(&out)
}

pub(super) async fn set_enabled(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: EnabledParams = parse_params(params)?;
    rpc.registry
        .set_agy_enabled(p.enabled)
        .map_err(RpcError::Failed)?;
    RpcReply::value(&status(rpc).await)
}

/// Connect (`on`) installs Cypher's plugin into agy; Disconnect removes it.
pub(super) async fn connect(rpc: &EngineRpc, on: bool) -> Result<RpcReply, RpcError> {
    let harness = rpc
        .registry
        .agy()
        .ok_or_else(|| RpcError::Failed(cypher_harness::agy::NEEDS_RUNTIME_UPDATE.into()))?;
    let agy = harness
        .agy_path()
        .ok_or_else(|| RpcError::Failed(cypher_harness::agy::AGY_NOT_INSTALLED.into()))?;
    let result = if on {
        let bundle = harness
            .plugin_bundle()
            .ok_or_else(|| RpcError::Failed(cypher_harness::agy::NEEDS_RUNTIME_UPDATE.into()))?;
        detect::connect_plugin(&agy, &bundle).await
    } else {
        detect::disconnect_plugin(&agy).await
    };
    let mut out = status(rpc).await;
    if let Err(err) = result {
        out.error = Some(err);
    }
    RpcReply::value(&out)
}

pub(super) async fn sign_in(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: SignInParams = parse_params(params)?;
    let mut out = status(rpc).await;
    let Some(method) = p.method.filter(|m| !m.trim().is_empty()) else {
        // The terminal path: the desktop runs `signInCommand` and asks for
        // the status (with `probe`) when it exits.
        return RpcReply::value(&serde_json::json!({
            "signInCommand": out.sign_in_command,
            "status": out,
        }));
    };
    let harness = rpc
        .registry
        .agy()
        .ok_or_else(|| RpcError::Failed(cypher_harness::agy::NEEDS_RUNTIME_UPDATE.into()))?;
    apply(&mut out, harness.sign_in(&method).await);
    RpcReply::value(&serde_json::json!({ "status": out }))
}

pub(super) async fn sign_out(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    let harness = rpc
        .registry
        .agy()
        .ok_or_else(|| RpcError::Failed(cypher_harness::agy::NEEDS_RUNTIME_UPDATE.into()))?;
    let mut out = status(rpc).await;
    apply(&mut out, harness.sign_out().await);
    RpcReply::value(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// agy chats start only where the policy can enforce (the driver's
    /// rule): the status says which way that falls, before any send.
    #[test]
    fn permission_control_follows_the_drivers_start_rule() {
        use crate::pi::permissions::{
            PiPermissionSettings, PiPermissionSnapshot, PiPermissionStatus,
        };
        let snapshot = |enabled: bool, installed: bool, sandbox: bool| PiPermissionSnapshot {
            settings: PiPermissionSettings {
                enabled,
                ..Default::default()
            },
            status: PiPermissionStatus {
                installed,
                sandbox_available: sandbox,
                implementation: None,
                error: None,
                reviewer: None,
                problem: None,
            },
            unreadable: false,
        };
        assert_eq!(permission_control(&snapshot(false, true, true)), "off");
        assert_eq!(permission_control(&snapshot(false, false, false)), "off");
        assert_eq!(
            permission_control(&snapshot(true, true, false)),
            "unavailable"
        );
        assert_eq!(
            permission_control(&snapshot(true, false, false)),
            "unavailable"
        );
        assert_eq!(permission_control(&snapshot(true, true, true)), "on");
    }

    #[test]
    fn a_probe_answer_folds_into_the_status() {
        let mut status = AgyStatus::default();
        apply(
            &mut status,
            Ok(ProbeReply::Models(
                serde_json::json!({"models": [], "tier": "free-tier"}),
            )),
        );
        assert_eq!(status.signed_in, Some(true));
        assert_eq!(status.tier.as_deref(), Some("free-tier"));
        // What agy really sends (session/new `_meta.antigravity.tier`, which
        // the driver forwards): Settings shows the tier's name.
        let mut status = AgyStatus::default();
        apply(
            &mut status,
            Ok(ProbeReply::Models(
                serde_json::json!({"models": [], "tier": {
                    "name": "Antigravity Starter Quota",
                    "id": "free-tier",
                    "upgradeUri": "https://antigravity.google/g1-upgrade"
                }}),
            )),
        );
        assert_eq!(status.tier.as_deref(), Some("Antigravity Starter Quota"));
        let mut status = AgyStatus::default();
        apply(
            &mut status,
            Ok(ProbeReply::Auth {
                signed_in: false,
                methods: vec!["oauth-personal".into()],
            }),
        );
        assert_eq!(status.signed_in, Some(false));
        assert_eq!(status.methods, vec!["oauth-personal".to_owned()]);
        // The wire shape the clients decode.
        let wire = serde_json::to_value(&status).unwrap();
        for key in [
            "enabled",
            "runtimeReady",
            "installed",
            "agyPath",
            "version",
            "minVersion",
            "supported",
            "plugin",
            "pluginInstalled",
            "pluginWant",
            "signedIn",
            "tier",
            "methods",
            "signInCommand",
            "error",
            "permissionControl",
            "autoConnectDisabled",
        ] {
            assert!(wire.get(key).is_some(), "{key}");
        }
    }
}
