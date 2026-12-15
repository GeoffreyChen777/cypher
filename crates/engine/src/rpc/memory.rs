//! Memory (docs/design/memory.md): the agents' memory tool calls, and the
//! app's view and edits of one store.

use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MemoryToolParams {
    chat_id: String,
    tool: String,
    #[serde(default)]
    args: serde_json::Value,
    #[serde(default)]
    tool_call_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScopeParams {
    scope: cypher_proto::MemoryScope,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EditParams {
    scope: cypher_proto::MemoryScope,
    edit: cypher_proto::MemoryEdit,
}

/// A refusal is an answer the model should read, so tool failures come
/// back as text, marked `isError` (as `BotTool`'s, rpc/bots.rs) so the run
/// records a failed call; only a malformed call is an RPC error.
pub(super) async fn memory_tool(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let p: MemoryToolParams = parse_params(params)?;
    let args = if p.args.is_null() {
        serde_json::json!({})
    } else {
        p.args
    };
    let call = p.tool_call_id.filter(|id| !id.is_empty());
    RpcReply::value(&memory_tool_reply(
        rpc.memory()?.tool(&p.chat_id, &p.tool, args, call).await,
    ))
}

/// `{text}`, or `{text, isError: true}` for a refusal or failure.
fn memory_tool_reply<E: std::fmt::Display>(result: Result<String, E>) -> serde_json::Value {
    match result {
        Ok(text) => serde_json::json!({ "text": text }),
        Err(err) => serde_json::json!({ "text": err.to_string(), "isError": true }),
    }
}

pub(super) fn watch_memory(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let p: ScopeParams = parse_params(params)?;
    let stream = rpc.memory()?.watch(p.scope).map_err(failed)?;
    Ok(RpcReply::Stream(stream))
}

pub(super) async fn edit_memory(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    // Development builds only: `{scope, seed: {path, text, at}}` writes a
    // file as if made at `at` (ms), to judge reclaims with old notes.
    #[cfg(feature = "development")]
    if params.get("seed").is_some() {
        #[derive(Deserialize)]
        struct Seed {
            path: String,
            text: String,
            at: i64,
        }
        #[derive(Deserialize)]
        struct SeedParams {
            scope: cypher_proto::MemoryScope,
            seed: Seed,
        }
        let p: SeedParams = parse_params(params)?;
        rpc.memory()?
            .seed_file(&p.scope, &p.seed.path, &p.seed.text, p.seed.at)
            .await
            .map_err(failed)?;
        return RpcReply::value(&serde_json::json!({ "text": "Seeded." }));
    }
    let p: EditParams = parse_params(params)?;
    let text = rpc.memory()?.edit(p.scope, p.edit).await.map_err(failed)?;
    RpcReply::value(&serde_json::json!({ "text": text }))
}

#[cfg(test)]
mod tests {
    use super::memory_tool_reply;

    #[test]
    fn a_failed_memory_call_is_marked_as_an_error() {
        assert_eq!(
            memory_tool_reply::<String>(Ok("saved".into())),
            serde_json::json!({ "text": "saved" })
        );
        assert_eq!(
            memory_tool_reply::<String>(Err("no such file: /project/x.md".into())),
            serde_json::json!({ "text": "no such file: /project/x.md", "isError": true })
        );
    }
}
