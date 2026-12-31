//! EngineRpc — the engine-side `RpcService`: sessions + docs + the workspace-doc
//! entity surface.
//!
//! The method catalogue is `cypher_rpc::methods`; `EngineRpc`'s
//! `RpcService::handle` dispatches each one.
//!
//! ## Device-addressed routing (`targetDeviceId`)
//!
//! ControlRpc methods are relay-forwardable: params may carry `targetDeviceId`. When it
//! names another device, the call is forwarded verbatim over that device's relay DO via
//! the [`LinkCache`] — the remote engine sees its own id and handles locally, so the
//! forward can never loop. Streaming methods are proxied by re-subscribing remotely and
//! piping items. To make another method device-addressable, nothing per-method is needed
//! beyond marking its `cypher_rpc::methods::SPECS` entry forwardable (and stream if it
//! streams); handlers stay transport-agnostic.

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde::Deserialize;
use std::collections::HashSet;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::sync::watch;

use cypher_doc::{MessagePart, SessionCommandPayload, SessionCommandStatus};
use cypher_proto::{
    ChildAgentProfile, EngineInfo, HarnessId, RunRequest, SessionForkRequest, ToolCall,
    WorkspaceScope,
};
use cypher_rpc::{LinkCache, RpcError, RpcReply, RpcService, methods, parse_params};

use crate::auth::Auth;
use crate::git::diff_sync::CheckoutDiffSync;
use crate::git::repos::{Repos, expand_home};
use crate::host::doc_host::DocHost;
use crate::host::workspace_host::WorkspaceHost;
use crate::registry::HarnessRegistry;
use crate::session::engine::SessionsEngine;
use crate::session::forks::SessionForks;
use crate::session::side_chats::SideChats;
use crate::terminals::Terminals;
use crate::uploads::Uploads;

mod agent;
mod antigravity;
mod bots;
mod chats;
mod commands;
mod computer_use;
mod diffs;
mod docs;
mod e2e;
mod files;
mod github;
mod goal;
mod harnesses;
mod mcp;
mod memory;
mod migrations;
mod mutate;
mod params;
mod pi;
pub mod relay;
mod repos;
mod settings;
mod terminals;
mod trust;
mod updates;
mod uploads;

pub use agent::AgentRpc;
use params::*;
pub use relay::{RelayRpc, is_relayed};

fn failed(e: impl std::fmt::Display) -> RpcError {
    RpcError::Failed(e.to_string())
}

/// Drop the routing field before a strict parse: the forwarder has consumed it,
/// and an explicit local target still carries it.
fn strip_target(mut params: serde_json::Value) -> serde_json::Value {
    if let Some(object) = params.as_object_mut() {
        object.remove("targetDeviceId");
    }
    params
}

pub struct EngineRpc {
    sessions: SessionsEngine,
    doc_host: DocHost,
    workspace: WorkspaceHost,
    registry: std::sync::Arc<HarnessRegistry>,
    repos: Repos,
    terminals: Terminals,
    diff_sync: CheckoutDiffSync,
    uploads: Uploads,
    side_chats: SideChats,
    session_forks: SessionForks,
    auth: Option<Auth>,
    links: Option<std::sync::Arc<LinkCache>>,
    updater: Option<cypher_update::Updater>,
    pi_runtime: Option<crate::pi::runtime::PiRuntimeManager>,
    mcp_logins: std::sync::Arc<crate::mcp::login::Logins>,
    provider_logins: std::sync::Arc<crate::pi::providers::Logins>,
    local_import: Option<crate::host::local_import::LocalImporter>,
    title_settings: Option<crate::session::title_settings::TitleSettingsStore>,
    context_recovery: Option<crate::session::context_recovery::ContextRecoveryService>,
    migrations: Option<crate::session::migrations::ChatMigrations>,
    github: Option<crate::git::github::Github>,
    bots: Option<crate::bots::Bots>,
    memory: Option<crate::memory::Memory>,
    desktop: Option<crate::computer_use::DesktopController>,
    trust: Option<crate::device_trust::DeviceTrust>,
    e2e: Option<crate::e2e::E2e>,
    engine_info: EngineInfo,
    /// Serializes `StartSubagent` (create-child scan → row → initial-run queue)
    /// so concurrent starts of the same `(parentChatId, runId)` cannot race the
    /// read-then-create scan and mint twins or double-queue the initial run.
    start_subagent_lock: Mutex<()>,
}

impl EngineRpc {
    pub fn with_mcp_logins(mut self, logins: std::sync::Arc<crate::mcp::login::Logins>) -> Self {
        self.mcp_logins = logins;
        self
    }
    pub fn with_provider_logins(
        mut self,
        logins: std::sync::Arc<crate::pi::providers::Logins>,
    ) -> Self {
        self.provider_logins = logins;
        self
    }
    #[allow(clippy::too_many_arguments)] // engine assembly seam, not a public API
    pub fn new(
        sessions: SessionsEngine,
        doc_host: DocHost,
        workspace: WorkspaceHost,
        registry: std::sync::Arc<HarnessRegistry>,
        repos: Repos,
        terminals: Terminals,
        diff_sync: CheckoutDiffSync,
        uploads: Uploads,
        side_chats: SideChats,
        session_forks: SessionForks,
        workspace_scope: WorkspaceScope,
    ) -> Self {
        let engine_info = EngineInfo {
            device_id: doc_host.device_id().to_string(),
            workspace_scope,
        };
        Self {
            sessions,
            doc_host,
            workspace,
            registry,
            repos,
            terminals,
            diff_sync,
            uploads,
            side_chats,
            session_forks,
            auth: None,
            links: None,
            updater: None,
            pi_runtime: None,
            mcp_logins: Default::default(),
            provider_logins: Default::default(),
            local_import: None,
            title_settings: None,
            context_recovery: None,
            migrations: None,
            github: None,
            bots: None,
            memory: None,
            desktop: None,
            trust: None,
            e2e: None,
            engine_info,
            start_subagent_lock: Mutex::new(()),
        }
    }

