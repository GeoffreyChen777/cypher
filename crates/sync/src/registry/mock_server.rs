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
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use cypher_doc::{RegistryRow, RowOp, apply_op};

use super::RegistryPullQuery;
use super::frames::E2eHead;
use crate::lock;

type NotifyHandler = Arc<dyn Fn(&str, &Value) -> Option<(u16, Value)> + Send + Sync>;

struct LiveSocket {
    device: String,
    conn_presence: bool,
    last_legacy_peers: Option<bool>,
    tx: mpsc::UnboundedSender<String>,
}

#[derive(Default)]
struct Shared {
    rows: HashMap<(String, String), RegistryRow>,
    seq: u64,
    gc_floor: u64,
    presence: HashMap<String, i64>,
    /// Recorded `(device, at, activity)` for every inbound `t: "presence"` frame.
    presence_frames: Vec<(String, i64, Option<Value>)>,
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
    /// When true, behave like an older Worker that does not negotiate
    /// `conn_presence` (omits `state.connPresence`/`state.legacyPeers` and
    /// never emits `presence_gone`/`presence_mode`).
    conn_presence_disabled: bool,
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
    /// Connected ready sockets for `conn_presence` peer tracking (W3-5).
    next_socket_id: u64,
    sockets: HashMap<u64, LiveSocket>,
    /// How long a hello waits for its `state` (a slow or stalled join).
    state_delay: std::time::Duration,
    /// When `Some(limit)`, a `hello` with `caps: ["paged_sync"]` whose pending
    /// serialized rows exceed `limit` bytes gets `state_paged` (with `ready = false`).
    state_paged_threshold: Option<usize>,
    /// Number of `state_paged` frames sent (assertion surface for tests).
    state_paged_sent: u64,
    /// Total WebSocket connections accepted (proves re-hello stays on same WS).
    ws_connections: u64,
}

fn has_legacy_peers(sockets: &HashMap<u64, LiveSocket>, for_id: u64, for_device: &str) -> bool {
    sockets.iter().any(|(&other_id, other)| {
        other_id != for_id
            && (for_device.is_empty() || other.device != for_device)
            && !other.conn_presence
    })
}

