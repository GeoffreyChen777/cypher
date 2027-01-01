//! Client side: request/stream multiplexing over string frames, plus the adapter that
//! runs a client over an already-dialed WebSocket (device-room links).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::{ClientFrame, RpcError, ServerFrame};

/// Result of a prompt-only macOS Computer Use TCC permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerUsePermissionPromptOutcome {
    /// The permission is already granted (or became granted immediately).
    Granted,
    /// macOS presented a native authorization prompt.
    PromptShown,
    /// macOS suppressed prompting; caller should confirm with the user before opening System Settings.
    NeedsSystemSettings,
}

/// Per-stream queue depth. Bounded: route_frame awaits a full queue, pausing
/// the connection reader — transport backpressure instead of unbounded growth
/// when a consumer stalls behind a fast producer (watch frames every 120ms
/// during streaming used to pile up whole-transcript payloads here).
const STREAM_QUEUE_CAP: usize = 256;

enum Pending {
    Call(oneshot::Sender<Result<serde_json::Value, RpcError>>),
    Stream(mpsc::Sender<serde_json::Value>),
}

struct Shared {
    pending: Mutex<HashMap<u64, Pending>>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Pending>> {
        crate::lock(&self.pending)
    }
}

/// Dials a replacement for a connection that closed
/// ([`RpcClient::with_redial`]).
pub type Redial =
    Arc<dyn Fn() -> futures::future::BoxFuture<'static, Result<RpcClient, RpcError>> + Send + Sync>;

/// A failed redial is not repeated for this long: every watch of a viewport
/// retries on its own, and one dial answers them all.
const REDIAL_PAUSE: std::time::Duration = std::time::Duration::from_millis(500);

struct Redialer {
    dial: Redial,
    /// One dial at a time; holds when the last one failed.
    last_failure: tokio::sync::Mutex<Option<std::time::Instant>>,
}

/// Why a request got no answer: it never left (the connection was already
/// closed, so sending it again elsewhere is safe), or it failed.
enum Unanswered {
    Unsent,
    Failed(RpcError),
}

impl From<Unanswered> for RpcError {
    fn from(unanswered: Unanswered) -> Self {
        match unanswered {
            Unanswered::Unsent => RpcError::Closed,
            Unanswered::Failed(err) => err,
        }
    }
}

/// One connection: its outbound queue, the requests waiting on it and the
/// task reading its frames.
struct Conn {
    out: mpsc::Sender<String>,
    shared: Arc<Shared>,
    next_id: AtomicU64,
    reader: tokio::task::JoinHandle<()>,
}

/// A multiplexing RPC client over any string-frame duplex ([`crate::memory_client`] or
/// [`crate::connect_local`]). Cheap to clone-by-Arc internally; use one per connection.
///
/// A client is one connection for life unless it was given a way to dial
/// another ([`Self::with_redial`]): then a request that finds the connection
/// closed dials again and goes out on the new one.
pub struct RpcClient {
    conn: Mutex<Arc<Conn>>,
    redial: Option<Redialer>,
}

// Unlike ordinary unary writes, desktop operations become unsafe when their
// caller leaves. Mirror engine-client.mjs's explicit AbortSignal cancellation.
struct CancelDesktopCall<'a>(&'a Conn, u64);

impl Drop for CancelDesktopCall<'_> {
    fn drop(&mut self) {
        let Self(conn, id) = *self;
        if conn.shared.lock().remove(&id).is_none() {
            return; // route_frame already delivered the response
        }
        let frame = ClientFrame {
            id,
            method: None,
            params: serde_json::Value::Null,
            cancel: true,
        };
        if let Ok(line) = serde_json::to_string(&frame)
            && let Err(mpsc::error::TrySendError::Full(line)) = conn.out.try_send(line)
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let out = conn.out.clone();
            handle.spawn(async move {
                let _ = out.send(line).await;
            });
        }
    }
}