    /// Share the device's title preferences with the automatic title runner.
    pub fn with_title_settings(
        mut self,
        settings: crate::session::title_settings::TitleSettingsStore,
    ) -> Self {
        self.title_settings = Some(settings);
        self
    }

    /// The device's context recovery: its settings, and the verdicts that
    /// hold a recovered child's result back from its parent.
    pub fn with_context_recovery(
        mut self,
        recovery: crate::session::context_recovery::ContextRecoveryService,
    ) -> Self {
        self.context_recovery = Some(recovery);
        self
    }

    /// Session migration, both ends (see `session::migrations`).
    pub fn with_migrations(
        mut self,
        migrations: crate::session::migrations::ChatMigrations,
    ) -> Self {
        self.migrations = Some(migrations);
        self
    }

    fn migrations(&self) -> Result<&crate::session::migrations::ChatMigrations, RpcError> {
        self.migrations.as_ref().ok_or_else(|| {
            RpcError::Failed("Session migration isn't available on this engine".into())
        })
    }

    /// This device's GitHub sign-in and API access.
    pub fn with_github(mut self, github: crate::git::github::Github) -> Self {
        self.github = Some(github);
        self
    }

    /// The bots hosted on this engine.
    pub fn with_bots(mut self, bots: crate::bots::Bots) -> Self {
        self.bots = Some(bots);
        self
    }

    /// Memory (docs/design/memory.md).
    pub fn with_memory(mut self, memory: crate::memory::Memory) -> Self {
        self.memory = Some(memory);
        self
    }

    /// Computer Use v1 desktop controller (docs/design/computer-use.md).
    pub fn with_desktop(mut self, desktop: crate::computer_use::DesktopController) -> Self {
        self.desktop = Some(desktop);
        self
    }

    pub(super) fn desktop(&self) -> Result<&crate::computer_use::DesktopController, RpcError> {
        self.desktop
            .as_ref()
            .ok_or_else(|| RpcError::Failed("Computer Use is not available on this engine".into()))
    }

    fn memory(&self) -> Result<&crate::memory::Memory, RpcError> {
        self.memory
            .as_ref()
            .ok_or_else(|| RpcError::Failed("Memory isn't available on this engine".into()))
    }

    fn bots(&self) -> Result<&crate::bots::Bots, RpcError> {
        self.bots
            .as_ref()
            .ok_or_else(|| RpcError::Failed("Agent bots aren't available on this engine".into()))
    }

    fn github(&self) -> Result<&crate::git::github::Github, RpcError> {
        self.github
            .as_ref()
            .ok_or_else(|| RpcError::Failed("GitHub isn't available on this engine".into()))
    }

    /// Attach the auth service (AuthStatus + AuthRpc mutations).
    pub fn with_auth(mut self, auth: Auth) -> Self {
        self.auth = Some(auth);
        self
    }

    /// Attach device trust (Settings → Devices pairing).
    pub fn with_trust(mut self, trust: crate::device_trust::DeviceTrust) -> Self {
        self.trust = Some(trust);
        self
    }

    /// Attach end-to-end encryption (Settings → Encryption).
    pub fn with_e2e(mut self, e2e: crate::e2e::E2e) -> Self {
        self.e2e = Some(e2e);
        self
    }

    /// Attach the peer link cache — enables `targetDeviceId` relay forwarding.
    pub fn with_links(mut self, links: std::sync::Arc<LinkCache>) -> Self {
        self.links = Some(links);
        self
    }

    /// Attach the release checker (UpdateStatus stream + ApplyUpdate).
    pub fn with_updater(mut self, updater: cypher_update::Updater) -> Self {
        self.updater = Some(updater);
        self
    }

    pub fn with_pi_runtime(mut self, runtime: crate::pi::runtime::PiRuntimeManager) -> Self {
        self.pi_runtime = Some(runtime);
        self
    }

    /// Attach the local→synced profile importer (synced runtimes only).
    pub fn with_local_import(mut self, importer: crate::host::local_import::LocalImporter) -> Self {
        self.local_import = Some(importer);
        self
    }

    fn auth(&self) -> Result<&Auth, RpcError> {
        self.auth
            .as_ref()
            .ok_or_else(|| RpcError::Failed("auth unavailable".into()))
    }

    fn updater(&self) -> Result<&cypher_update::Updater, RpcError> {
        self.updater
            .as_ref()
            .ok_or_else(|| RpcError::Failed("updates unavailable".into()))
    }

    fn pi_runtime(&self) -> Result<&crate::pi::runtime::PiRuntimeManager, RpcError> {
        self.pi_runtime
            .as_ref()
            .ok_or_else(|| RpcError::Failed("Pi Runtime unavailable".into()))
    }

    /// Pi's settings changed (`what`: its packages, or something every
    /// runtime reads such as MCP servers, providers, subagent profiles):
    /// rediscover slash commands/models and recycle the parked sessions it
    /// affects so their next turn loads the new settings.
    async fn reload_pi_runtime(&self, what: crate::session::engine::Recycle) {
        self.registry.invalidate_discovery(HarnessId::Pi);
        self.sessions.recycle_idle_sessions(what).await;
    }

    /// Reject a selection naming a model outside THIS device's Pi catalog.
    async fn require_pi_catalog_models(
        &self,
        models: &[impl AsRef<str>],
        timeout: Duration,
        missing: &'static str,
    ) -> Result<(), RpcError> {
        // The catalogue the pickers list: Pi's, with the Claude runtime's
        // models under the Claude subscription's name (helper models run
        // where they are served, `registry::one_shot_route`).
        let available = tokio::time::timeout(timeout, self.registry.list_models(HarnessId::Pi))
            .await
            .map_err(|_| RpcError::Failed("Model catalog timed out".into()))?
            .map_err(failed)?
            .into_iter()
            .map(|model| model.id)
            .collect::<HashSet<_>>();
        if models
            .iter()
            .any(|model| !available.contains(model.as_ref()))
        {
            return Err(RpcError::BadParams(missing.into()));
        }
        Ok(())
    }