fn disconnect_socket(state: &Arc<Mutex<Shared>>, socket_id: u64) {
    let mut state = lock(state);
    let Some(leaving) = state.sockets.remove(&socket_id) else {
        return;
    };
    let still_connected =
        !leaving.device.is_empty() && state.sockets.values().any(|s| s.device == leaving.device);
    let now = crate::now_ms();
    if !leaving.device.is_empty() && !still_connected {
        state.presence.remove(&leaving.device);
        let gone = json!({"t": "presence_gone", "device": leaving.device, "at": now}).to_string();
        for other in state.sockets.values() {
            if other.conn_presence {
                let _ = other.tx.send(gone.clone());
            }
        }
    }
    let updates: Vec<(u64, bool)> = state
        .sockets
        .iter()
        .filter(|(_, s)| s.conn_presence)
        .map(|(&id, s)| (id, has_legacy_peers(&state.sockets, id, &s.device)))
        .collect();
    for (id, next_legacy) in updates {
        if let Some(other) = state.sockets.get_mut(&id)
            && other.last_legacy_peers != Some(next_legacy)
        {
            other.last_legacy_peers = Some(next_legacy);
            let _ = other
                .tx
                .send(json!({"t": "presence_mode", "legacyPeers": next_legacy}).to_string());
        }
    }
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
                    lock(&state).ws_connections += 1;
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

    /// Enable or disable `conn_presence` capability negotiation (`false`
    /// simulates an older Worker that omits `state.connPresence`/`legacyPeers`
    /// and never emits `presence_gone`/`presence_mode`).
    pub fn set_conn_presence_supported(&self, supported: bool) {
        lock(&self.state).conn_presence_disabled = !supported;
    }

    /// Recorded `(device, at, activity)` for every inbound `t: "presence"` frame.
    pub fn presence_frames(&self) -> Vec<(String, i64, Option<Value>)> {
        lock(&self.state).presence_frames.clone()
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

    /// Configure the byte threshold above which `hello` with `paged_sync`
    /// answers `state_paged` instead of a single `state` frame.
    pub fn set_state_paged_threshold(&self, threshold: Option<usize>) {
        lock(&self.state).state_paged_threshold = threshold;
    }

    /// Number of `state_paged` frames sent so far.
    pub fn state_paged_sent(&self) -> u64 {
        lock(&self.state).state_paged_sent
    }

    /// Total WebSocket connections accepted so far.
    pub fn ws_connections(&self) -> u64 {
        lock(&self.state).ws_connections
    }

    /// Apply a batch of ops directly on the mock server (simulating a
    /// concurrent writer during pagination or before a client joins).
    pub fn apply_ops(&self, ops: &[RowOp]) -> u64 {
        let mut state = lock(&self.state);
        let next_seq = state.seq + 1;
        let mut touched: Vec<RegistryRow> = Vec::new();
        let mut applied = 0u64;
        for op in ops {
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
        state.seq
    }

    /// Serve `GET /rows` (paginated when `query.paged && !legacy_unpaged`)
    /// matching `apps/edge/src/registry/registry-room.ts`.
    pub fn http_rows(
        &self,
        query: &RegistryPullQuery,
        max_rows_override: Option<usize>,
        legacy_unpaged: bool,
    ) -> String {
        let state = lock(&self.state);
        let seq = state.seq;
        let gc_floor = state.gc_floor;
        let cursor = query.since;
        let full = match cursor {
            None => true,
            Some(c) => c < gc_floor || c > seq,
        };
        if !query.paged || legacy_unpaged {
            let mut rows: Vec<&RegistryRow> = state
                .rows
                .values()
                .filter(|r| full || r.seq > cursor.unwrap_or(0))
                .collect();
            rows.sort_by_key(|r| (r.seq, &r.kind, &r.id));
            return json!({
                "seq": seq,
                "full": full,
                "gcFloor": gc_floor,
                "rows": rows,
                "presence": state.presence,
            })
            .to_string();
        }
        let max_bytes = query.max_bytes.unwrap_or(1_048_576);
        let max_rows = max_rows_override
            .or(query.max_rows)
            .unwrap_or(1000)
            .clamp(1, 5000);
        if full {
            let mut all: Vec<&RegistryRow> = state.rows.values().collect();
            all.sort_by(|a, b| (&a.kind, &a.id).cmp(&(&b.kind, &b.id)));
            let iter = all.into_iter().filter(|r| match &query.after_kind {
                Some(ak) => {
                    let ai = query.after_id.as_deref().unwrap_or("");
                    r.kind.as_str() > ak.as_str()
                        || (r.kind.as_str() == ak.as_str() && r.id.as_str() > ai)
                }
                None => true,
            });
            let mut rows: Vec<&RegistryRow> = Vec::new();
            let mut used_bytes = 0usize;
            let mut has_more = false;
            for r in iter {
                if rows.len() >= max_rows {
                    has_more = true;
                    break;
                }
                let row_bytes = serde_json::to_string(r).unwrap().len() + 1;
                if !rows.is_empty() && used_bytes + row_bytes > max_bytes {
                    has_more = true;
                    break;
                }
                rows.push(r);
                used_bytes += row_bytes;
            }
            let mut body = json!({
                "seq": seq,
                "full": true,
                "gcFloor": gc_floor,
                "rows": rows,
                "presence": state.presence,
                "hasMore": has_more,
            });
            if has_more && let Some(last) = rows.last() {
                body["nextAfterKind"] = json!(last.kind);
                body["nextAfterId"] = json!(last.id);
            }
            return body.to_string();
        }

        // Delta mode: atomic seq-boundary pagination.
        let since = cursor.unwrap_or(0);
        let mut all: Vec<&RegistryRow> = state.rows.values().filter(|r| r.seq > since).collect();
        all.sort_by(|a, b| (a.seq, &a.kind, &a.id).cmp(&(b.seq, &b.kind, &b.id)));
        let mut rows: Vec<&RegistryRow> = Vec::new();
        let mut used_bytes = 0usize;
        let mut last_emitted_seq = since;
        let mut has_more = false;

        let mut batch_seq: Option<u64> = None;
        let mut batch_rows: Vec<&RegistryRow> = Vec::new();
        let mut batch_bytes = 0usize;

        for r in all {
            let row_bytes = serde_json::to_string(r).unwrap().len() + 1;
            if let Some(bs) = batch_seq
                && r.seq != bs
            {
                rows.append(&mut batch_rows);
                used_bytes += batch_bytes;
                last_emitted_seq = bs;
                batch_seq = Some(r.seq);
                if !rows.is_empty()
                    && (rows.len() + 1 > max_rows || used_bytes + row_bytes > max_bytes)
                {
                    has_more = true;
                    break;
                }
                batch_rows.push(r);
                batch_bytes = row_bytes;
                continue;
            }
            batch_seq = Some(r.seq);
            if !rows.is_empty()
                && (rows.len() + batch_rows.len() + 1 > max_rows
                    || used_bytes + batch_bytes + row_bytes > max_bytes)
            {
                batch_rows.clear();
                has_more = true;
                break;
            }
            batch_rows.push(r);
            batch_bytes += row_bytes;
        }
        if !has_more
            && let Some(bs) = batch_seq
            && !batch_rows.is_empty()
        {
            rows.append(&mut batch_rows);
            last_emitted_seq = bs;
        }
        let mut body = json!({
            "seq": if has_more { last_emitted_seq } else { seq },
            "full": false,
            "gcFloor": gc_floor,
            "rows": rows,
            "presence": state.presence,
            "hasMore": has_more,
        });
        if has_more {
            body["nextSince"] = json!(last_emitted_seq);
        }
        body.to_string()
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
    let (direct_tx, mut direct_rx) = mpsc::unbounded_channel::<String>();
    let socket_id = {
        let mut s = lock(&state);
        s.next_socket_id += 1;
        s.next_socket_id
    };
    struct DisconnectGuard {
        state: Arc<Mutex<Shared>>,
        socket_id: u64,
    }
    impl Drop for DisconnectGuard {
        fn drop(&mut self) {
            disconnect_socket(&self.state, self.socket_id);
        }
    }
    let _disconnect_guard = DisconnectGuard {
        state: state.clone(),
        socket_id,
    };
    let mut device = String::new();
    let mut ready = false;
    let mut trust_capable = false;
    let mut e2e_capable = false;
    let mut notify_capable = false;
    loop {
        tokio::select! {
            _ = drop_rx.recv() => return,
            direct = direct_rx.recv() => {
                if let Some(text) = direct
                    && sink.send(WsMessage::Text(text)).await.is_err()
                {
                    return;
                }
            }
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
                        let caps: Vec<String> = frame
                            .get("caps")
                            .and_then(Value::as_array)
                            .map(|caps| {
                                caps.iter()
                                    .filter_map(|c| c.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let paged_sync_capable = caps.iter().any(|c| c == "paged_sync");
                        let maybe_paged = {
                            let mut state = lock(&state);
                            let full = match cursor {
                                None => true,
                                Some(c) => c < state.gc_floor || c > state.seq,
                            };
                            if paged_sync_capable
                                && let Some(limit) = state.state_paged_threshold
                            {
                                let est: usize = state
                                    .rows
                                    .values()
                                    .filter(|r| full || r.seq > cursor.unwrap_or(0))
                                    .map(|r| serde_json::to_string(r).unwrap().len() + 128)
                                    .sum();
                                if est > limit {
                                    state.hello_caps.push(caps.clone());
                                    state.state_paged_sent += 1;
                                    Some((
                                        json!({
                                            "t": "state_paged",
                                            "seq": state.seq,
                                            "full": full,
                                            "gcFloor": state.gc_floor,
                                        })
                                        .to_string(),
                                        state.state_delay,
                                    ))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        };
                        if let Some((reply, delay)) = maybe_paged {
                            ready = false;
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                            if sink.send(WsMessage::Text(reply)).await.is_err() {
                                return;
                            }
                            continue;
                        }
                        ready = true;
                        trust_capable = caps.iter().any(|c| c == "trust");
                        e2e_capable = caps.iter().any(|c| c == "e2e1");
                        let reply = {
                            let mut state = lock(&state);
                            notify_capable =
                                !state.notify_disabled && caps.iter().any(|c| c == "notify");
                            let conn_presence_capable = !state.conn_presence_disabled
                                && caps.iter().any(|c| c == "conn_presence");
                            let now = crate::now_ms();
                            state.hello_caps.push(caps.clone());
                            state.seen.insert(device.clone(), (now, caps));
                            if !device.is_empty() {
                                state.presence.insert(device.clone(), now);
                            }
                            let legacy_peers = conn_presence_capable
                                .then(|| has_legacy_peers(&state.sockets, socket_id, &device));
                            state.sockets.insert(
                                socket_id,
                                LiveSocket {
                                    device: device.clone(),
                                    conn_presence: conn_presence_capable,
                                    last_legacy_peers: legacy_peers,
                                    tx: direct_tx.clone(),
                                },
                            );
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
                            if let Some(legacy_peers) = legacy_peers {
                                reply["connPresence"] = json!(true);
                                reply["legacyPeers"] = json!(legacy_peers);
                            }
                            // Notify already-connected peers of join presence and
                            // any `legacyPeers` flip (strictly isolating legacy sockets).
                            let mode_updates: Vec<(u64, bool)> = state
                                .sockets
                                .iter()
                                .filter(|&(&id, s)| id != socket_id && s.conn_presence)
                                .map(|(&id, s)| (id, has_legacy_peers(&state.sockets, id, &s.device)))
                                .collect();
                            if !device.is_empty() {
                                let join_presence = json!({"t": "presence", "device": device, "at": now}).to_string();
                                for (&id, other) in state.sockets.iter() {
                                    if id != socket_id && (conn_presence_capable || other.conn_presence) {
                                        let _ = other.tx.send(join_presence.clone());
                                    }
                                }
                            }
                            for (id, next_legacy) in mode_updates {
                                if let Some(other) = state.sockets.get_mut(&id)
                                    && other.last_legacy_peers != Some(next_legacy)
                                {
                                    other.last_legacy_peers = Some(next_legacy);
                                    let _ = other.tx.send(
                                        json!({"t": "presence_mode", "legacyPeers": next_legacy})
                                            .to_string(),
                                    );
                                }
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
                        let activity = frame.get("activity").cloned();
                        {
                            let mut s = lock(&state);
                            s.presence.insert(device.clone(), at);
                            s.presence_frames.push((device.clone(), at, activity));
                        }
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
