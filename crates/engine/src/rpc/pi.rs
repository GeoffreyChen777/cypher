//! Pi runtime: install, packages, subagent profiles, translation, permissions,
//! providers.

use serde_json::Value;

use super::*;

pub(super) async fn install_pi(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    rpc.pi_runtime()?
        .install_latest()
        .await
        .map_err(RpcError::Failed)?;
    rpc.registry.invalidate_discovery(HarnessId::Pi);
    RpcReply::value(&crate::pi::packages::list(rpc.pi_runtime()?.paths()))
}

pub(super) async fn install_pi_package(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let p: PiPackageParams = parse_params(params)?;
    crate::pi::packages::install_package(rpc.pi_runtime()?.paths(), &p.source)
        .await
        .map_err(RpcError::Failed)?;
    rpc.reload_pi_runtime(crate::session::engine::Recycle::PiPackages)
        .await;
    RpcReply::value(&crate::pi::packages::list(rpc.pi_runtime()?.paths()))
}

pub(super) async fn set_pi_package_enabled(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let p: crate::pi::packages::SetPackageEnabled = parse_params(params)?;
    crate::pi::packages::set_package_enabled(rpc.pi_runtime()?.paths(), p)
        .map_err(RpcError::Failed)?;
    rpc.reload_pi_runtime(crate::session::engine::Recycle::PiPackages)
        .await;
    RpcReply::value(&crate::pi::packages::list(rpc.pi_runtime()?.paths()))
}

pub(super) async fn list_pi_subagents(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    let paths = rpc.pi_runtime()?.paths().clone();
    let agents = crate::util::off_runtime(move || crate::pi::subagents::list(&paths))
        .await
        .map_err(RpcError::Failed)?;
    RpcReply::value(&agents)
}

pub(super) async fn save_pi_subagent(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let body = strip_target(params);
    let request: SavePiSubagentParams = parse_params(body)?;
    request.agent.validate().map_err(RpcError::BadParams)?;
    let paths = rpc.pi_runtime()?.paths().clone();
    let list_paths = paths.clone();
    crate::util::off_runtime(move || {
        crate::pi::subagents::save(&paths, &request.agent, request.original_name.as_deref())
    })
    .await
    .map_err(RpcError::Failed)?
    .map_err(RpcError::BadParams)?;
    // The next child spawn has to read the new profile, and the
    // extension loads `agents/` once per process.
    rpc.reload_pi_runtime(crate::session::engine::Recycle::AllRuntimes)
        .await;
    let agents = crate::util::off_runtime(move || crate::pi::subagents::list(&list_paths))
        .await
        .map_err(RpcError::Failed)?;
    RpcReply::value(&agents)
}

pub(super) async fn delete_pi_subagent(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let body = strip_target(params);
    let request: DeletePiSubagentParams = parse_params(body)?;
    let paths = rpc.pi_runtime()?.paths().clone();
    let list_paths = paths.clone();
    crate::util::off_runtime(move || crate::pi::subagents::delete(&paths, &request.name))
        .await
        .map_err(RpcError::Failed)?
        .map_err(RpcError::BadParams)?;
    rpc.reload_pi_runtime(crate::session::engine::Recycle::AllRuntimes)
        .await;
    let agents = crate::util::off_runtime(move || crate::pi::subagents::list(&list_paths))
        .await
        .map_err(RpcError::Failed)?;
    RpcReply::value(&agents)
}

pub(super) async fn get_pi_translation_settings(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    let paths = rpc.pi_runtime()?.paths().clone();
    let settings = crate::util::off_runtime(move || crate::pi::translation::load(&paths))
        .await
        .map_err(RpcError::Failed)?;
    RpcReply::value(&settings)
}

pub(super) async fn set_pi_translation_settings(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let body = strip_target(params);
    let settings: crate::pi::translation::PiTranslationSettings = parse_params(body)?;
    settings.validate().map_err(RpcError::BadParams)?;
    let paths = rpc.pi_runtime()?.paths().clone();
    let previous_paths = paths.clone();
    let previous = crate::util::off_runtime(move || crate::pi::translation::load(&previous_paths))
        .await
        .map_err(RpcError::Failed)?;
    // Language/display changes and deselection need no model
    // discovery. Only newly selected ids require catalog validation.
    let added = settings.new_model_selections(&previous);
    if !added.is_empty() {
        rpc.require_pi_catalog_models(
            &added,
            Duration::from_secs(10),
            "Selected model is not in this device's Pi catalog; refresh and choose again",
        )
        .await?;
    }
    let saved = crate::util::off_runtime(move || crate::pi::translation::save(&paths, settings))
        .await
        .and_then(|result| result)
        .map_err(RpcError::Failed)?;
    // The extension reads translation.json on every input/message
    // hook. Do not invalidate model discovery or recycle sessions.
    RpcReply::value(&saved)
}

