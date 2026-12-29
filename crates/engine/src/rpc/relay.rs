//! The service this device serves through its device-room relay: the full
//! engine surface, minus
//! - the methods only this device's own viewports and CLI may call
//!   (`MethodSpec::local` — device trust), so no other device can approve
//!   itself here or change the group's policy through this device's keys;
//! - forwarding to a third device. A relayed caller is answered here, never
//!   passed on under this device's identity — which would let an unpaired
//!   device borrow a paired one's trust.

use std::sync::Arc;

use async_trait::async_trait;
use cypher_rpc::{RpcError, RpcReply, RpcService, methods};
use serde_json::Value;

tokio::task_local! {
    /// Set while a relayed call runs: what it does is another device's
    /// request, so this device signs no launch records for it.
    static RELAYED: ();
}

/// Whether the current call came through the device-room relay.
pub fn is_relayed() -> bool {
    RELAYED.try_with(|_| ()).is_ok()
}

/// Whether a call names end-to-end encrypted content: `(method, params)`
/// → true when the chat or workspace it names is encrypted, or, naming
/// none, when this device holds encrypted chats at all.
pub type ContentGuard = Arc<dyn Fn(&str, &Value) -> bool + Send + Sync>;

/// The answer to encrypted content asked for over a plaintext link
/// (docs/design/e2e-chats.md §10.3).
pub use cypher_proto::E2E_REQUIRES_PAIRED;

pub struct RelayRpc {
    inner: Arc<dyn RpcService>,
    device_id: String,
    content_guard: Option<ContentGuard>,
}

impl RelayRpc {
    pub fn new(inner: Arc<dyn RpcService>, device_id: impl Into<String>) -> Self {
        Self {
            inner,
            device_id: device_id.into(),
            content_guard: None,
        }
    }

    /// Refuse encrypted chats' content on plaintext links (§10.3).
    pub fn with_content_guard(mut self, guard: ContentGuard) -> Self {
        self.content_guard = Some(guard);
        self
    }

    /// Whether `method` must be refused here: it carries chat content, the
    /// link isn't a Noise session, and what it names is encrypted (or it is
    /// one of the encryption RPCs, which never cross a plaintext link).
    fn refuses_content(&self, method: &str, params: &Value) -> bool {
        let Some(spec) = methods::spec(method) else {
            return false;
        };
        if !spec.chat_content || !cypher_rpc::on_plaintext_link() {
            return false;
        }
        spec.noise_only
            || self
                .content_guard
                .as_ref()
                .is_some_and(|guard| guard(method, params))
    }
}

/// The chat ids a call names (`chatId` and every `…ChatId`), and the
/// workspace ids (`botId`).
pub fn named_rows(params: &Value) -> (Vec<String>, Vec<String>) {
    let mut chats = Vec::new();
    let mut bots = Vec::new();
    if let Some(object) = params.as_object() {
        for (key, value) in object {
            let Some(id) = value.as_str() else { continue };
            if key == "chatId" || key.ends_with("ChatId") {
                chats.push(id.to_string());
            } else if key == "botId" {
                bots.push(id.to_string());
            }
        }
    }
    (chats, bots)
}

