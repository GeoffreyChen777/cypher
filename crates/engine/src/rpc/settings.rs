//! Device settings that pin a helper model (titles and context recovery),
//! and the appended system prompt.

use serde_json::Value;

use super::*;

/// What a desktop up to 0.4.10 gets for Settings → Providers → Claude's
/// web-search fallback, which only routed the search of pi-claude-bridge
/// chats (docs/design/runtimes.md §15.14). It shows it as the reason the
/// control is unavailable.
pub(super) const WEB_SEARCH_FALLBACK_RETIRED: &str = "Claude chats now search with Claude Code's own web search, and other models with their own; there is no fallback to set";

pub(super) async fn set_append_system_prompt(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let body = strip_target(params);
    let request: crate::pi::system_prompt::SetAppendSystemPrompt = parse_params(body)?;
    let saved = crate::pi::system_prompt::save(rpc.pi_runtime()?.paths(), request)
        .map_err(RpcError::Failed)?;
    // Pi reads the file at process start: drop parked children so each
    // chat's next message picks it up. Running turns finish untouched.
    rpc.sessions
        .recycle_idle_sessions(crate::session::engine::Recycle::AllRuntimes)
        .await;
    RpcReply::value(&saved)
}

pub(super) fn get_title_model_settings(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    let store = rpc.title_settings.as_ref().ok_or_else(|| {
        RpcError::Failed("Title settings unavailable; update this device's engine".into())
    })?;
    let settings = store.load_for_page().map_err(failed)?;
    RpcReply::value(&settings)
}

pub(super) async fn set_title_model_settings(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    // Require an explicit model field, including null for Auto.
    // An accidental {} must not clear the user's chosen model.
    if params.get("model").is_none() {
        return Err(RpcError::BadParams(
            "model is required (null selects Automatic)".into(),
        ));
    }
    let settings: cypher_proto::TitleModelSettings = parse_params(params)?;
    crate::session::title_settings::validate(&settings)
        .map_err(|e| RpcError::BadParams(e.to_string()))?;
    let store = rpc.title_settings.as_ref().ok_or_else(|| {
        RpcError::Failed("Title settings unavailable; update this device's engine".into())
    })?;
    if let Some(model) = &settings.model {
        rpc.require_pi_catalog_models(
            &[model.as_str()],
            Duration::from_secs(20),
            "Model is not in this device's Pi catalog; refresh and choose again",
        )
        .await?;
    }
    store.save(&settings).map_err(failed)?;
    RpcReply::value(&settings)
}

fn context_recovery_store(
    rpc: &EngineRpc,
) -> Result<&crate::session::context_recovery::ContextRecoverySettingsStore, RpcError> {
    rpc.context_recovery
        .as_ref()
        .map(|r| r.settings())
        .ok_or_else(|| {
            RpcError::Failed("Context recovery is unavailable; update this device's engine".into())
        })
}

pub(super) fn get_context_recovery_settings(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    let settings = context_recovery_store(rpc)?.load().map_err(failed)?;
    RpcReply::value(&settings)
}

pub(super) async fn set_context_recovery_settings(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let body = strip_target(params);
    let settings: cypher_proto::ContextRecoverySettings = parse_params(body)?;
    settings.validate().map_err(RpcError::BadParams)?;
    let store = context_recovery_store(rpc)?;
    // Only newly chosen models need the catalog: editing triggers or the
    // instruction, or deselecting, works while the catalog is unreachable.
    let previous = store.load().unwrap_or_default();
    let added = settings.new_model_selections(&previous);
    if !added.is_empty() {
        rpc.require_pi_catalog_models(
            &added,
            Duration::from_secs(10),
            "Selected model is not in this device's Pi catalog; refresh and choose again",
        )
        .await?;
    }
    store.save(&settings).map_err(failed)?;
    RpcReply::value(&settings)
}