impl Conn {
    fn new(out: mpsc::Sender<String>, mut inbound: mpsc::Receiver<String>) -> Self {
        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
        });
        let reader_shared = shared.clone();
        let reader_out = out.clone();
        let reader = tokio::spawn(async move {
            while let Some(payload) = inbound.recv().await {
                for line in payload.lines() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let frame: ServerFrame = match serde_json::from_str(line) {
                        Ok(frame) => frame,
                        Err(err) => {
                            tracing::warn!(error = %err, "rpc: dropping malformed server frame");
                            continue;
                        }
                    };
                    route_frame(&reader_shared, &reader_out, frame).await;
                }
            }
            // Connection closed: fail everything still pending.
            let drained: Vec<Pending> = {
                let mut pending = reader_shared.lock();
                pending.drain().map(|(_, p)| p).collect()
            };
            for entry in drained {
                if let Pending::Call(tx) = entry {
                    let _ = tx.send(Err(RpcError::Closed));
                }
                // Streams end by sender drop.
            }
        });
        Self {
            out,
            shared,
            next_id: AtomicU64::new(1),
            reader,
        }
    }

    async fn call(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, Unanswered> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.shared.lock().insert(id, Pending::Call(tx));
        let _cancel = (method == crate::methods::DESKTOP_TOOL).then(|| CancelDesktopCall(self, id));
        self.send(ClientFrame {
            id,
            method: Some(method.into()),
            params,
            cancel: false,
        })
        .await
        .inspect_err(|_| {
            self.shared.lock().remove(&id);
        })?;
        rx.await
            .map_err(|_| Unanswered::Failed(RpcError::Closed))?
            .map_err(Unanswered::Failed)
    }

    async fn subscribe(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<mpsc::Receiver<serde_json::Value>, Unanswered> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(STREAM_QUEUE_CAP);
        self.shared.lock().insert(id, Pending::Stream(tx));
        self.send(ClientFrame {
            id,
            method: Some(method.into()),
            params,
            cancel: false,
        })
        .await
        .inspect_err(|_| {
            self.shared.lock().remove(&id);
        })?;
        Ok(rx)
    }

    async fn send(&self, frame: ClientFrame) -> Result<(), Unanswered> {
        let json = serde_json::to_string(&frame).map_err(|e| {
            Unanswered::Failed(RpcError::Transport(format!("serialize frame: {e}")))
        })?;
        self.out.send(json).await.map_err(|_| Unanswered::Unsent)
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl RpcClient {
    /// Wrap an existing duplex: `out` carries client frames, `inbound` server frames.
    pub fn new(out: mpsc::Sender<String>, inbound: mpsc::Receiver<String>) -> Self {
        Self {
            conn: Mutex::new(Arc::new(Conn::new(out, inbound))),
            redial: None,
        }
    }

    /// Dial again with `dial` when a request finds the connection closed
    /// (the engine it reached restarted). Requests in flight when it closed
    /// still fail, and streams still end: only a request that never left is
    /// sent on the new connection, so nothing is delivered twice.
    ///
    /// `dial` is called on whatever executor made the request, which need
    /// not be a Tokio runtime: a dial that needs one hops onto it itself.
    pub fn with_redial(mut self, dial: Redial) -> Self {
        self.redial = Some(Redialer {
            dial,
            last_failure: tokio::sync::Mutex::new(None),
        });
        self
    }

    fn conn(&self) -> Arc<Conn> {
        crate::lock(&self.conn).clone()
    }

    /// The connection to use after `closed` turned out closed: one another
    /// request already dialed, else a new one.
    async fn reconnect(&self, closed: &Arc<Conn>) -> Result<Arc<Conn>, RpcError> {
        let Some(redialer) = &self.redial else {
            return Err(RpcError::Closed);
        };
        let mut last_failure = redialer.last_failure.lock().await;
        let current = self.conn();
        if !Arc::ptr_eq(&current, closed) {
            return Ok(current);
        }
        if last_failure.is_some_and(|at| at.elapsed() < REDIAL_PAUSE) {
            return Err(RpcError::Closed);
        }
        match (redialer.dial)().await {
            Ok(client) => {
                let conn = client.conn();
                *crate::lock(&self.conn) = conn.clone();
                *last_failure = None;
                tracing::info!("rpc: reconnected");
                Ok(conn)
            }
            Err(err) => {
                tracing::debug!(error = %err, "rpc: redial failed");
                *last_failure = Some(std::time::Instant::now());
                Err(RpcError::Closed)
            }
        }
    }

    /// Unary request.
    pub async fn call(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        let conn = self.conn();
        if self.redial.is_none() {
            return Ok(conn.call(method, params).await?);
        }
        match conn.call(method, params.clone()).await {
            Err(Unanswered::Unsent) => {
                let conn = self.reconnect(&conn).await?;
                Ok(conn.call(method, params).await?)
            }
            other => Ok(other?),
        }
    }

    /// Typed unary request.
    pub async fn call_as<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<T, RpcError> {
        let value = self.call(method, params).await?;
        serde_json::from_value(value).map_err(|e| RpcError::BadParams(e.to_string()))
    }

    async fn call_targeted<Req: serde::Serialize, Res: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        request: &Req,
        target_device_id: Option<&str>,
    ) -> Result<Res, RpcError> {
        let mut params = serde_json::to_value(request)
            .map_err(|e| RpcError::BadParams(format!("serialize params: {e}")))?;
        if let Some(target) = target_device_id.filter(|id| !id.trim().is_empty())
            && let Some(obj) = params.as_object_mut()
        {
            obj.insert(
                "targetDeviceId".into(),
                serde_json::Value::String(target.into()),
            );
        }
        self.call_as(method, params).await
    }

    /// Open a new parallel topic in a workspace on its host device.
    pub async fn open_workspace_topic(
        &self,
        request: &cypher_proto::OpenWorkspaceTopicRequest,
        target_device_id: Option<&str>,
    ) -> Result<cypher_proto::OpenWorkspaceTopicReply, RpcError> {
        self.call_targeted(
            crate::methods::OPEN_WORKSPACE_TOPIC,
            request,
            target_device_id,
        )
        .await
    }

    /// Archive (close) one open topic of a workspace on its host device.
    pub async fn archive_workspace_topic(
        &self,
        request: &cypher_proto::ArchiveWorkspaceTopicRequest,
        target_device_id: Option<&str>,
    ) -> Result<cypher_proto::ArchiveWorkspaceTopicReply, RpcError> {
        self.call_targeted(
            crate::methods::ARCHIVE_WORKSPACE_TOPIC,
            request,
            target_device_id,
        )
        .await
    }

    /// Focus one open topic of a workspace on its host device (`Bot.chatId`).
    pub async fn focus_workspace_topic(
        &self,
        request: &cypher_proto::FocusWorkspaceTopicRequest,
        target_device_id: Option<&str>,
    ) -> Result<cypher_proto::FocusWorkspaceTopicReply, RpcError> {
        self.call_targeted(
            crate::methods::FOCUS_WORKSPACE_TOPIC,
            request,
            target_device_id,
        )
        .await
    }

    /// Steer running `BotWork` on its host device (docs/design/work-v2.md §7).
    /// Steer prose is delivered ONLY over the E2E-encrypted
    /// `SessionCommandPayload::Steer` channel on `BotWork::steer_target_chat_id()`,
    /// NEVER stored in plaintext on `BotWork` registry rows.
    pub async fn steer_bot_work(
        &self,
        request: &cypher_proto::SteerBotWorkRequest,
        target_device_id: Option<&str>,
    ) -> Result<cypher_proto::SteerBotWorkReply, RpcError> {
        self.call_targeted(crate::methods::STEER_BOT_WORK, request, target_device_id)
            .await
    }

    /// Read device-local Computer Use v1 settings.
    pub async fn get_computer_use_settings(
        &self,
    ) -> Result<cypher_proto::ComputerUseSettings, RpcError> {
        self.call_as(
            crate::methods::GET_COMPUTER_USE_SETTINGS,
            serde_json::json!({}),
        )
        .await
    }

    /// Persist device-local Computer Use v1 settings (defaults are always preserved).
    pub async fn set_computer_use_settings(
        &self,
        settings: &cypher_proto::ComputerUseSettings,
    ) -> Result<cypher_proto::ComputerUseSettings, RpcError> {
        let params = serde_json::to_value(settings)
            .map_err(|e| RpcError::BadParams(format!("serialize params: {e}")))?;
        self.call_as(crate::methods::SET_COMPUTER_USE_SETTINGS, params)
            .await
    }

    /// Read Computer Use v1 platform eligibility, macOS TCC state, and active lock holder.
    pub async fn get_computer_use_status(
        &self,
    ) -> Result<cypher_proto::ComputerUseStatus, RpcError> {
        self.call_as(
            crate::methods::GET_COMPUTER_USE_STATUS,
            serde_json::json!({}),
        )
        .await
    }

    /// Trigger the native macOS TCC permission prompt for Computer Use without
    /// directly launching System Settings, returning whether a native prompt appeared
    /// or System Settings confirmation is required.
    pub async fn request_computer_use_permission(
        &self,
        pane: cypher_proto::ComputerUseSystemSettingsPane,
    ) -> Result<ComputerUsePermissionPromptOutcome, RpcError> {
        let value = self
            .call(
                crate::methods::OPEN_COMPUTER_USE_SYSTEM_SETTINGS,
                serde_json::json!({ "pane": pane, "promptOnly": true }),
            )
            .await?;
        let outcome = value
            .get("outcome")
            .cloned()
            .and_then(|v| serde_json::from_value::<ComputerUsePermissionPromptOutcome>(v).ok())
            .unwrap_or(ComputerUsePermissionPromptOutcome::NeedsSystemSettings);
        Ok(outcome)
    }

    /// Open a macOS System Settings privacy pane for Computer Use permissions.
    pub async fn open_computer_use_system_settings(
        &self,
        pane: cypher_proto::ComputerUseSystemSettingsPane,
    ) -> Result<(), RpcError> {
        let _ = self
            .call(
                crate::methods::OPEN_COMPUTER_USE_SYSTEM_SETTINGS,
                serde_json::json!({ "pane": pane }),
            )
            .await?;
        Ok(())
    }

    /// Immediately abort and release active desktop control (optionally scoped to `chat_id`).
    pub async fn stop_desktop_control(
        &self,
        chat_id: Option<&str>,
    ) -> Result<cypher_proto::StopDesktopControlReply, RpcError> {
        let params = match chat_id {
            Some(chat_id) => serde_json::json!({ "chatId": chat_id }),
            None => serde_json::json!({}),
        };
        self.call_as(crate::methods::STOP_DESKTOP_CONTROL, params)
            .await
    }

    /// Bring the target application window for an active Computer Use pause card to the front
    /// for the local user (`Show <App>`) without resolving or dismissing the pause wait.
    pub async fn present_desktop_pause_window(
        &self,
        chat_id: &str,
        request_id: &str,
    ) -> Result<cypher_proto::PresentDesktopPauseWindowReply, RpcError> {
        self.call_as(
            crate::methods::PRESENT_DESKTOP_PAUSE_WINDOW,
            serde_json::json!({ "chatId": chat_id, "requestId": request_id }),
        )
        .await
    }

    /// Streaming request: items arrive on the receiver; it closes when the server sends
    /// `{done}` or `{err}`, or the connection drops. Dropping the receiver cancels the
    /// stream server-side (the reader notices the dead channel and sends `{id, cancel}`).
    pub async fn subscribe(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<mpsc::Receiver<serde_json::Value>, RpcError> {
        let conn = self.conn();
        if self.redial.is_none() {
            return Ok(conn.subscribe(method, params).await?);
        }
        match conn.subscribe(method, params.clone()).await {
            Err(Unanswered::Unsent) => {
                let conn = self.reconnect(&conn).await?;
                Ok(conn.subscribe(method, params).await?)
            }
            other => Ok(other?),
        }
    }
}

async fn route_frame(shared: &Arc<Shared>, out: &mpsc::Sender<String>, frame: ServerFrame) {
    let id = frame.id;
    if let Some(err) = frame.err {
        match shared.lock().remove(&id) {
            Some(Pending::Call(tx)) => {
                let _ = tx.send(Err(RpcError::Failed(err)));
            }
            Some(Pending::Stream(_)) | None => {
                // Stream errored: the sender drop closes the receiver.
                tracing::debug!(id, %err, "rpc: stream ended with error");
            }
        }
        return;
    }
    if let Some(value) = frame.ok {
        if let Some(Pending::Call(tx)) = shared.lock().remove(&id) {
            let _ = tx.send(Ok(value));
        }
        return;
    }
    if let Some(item) = frame.item {
        // Clone the sender out of the lock: the bounded send must await
        // (backpressure) without holding `shared`.
        let tx = match shared.lock().get(&id) {
            Some(Pending::Stream(tx)) => Some(tx.clone()),
            _ => None,
        };
        let dead = match tx {
            Some(tx) => tx.send(item).await.is_err(),
            None => false,
        };
        if dead {
            // Receiver was dropped — cancel server-side and forget the stream.
            // Never await `out.send` inline on the reader task: if `out` is
            // full while the transport pump is blocked forwarding into
            // `inbound`, awaiting here forms a two-task deadlock cycle.
            shared.lock().remove(&id);
            if let Ok(json) = serde_json::to_string(&ClientFrame {
                id,
                method: None,
                params: serde_json::Value::Null,
                cancel: true,
            }) && let Err(mpsc::error::TrySendError::Full(json)) = out.try_send(json)
                && let Ok(handle) = tokio::runtime::Handle::try_current()
            {
                let out = out.clone();
                handle.spawn(async move {
                    let _ = out.send(json).await;
                });
            }
        }
        return;
    }
    if frame.done {
        shared.lock().remove(&id);
    }
}

pub(crate) fn client_from_websocket<S>(ws: tokio_tungstenite::WebSocketStream<S>) -> RpcClient
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut stream) = ws.split();
    let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
    let (in_tx, in_rx) = mpsc::channel::<String>(256);
    tokio::spawn(async move {
        let writer = async move {
            while let Some(text) = out_rx.recv().await {
                if sink.send(WsMessage::Text(text)).await.is_err() {
                    break;
                }
            }
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                sink.send(WsMessage::Close(None)),
            )
            .await;
        };
        let reader = async move {
            while let Some(message) = stream.next().await {
                match message {
                    Ok(WsMessage::Text(text)) => {
                        if in_tx.send(text).await.is_err() {
                            break;
                        }
                    }
                    Ok(WsMessage::Close(_)) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        };
        tokio::select! {
            _ = writer => {}
            _ = reader => {}
        }
    });
    RpcClient::new(out_tx, in_rx)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// When a subscription receiver is dropped while `out` is full (simulating a
    /// transport pump blocked trying to forward into `inbound`), `route_frame`
    /// must NOT await `out.send(cancel)` inline on the reader task — otherwise
    /// `reader` stops draining `inbound` and deadlocks the pump.
    #[tokio::test]
    async fn dropped_stream_cancel_does_not_deadlock_reader_when_out_and_in_are_full() {
        let (out_tx, mut out_rx) = mpsc::channel::<String>(2);
        let (in_tx, in_rx) = mpsc::channel::<String>(2);
        let client = Arc::new(RpcClient::new(out_tx.clone(), in_rx));

        // Open a subscription and read its request frame so we know its id.
        let sub_rx = client
            .subscribe("Stream", serde_json::json!({}))
            .await
            .unwrap();
        let sub_req: ClientFrame = serde_json::from_str(&out_rx.recv().await.unwrap()).unwrap();
        drop(sub_rx);

        // Start a unary call whose reply will prove the reader kept draining `inbound`.
        let call_task = tokio::spawn({
            let client = client.clone();
            async move { client.call("Ping", serde_json::json!({})).await }
        });
        let call_req: ClientFrame = serde_json::from_str(&out_rx.recv().await.unwrap()).unwrap();

        // Completely saturate `out_tx` (cap 2) without draining `out_rx`.
        out_tx.try_send("blocker-1".into()).unwrap();
        out_tx.try_send("blocker-2".into()).unwrap();
        assert_eq!(out_tx.capacity(), 0);

        // Push more frames than `in_tx`'s capacity (2): the first triggers
        // `dead == true` cancel sending, and subsequent frames + the unary reply
        // must all drain cleanly without deadlocking.
        tokio::time::timeout(Duration::from_secs(2), async {
            for i in 0..8 {
                let item = serde_json::to_string(&ServerFrame {
                    id: sub_req.id,
                    item: Some(serde_json::json!(i)),
                    ..Default::default()
                })
                .unwrap();
                in_tx.send(item).await.unwrap();
            }
            let reply = serde_json::to_string(&ServerFrame {
                id: call_req.id,
                ok: Some(serde_json::json!("pong")),
                ..Default::default()
            })
            .unwrap();
            in_tx.send(reply).await.unwrap();
        })
        .await
        .expect("reader must keep draining inbound even while out is full");

        let answer = tokio::time::timeout(Duration::from_secs(2), call_task)
            .await
            .expect("unary call reply must be delivered")
            .unwrap()
            .unwrap();
        assert_eq!(answer, serde_json::json!("pong"));

        // Once `out_rx` drains the blockers, the spawned cancel task delivers `{id, cancel}`.
        assert_eq!(out_rx.recv().await.as_deref(), Some("blocker-1"));
        assert_eq!(out_rx.recv().await.as_deref(), Some("blocker-2"));
        let cancel_raw = tokio::time::timeout(Duration::from_secs(2), out_rx.recv())
            .await
            .expect("cancel frame should arrive once out_rx drains")
            .unwrap();
        let cancel: ClientFrame = serde_json::from_str(&cancel_raw).unwrap();
        assert_eq!(cancel.id, sub_req.id);
        assert!(cancel.cancel);
    }
}