pub(super) async fn get_pi_permission_settings(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    let paths = rpc.pi_runtime()?.paths().clone();
    // `landstrip doctor` spawns a process: keep it off the runtime threads.
    let snapshot = crate::util::off_runtime(move || crate::pi::permissions::load(&paths))
        .await
        .map_err(RpcError::Failed)?;
    RpcReply::value(&snapshot)
}

pub(super) async fn set_pi_permission_settings(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let body = strip_target(params);
    let settings: crate::pi::permissions::PiPermissionSettings = parse_params(body)?;
    settings.validate().map_err(RpcError::BadParams)?;
    let paths = rpc.pi_runtime()?.paths().clone();
    let snapshot = crate::util::off_runtime(move || crate::pi::permissions::save(&paths, settings))
        .await
        .and_then(|result| result)
        .map_err(RpcError::Failed)?;
    // The extension reads permissions.json at the start of every turn: no
    // session needs recycling.
    RpcReply::value(&snapshot)
}

pub(super) fn detect_pi_language(params: Value) -> Result<RpcReply, RpcError> {
    let p: DetectPiLanguageParams = parse_params(params)?;
    if p.text.chars().count() > 24_000 {
        return Err(RpcError::BadParams(
            "Text is too long for offline language detection".into(),
        ));
    }
    RpcReply::value(&crate::pi::translation::detect_language(&p.text))
}

pub(super) async fn pi_provider(
    rpc: &EngineRpc,
    method: &str,
    params: Value,
) -> Result<RpcReply, RpcError> {
    // Routing is consumed here, never passed to the Runtime helper.
    // Non-local requests have already been forwarded above.
    let params = strip_target(params);
    let (action, args) = match method {
        methods::LIST_PI_PROVIDERS => ("list", serde_json::json!({})),
        methods::SAVE_PI_PROVIDER => {
            let p = serde_json::from_value::<crate::pi::providers::SaveProvider>(params)
                .map_err(|_| RpcError::BadParams("Invalid provider settings.".into()))?;
            (
                "save",
                serde_json::to_value(p)
                    .map_err(|_| RpcError::BadParams("Invalid provider.".into()))?,
            )
        }
        _ => {
            let id = params
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| RpcError::BadParams("Missing provider id.".into()))?;
            let action = match method {
                methods::REFRESH_PI_PROVIDER => "refresh",
                methods::LOGOUT_PI_PROVIDER => "logout",
                _ => "remove",
            };
            (action, serde_json::json!({ "id": id }))
        }
    };
    let result = crate::pi::providers::request(rpc.pi_runtime()?.paths(), action, args).await;
    // Even a partially completed disk operation needs cache invalidation.
    if action != "list" {
        rpc.reload_pi_runtime(crate::session::engine::Recycle::AllRuntimes)
            .await;
    }
    RpcReply::value(&result.map_err(RpcError::Failed)?)
}

pub(super) fn begin_pi_provider_login(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let id = params
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RpcError::BadParams("Missing provider id.".into()))?;
    let status = rpc
        .provider_logins
        .begin(rpc.pi_runtime()?.paths(), id)
        .map_err(RpcError::Failed)?;
    RpcReply::value(&status)
}

pub(super) async fn pi_provider_login(
    rpc: &EngineRpc,
    method: &str,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let id = params
        .get("attemptId")
        .and_then(serde_json::Value::as_str)
        .filter(|id| id.len() <= 64)
        .ok_or_else(|| RpcError::BadParams("Provider sign-in attempt ID required.".into()))?;
    let status = match method {
        methods::COMPLETE_PI_PROVIDER_LOGIN => {
            let callback = params
                .get("callbackUrl")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| RpcError::BadParams("Callback URL required.".into()))?;
            rpc.provider_logins.respond(id, callback)
        }
        methods::CANCEL_PI_PROVIDER_LOGIN => rpc.provider_logins.cancel(id),
        _ => rpc.provider_logins.status(id),
    }
    .map_err(RpcError::Failed)?;
    if status.phase == "succeeded" {
        // A provider whose bundled package stays off until sign-in (Devin)
        // needs it in settings.json before Pi sessions can list its models.
        if let Some(source) = crate::pi::packages::sign_in_package(&status.provider_id) {
            let paths = rpc.pi_runtime()?.paths().clone();
            if !crate::pi::packages::enabled(&paths, source) {
                let enabled = crate::pi::packages::set_package_enabled(
                    &paths,
                    crate::pi::packages::SetPackageEnabled {
                        source: source.into(),
                        enabled: true,
                    },
                );
                if let Err(error) = enabled {
                    tracing::warn!(%error, "could not enable the signed-in provider's package");
                }
            }
        }
        rpc.reload_pi_runtime(crate::session::engine::Recycle::AllRuntimes)
            .await;
    }
    RpcReply::value(&status)
}

