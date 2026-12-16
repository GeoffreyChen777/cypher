//! In-process registry server speaking the same JSON WS protocol as
//! `apps/edge/src/registry/registry-room.ts`, built on the SAME merge fn the client uses
//! (`cypher_doc::apply_op`). Test infrastructure only (`mock-server` feature):
//! cypher-sync's client tests and cypher-engine's two-engine integration tests
//! run against this; TS↔Rust interop is proven separately against a real DO
//! by the `--ignored` live-edge tests and scripts/e2e-smoke.sh.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use cypher_doc::{RegistryRow, RowOp, apply_op};

use super::frames::E2eHead;
use crate::lock;

type NotifyHandler = Arc<dyn Fn(&str, &Value) -> Option<(u16, Value)> + Send + Sync>;

#[derive(Default)]
struct Shared {
    rows: HashMap<(String, String), RegistryRow>,
    seq: u64,
    gc_floor: u64,
    presence: HashMap<String, i64>,
    /// Pushes accepted per device (assertion surface for tests).
    pushes: HashMap<String, u64>,
    /// The trust chain length the room reports (`state.trust`, `trust`
    /// frames); `None` behaves like a Worker without chain-head pushes.
    trust: Option<u64>,
    /// The E2E head the room reports inside `state.trust.e2e` and `trust.e2e`
    /// to sockets that declared both `trust` and `e2e1`.
    trust_e2e: Option<E2eHead>,
    /// When true, behave like an older Worker that does not negotiate `notify`.
    notify_disabled: bool,
    /// Optional custom handler for `t: "notify"` frames; returning `None`
    /// suppresses the reply (e.g. to simulate a dropped socket mid-flight).
    notify_handler: Option<NotifyHandler>,
    /// Recorded `(path, body)` for every accepted `t: "notify"` frame.
    notifies: Vec<(String, Value)>,
    /// Every hello's `caps`, in arrival order.
    hello_caps: Vec<Vec<String>>,
    /// Devices seen saying hello: `device → (at, caps)` (the RegistryRoom's
    /// `device_seen`, docs/design/e2e-chats.md §8.2).
    seen: HashMap<String, (i64, Vec<String>)>,
    /// How long a hello waits for its `state` (a slow or stalled join).
    state_delay: std::time::Duration,
}

