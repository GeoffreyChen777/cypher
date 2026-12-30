//! Computer Use RPC handlers (`DesktopTool`, settings, status, System Settings deep-link,
//! `StopDesktopControl`, and `PresentDesktopPauseWindow`).

use cypher_proto::{
    ComputerUseSettings, ComputerUseSystemSettingsPane, DesktopToolReply,
    PresentDesktopPauseWindowReply,
};
use serde::Deserialize;
use serde_json::Value;

use crate::computer_use::DesktopToolError;

use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DesktopToolParams {
    chat_id: String,
    tool: String,
    #[serde(default)]
    args: Value,
    #[serde(default)]
    tool_call_id: Option<String>,
    #[serde(default)]
    desktop_grant: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpenSystemSettingsParams {
    pane: ComputerUseSystemSettingsPane,
    #[serde(default, alias = "prompt_only")]
    prompt_only: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StopDesktopControlParams {
    #[serde(default)]
    chat_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PresentDesktopPauseWindowParams {
    chat_id: String,
    request_id: String,
}

/// Agent-facing `DesktopTool` RPC (`{ chatId, tool, args?, toolCallId? }` → `{ text, images?, isError? }`).
///
/// Eligibility failures (headless mode, unsupported OS, disabled in Settings) return an
/// `RpcError::Failed` refusal; runtime tool refusals and desktop errors return
/// `{ text, isError: true }` matching `MemoryTool` and `BotTool`.
pub(super) async fn desktop_tool(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: DesktopToolParams = parse_params(params)?;
    if p.chat_id.trim().is_empty() || p.chat_id.chars().count() > 256 {
        return Err(RpcError::BadParams("invalid chatId".into()));
    }
    let controller = rpc.desktop()?;
    // Enforce hard eligibility before dispatching.
    controller.ensure_eligible().map_err(failed)?;

    let tool_call_id = p.tool_call_id.filter(|id| !id.is_empty());
    match controller
        .execute_rpc_tool(
            &p.chat_id,
            &p.tool,
            p.args,
            tool_call_id,
            p.desktop_grant.as_deref(),
        )
        .await
    {
        Ok(reply) => RpcReply::value(&reply),
        Err(DesktopToolError::Ineligible(msg)) => Err(RpcError::Failed(msg)),
        Err(DesktopToolError::ToolFailed(msg)) => RpcReply::value(&DesktopToolReply::error(msg)),
    }
}

pub(super) fn get_computer_use_settings(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    let settings = rpc.desktop()?.settings().map_err(failed)?;
    RpcReply::value(&settings)
}

pub(super) async fn set_computer_use_settings(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let body = strip_target(params);
    let settings: ComputerUseSettings = parse_params(body)?;
    settings.validate().map_err(RpcError::BadParams)?;
    let saved = rpc.desktop()?.set_settings(&settings).map_err(failed)?;
    rpc.sessions.retire_all_stale_desktop_runs().await;
    RpcReply::value(&saved)
}

pub(super) fn get_computer_use_status(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    let status = rpc.desktop()?.status();
    RpcReply::value(&status)
}

pub(super) async fn open_computer_use_system_settings(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let body = strip_target(params);
    let p: OpenSystemSettingsParams = parse_params(body)?;
    let desktop = rpc.desktop()?.clone();
    if p.prompt_only {
        let pane = p.pane;
        let outcome = tokio::task::spawn_blocking(move || desktop.request_tcc_permission(pane))
            .await
            .map_err(|err| RpcError::Failed(format!("permission prompt task failed: {err}")))?
            .map_err(failed)?;
        return RpcReply::value(&serde_json::json!({
            "ok": true,
            "outcome": outcome,
        }));
    }
    desktop.open_system_settings(p.pane).map_err(failed)?;
    RpcReply::ok()
}

pub(super) fn stop_desktop_control(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let body = strip_target(params);
    let p: StopDesktopControlParams = if body.is_null() {
        StopDesktopControlParams::default()
    } else {
        parse_params(body)?
    };
    let reply = rpc.desktop()?.stop_desktop_control(p.chat_id.as_deref());
    RpcReply::value(&reply)
}

pub(super) fn present_desktop_pause_window(
    rpc: &EngineRpc,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let body = strip_target(params);
    let p: PresentDesktopPauseWindowParams = parse_params(body)?;
    if p.chat_id.trim().is_empty()
        || p.chat_id.chars().count() > 256
        || !p.request_id.starts_with(cypher_proto::CU_RESUME_PREFIX)
        || p.request_id.chars().count() > 256
    {
        return Err(RpcError::BadParams("invalid chatId or requestId".into()));
    }
    let presented = rpc
        .desktop()?
        .present_paused_window(&p.chat_id, &p.request_id)
        .map_err(failed)?;
    RpcReply::value(&PresentDesktopPauseWindowReply { presented })
}