    /// Reject a title-model selection outside THIS device's catalog (Pi +
    /// Claude subscription, or Antigravity for `antigravity/<id>`).
    async fn require_title_catalog_model(
        &self,
        model: &str,
        timeout: Duration,
    ) -> Result<(), RpcError> {
        if let Some(bare) = model.strip_prefix(cypher_harness::agy::wire::MODEL_PREFIX) {
            if bare.is_empty() {
                return Err(RpcError::BadParams(
                    "Choose a valid model from this device's catalog".into(),
                ));
            }
            let available =
                tokio::time::timeout(timeout, self.registry.list_models(HarnessId::Antigravity))
                    .await
                    .map_err(|_| RpcError::Failed("Antigravity model catalog timed out".into()))?
                    .map_err(failed)?
                    .into_iter()
                    .map(|m| m.id)
                    .collect::<HashSet<_>>();
            if !available.contains(bare) && !available.contains(model) {
                return Err(RpcError::BadParams(
                    "Model is not in this device's Antigravity catalog; refresh and choose again"
                        .into(),
                ));
            }
            return Ok(());
        }
        self.require_pi_catalog_models(
            &[model],
            timeout,
            "Model is not in this device's Pi catalog; refresh and choose again",
        )
        .await
    }

    fn local_importer(&self) -> Result<&crate::host::local_import::LocalImporter, RpcError> {
        self.local_import
            .as_ref()
            .ok_or_else(|| RpcError::Failed("local import requires a synced account".into()))
    }

    /// Config changes the active MCP / provider sign-in would race.
    fn refuse_during_login(&self, method: &str) -> Result<(), RpcError> {
        if self.mcp_logins.active()
            && matches!(
                method,
                methods::ADD_MCP_SERVERS
                    | methods::REMOVE_MCP_SERVER
                    | methods::SET_MCP_SERVER_ENABLED
                    | methods::START_MCP_AUTH
                    | methods::LOGOUT_MCP_SERVER
            )
        {
            return Err(RpcError::Failed(
                "Finish or cancel the active MCP sign-in before changing MCP configuration.".into(),
            ));
        }
        if self.provider_logins.active()
            && matches!(
                method,
                methods::SAVE_PI_PROVIDER
                    | methods::LOGOUT_PI_PROVIDER
                    | methods::REMOVE_PI_PROVIDER
                    | methods::BEGIN_PI_PROVIDER_LOGIN
            )
        {
            return Err(RpcError::Failed(
                "Finish or cancel the active provider sign-in before changing providers.".into(),
            ));
        }
        Ok(())
    }

    /// Forward a device-addressed call over the target device's relay. On transport
    /// failure the cached link is invalidated so the next call re-dials.
    async fn forward(
        &self,
        target: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<RpcReply, RpcError> {
        let Some(links) = &self.links else {
            return Err(RpcError::Failed(format!(
                "cannot reach device {target}: remote routing unavailable (offline)"
            )));
        };
        if needs_credential_transport(method) && !links.credential_transport_allowed() {
            return Err(RpcError::Failed(if method != methods::SAVE_PI_PROVIDER {
                "Remote MCP configuration requires an HTTPS/WSS relay (loopback development is allowed).".into()
            } else {
                "Remote provider credentials require an HTTPS/WSS relay (loopback development is allowed).".into()
            }));
        }
        let client = links.client(target).await?;
        if is_stream_method(method) {
            let rx = match client.subscribe(method, params).await {
                Ok(rx) => rx,
                Err(err) => {
                    links.invalidate(target);
                    return Err(err);
                }
            };
            // Pipe remote items; the held client keeps the link's RpcClient alive for
            // the stream's lifetime. A remote error just ends the stream (the relay
            // link-down path fails pending calls; stream receivers close).
            let stream = futures::stream::unfold((rx, client), |(mut rx, client)| async move {
                rx.recv().await.map(|item| (item, (rx, client)))
            });
            return Ok(RpcReply::Stream(stream.boxed()));
        }
        match client.call(method, params).await {
            Ok(value) => Ok(RpcReply::Value(value)),
            Err(err) => {
                if matches!(err, RpcError::Closed | RpcError::Transport(_)) {
                    links.invalidate(target);
                }
                Err(err)
            }
        }
    }
}

/// Checks that run before a call can be forwarded: a blank `targetDeviceId`, and
/// bodies that must never reach another device unvalidated.
fn preflight(method: &str, params: &serde_json::Value) -> Result<(), RpcError> {
    if forwardable(method)
        && let Some(target) = params.get("targetDeviceId")
        && !target.as_str().is_some_and(|id| !id.trim().is_empty())
    {
        return Err(RpcError::BadParams("Invalid target device.".into()));
    }
    if method == methods::SAVE_PI_PROVIDER {
        // Validate before forwarding, without echoing malformed credentials.
        let body = strip_target(params.clone());
        serde_json::from_value::<crate::pi::providers::SaveProvider>(body)
            .map_err(|_| RpcError::BadParams("Invalid provider settings.".into()))?;
    }
    if method == methods::ADD_MCP_SERVERS {
        if !params
            .get("targetDeviceId")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|id| !id.trim().is_empty())
        {
            return Err(RpcError::BadParams(
                "Select a target device before adding MCP servers.".into(),
            ));
        }
        let body = strip_target(params.clone());
        let request = serde_json::from_value::<crate::mcp::AddMcpServers>(body)
            .map_err(|_| RpcError::BadParams("Invalid MCP configuration.".into()))?;
        request.validate().map_err(RpcError::BadParams)?;
    }
    if method == methods::REMOVE_MCP_SERVER {
        if !params
            .get("targetDeviceId")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|id| !id.trim().is_empty())
        {
            return Err(RpcError::BadParams(
                "Select a target device before deleting an MCP server.".into(),
            ));
        }
        let body = strip_target(params.clone());
        let request = serde_json::from_value::<crate::mcp::RemoveMcpServer>(body)
            .map_err(|_| RpcError::BadParams("Invalid MCP deletion request.".into()))?;
        request.validate().map_err(RpcError::BadParams)?;
    }
    Ok(())
}

/// Methods that honor `targetDeviceId` (see `cypher_rpc::methods::SPECS`).
fn forwardable(method: &str) -> bool {
    methods::spec(method).is_some_and(|spec| spec.forwardable)
}

