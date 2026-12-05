//! What the engine asks of the Edge for end-to-end encryption: the
//! TrustRoom's key records (`/trust/e2e*`, docs/design/e2e-chats.md §3.9)
//! and an encrypted chat's stub (`POST /chat2/{chatId}/stub`, §5.2).
//! [`HttpE2eEdge`] is the real one; tests substitute an in-memory edge.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use cypher_e2e::{AkRecord, KeyEnvelope, PolicyRecord, RecoveryRecord, Switch};
use cypher_rpc::TokenSource;
use serde_json::{Value, json};

/// `GET /trust/e2e`, parsed. Records that don't parse are dropped (and
/// counted) rather than failing the whole read: each one is verified
/// against the chain anyway.
#[derive(Debug, Clone, Default)]
pub struct E2eSnapshot {
    pub keys: Vec<AkRecord>,
    pub envelopes: Vec<KeyEnvelope>,
    pub recovery: Option<RecoveryRecord>,
    pub policy: Option<PolicyRecord>,
    /// The Worker var `E2E_NEW_CHATS` (§8.1): what clients offer.
    pub new_chats: Switch,
    /// The TrustRoom's change counter (`head.rev`), when it sends one.
    pub rev: Option<u64>,
    pub unreadable: usize,
}

impl E2eSnapshot {
    pub fn parse(body: &Value) -> Self {
        let mut unreadable = 0;
        let list = |key: &str| -> Vec<Value> {
            body.get(key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let keys = list("keys")
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).map_err(|_| unreadable += 1).ok())
            .collect();
        let envelopes = list("envelopes")
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).map_err(|_| unreadable += 1).ok())
            .collect();
        let one = |key: &str| body.get(key).filter(|v| !v.is_null()).cloned();
        let recovery = one("recovery").and_then(|v| serde_json::from_value(v).ok());
        let policy = one("policy").and_then(|v| serde_json::from_value(v).ok());
        Self {
            keys,
            envelopes,
            recovery,
            policy,
            new_chats: Switch::parse(body["newChats"].as_str().unwrap_or("off")),
            rev: body["head"]["rev"].as_u64(),
            unreadable,
        }
    }
}

/// A compare-and-swap write's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Swap {
    Done,
    /// Someone wrote first (409): read again.
    Conflict,
}

#[async_trait]
pub trait E2eEdge: Send + Sync + 'static {
    async fn fetch(&self) -> Result<E2eSnapshot, String>;
    /// `POST /trust/e2e/keys {expect, key, envelopes}`.
    async fn post_key(
        &self,
        expect: u32,
        key: &AkRecord,
        envelopes: &[KeyEnvelope],
    ) -> Result<Swap, String>;
    /// `PUT /trust/e2e/envelopes {envelopes}` (insert-or-ignore).
    async fn put_envelopes(&self, envelopes: &[KeyEnvelope]) -> Result<(), String>;
    /// `PUT /trust/e2e/recovery {expectRev, recovery, envelopes}`.
    async fn put_recovery(
        &self,
        expect_rev: u32,
        recovery: &RecoveryRecord,
        envelopes: &[KeyEnvelope],
    ) -> Result<Swap, String>;
    /// `PUT /trust/e2e/policy {expectRev, policy}`.
    async fn put_policy(&self, expect_rev: u32, policy: &PolicyRecord) -> Result<Swap, String>;
    /// `POST /chat2/{chatId}/stub`: install the stub (body = its snapshot,
    /// `x-chat2-frontier` = the frontier to advertise).
    async fn post_stub(
        &self,
        chat_id: &str,
        snapshot: &[u8],
        frontier: &[u8],
    ) -> Result<(), String>;
}

/// The Edge over HTTP.
pub struct HttpE2eEdge {
    base: String,
    token: Arc<dyn TokenSource>,
    http: reqwest::Client,
}

impl HttpE2eEdge {
    pub fn new(edge_url: &str, token: Arc<dyn TokenSource>) -> Self {
        Self {
            base: edge_url.trim_end_matches('/').to_string(),
            token,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> Result<reqwest::RequestBuilder, String> {
        let token = self.token.token().await.ok_or("not signed in")?;
        Ok(self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(token))
    }

    async fn swap(&self, method: reqwest::Method, path: &str, body: Value) -> Result<Swap, String> {
        let response = self
            .request(method, path)
            .await?
            .json(&body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        match response.status().as_u16() {
            200..=299 => Ok(Swap::Done),
            409 => Ok(Swap::Conflict),
            status => {
                let body: Value = response.json().await.unwrap_or_default();
                Err(format!(
                    "{path} refused (HTTP {status}): {}",
                    body["reason"]
                        .as_str()
                        .or(body["error"].as_str())
                        .unwrap_or("")
                ))
            }
        }
    }
}

#[async_trait]
impl E2eEdge for HttpE2eEdge {
    async fn fetch(&self) -> Result<E2eSnapshot, String> {
        let response = self
            .request(reqwest::Method::GET, "/trust/e2e")
            .await?
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            // A Worker without the e2e routes: nothing to read, nothing on.
            return Ok(E2eSnapshot::default());
        }
        let body: Value = response
            .error_for_status()
            .map_err(|e| e.to_string())?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        Ok(E2eSnapshot::parse(&body))
    }

    async fn post_key(
        &self,
        expect: u32,
        key: &AkRecord,
        envelopes: &[KeyEnvelope],
    ) -> Result<Swap, String> {
        self.swap(
            reqwest::Method::POST,
            "/trust/e2e/keys",
            json!({"expect": expect, "key": key, "envelopes": envelopes}),
        )
        .await
    }

    async fn put_envelopes(&self, envelopes: &[KeyEnvelope]) -> Result<(), String> {
        for chunk in envelopes.chunks(64) {
            self.swap(
                reqwest::Method::PUT,
                "/trust/e2e/envelopes",
                json!({"envelopes": chunk}),
            )
            .await?;
        }
        Ok(())
    }

    async fn put_recovery(
        &self,
        expect_rev: u32,
        recovery: &RecoveryRecord,
        envelopes: &[KeyEnvelope],
    ) -> Result<Swap, String> {
        self.swap(
            reqwest::Method::PUT,
            "/trust/e2e/recovery",
            json!({"expectRev": expect_rev, "recovery": recovery, "envelopes": envelopes}),
        )
        .await
    }

    async fn put_policy(&self, expect_rev: u32, policy: &PolicyRecord) -> Result<Swap, String> {
        self.swap(
            reqwest::Method::PUT,
            "/trust/e2e/policy",
            json!({"expectRev": expect_rev, "policy": policy}),
        )
        .await
    }

    async fn post_stub(
        &self,
        chat_id: &str,
        snapshot: &[u8],
        frontier: &[u8],
    ) -> Result<(), String> {
        use base64::Engine as _;
        let response = self
            .request(reqwest::Method::POST, &format!("/chat2/{chat_id}/stub"))
            .await?
            .header(
                "x-chat2-frontier",
                base64::engine::general_purpose::STANDARD.encode(frontier),
            )
            .body(snapshot.to_vec())
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!(
                "stub refused (HTTP {})",
                response.status().as_u16()
            ))
        }
    }
}