#[async_trait]
impl RpcService for RelayRpc {
    async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
        if methods::spec(method).is_some_and(|spec| spec.local) {
            return Err(RpcError::Failed(format!(
                "{method} can only be used on the device itself."
            )));
        }
        if params
            .get("targetDeviceId")
            .and_then(Value::as_str)
            .is_some_and(|target| target != self.device_id)
        {
            return Err(RpcError::Failed(
                "Calls through this device can't be passed on to another device.".into(),
            ));
        }
        if self.refuses_content(method, &params) {
            return Err(RpcError::Failed(format!(
                "{E2E_REQUIRES_PAIRED}: this chat is end-to-end encrypted; pair this device to open it."
            )));
        }
        RELAYED.scope((), self.inner.handle(method, params)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo;

    #[async_trait]
    impl RpcService for Echo {
        async fn handle(&self, method: &str, _: Value) -> Result<RpcReply, RpcError> {
            Ok(RpcReply::Value(serde_json::json!(method)))
        }
    }

    async fn call(method: &str, params: Value) -> Result<RpcReply, RpcError> {
        RelayRpc::new(Arc::new(Echo), "dev-a")
            .handle(method, params)
            .await
    }

    #[tokio::test]
    async fn relayed_calls_cannot_reach_local_methods_or_other_devices() {
        for method in [
            methods::SET_REQUIRE_PAIRED_DEVICES,
            methods::SET_DEVICE_RECEIVE_ONLY,
            methods::APPROVE_DEVICE_PAIRING,
            methods::JOIN_DEVICE_GROUP,
            methods::REMOVE_TRUSTED_DEVICE,
            methods::WATCH_DEVICE_TRUST,
            methods::DESKTOP_TOOL,
            methods::GET_COMPUTER_USE_SETTINGS,
            methods::SET_COMPUTER_USE_SETTINGS,
            methods::GET_COMPUTER_USE_STATUS,
            methods::OPEN_COMPUTER_USE_SYSTEM_SETTINGS,
            methods::STOP_DESKTOP_CONTROL,
            methods::PRESENT_DESKTOP_PAUSE_WINDOW,
        ] {
            let err = call(method, serde_json::json!({})).await.err().unwrap();
            assert!(
                err.to_string()
                    .contains("only be used on the device itself"),
                "{method}"
            );
        }
        let err = call(
            methods::OPEN_TERMINAL,
            serde_json::json!({ "targetDeviceId": "dev-c" }),
        )
        .await
        .err()
        .unwrap();
        assert!(err.to_string().contains("can't be passed on"), "{err}");

        assert!(
            call(
                methods::OPEN_TERMINAL,
                serde_json::json!({ "targetDeviceId": "dev-a" })
            )
            .await
            .is_ok()
        );
        assert!(
            call(methods::LIST_REPOS, serde_json::json!({}))
                .await
                .is_ok()
        );
    }

    /// §10.3: an encrypted chat's content crosses only Noise sessions; a
    /// plaintext link still reaches plaintext chats, files and terminals.
    #[tokio::test]
    async fn encrypted_content_is_refused_on_a_plaintext_link() {
        let guard: ContentGuard = Arc::new(|_, params| {
            let (chats, bots) = named_rows(params);
            chats.iter().any(|c| c == "c-enc") || bots.iter().any(|b| b == "w-enc")
        });
        let relay: Arc<dyn RpcService> =
            Arc::new(RelayRpc::new(Arc::new(Echo), "dev-a").with_content_guard(guard));
        let plaintext = cypher_rpc::PlaintextLink(relay.clone());
        let refused = |result: Result<RpcReply, RpcError>| {
            result
                .err()
                .is_some_and(|err| err.to_string().contains(E2E_REQUIRES_PAIRED))
        };
        for (method, params) in [
            (
                methods::WATCH_DOC_MESSAGES,
                serde_json::json!({"chatId": "c-enc"}),
            ),
            (
                methods::FETCH_TOOL_BLOB,
                serde_json::json!({"chatId": "c-enc", "partId": "p"}),
            ),
            (
                methods::UPLOAD_CHUNK,
                serde_json::json!({"chatId": "c-enc"}),
            ),
            (
                methods::START_SIDE_CHAT,
                serde_json::json!({"parentChatId": "c-enc"}),
            ),
            (
                methods::SEARCH_WORKSPACE_HISTORY,
                serde_json::json!({"botId": "w-enc"}),
            ),
            (methods::MIGRATE_BOT, serde_json::json!({"botId": "w-enc"})),
            (
                methods::OPEN_WORKSPACE_TOPIC,
                serde_json::json!({"botId": "w-enc"}),
            ),
            (
                methods::ARCHIVE_WORKSPACE_TOPIC,
                serde_json::json!({"botId": "w-enc", "chatId": "c-enc"}),
            ),
            (
                methods::FOCUS_WORKSPACE_TOPIC,
                serde_json::json!({"botId": "w-enc", "chatId": "c-enc"}),
            ),
            (methods::GET_ENCRYPTION_STATE, serde_json::json!({})),
        ] {
            assert!(
                refused(plaintext.handle(method, params.clone()).await),
                "{method}"
            );
            // The same call inside a Noise session is answered.
            assert!(
                relay.handle(method, params).await.is_ok(),
                "{method} over Noise"
            );
        }
        for (method, params) in [
            (
                methods::WATCH_DOC_MESSAGES,
                serde_json::json!({"chatId": "c-plain"}),
            ),
            (
                methods::MIGRATE_BOT,
                serde_json::json!({"botId": "w-plain"}),
            ),
            (
                methods::OPEN_TERMINAL,
                serde_json::json!({"chatId": "c-enc"}),
            ),
            (
                methods::READ_WORKSPACE_FILE,
                serde_json::json!({"chatId": "c-enc"}),
            ),
        ] {
            assert!(plaintext.handle(method, params).await.is_ok(), "{method}");
        }
    }
}