/// Forwarded methods that carry credentials or server configuration.
fn needs_credential_transport(method: &str) -> bool {
    methods::spec(method).is_some_and(|spec| spec.credentials)
}

/// Forwardable methods whose reply is a stream (proxied item-by-item).
fn is_stream_method(method: &str) -> bool {
    methods::spec(method).is_some_and(|spec| spec.forwardable && spec.stream)
}

/// A watch receiver as a stream: current value first, then every change.
fn watch_stream<T>(rx: watch::Receiver<T>) -> BoxStream<'static, serde_json::Value>
where
    T: serde::Serialize + Clone + Send + Sync + 'static,
{
    futures::stream::unfold((rx, false), |(mut rx, emitted)| async move {
        if emitted {
            rx.changed().await.ok()?;
        }
        let value = {
            let borrowed = rx.borrow_and_update();
            serde_json::to_value(&*borrowed).ok()?
        };
        Some((value, (rx, true)))
    })
    .boxed()
}

/// The transcript watch as delta frames (`cypher_doc::transcript_delta`): a
/// full `reset` first, then only changed entries per commit — the whole-Vec
/// serialization here was the per-tick cost that scaled with transcript size.
fn doc_messages_stream(
    rx: watch::Receiver<Vec<cypher_doc::SessionMessageEntry>>,
) -> BoxStream<'static, serde_json::Value> {
    use cypher_doc::transcript_delta::{TranscriptFrame, diff_transcript};
    futures::stream::unfold(
        (rx, None::<Vec<cypher_doc::SessionMessageEntry>>),
        |(mut rx, mut prev)| async move {
            loop {
                if prev.is_some() {
                    rx.changed().await.ok()?;
                }
                let current: Vec<_> = rx.borrow_and_update().clone();
                let frame = match prev.as_deref() {
                    None => TranscriptFrame::reset(&current),
                    Some(prev) => diff_transcript(prev, &current),
                };
                prev = Some(current);
                // No-op commits (a second watcher attaching, command-only
                // changes) produce empty deltas — skip the frame entirely.
                if frame.is_empty_delta() {
                    continue;
                }
                let value = serde_json::to_value(&frame).ok()?;
                return Some((value, (rx, prev)));
            }
        },
    )
    .boxed()
}

/// Authentication-only RPC surface used while the headed app is waiting for a
/// production WorkOS session. Keeping this independent from [`EngineRpc`] lets
/// the UI show its sign-in and organization gates before identity-scoped Loro
/// stores are opened.
#[derive(Clone)]
pub struct AuthRpc {
    auth: Auth,
}

impl AuthRpc {
    pub fn new(auth: Auth) -> Self {
        Self { auth }
    }

    /// Methods this auth-only surface answers.
    pub fn handles(method: &str) -> bool {
        methods::spec(method).is_some_and(|spec| spec.auth)
    }
}

#[async_trait]
impl RpcService for AuthRpc {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
        match method {
            methods::NOTIFICATION_ACTIVITY => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase", deny_unknown_fields)]
                struct P {
                    expected_user_id: String,
                    expected_org_id: String,
                    client_id: String,
                    sequence: u64,
                    foreground: bool,
                    interaction_age_ms: u64,
                    chat_id: Option<String>,
                }
                let p: P = parse_params(params)?;
                let valid_id = |s: &str| {
                    !s.is_empty()
                        && s.len() <= 128
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                };
                if !valid_id(&p.client_id)
                    || p.chat_id.as_deref().is_some_and(|id| !valid_id(id))
                    || p.interaction_age_ms > 86_400_000
                    || p.sequence == 0
                    || p.sequence > 9_007_199_254_740_991
                {
                    return Err(RpcError::BadParams("invalid activity".into()));
                }
                let activity = serde_json::json!({
                    "clientId": p.client_id, "sequence": p.sequence, "platform": "desktop", "foreground": p.foreground,
                    "interactionAgeMs": p.interaction_age_ms, "chatId": p.chat_id,
                });
                // A refresh of the same state rides the presence beat that is
                // already going out every 15s, costing no request of its own.
                if !self.auth.viewport_activity().record(activity.clone()) {
                    return RpcReply::value(&serde_json::json!({ "ok": true, "deferred": true }));
                }
                // A transition (another chat, or entering/leaving the
                // foreground) must reach the Worker PROMPTLY -- its push
                // suppression reads `foreground` -- but it needs no reply here:
                // `readEventIds` is iOS-only and the desktop UI discards the
                // badge. So it goes out now as an extra presence beat on the
                // open socket (20:1) instead of as an HTTP request (1:1). Every
                // alt-tab used to cost two billable requests this way, ~190 an
                // hour in production. HTTP remains the path when no socket is
                // live, so a socketless client is exactly as prompt as before.
                // Same identity guard as the HTTP path; on a mismatch fall
                // through so that path returns its error.
                if self
                    .auth
                    .notification_identity_matches(&p.expected_user_id, &p.expected_org_id)
                {
                    if self.auth.viewport_activity().beat_now() {
                        return RpcReply::value(
                            &serde_json::json!({ "ok": true, "viaPresence": true }),
                        );
                    }
                    // When not carried by presence, try the registry socket's
                    // `notify` frame (N2, 20:1) before spending an HTTP POST.
                    if let Ok((status, body)) = self
                        .auth
                        .viewport_activity()
                        .notify_activity(&p.expected_user_id, &p.expected_org_id, activity.clone())
                        .await
                    {
                        if (200..=299).contains(&status) {
                            return RpcReply::value(&body);
                        }
                        if (400..=499).contains(&status) {
                            return Err(failed(crate::EngineError::Other(
                                "notification activity unavailable".into(),
                            )));
                        }
                    }
                }
                let response = self
                    .auth
                    .report_notification_activity(&p.expected_user_id, &p.expected_org_id, activity)
                    .await
                    .map_err(failed)?;
                RpcReply::value(&response)
            }
            methods::AUTH_STATUS => Ok(RpcReply::Stream(watch_stream(self.auth.watch_state()))),
            methods::SIGN_IN => {
                let url = self.auth.start_sign_in().await.map_err(failed)?;
                RpcReply::value(&serde_json::json!({ "url": url }))
            }
            methods::SIGN_IN_HEADLESS => {
                let url = self.auth.start_headless_sign_in();
                RpcReply::value(&serde_json::json!({ "url": url }))
            }
            methods::COMPLETE_SIGN_IN => {
                #[derive(Deserialize)]
                struct P {
                    code: String,
                }
                let p: P = parse_params(params)?;
                self.auth.complete_sign_in(&p.code).await.map_err(failed)?;
                RpcReply::ok()
            }
            methods::SIGN_OUT => {
                self.auth.sign_out();
                RpcReply::ok()
            }
            methods::LIST_ORGS => {
                let orgs = self.auth.list_orgs().await.map_err(failed)?;
                RpcReply::value(&serde_json::json!({ "orgs": orgs }))
            }
            methods::CREATE_ORG => {
                #[derive(Deserialize)]
                struct P {
                    name: String,
                }
                let p: P = parse_params(params)?;
                self.auth.create_org(&p.name).await.map_err(failed)?;
                RpcReply::ok()
            }
            methods::SELECT_ORG => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct P {
                    organization_id: String,
                }
                let p: P = parse_params(params)?;
                self.auth
                    .select_org(&p.organization_id)
                    .await
                    .map_err(failed)?;
                RpcReply::ok()
            }
            _ => Err(RpcError::UnknownMethod(method.to_string())),
        }
    }
}

