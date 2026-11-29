//! End-to-end encryption: Settings → Encryption (docs/design/e2e-chats.md
//! §11), answered by the engine that holds the keys. Relayed only inside a
//! Noise session (`MethodSpec::noise_only`).

use futures::StreamExt;
use serde_json::Value;

use super::*;
use crate::e2e::E2e;

fn e2e(rpc: &EngineRpc) -> Result<&E2e, RpcError> {
    rpc.e2e.as_ref().ok_or_else(|| {
        RpcError::Failed("Encryption needs a signed-in device in your device group.".into())
    })
}

/// The state, then a fresh one on every key-ring change.
pub(super) fn watch(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    let keyring = e2e(rpc)?.keyring.clone();
    let changes = keyring.watch();
    let first = serde_json::to_value(keyring.state()).map_err(failed)?;
    let rest = futures::stream::unfold((keyring, changes), |(keyring, mut changes)| async move {
        changes.changed().await.ok()?;
        let state = serde_json::to_value(keyring.state()).ok()?;
        Some((state, (keyring, changes)))
    });
    Ok(RpcReply::Stream(
        futures::stream::once(async move { first })
            .chain(rest)
            .boxed(),
    ))
}

pub(super) async fn call(
    rpc: &EngineRpc,
    method: &str,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let e2e = e2e(rpc)?;
    let keyring = &e2e.keyring;
    let state = match method {
        methods::GET_ENCRYPTION_STATE => Ok(keyring.state()),
        methods::SET_UP_ENCRYPTION => {
            let p: cypher_proto::EncryptionPassphrase = parse_params(params)?;
            keyring.set_up(&p.passphrase).await
        }
        methods::UNLOCK_ENCRYPTION => {
            let p: cypher_proto::EncryptionPassphrase = parse_params(params)?;
            keyring.unlock(&p.passphrase).await
        }
        methods::CHANGE_RECOVERY_PASSPHRASE => {
            let p: cypher_proto::EncryptionPassphrase = parse_params(params)?;
            keyring.change_recovery(&p.passphrase).await
        }
        methods::ROTATE_KEYS => keyring.rotate_now().await,
        methods::ALLOW_DEVICE_KEY => {
            let p: cypher_proto::AllowDeviceKeyRequest = parse_params(params)?;
            keyring.allow_device(&p.device_id).await
        }
        methods::SET_NEW_CHATS_ENCRYPTED => {
            let p: cypher_proto::NewChatsEncryptedRequest = parse_params(params)?;
            keyring.set_new_chats(p.encrypted).await
        }
        methods::GET_CHAT_ENCRYPTION => {
            let p: cypher_proto::ChatEncryptionRequest = parse_params(params)?;
            return RpcReply::value(&chat_encryption(rpc, e2e, &p.chat_id));
        }
        other => return Err(RpcError::UnknownMethod(other.to_string())),
    }
    .map_err(RpcError::Failed)?;
    RpcReply::value(&state)
}

/// What this engine knows about `chat_id`'s encryption (§3.10: a device
/// that suspects a downgrade asks the chat's host over Noise).
fn chat_encryption(rpc: &EngineRpc, e2e: &E2e, chat_id: &str) -> cypher_proto::ChatEncryption {
    let row = rpc.workspace.row_e2e("chats", chat_id);
    let readable = row
        .as_ref()
        .is_some_and(|row| !e2e.keyring.row_keys("chats", chat_id, row).0.is_empty());
    cypher_proto::ChatEncryption {
        chat_id: chat_id.to_string(),
        encrypted: row
            .as_ref()
            .is_some_and(|row| row.state == cypher_e2e::RowState::On),
        state: row.as_ref().map(|row| {
            match row.state {
                cypher_e2e::RowState::On => "on",
                cypher_e2e::RowState::Converting => "converting",
            }
            .to_string()
        }),
        since: row.as_ref().and_then(|row| row.since),
        readable,
        hosted_here: rpc.workspace.is_host(chat_id),
        unreadable_rows: rpc
            .doc_host
            .room_stats(chat_id)
            .map_or(0, |(_, stats)| stats.unreadable_rows),
    }
}