/// A running mock registry server on a local TCP port.
pub struct MockRegistryServer {
    addr: std::net::SocketAddr,
    state: Arc<Mutex<Shared>>,
    trust_tx: broadcast::Sender<(u64, Option<E2eHead>)>,
    drop_tx: broadcast::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl MockRegistryServer {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let state = Arc::new(Mutex::new(Shared::default()));
        let (tx, _) = broadcast::channel(1024);
        let (trust_tx, _) = broadcast::channel(64);
        let (drop_tx, _) = broadcast::channel(16);
        let accept_state = state.clone();
        let accept_tx = tx.clone();
        let accept_trust = trust_tx.clone();
        let accept_drop = drop_tx.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let state = accept_state.clone();
                let bcast = accept_tx.clone();
                let trust = accept_trust.subscribe();
                let drop_rx = accept_drop.subscribe();
                tokio::spawn(async move {
                    let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    serve(ws, state, bcast, trust, drop_rx).await;
                });
            }
        });
        Self {
            addr,
            state,
            trust_tx,
            drop_tx,
            task,
        }
    }

    /// Start reporting the trust chain length (`None`: like an old Worker).
    pub fn set_trust_head(&self, length: Option<u64>) {
        lock(&self.state).trust = length;
    }

    /// Start reporting an E2E head inside `state.trust.e2e` / `trust.e2e`.
    pub fn set_trust_e2e_head(&self, e2e: Option<E2eHead>) {
        lock(&self.state).trust_e2e = e2e;
    }

    /// The chain grew: store `length` and send the `trust` frame to every
    /// ready socket whose hello declared the capability.
    pub fn push_trust_head(&self, length: u64) {
        let e2e = {
            let mut state = lock(&self.state);
            state.trust = Some(length);
            state.trust_e2e
        };
        let _ = self.trust_tx.send((length, e2e));
    }

    /// The chain or E2E records changed: store both and send the `trust` frame
    /// to ready sockets (carrying `e2e` to `e2e1` sockets).
    pub fn push_trust_e2e_head(&self, length: u64, e2e: E2eHead) {
        {
            let mut state = lock(&self.state);
            state.trust = Some(length);
            state.trust_e2e = Some(e2e);
        }
        let _ = self.trust_tx.send((length, Some(e2e)));
    }

    /// Hold every hello's `state` answer for `delay` (zero: answer at once),
    /// like a room whose upgrade went through but whose join is slow.
    pub fn set_state_delay(&self, delay: std::time::Duration) {
        lock(&self.state).state_delay = delay;
    }

    /// Record a device as seen with `caps` (a client that isn't connected,
    /// such as a shipped iPhone).
    pub fn saw_device(&self, device: &str, at: i64, caps: &[&str]) {
        lock(&self.state).seen.insert(
            device.to_string(),
            (at, caps.iter().map(|c| c.to_string()).collect()),
        );
    }

    /// Enable or disable `notify` capability negotiation (`false` simulates an
    /// older Worker that omits `state.notify`).
    pub fn set_notify_supported(&self, supported: bool) {
        lock(&self.state).notify_disabled = !supported;
    }

    /// Install a handler for `t: "notify"` frames. Returning `None` drops the
    /// reply without closing the socket (or combine with [`Self::disconnect_all`]).
    pub fn set_notify_handler(
        &self,
        handler: impl Fn(&str, &Value) -> Option<(u16, Value)> + Send + Sync + 'static,
    ) {
        lock(&self.state).notify_handler = Some(Arc::new(handler));
    }

    /// Every `(path, body)` received on `t: "notify"` frames so far.
    pub fn notifies(&self) -> Vec<(String, Value)> {
        lock(&self.state).notifies.clone()
    }

    /// Drop every currently connected socket immediately.
    pub fn disconnect_all(&self) {
        let _ = self.drop_tx.send(());
    }

    /// Every hello's `caps` so far.
    pub fn hello_caps(&self) -> Vec<Vec<String>> {
        lock(&self.state).hello_caps.clone()
    }

    pub fn url(&self) -> String {
        format!("ws://{}", self.addr)
    }

    pub fn seq(&self) -> u64 {
        lock(&self.state).seq
    }

    pub fn row(&self, kind: &str, id: &str) -> Option<RegistryRow> {
        lock(&self.state)
            .rows
            .get(&(kind.to_string(), id.to_string()))
            .cloned()
    }

    /// Every stored row (what the room holds, for tests that scan it).
    pub fn all_rows(&self) -> Vec<RegistryRow> {
        let mut rows: Vec<RegistryRow> = lock(&self.state).rows.values().cloned().collect();
        rows.sort_by(|a, b| (&a.kind, &a.id).cmp(&(&b.kind, &b.id)));
        rows
    }

    pub fn row_count(&self) -> usize {
        lock(&self.state).rows.len()
    }

    pub fn pushes(&self, device: &str) -> u64 {
        lock(&self.state).pushes.get(device).copied().unwrap_or(0)
    }

    /// Simulate an operator wipe (`POST /reset`): clients re-seed on rejoin.
    pub fn reset(&self) {
        let mut state = lock(&self.state);
        state.rows.clear();
        state.seq = 0;
        state.gc_floor = 0;
    }

    /// Simulate a tombstone-GC horizon jump: cursors below `floor` full-resync.
    pub fn set_gc_floor(&self, floor: u64) {
        lock(&self.state).gc_floor = floor;
    }
}