#[async_trait]
impl RpcService for EngineRpc {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
        preflight(method, &params)?;
        // A device-local method never runs anywhere else; naming another
        // device must not quietly apply it here instead.
        if methods::spec(method).is_some_and(|spec| spec.local)
            && params
                .get("targetDeviceId")
                .and_then(|v| v.as_str())
                .is_some_and(|target| target != self.doc_host.device_id())
        {
            return Err(RpcError::BadParams(format!(
                "{method} only applies to this device."
            )));
        }
        // Device-addressed routing: forward calls that target another device over its
        // relay. The target compares the id to its own, so forwards cannot loop.
        if forwardable(method)
            && let Some(target) = params.get("targetDeviceId").and_then(|v| v.as_str())
            && target != self.doc_host.device_id()
        {
            let target = target.to_string();
            return Box::pin(self.forward(&target, method, params)).await;
        }
        if AuthRpc::handles(method) {
            return AuthRpc::new(self.auth()?.clone())
                .handle(method, params)
                .await;
        }
        self.refuse_during_login(method)?;
        // Handler futures are boxed: in debug builds each future awaited
        // inline adds its whole size to this poll's frame. Boxing keeps them
        // out of this future, not out of this frame (the future is built on
        // the stack first), so large handler futures still cost stack here:
        // `checkout_diff_rpcs_fit_in_half_a_worker_stack` keeps the diff
        // handlers, the deepest, within half a worker stack.
        match method {
            methods::ENGINE_INFO => RpcReply::value(&self.engine_info),
            methods::ENGINE_READY => RpcReply::value(&serde_json::json!({ "ready": true })),
            methods::LIST_HARNESSES => RpcReply::value(&self.registry.descriptors()),
            methods::SET_HARNESS_ENABLED => harnesses::set_harness_enabled(self, params),
            methods::GET_ANTIGRAVITY_STATUS => {
                Box::pin(antigravity::get_status(self, params)).await
            }
            methods::SET_ANTIGRAVITY_ENABLED => {
                Box::pin(antigravity::set_enabled(self, params)).await
            }
            methods::CONNECT_ANTIGRAVITY => Box::pin(antigravity::connect(self, true)).await,
            methods::DISCONNECT_ANTIGRAVITY => Box::pin(antigravity::connect(self, false)).await,
            methods::ANTIGRAVITY_SIGN_IN => Box::pin(antigravity::sign_in(self, params)).await,
            methods::ANTIGRAVITY_SIGN_OUT => Box::pin(antigravity::sign_out(self)).await,
            methods::LIST_PI_PACKAGES => {
                RpcReply::value(&crate::pi::packages::list(self.pi_runtime()?.paths()))
            }
            methods::INSTALL_PI => Box::pin(pi::install_pi(self)).await,
            methods::INSTALL_PI_PACKAGE => Box::pin(pi::install_pi_package(self, params)).await,
            methods::SET_PI_PACKAGE_ENABLED => {
                Box::pin(pi::set_pi_package_enabled(self, params)).await
            }
            methods::PI_RUNTIME_STATUS => RpcReply::value(&self.pi_runtime()?.status()),
            methods::LIST_PI_SUBAGENTS => Box::pin(pi::list_pi_subagents(self)).await,
            methods::SAVE_PI_SUBAGENT => Box::pin(pi::save_pi_subagent(self, params)).await,
            methods::DELETE_PI_SUBAGENT => Box::pin(pi::delete_pi_subagent(self, params)).await,
            methods::GET_PI_TRANSLATION_SETTINGS => {
                Box::pin(pi::get_pi_translation_settings(self)).await
            }
            methods::SET_PI_TRANSLATION_SETTINGS => {
                Box::pin(pi::set_pi_translation_settings(self, params)).await
            }
            methods::DETECT_PI_LANGUAGE => pi::detect_pi_language(params),
            methods::GET_PI_PERMISSION_SETTINGS => {
                Box::pin(pi::get_pi_permission_settings(self)).await
            }
            methods::SET_PI_PERMISSION_SETTINGS => {
                Box::pin(pi::set_pi_permission_settings(self, params)).await
            }
            methods::LIST_PI_PROVIDERS
            | methods::SAVE_PI_PROVIDER
            | methods::REFRESH_PI_PROVIDER
            | methods::LOGOUT_PI_PROVIDER
            | methods::REMOVE_PI_PROVIDER => Box::pin(pi::pi_provider(self, method, params)).await,
            methods::BEGIN_PI_PROVIDER_LOGIN => pi::begin_pi_provider_login(self, params),
            methods::PI_PROVIDER_LOGIN_STATUS
            | methods::COMPLETE_PI_PROVIDER_LOGIN
            | methods::CANCEL_PI_PROVIDER_LOGIN => {
                Box::pin(pi::pi_provider_login(self, method, params)).await
            }
            methods::LIST_MCP_SERVERS => Box::pin(mcp::list_mcp_servers(self)).await,
            methods::ADD_MCP_SERVERS => Box::pin(mcp::add_mcp_servers(self, params)).await,
            methods::SET_MCP_SERVER_ENABLED => {
                Box::pin(mcp::set_mcp_server_enabled(self, params)).await
            }
            methods::REMOVE_MCP_SERVER => Box::pin(mcp::remove_mcp_server(self, params)).await,
            methods::BEGIN_MCP_LOGIN => mcp::begin_mcp_login(self, params),
            methods::MCP_LOGIN_STATUS | methods::COMPLETE_MCP_LOGIN | methods::CANCEL_MCP_LOGIN => {
                Box::pin(mcp::mcp_login(self, method, params)).await
            }
            methods::START_MCP_AUTH => Box::pin(mcp::start_mcp_auth(self, params)).await,
            methods::LOGOUT_MCP_SERVER => Box::pin(mcp::logout_mcp_server(self, params)).await,
            // Settings → Providers → Claude of desktops up to 0.4.10 still
            // asks; the fallback went with pi-claude-bridge (phase 4b).
            methods::GET_WEB_SEARCH_FALLBACK | methods::SET_WEB_SEARCH_FALLBACK => Err(
                RpcError::Failed(settings::WEB_SEARCH_FALLBACK_RETIRED.into()),
            ),
            methods::GET_APPEND_SYSTEM_PROMPT => {
                RpcReply::value(&crate::pi::system_prompt::load(self.pi_runtime()?.paths()))
            }
            methods::SET_APPEND_SYSTEM_PROMPT => {
                Box::pin(settings::set_append_system_prompt(self, params)).await
            }
            methods::GET_TITLE_MODEL_SETTINGS => settings::get_title_model_settings(self),
            methods::SET_TITLE_MODEL_SETTINGS => {
                Box::pin(settings::set_title_model_settings(self, params)).await
            }
            methods::GET_CONTEXT_RECOVERY_SETTINGS => settings::get_context_recovery_settings(self),
            methods::SET_CONTEXT_RECOVERY_SETTINGS => {
                Box::pin(settings::set_context_recovery_settings(self, params)).await
            }
            methods::LIST_MODELS => {
                let p: ListModelsParams = parse_params(params)?;
                let models = self.registry.list_models(p.harness).await.map_err(failed)?;
                RpcReply::value(&models)
            }
            methods::LIST_COMMANDS => Box::pin(harnesses::list_commands(self, params)).await,
            methods::PI_SESSION_MODES => Box::pin(pi::pi_session_modes(self, params)).await,
            methods::SET_CHAT_FAST_MODE => Box::pin(pi::set_chat_fast_mode(self, params)).await,
            methods::SET_CHAT_GOAL => goal::set_chat_goal(self, params),
            methods::NOTE_COMPOSING => goal::note_composing(self, params),
            methods::WATCH_CHAT_GOAL => goal::watch_chat_goal(self, params),
            methods::GET_GOAL_SETTINGS => goal::get_goal_settings(self),
            methods::SET_GOAL_SETTINGS => goal::set_goal_settings(self, params),
            methods::LIST_CUSTOM_COMMANDS => commands::list_custom_commands(self),
            methods::SAVE_CUSTOM_COMMAND => commands::save_custom_command(self, params),
            methods::DELETE_CUSTOM_COMMAND => commands::delete_custom_command(self, params),
            methods::LIST_COMMAND_FILES => commands::list_command_files(self),
            methods::QUEUE_COMMAND => docs::queue_command(self, params),
            methods::RETRY_COMMAND => docs::retry_command(self, params),
            methods::DISMISS_COMMAND => docs::dismiss_command(self, params),
            methods::FAIL_UPLOADS => docs::fail_uploads(self, params),
            methods::WATCH_DOC_MESSAGES => docs::watch_doc_messages(self, params),
            methods::WATCH_DOC_COMMANDS => docs::watch_doc_commands(self, params),
            methods::WATCH_PLAN_BODY => docs::watch_plan_body(self, params),
            methods::PROBE_SYNC => {
                self.workspace.probe();
                self.doc_host.probe_open_chats();
                RpcReply::value(&serde_json::json!({}))
            }
            methods::SYNC_STATUS => docs::sync_status(self),
            methods::WATCH_CHATS => {
                Ok(RpcReply::Stream(watch_stream(self.workspace.watch_chats())))
            }
            methods::WATCH_DEVICES => Ok(RpcReply::Stream(watch_stream(
                self.workspace.watch_devices(),
            ))),
            methods::WATCH_SPACES => Ok(RpcReply::Stream(watch_stream(
                self.workspace.watch_spaces(),
            ))),
            methods::WATCH_SESSIONS => docs::watch_sessions(self),
            methods::LOCAL_IMPORT_STATUS => Box::pin(docs::local_import_status(self)).await,
            methods::IMPORT_LOCAL_WORKSPACE => docs::import_local_workspace(self),
            methods::UPDATE_STATUS => Ok(RpcReply::Stream(watch_stream(self.updater()?.watch()))),
            methods::CHECK_UPDATE => RpcReply::value(&self.updater()?.check().await),
            methods::UPDATE_ON_ACTIVATION => RpcReply::value(&serde_json::json!({
                "woke": self.updater()?.check_on_activation(),
            })),
            methods::APPLY_UPDATE => Box::pin(updates::apply_update(self, params)).await,
            methods::PI_UPDATE_STATUS => Ok(RpcReply::Stream(watch_stream(
                self.pi_runtime()?.watch_updates(),
            ))),
            methods::CHECK_PI_UPDATE => Box::pin(updates::check_pi_update(self)).await,
            methods::APPLY_PI_UPDATES => Box::pin(updates::apply_pi_updates(self)).await,
            methods::MUTATE => {
                let p: MutateParams = parse_params(params)?;
                self.mutate(p)?;
                RpcReply::ok()
            }
            methods::WATCH_CHECKOUT_DIFFS => {
                Ok(RpcReply::Stream(watch_stream(self.diff_sync.watch_diffs())))
            }
            // Keep the scoped-diff futures off the dispatcher's stack: the
            // per-commit path adds another nested git-capture future, and every
            // unrelated RPC would otherwise carry their state in `handle`'s frame.
            methods::GET_CHECKOUT_DIFF => Box::pin(diffs::get_checkout_diff(self, params)).await,
            methods::GET_CHECKOUT_FILE_DIFF_TEXT => {
                Box::pin(diffs::get_checkout_file_diff_text(self, params)).await
            }
            methods::LIST_REPOS => RpcReply::value(&self.repos.list().await),
            methods::ADD_REPO => {
                let p: PathParams = parse_params(params)?;
                let repo = self.repos.add(&p.path).await.map_err(failed)?;
                RpcReply::value(&repo)
            }
            methods::CLONE_REPO => {
                let p: UrlParams = parse_params(params)?;
                let repo = self.repos.clone_repo(&p.url).await.map_err(failed)?;
                RpcReply::value(&repo)
            }
            methods::CREATE_REPO => {
                let p: NameParams = parse_params(params)?;
                let repo = self.repos.create(&p.name).await.map_err(failed)?;
                RpcReply::value(&repo)
            }
            methods::LIST_BRANCHES => Box::pin(repos::list_branches(self, params)).await,
            methods::LIST_REFS => Box::pin(repos::list_refs(self, params)).await,
            methods::LIST_GIT_HISTORY => Box::pin(repos::list_git_history(self, params)).await,
            methods::FETCH_ALL => Box::pin(repos::fetch_all(self, params)).await,
            methods::SWITCH_REF => Box::pin(repos::switch_ref(self, params)).await,
            methods::LIST_FOLDERS => {
                let p: ListFoldersParams = parse_params(params)?;
                let listing = self.repos.list_folders(p.path).await.map_err(failed)?;
                RpcReply::value(&listing)
            }
            methods::LIST_WORKSPACE_FILES
            | methods::READ_WORKSPACE_FILE
            | methods::WRITE_WORKSPACE_FILE
            | methods::READ_WORKSPACE_FILE_CHUNK
            | methods::CREATE_WORKSPACE_ENTRY
            | methods::WRITE_WORKSPACE_FILE_CHUNK
            | methods::MOVE_WORKSPACE_ENTRY
            | methods::COPY_WORKSPACE_ENTRY
            | methods::DELETE_WORKSPACE_ENTRY => {
                Box::pin(files::workspace_file(self, method, params)).await
            }
            methods::LIST_CHAT_FILE_ROOTS => {
                Box::pin(files::list_chat_file_roots(self, params)).await
            }
            methods::GRANT_CHAT_READ_ROOT => {
                Box::pin(files::grant_chat_read_root(self, params)).await
            }
            methods::SEARCH_FILES => Box::pin(files::search_files(self, params)).await,
            methods::SEARCH_GITHUB_ISSUES => {
                Box::pin(github::search_github_issues(self, params)).await
            }
            methods::GET_GITHUB_ISSUE => Box::pin(github::get_github_issue(self, params)).await,
            methods::RESOLVE_GIT_REF => Box::pin(github::resolve_git_ref(self, params)).await,
            methods::GITHUB_ACCOUNT_STATUS => RpcReply::value(&self.github()?.status().await),
            methods::START_GITHUB_LOGIN => {
                let start = self.github()?.start_login().await.map_err(failed)?;
                RpcReply::value(&start)
            }
            methods::POLL_GITHUB_LOGIN | methods::CANCEL_GITHUB_LOGIN => {
                github::github_login(self, method, params)
            }
            methods::SIGN_OUT_GITHUB => {
                self.github()?.sign_out().await;
                RpcReply::ok()
            }
            methods::CREATE_WORKTREE => Box::pin(repos::create_worktree(self, params)).await,
            methods::DELETE_WORKTREE => Box::pin(repos::delete_worktree(self, params)).await,
            methods::CREATE_SCRATCH_DIR => {
                let p: ChatParams = parse_params(params)?;
                let path = crate::session::scratch::create(&p.chat_id).map_err(RpcError::Failed)?;
                RpcReply::value(&serde_json::json!({ "path": path }))
            }
            methods::DELETE_SCRATCH_DIR => {
                let p: DeleteScratchDirParams = parse_params(params)?;
                let removed = crate::session::scratch::delete(&p.chat_id, &p.path)
                    .map_err(RpcError::Failed)?;
                // The folder's lasting rules ("Always in this chat") and the
                // chat's permission files go when its row's tombstone reaches
                // this host (pi/forget.rs), not here: this call is sent only
                // for Quick chats, and not at all for a chat deleted while
                // its host was away.
                RpcReply::value(&serde_json::json!({ "ok": true, "removed": removed }))
            }
            methods::OPEN_TERMINAL => terminals::open_terminal(self, params),
            methods::SUBSCRIBE_TERMINAL => terminals::subscribe_terminal(self, params),
            methods::WRITE_TERMINAL => terminals::write_terminal(self, params),
            methods::RESIZE_TERMINAL => terminals::resize_terminal(self, params),
            methods::CLOSE_TERMINAL => {
                let p: TerminalIdParams = parse_params(params)?;
                self.terminals.close(&p.terminal_id).map_err(failed)?;
                RpcReply::ok()
            }
            methods::UPLOAD_CHUNK => uploads::upload_chunk(self, params),
            methods::UPLOAD_COMMIT => uploads::upload_commit(self, params),
            methods::READ_ATTACHMENT_CHUNK => uploads::read_attachment_chunk(self, params),
            methods::FETCH_TOOL_BLOB => Box::pin(uploads::fetch_tool_blob(self, params)).await,
            methods::START_SUBAGENT => {
                let p: StartSubagentParams = parse_params(params)?;
                Box::pin(self.start_subagent(p)).await
            }
            methods::START_SIDE_CHAT => chats::start_side_chat(self, params),
            methods::SEND_SIDE_CHAT => Box::pin(chats::send_side_chat(self, params)).await,
            methods::INTERRUPT_SIDE_CHAT => {
                Box::pin(chats::interrupt_side_chat(self, params)).await
            }
            methods::RESPOND_SIDE_CHAT_INPUT => chats::respond_side_chat_input(self, params),
            methods::WATCH_SIDE_CHAT_STATUS => chats::watch_side_chat_status(self, params),
            methods::PROMOTE_SIDE_CHAT => {
                let p: SideChatIdParams = parse_params(params)?;
                let promoted = self.side_chats.promote(&p.side_chat_id).map_err(failed)?;
                RpcReply::value(&promoted)
            }
            methods::DISPOSE_SIDE_CHAT => Box::pin(chats::dispose_side_chat(self, params)).await,
            methods::FORK_SESSION => {
                let p: SessionForkRequest = parse_params(params)?;
                let reply = Box::pin(self.session_forks.fork(p)).await.map_err(failed)?;
                RpcReply::value(&reply)
            }
            methods::REWIND_SESSION => {
                let p: cypher_proto::SessionRewindRequest = parse_params(params)?;
                let reply = Box::pin(self.session_forks.rewind(p))
                    .await
                    .map_err(failed)?;
                RpcReply::value(&reply)
            }
            methods::WATCH_AGENT_EVENTS => chats::watch_agent_events(self, params),
            methods::OWNER_WORDS => chats::owner_words(self, params),
            methods::PERMISSION_LEVEL => chats::permission_level(self, params),
            methods::CREATE_BOT => bots::create_bot(self, params),
            methods::MIGRATE_BOT => Box::pin(bots::migrate_bot(self, params)).await,
            methods::WATCH_BOTS => Ok(RpcReply::Stream(watch_stream(self.workspace.watch_bots()))),
            methods::WATCH_BOT_RECORDS => Ok(RpcReply::Stream(watch_stream(
                self.workspace.watch_bot_records(),
            ))),
            // Boxed: `project_git` awaits three relay calls at once, and its
            // future inlined here overflowed a default worker stack.
            methods::BOT_TOOL => Box::pin(bots::bot_tool(self, params)).await,
            methods::SEARCH_WORKSPACE_HISTORY => {
                Box::pin(bots::search_workspace_history(self, params)).await
            }
            methods::GET_TOPIC_DIGEST => bots::get_topic_digest(self, params),
            methods::PREVIEW_TOPIC_CUT => bots::preview_topic_cut(self, params),
            methods::OPEN_WORKSPACE_TOPIC => {
                Box::pin(bots::open_workspace_topic(self, params)).await
            }
            methods::ARCHIVE_WORKSPACE_TOPIC => {
                Box::pin(bots::archive_workspace_topic(self, params)).await
            }
            methods::FOCUS_WORKSPACE_TOPIC => bots::focus_workspace_topic(self, params),
            methods::STEER_BOT_WORK => Box::pin(bots::steer_bot_work(self, params)).await,
            methods::MEMORY_TOOL => Box::pin(memory::memory_tool(self, params)).await,
            methods::DESKTOP_TOOL => Box::pin(computer_use::desktop_tool(self, params)).await,
            methods::GET_COMPUTER_USE_SETTINGS => computer_use::get_computer_use_settings(self),
            methods::SET_COMPUTER_USE_SETTINGS => {
                Box::pin(computer_use::set_computer_use_settings(self, params)).await
            }
            methods::GET_COMPUTER_USE_STATUS => computer_use::get_computer_use_status(self),
            methods::OPEN_COMPUTER_USE_SYSTEM_SETTINGS => {
                Box::pin(computer_use::open_computer_use_system_settings(
                    self, params,
                ))
                .await
            }
            methods::STOP_DESKTOP_CONTROL => computer_use::stop_desktop_control(self, params),
            methods::PRESENT_DESKTOP_PAUSE_WINDOW => {
                computer_use::present_desktop_pause_window(self, params)
            }
            methods::GOAL_TOOL => goal::goal_tool(self, params),
            methods::WATCH_MEMORY => memory::watch_memory(self, params),
            methods::EDIT_MEMORY => Box::pin(memory::edit_memory(self, params)).await,
            methods::CREATE_BOT_INVITE => Box::pin(bots::create_bot_invite(self, params)).await,
            methods::REDEEM_BOT_INVITE => Box::pin(bots::redeem_bot_invite(self, params)).await,
            methods::WATCH_DEVICE_TRUST => trust::watch(self),
            methods::WATCH_ENCRYPTION_STATE => e2e::watch(self),
            methods::GET_ENCRYPTION_STATE
            | methods::SET_UP_ENCRYPTION
            | methods::UNLOCK_ENCRYPTION
            | methods::CHANGE_RECOVERY_PASSPHRASE
            | methods::ROTATE_KEYS
            | methods::ALLOW_DEVICE_KEY
            | methods::SET_NEW_CHATS_ENCRYPTED
            | methods::GET_CHAT_ENCRYPTION => Box::pin(e2e::call(self, method, params)).await,
            methods::START_DEVICE_PAIRING
            | methods::APPROVE_DEVICE_PAIRING
            | methods::CANCEL_DEVICE_PAIRING
            | methods::JOIN_DEVICE_GROUP
            | methods::REMOVE_TRUSTED_DEVICE
            | methods::SET_REQUIRE_PAIRED_DEVICES
            | methods::SET_DEVICE_RECEIVE_ONLY => Box::pin(trust::call(self, method, params)).await,
            methods::MIGRATE_CHATS => migrations::migrate_chats(self, params),
            methods::BEGIN_CHAT_MIGRATION
            | methods::WRITE_CHAT_MIGRATION_CHUNK
            | methods::COMMIT_CHAT_MIGRATION
            | methods::ABORT_CHAT_MIGRATION => {
                Box::pin(migrations::receive(self, method, params)).await
            }
            other => Err(RpcError::UnknownMethod(other.to_string())),
        }
    }
}

#[cfg(test)]
mod tests;
