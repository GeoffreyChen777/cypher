//! Harness catalog toggles and slash-command discovery.

use serde_json::Value;

use super::*;

pub(super) fn set_harness_enabled(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: SetHarnessEnabledParams = parse_params(params)?;
    rpc.registry
        .set_enabled(p.harness, p.enabled)
        .map_err(RpcError::Failed)?;
    // Fresh catalog in the reply: the page repaints from it in one
    // round trip, and a refused/raced toggle self-corrects.
    RpcReply::value(&rpc.registry.descriptors())
}

pub(super) async fn list_commands(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    // Same shape as ListModels: forces a lazy resolve, then the
    // harness's own (cached) discovery. A harness without slash commands
    // returns an empty list from the trait default.
    let p: ListCommandsParams = parse_params(params)?;
    let harness = rpc.registry.resolve(p.harness).map_err(failed)?;
    let commands = harness.commands().await.map_err(failed)?;
    // The table (docs/design/commands.md §2.4) for a client that asks for
    // it; the legacy list otherwise, byte for byte what a shipped client
    // has always read.
    let runtime = crate::commands::Runtime::of(p.harness);
    match (p.table, runtime) {
        (Some(version), Some(runtime)) if version >= 1 => {
            let chat = p
                .chat_id
                .as_deref()
                .and_then(|id| rpc.workspace.chat(id).ok().flatten());
            let customs = rpc
                .workspace
                .records::<cypher_proto::CustomCommand>(cypher_proto::KIND_CUSTOM_COMMANDS);
            RpcReply::value(&crate::commands::table_listing(
                runtime,
                &commands,
                chat.as_ref(),
                &customs,
            ))
        }
        _ => RpcReply::value(&commands),
    }
}