pub(super) async fn pi_session_modes(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: PiSessionModesParams = parse_params(params)?;
    let sessions = rpc.sessions.clone();
    // A native Claude chat needs no Pi Runtime for this (the agent dir only
    // gives Fast mode's default).
    if let Some(chat_id) = p.chat_id.clone()
        && sessions.is_claude_native(&chat_id)
    {
        let agent_dir = rpc.pi_runtime().ok().map(|r| r.paths().agent_dir.clone());
        // A toggle made while no driver was live waits in the harness for the
        // chat's next start; until then the sidecar still holds the old value.
        let pending = rpc
            .registry
            .resolve(cypher_proto::HarnessId::ClaudeCode)
            .ok()
            .and_then(|harness| harness.pending_fast_mode(&chat_id));
        let mut modes = crate::util::off_runtime(move || {
            let sidecar = sessions.claude_sidecar_file(&chat_id);
            crate::pi::session_modes::read_claude(sidecar.as_deref(), agent_dir.as_deref())
        })
        .await
        .map_err(RpcError::Failed)?;
        if let Some(fast) = pending {
            modes.fast = fast;
        }
        modes.goal = p
            .chat_id
            .as_deref()
            .and_then(|id| rpc.sessions.goal_badge(id));
        return RpcReply::value(&modes);
    }
    if let Some(chat_id) = p.chat_id.clone()
        && sessions.is_antigravity(&chat_id)
    {
        let mut modes = crate::util::off_runtime(move || {
            let sidecar = sessions.agy_sidecar_file(&chat_id);
            crate::pi::session_modes::read_claude(sidecar.as_deref(), None)
        })
        .await
        .map_err(RpcError::Failed)?;
        modes.fast = false;
        modes.goal = p
            .chat_id
            .as_deref()
            .and_then(|id| rpc.sessions.goal_badge(id));
        return RpcReply::value(&modes);
    }
    let agent_dir = rpc.pi_runtime()?.paths().agent_dir.clone();
    // The goal is the engine's (docs/design/commands.md §3.1) wherever this
    // host runs goals; an older Runtime's pi-goal keeps its session entry.
    let engine_goal = p
        .chat_id
        .as_deref()
        .filter(|_| rpc.sessions.goals_available())
        .map(|chat_id| rpc.sessions.goal_badge(chat_id));
    let modes = crate::util::off_runtime(move || {
        let session = p
            .chat_id
            .as_deref()
            .and_then(|chat_id| sessions.pi_session_file(chat_id));
        crate::pi::session_modes::read(session.as_deref(), &agent_dir)
    })
    .await
    .map_err(RpcError::Failed)?;
    let mut modes = modes;
    if let Some(goal) = engine_goal {
        modes.goal = goal;
    }
    RpcReply::value(&modes)
}

/// `SetChatFastMode {chatId, enabled}`: the `/` menu's Fast mode toggle on a
/// native Claude chat (runtimes.md §7.1). The engine sends the driver
/// `level {fastMode}` (a value, not a flip, and no turn: the menu's state and
/// the driver's cannot cross), or, with no driver live, the chat's next start
/// carries it. A Pi chat keeps `/fast` (its plugin owns the switch).
pub(super) async fn set_chat_fast_mode(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let p: SetChatFastModeParams = parse_params(params)?;
    if !rpc.sessions.is_claude_native(&p.chat_id) {
        return Err(RpcError::BadParams(
            "Fast mode is set with /fast on this chat".into(),
        ));
    }
    let harness = rpc
        .registry
        .resolve(cypher_proto::HarnessId::ClaudeCode)
        .map_err(|e| RpcError::Failed(e.to_string()))?;
    let applied = harness.set_fast_mode(&p.chat_id, p.enabled);
    RpcReply::value(&serde_json::json!({ "applied": applied, "enabled": p.enabled }))
}