impl Drop for MockRegistryServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    ws: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    state: Arc<Mutex<Shared>>,
    bcast: broadcast::Sender<String>,
    mut trust_rx: broadcast::Receiver<(u64, Option<E2eHead>)>,
    mut drop_rx: broadcast::Receiver<()>,
) {
    let (mut sink, mut stream) = ws.split();
    let mut rx = bcast.subscribe();
    let mut device = String::new();
    let mut ready = false;
    let mut trust_capable = false;
    let mut e2e_capable = false;
    let mut notify_capable = false;
    loop {
        tokio::select! {
            _ = drop_rx.recv() => return,
            frame = stream.next() => {
                let text = match frame {
                    Some(Ok(WsMessage::Text(text))) => text.to_string(),
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => return,
                    Some(Ok(_)) => continue,
                };
                if text == "ping" {
                    if sink.send(WsMessage::Text("pong".into())).await.is_err() {
                        return;
                    }
                    continue;
                }
                let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                    return;
                };
                match frame.get("t").and_then(Value::as_str) {
                    Some("hello") => {
                        let cursor = frame.get("cursor").and_then(Value::as_u64);
                        device = frame
                            .get("device")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        ready = true;
                        let caps: Vec<String> = frame
                            .get("caps")
                            .and_then(Value::as_array)
                            .map(|caps| {
                                caps.iter()
                                    .filter_map(|c| c.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        trust_capable = caps.iter().any(|c| c == "trust");
                        e2e_capable = caps.iter().any(|c| c == "e2e1");
                        let reply = {
                            let mut state = lock(&state);
                            notify_capable =
                                !state.notify_disabled && caps.iter().any(|c| c == "notify");
                            state.hello_caps.push(caps.clone());
                            state
                                .seen
                                .insert(device.clone(), (crate::now_ms(), caps));
                            let full = match cursor {
                                None => true,
                                Some(c) => c < state.gc_floor || c > state.seq,
                            };
                            let rows: Vec<&RegistryRow> = state
                                .rows
                                .values()
                                .filter(|r| full || r.seq > cursor.unwrap_or(0))
                                .collect();
                            let mut reply = json!({
                                "t": "state",
                                "seq": state.seq,
                                "full": full,
                                "gcFloor": state.gc_floor,
                                "rows": rows,
                                "presence": state.presence,
                            });
                            if let Some(length) = state.trust.filter(|_| trust_capable) {
                                let mut trust = json!({ "length": length });
                                if e2e_capable
                                    && let Some(e2e) = state.trust_e2e
                                {
                                    trust["e2e"] = serde_json::to_value(e2e).unwrap();
                                }
                                reply["trust"] = trust;
                            }
                            if e2e_capable {
                                let mut clients: Vec<Value> = state
                                    .seen
                                    .iter()
                                    .map(|(device, (at, caps))| {
                                        json!({"device": device, "at": at, "caps": caps})
                                    })
                                    .collect();
                                clients.sort_by(|a, b| {
                                    a["device"].as_str().cmp(&b["device"].as_str())
                                });
                                reply["clients"] = Value::Array(clients);
                            }
                            if notify_capable {
                                reply["notify"] = json!(true);
                            }
                            (reply.to_string(), state.state_delay)
                        };
                        let (reply, delay) = reply;
                        if !delay.is_zero() {
                            tokio::time::sleep(delay).await;
                        }
                        if sink.send(WsMessage::Text(reply)).await.is_err() {
                            return;
                        }
                    }
                    Some("push") if ready => {
                        let batch = frame
                            .get("batch")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let Ok(ops) = serde_json::from_value::<Vec<RowOp>>(
                            frame.get("ops").cloned().unwrap_or(Value::Null),
                        ) else {
                            let _ = sink
                                .send(WsMessage::Text(
                                    json!({"t":"error","code":"invalid_op","message":"bad ops"})
                                        .to_string(),
                                ))
                                .await;
                            continue;
                        };
                        let (ack, rows_frame) = {
                            let mut state = lock(&state);
                            let next_seq = state.seq + 1;
                            let mut touched: Vec<RegistryRow> = Vec::new();
                            let mut applied = 0u64;
                            for op in &ops {
                                let key = (op.kind.clone(), op.id.clone());
                                let before = touched
                                    .iter()
                                    .find(|r| r.kind == op.kind && r.id == op.id)
                                    .or_else(|| state.rows.get(&key));
                                let (next, changed) = apply_op(before, op);
                                let Some(mut next) = next else { continue };
                                if !changed {
                                    continue;
                                }
                                applied += 1;
                                next.seq = next_seq;
                                touched.retain(|r| !(r.kind == next.kind && r.id == next.id));
                                touched.push(next);
                            }
                            if applied > 0 {
                                for row in &touched {
                                    state
                                        .rows
                                        .insert((row.kind.clone(), row.id.clone()), row.clone());
                                }
                                state.seq = next_seq;
                            }
                            *state.pushes.entry(device.clone()).or_default() += 1;
                            let seq = state.seq;
                            let ack =
                                json!({"t":"ack","batch":batch,"seq":seq,"applied":applied})
                                    .to_string();
                            let rows_frame = (applied > 0)
                                .then(|| json!({"t":"rows","seq":seq,"rows":touched}).to_string());
                            (ack, rows_frame)
                        };
                        // Same ordering as the DO: rows to everyone (this
                        // socket included, via the broadcast), then the ack.
                        if let Some(rows) = rows_frame {
                            let _ = bcast.send(rows);
                            // Drain our own broadcast copy first so ordering
                            // matches (rows before ack) on this socket too.
                            while let Ok(text) = rx.try_recv() {
                                if sink.send(WsMessage::Text(text)).await.is_err() {
                                    return;
                                }
                            }
                        }
                        if sink.send(WsMessage::Text(ack)).await.is_err() {
                            return;
                        }
                    }
                    Some("presence") if ready => {
                        let at = frame.get("at").and_then(Value::as_i64).unwrap_or(0);
                        lock(&state).presence.insert(device.clone(), at);
                        let _ = bcast.send(
                            json!({"t":"presence","device":device,"at":at}).to_string(),
                        );
                    }
                    Some("notify") => {
                        if !ready || !notify_capable {
                            let _ = sink
                                .send(WsMessage::Text(
                                    json!({"t":"error","code":"bad_frame","message":"notify requires hello with notify capability"})
                                        .to_string(),
                                ))
                                .await;
                            continue;
                        }
                        let id = frame.get("id").and_then(Value::as_str);
                        let path = frame.get("path").and_then(Value::as_str);
                        let Some((id, path)) = id.zip(path).filter(|(id, path)| {
                            !id.is_empty()
                                && id.len() <= 128
                                && (*path == "event" || *path == "activity")
                        }) else {
                            let _ = sink
                                .send(WsMessage::Text(
                                    json!({"t":"error","code":"bad_frame","message":"invalid notify frame"})
                                        .to_string(),
                                ))
                                .await;
                            continue;
                        };
                        let body = frame.get("body").cloned().unwrap_or(Value::Null);
                        if !body.is_object() {
                            let _ = sink
                                .send(WsMessage::Text(
                                    json!({"t":"notified","id":id,"status":400,"body":{"error":"invalid_request"}})
                                        .to_string(),
                                ))
                                .await;
                            continue;
                        }
                        let handler = {
                            let mut state = lock(&state);
                            state.notifies.push((path.to_string(), body.clone()));
                            state.notify_handler.clone()
                        };
                        let outcome = match handler {
                            Some(handler) => handler(path, &body),
                            None => Some((200, json!({"ok": true}))),
                        };
                        if let Some((status, reply_body)) = outcome
                            && sink
                                .send(WsMessage::Text(
                                    json!({"t":"notified","id":id,"status":status,"body":reply_body})
                                        .to_string(),
                                ))
                                .await
                                .is_err()
                        {
                            return;
                        }
                    }
                    Some("probe") => {
                        let seq = lock(&state).seq;
                        if sink
                            .send(WsMessage::Text(
                                json!({"t":"probe-ok","seq":seq}).to_string(),
                            ))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    _ => {
                        let _ = sink
                            .send(WsMessage::Text(
                                json!({"t":"error","code":"bad_frame","message":"unknown"})
                                    .to_string(),
                            ))
                            .await;
                    }
                }
            }
            pushed = trust_rx.recv() => {
                match pushed {
                    Ok((length, e2e)) => {
                        if ready && trust_capable {
                            let mut frame = json!({"t":"trust","length":length});
                            if e2e_capable
                                && let Some(e2e) = e2e
                            {
                                frame["e2e"] = serde_json::to_value(e2e).unwrap();
                            }
                            if sink.send(WsMessage::Text(frame.to_string())).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
            text = rx.recv() => {
                match text {
                    Ok(text) => {
                        if ready && sink.send(WsMessage::Text(text)).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        }
    }
}
