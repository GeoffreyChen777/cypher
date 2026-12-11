//! An in-process Edge for the end-to-end encryption tests
//! (docs/design/e2e-chats.md): the chat2 protocol of ChatRoom
//! (`apps/edge/src/chat/chat-room.ts`) for `chat2/{id}` and `e2e1/{id}`
//! rooms over one port — WebSocket frames, `GET/POST rows`, `GET/POST
//! checkpoint` — with the `e2e1` header check and the stub mode, the
//! registry socket proxied to [`MockRegistryServer`], and the user's
//! TrustRoom (chain and e2e records) in memory.
//!
//! Everything the Edge stores is reachable through [`MockEdge::stored`], so
//! a test can scan it for content that must not be there.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base64::Engine as _;
use cypher_e2e::{AkRecord, Header, KeyEnvelope, Kind, PolicyRecord, RecoveryRecord, Switch};
use cypher_engine::device_trust::{Append, TrustEdge};
use cypher_engine::e2e::{E2eEdge, E2eSnapshot, Swap};
use cypher_sync::chat_frames::{self as wire, frame_type};
use cypher_sync::registry::mock_server::MockRegistryServer;
use cypher_trust::{TrustChain, TrustEntry};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message as WsMessage;

const ACK: u8 = 0x07;
const PROBE: u8 = 0x09;
const PROBE_OK: u8 = 0x0a;
const ERROR: u8 = 0x0b;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Plain,
    E2e1,
    Stub,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub seq: u64,
    pub device: String,
    pub batch_id: String,
    pub bytes: Vec<u8>,
}

pub struct Room {
    pub mode: Mode,
    pub rows: Vec<Row>,
    pub head_seq: u64,
    /// `(body, frontier, seqCovered)`.
    pub checkpoint: Option<(Vec<u8>, Vec<u8>, u64)>,
    live: broadcast::Sender<(u64, Vec<u8>)>,
}

impl Room {
    fn new(name: &str) -> Self {
        Self {
            mode: if name.starts_with("e2e1/") {
                Mode::E2e1
            } else {
                Mode::Plain
            },
            rows: Vec::new(),
            head_seq: 0,
            checkpoint: None,
            live: broadcast::channel(256).0,
        }
    }

    fn state(&self) -> (Value, Vec<u8>) {
        let (size, seq, frontier) = match &self.checkpoint {
            Some((body, frontier, seq)) => (body.len() as u64, *seq, frontier.clone()),
            None => (0, 0, Vec::new()),
        };
        let floor = seq;
        let rows: Vec<&Row> = self.rows.iter().filter(|r| r.seq > floor).collect();
        let mut header = json!({
            "headSeq": self.head_seq,
            "seqFloor": floor,
            "checkpointSeq": seq,
            "checkpointSize": size,
            "rowCount": rows.len(),
            "rowBytes": rows.iter().map(|r| r.bytes.len()).sum::<usize>(),
        });
        if self.mode == Mode::Stub {
            header["stub"] = json!("e2e1");
        }
        (header, frontier)
    }

    /// One push: the ack header, or the error code.
    fn push(
        &mut self,
        batch_id: &str,
        device: &str,
        bytes: &[u8],
    ) -> Result<(Value, Option<Vec<u8>>), &'static str> {
        match self.mode {
            Mode::Stub => return Err("bad_push"),
            Mode::E2e1 if Header::check(bytes, Kind::Row).is_err() => return Err("bad_push"),
            _ => {}
        }
        if let Some(row) = self.rows.iter().find(|r| r.batch_id == batch_id) {
            return Ok((
                json!({"batchId": batch_id, "seq": row.seq, "dup": true}),
                None,
            ));
        }
        self.head_seq += 1;
        let row = Row {
            seq: self.head_seq,
            device: device.to_string(),
            batch_id: batch_id.to_string(),
            bytes: bytes.to_vec(),
        };
        let frame = row_frame(&row);
        self.rows.push(row);
        Ok((
            json!({"batchId": batch_id, "seq": self.head_seq, "dup": false}),
            Some(frame),
        ))
    }
}

fn row_frame(row: &Row) -> Vec<u8> {
    wire::encode(
        frame_type::ROW,
        &json!({"seq": row.seq, "device": row.device, "batchId": row.batch_id}),
        &row.bytes,
    )
}

/// The user's TrustRoom: the device chain and the end-to-end records.
#[derive(Default)]
pub struct TrustRoom {
    pub entries: Mutex<Vec<TrustEntry>>,
    pub keys: Mutex<Vec<AkRecord>>,
    pub envelopes: Mutex<Vec<KeyEnvelope>>,
    pub recovery: Mutex<Option<RecoveryRecord>>,
    pub policy: Mutex<Option<PolicyRecord>>,
    pub switch: Mutex<Option<Switch>>,
}

#[async_trait]
impl TrustEdge for TrustRoom {
    async fn chain(&self) -> Result<Vec<TrustEntry>, String> {
        Ok(self.entries.lock().unwrap().clone())
    }

    async fn append(&self, entry: &TrustEntry) -> Result<Append, String> {
        let mut entries = self.entries.lock().unwrap();
        if entry.seq != entries.len() as u64 {
            return Ok(Append::Conflict);
        }
        let mut next = entries.clone();
        next.push(entry.clone());
        if let Err(err) = TrustChain::verify(next) {
            return Ok(Append::Invalid(err.to_string()));
        }
        entries.push(entry.clone());
        Ok(Append::Done)
    }

    async fn put(&self, _: &str, _: &str, _: Value) -> Result<(), String> {
        Ok(())
    }

    async fn get(&self, _: &str, _: &str) -> Result<Option<Value>, String> {
        Ok(None)
    }

    async fn delete(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

/// What a device's engine asks of the Edge for its keys and stubs.
pub struct E2eRoutes {
    trust: Arc<TrustRoom>,
    rooms: Arc<Mutex<HashMap<String, Room>>>,
    r2: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

#[async_trait]
impl E2eEdge for E2eRoutes {
    async fn fetch(&self) -> Result<E2eSnapshot, String> {
        Ok(E2eSnapshot {
            keys: self.trust.keys.lock().unwrap().clone(),
            envelopes: self.trust.envelopes.lock().unwrap().clone(),
            recovery: self.trust.recovery.lock().unwrap().clone(),
            policy: self.trust.policy.lock().unwrap().clone(),
            new_chats: self.trust.switch.lock().unwrap().unwrap_or(Switch::Manual),
            rev: None,
            unreadable: 0,
        })
    }

    async fn post_key(
        &self,
        expect: u32,
        key: &AkRecord,
        envelopes: &[KeyEnvelope],
    ) -> Result<Swap, String> {
        {
            let mut keys = self.trust.keys.lock().unwrap();
            if keys.len() as u32 != expect || key.version != expect + 1 {
                return Ok(Swap::Conflict);
            }
            keys.push(key.clone());
        }
        self.put_envelopes(envelopes).await?;
        Ok(Swap::Done)
    }

    async fn put_envelopes(&self, envelopes: &[KeyEnvelope]) -> Result<(), String> {
        let mut stored = self.trust.envelopes.lock().unwrap();
        for envelope in envelopes {
            let exists = stored.iter().any(|e| {
                e.version == envelope.version && e.to == envelope.to && e.to_key == envelope.to_key
            });
            if !exists {
                stored.push(envelope.clone());
            }
        }
        Ok(())
    }

    async fn put_recovery(
        &self,
        expect_rev: u32,
        recovery: &RecoveryRecord,
        envelopes: &[KeyEnvelope],
    ) -> Result<Swap, String> {
        {
            let mut stored = self.trust.recovery.lock().unwrap();
            if stored.as_ref().map_or(0, |r| r.rev) != expect_rev {
                return Ok(Swap::Conflict);
            }
            *stored = Some(recovery.clone());
            self.trust
                .envelopes
                .lock()
                .unwrap()
                .retain(|e| e.to != cypher_e2e::RECOVERY);
        }
        self.put_envelopes(envelopes).await?;
        Ok(Swap::Done)
    }

    async fn put_policy(&self, expect_rev: u32, policy: &PolicyRecord) -> Result<Swap, String> {
        let mut stored = self.trust.policy.lock().unwrap();
        if stored.as_ref().map_or(0, |p| p.rev) != expect_rev {
            return Ok(Swap::Conflict);
        }
        *stored = Some(policy.clone());
        Ok(Swap::Done)
    }

    async fn post_stub(
        &self,
        chat_id: &str,
        snapshot: &[u8],
        frontier: &[u8],
    ) -> Result<(), String> {
        let mut rooms = self.rooms.lock().unwrap();
        let name = format!("chat2/{chat_id}");
        let room = rooms
            .entry(name.clone())
            .or_insert_with(|| Room::new(&name));
        let head = room.head_seq;
        room.rows.clear();
        room.mode = Mode::Stub;
        room.checkpoint = Some((snapshot.to_vec(), frontier.to_vec(), head));
        // The room's R2 backup, the retired s2 backup and the chat's
        // tool-output blobs (chat-room.ts `installStub` → `deleteChatR2`).
        let blobs = format!("/{chat_id}/");
        self.r2.lock().unwrap().retain(|key, _| {
            key != &format!("backup/{name}/latest.json")
                && key != &format!("backup/{chat_id}/latest.loro")
                && !(key.starts_with("blob/") && key.contains(&blobs))
        });
        Ok(())
    }
}

/// Test hooks on the chat rooms (none set by default).
#[derive(Default)]
pub struct Gates {
    /// Rooms whose socket upgrade is refused: their clients go over HTTPS.
    no_sockets: Mutex<std::collections::HashSet<String>>,
    /// Rooms whose pushes (`POST rows` and socket `push`) wait for a release.
    holds: Mutex<HashMap<String, Arc<Hold>>>,
}

impl Gates {
    fn hold(&self, room: &str) -> Option<Arc<Hold>> {
        self.holds.lock().unwrap().get(room).cloned()
    }

    fn refuses_sockets(&self, room: &str) -> bool {
        self.no_sockets.lock().unwrap().contains(room)
    }
}

/// Pushes into one room, held until [`Hold::release`].
#[derive(Default)]
pub struct Hold {
    waiting: std::sync::atomic::AtomicUsize,
    open: std::sync::atomic::AtomicBool,
    released: tokio::sync::Notify,
}

impl Hold {
    /// Pushes that arrived and wait.
    pub fn waiting(&self) -> usize {
        self.waiting.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Let every held and later push through.
    pub fn release(&self) {
        self.open.store(true, std::sync::atomic::Ordering::SeqCst);
        self.released.notify_waiters();
    }

    async fn pass(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        if self.open.load(SeqCst) {
            return;
        }
        self.waiting.fetch_add(1, SeqCst);
        loop {
            let released = self.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if self.open.load(SeqCst) {
                return;
            }
            released.await;
        }
    }
}

/// The Edge: chat rooms, the registry, the TrustRoom.
pub struct MockEdge {
    gates: Arc<Gates>,
    addr: std::net::SocketAddr,
    pub rooms: Arc<Mutex<HashMap<String, Room>>>,
    /// R2: nightly room backups (`backup/{room}/latest.json`), the retired
    /// s2 backups and tool-output blobs.
    pub r2: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    pub registry: MockRegistryServer,
    pub trust: Arc<TrustRoom>,
    registry_delays: RegistryDelays,
    task: tokio::task::JoinHandle<()>,
}

/// Per device: how late the registry's bytes reach it (none by default).
type RegistryDelays = Arc<Mutex<HashMap<String, std::time::Duration>>>;

impl Drop for MockEdge {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockEdge {
    pub async fn start() -> Self {
        let registry = MockRegistryServer::start().await;
        let registry_addr = registry.url().trim_start_matches("ws://").to_string();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let rooms: Arc<Mutex<HashMap<String, Room>>> = Arc::default();
        let registry_delays = RegistryDelays::default();
        let gates: Arc<Gates> = Arc::default();
        let accept_rooms = rooms.clone();
        let accept_delays = registry_delays.clone();
        let accept_gates = gates.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let rooms = accept_rooms.clone();
                let registry_addr = registry_addr.clone();
                let delays = accept_delays.clone();
                let gates = accept_gates.clone();
                tokio::spawn(async move {
                    let _ = serve(stream, rooms, registry_addr, delays, gates).await;
                });
            }
        });
        Self {
            gates,
            addr,
            rooms,
            r2: Arc::default(),
            registry,
            trust: Arc::default(),
            registry_delays,
            task,
        }
    }

    /// Make the registry slow towards `device`: from now on every byte the
    /// registry sends it arrives `delay` late (on sockets already open
    /// too); what it sends the registry is not delayed. A peer that hasn't
    /// received a row yet, as on a loaded machine.
    pub fn delay_registry_to(&self, device: &str, delay: std::time::Duration) {
        self.registry_delays
            .lock()
            .unwrap()
            .insert(device.to_string(), delay);
    }

    /// The Edge base URL (`http://…`).
    /// Refuse socket upgrades for `room` (`chat2/{id}`): its clients sync
    /// over HTTPS only.
    pub fn refuse_sockets(&self, room: &str) {
        self.gates
            .no_sockets
            .lock()
            .unwrap()
            .insert(room.to_string());
    }

    /// Hold every push into `room` until the returned hold is released.
    pub fn hold_pushes(&self, room: &str) -> Arc<Hold> {
        self.gates
            .holds
            .lock()
            .unwrap()
            .entry(room.to_string())
            .or_default()
            .clone()
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn e2e_routes(&self) -> Arc<E2eRoutes> {
        Arc::new(E2eRoutes {
            trust: self.trust.clone(),
            rooms: self.rooms.clone(),
            r2: self.r2.clone(),
        })
    }

    pub fn set_switch(&self, switch: Switch) {
        *self.trust.switch.lock().unwrap() = Some(switch);
    }

    /// The nightly backup (`chat-backup.ts`): every room that isn't a stub
    /// copied to R2 (checkpoint, frontier and rows, as the backup JSON
    /// carries them).
    pub fn backup_now(&self) {
        let rooms = self.rooms.lock().unwrap();
        let mut r2 = self.r2.lock().unwrap();
        for (name, room) in rooms.iter() {
            if room.mode == Mode::Stub {
                continue;
            }
            let mut bytes = Vec::new();
            if let Some((body, frontier, _)) = &room.checkpoint {
                bytes.extend_from_slice(body);
                bytes.extend_from_slice(frontier);
            }
            for row in &room.rows {
                bytes.extend_from_slice(&row.bytes);
            }
            r2.insert(format!("backup/{name}/latest.json"), bytes);
        }
    }

    /// Put an object in R2 (an s2 backup or a tool-output blob of before).
    pub fn put_r2(&self, key: &str, bytes: &[u8]) {
        self.r2
            .lock()
            .unwrap()
            .insert(key.to_string(), bytes.to_vec());
    }

    pub fn r2_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.r2.lock().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    }

    /// The batch ids of a room's rows.
    pub fn room_batches(&self, name: &str) -> Vec<String> {
        self.rooms
            .lock()
            .unwrap()
            .get(name)
            .map(|room| room.rows.iter().map(|r| r.batch_id.clone()).collect())
            .unwrap_or_default()
    }

    pub fn room_has_checkpoint(&self, name: &str) -> bool {
        self.rooms
            .lock()
            .unwrap()
            .get(name)
            .is_some_and(|room| room.checkpoint.is_some())
    }

    /// Every byte the Edge stores: chat rows, checkpoints and frontiers of
    /// every room, R2, the registry rows, the TrustRoom's records.
    pub fn stored(&self) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for (key, bytes) in self.r2.lock().unwrap().iter() {
            out.push((format!("r2 {key}"), bytes.clone()));
        }
        for (name, room) in self.rooms.lock().unwrap().iter() {
            for row in &room.rows {
                out.push((format!("{name} row {}", row.seq), row.bytes.clone()));
            }
            if let Some((body, frontier, _)) = &room.checkpoint {
                out.push((format!("{name} checkpoint"), body.clone()));
                out.push((format!("{name} frontier"), frontier.clone()));
            }
        }
        out.push((
            "registry".into(),
            serde_json::to_vec(&self.registry.all_rows()).unwrap(),
        ));
        out.push((
            "trust".into(),
            serde_json::to_vec(&json!({
                "keys": *self.trust.keys.lock().unwrap(),
                "envelopes": *self.trust.envelopes.lock().unwrap(),
                "recovery": *self.trust.recovery.lock().unwrap(),
                "policy": *self.trust.policy.lock().unwrap(),
            }))
            .unwrap(),
        ));
        out
    }

    /// Where `needle` appears in what the Edge stores.
    pub fn find(&self, needle: &str) -> Vec<String> {
        let needle = needle.as_bytes();
        self.stored()
            .into_iter()
            .filter(|(_, bytes)| bytes.windows(needle.len()).any(|w| w == needle))
            .map(|(name, _)| name)
            .collect()
    }

    pub fn room_mode(&self, name: &str) -> Option<Mode> {
        self.rooms.lock().unwrap().get(name).map(|r| r.mode)
    }

    pub fn room_rows(&self, name: &str) -> usize {
        self.rooms
            .lock()
            .unwrap()
            .get(name)
            .map_or(0, |r| r.rows.len())
    }
}

// ── the wire ────────────────────────────────────────────────────────────────

async fn serve(
    mut stream: TcpStream,
    rooms: Arc<Mutex<HashMap<String, Room>>>,
    registry_addr: String,
    registry_delays: RegistryDelays,
    gates: Arc<Gates>,
) -> std::io::Result<()> {
    // Peek the request head to route: the WebSocket handshake needs the
    // bytes still in the socket.
    let mut buf = vec![0u8; 8192];
    let head = loop {
        let n = stream.peek(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        if let Some(end) = buf[..n].windows(4).position(|w| w == b"\r\n\r\n") {
            break String::from_utf8_lossy(&buf[..end]).into_owned();
        }
        if n == buf.len() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    };
    let target = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    let upgrade = head.to_ascii_lowercase().contains("upgrade: websocket");
    let path = target.split('?').next().unwrap_or("").to_string();
    if upgrade && path.starts_with("/registry/") {
        let upstream = TcpStream::connect(&registry_addr).await?;
        let device = query_param(&target, "device").unwrap_or_default();
        return proxy_registry(stream, upstream, registry_delays, device).await;
    }
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if upgrade && parts.len() == 3 && parts[2] == "ws" {
        let name = format!("{}/{}", parts[0], parts[1]);
        if gates.refuses_sockets(&name) {
            return respond(&mut stream, 503, &[], br#"{"error":"no_sockets"}"#).await;
        }
        let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
            return Ok(());
        };
        serve_socket(ws, rooms, name, gates).await;
        return Ok(());
    }
    let (method, target, headers, body) = read_request(&mut stream).await?;
    let path = target.split('?').next().unwrap_or("");
    let query = |key: &str| query_param(&target, key);
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if parts.len() != 3 || !(parts[0] == "chat2" || parts[0] == "e2e1") {
        return respond(&mut stream, 404, &[], br#"{"error":"not_found"}"#).await;
    }
    let name = format!("{}/{}", parts[0], parts[1]);
    match (method.as_str(), parts[2]) {
        ("GET", "rows") => {
            let after: u64 = query("after").and_then(|v| v.parse().ok()).unwrap_or(0);
            let device = query("device").unwrap_or_default();
            let exclude = query("excludeOwn").as_deref() == Some("1");
            let body = {
                let mut rooms = rooms.lock().unwrap();
                let room = rooms
                    .entry(name.clone())
                    .or_insert_with(|| Room::new(&name));
                let (header, frontier) = room.state();
                let mut frames = vec![wire::encode(frame_type::STATE, &header, &frontier)];
                for row in room.rows.iter().filter(|r| r.seq > after) {
                    if exclude && row.device == device {
                        continue;
                    }
                    frames.push(row_frame(row));
                }
                frames.push(wire::encode(
                    frame_type::ROWS_DONE,
                    &json!({"headSeq": room.head_seq}),
                    &[],
                ));
                let mut body = Vec::new();
                for frame in frames {
                    body.extend_from_slice(&(frame.len() as u32).to_le_bytes());
                    body.extend_from_slice(&frame);
                }
                body
            };
            respond(&mut stream, 200, &[], &body).await
        }
        ("POST", "rows") => {
            let batch = query("batchId").unwrap_or_default();
            let device = query("device").unwrap_or_default();
            if let Some(hold) = gates.hold(&name) {
                hold.pass().await;
            }
            let result = {
                let mut rooms = rooms.lock().unwrap();
                let room = rooms
                    .entry(name.clone())
                    .or_insert_with(|| Room::new(&name));
                let result = room.push(&batch, &device, &body);
                if let Ok((_, Some(frame))) = &result {
                    let _ = room.live.send((u64::MAX, frame.clone()));
                }
                result
            };
            match result {
                Ok((ack, _)) => respond(&mut stream, 200, &[], ack.to_string().as_bytes()).await,
                Err(code) => {
                    let status = if code == "bad_push" { 409 } else { 400 };
                    respond(
                        &mut stream,
                        status,
                        &[],
                        json!({"error": code}).to_string().as_bytes(),
                    )
                    .await
                }
            }
        }
        ("GET", "checkpoint") => {
            let checkpoint = rooms
                .lock()
                .unwrap()
                .get(&name)
                .and_then(|room| room.checkpoint.clone());
            match checkpoint {
                Some((body, _, seq)) => {
                    respond(
                        &mut stream,
                        200,
                        &[("x-chat2-checkpoint-seq", seq.to_string())],
                        &body,
                    )
                    .await
                }
                None => respond(&mut stream, 404, &[], b"{}").await,
            }
        }
        ("POST", "checkpoint") => {
            let seq: u64 = query("seqCovered")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let frontier = headers
                .get("x-chat2-frontier")
                .and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok())
                .unwrap_or_default();
            let refused = {
                let mut rooms = rooms.lock().unwrap();
                let room = rooms
                    .entry(name.clone())
                    .or_insert_with(|| Room::new(&name));
                let refused = match room.mode {
                    Mode::Stub => true,
                    Mode::E2e1 => {
                        Header::check(&body, Kind::Checkpoint).is_err()
                            || Header::check(&frontier, Kind::Frontier).is_err()
                    }
                    Mode::Plain => false,
                };
                if !refused {
                    room.checkpoint = Some((body, frontier, seq));
                }
                refused
            };
            if refused {
                return respond(&mut stream, 409, &[], br#"{"error":"refused"}"#).await;
            }
            respond(&mut stream, 200, &[], b"{}").await
        }
        ("POST", "reset") => {
            let refused = {
                let mut rooms = rooms.lock().unwrap();
                match rooms.get_mut(&name) {
                    Some(room) if room.mode == Mode::Stub => true,
                    Some(room) => {
                        room.rows.clear();
                        room.checkpoint = None;
                        room.head_seq = 0;
                        false
                    }
                    None => false,
                }
            };
            if refused {
                return respond(&mut stream, 409, &[], br#"{"error":"stub"}"#).await;
            }
            respond(&mut stream, 200, &[], br#"{"ok":true}"#).await
        }
        _ => respond(&mut stream, 404, &[], br#"{"error":"not_found"}"#).await,
    }
}

/// The registry socket, byte for byte. What the registry sends `device`
/// goes through a delay line: each chunk is due its delay after it was
/// read (latency, not throughput, so a slow peer still keeps up).
async fn proxy_registry(
    client: TcpStream,
    upstream: TcpStream,
    delays: RegistryDelays,
    device: String,
) -> std::io::Result<()> {
    let (mut client_read, mut client_write) = client.into_split();
    let (mut upstream_read, mut upstream_write) = upstream.into_split();
    let up = async {
        tokio::io::copy(&mut client_read, &mut upstream_write).await?;
        upstream_write.shutdown().await
    };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let read_down = async move {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let n = upstream_read.read(&mut buf).await?;
            if n == 0 {
                return Ok::<_, std::io::Error>(());
            }
            let delay = delays.lock().unwrap().get(&device).copied();
            let due = tokio::time::Instant::now() + delay.unwrap_or_default();
            if tx.send((due, buf[..n].to_vec())).is_err() {
                return Ok(());
            }
        }
    };
    let write_down = async {
        while let Some((due, bytes)) = rx.recv().await {
            tokio::time::sleep_until(due).await;
            client_write.write_all(&bytes).await?;
        }
        client_write.shutdown().await
    };
    tokio::try_join!(up, read_down, write_down)?;
    Ok(())
}

async fn serve_socket(
    ws: tokio_tungstenite::WebSocketStream<TcpStream>,
    rooms: Arc<Mutex<HashMap<String, Room>>>,
    name: String,
    gates: Arc<Gates>,
) {
    static CONN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let conn = CONN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (mut sink, mut stream) = ws.split();
    let mut live = {
        let mut rooms = rooms.lock().unwrap();
        rooms
            .entry(name.clone())
            .or_insert_with(|| Room::new(&name))
            .live
            .subscribe()
    };
    let mut device = String::new();
    loop {
        tokio::select! {
            frame = stream.next() => {
                let bytes = match frame {
                    Some(Ok(WsMessage::Binary(bytes))) => bytes.to_vec(),
                    Some(Ok(WsMessage::Text(text))) => {
                        if text.as_str() == "ping" && sink.send(WsMessage::Text("pong".into())).await.is_err() {
                            return;
                        }
                        continue;
                    }
                    Some(Ok(_)) => continue,
                    _ => return,
                };
                let Some(frame) = wire::decode(&bytes) else { return };
                if frame.kind == frame_type::PUSH
                    && let Some(hold) = gates.hold(&name)
                {
                    hold.pass().await;
                }
                let mut replies: Vec<Vec<u8>> = Vec::new();
                {
                    let mut rooms = rooms.lock().unwrap();
                    let room = rooms.entry(name.clone()).or_insert_with(|| Room::new(&name));
                    match frame.kind {
                        frame_type::HELLO => {
                            device = frame.header["device"].as_str().unwrap_or("").to_string();
                            let (header, frontier) = room.state();
                            replies.push(wire::encode(frame_type::STATE, &header, &frontier));
                        }
                        frame_type::ROWS_REQ => {
                            let after = frame.header["after"].as_u64().unwrap_or(0);
                            let exclude = frame.header["excludeOwn"].as_bool().unwrap_or(false);
                            for row in room.rows.iter().filter(|r| r.seq > after) {
                                if exclude && row.device == device {
                                    continue;
                                }
                                replies.push(row_frame(row));
                            }
                            replies.push(wire::encode(frame_type::ROWS_DONE, &json!({"headSeq": room.head_seq}), &[]));
                        }
                        frame_type::PUSH => {
                            let batch = frame.header["batchId"].as_str().unwrap_or("").to_string();
                            match room.push(&batch, &device, &frame.payload) {
                                Ok((ack, row)) => {
                                    replies.push(wire::encode(ACK, &ack, &[]));
                                    if let Some(row) = row {
                                        let _ = room.live.send((conn, row));
                                    }
                                }
                                Err(code) => replies.push(wire::encode(
                                    ERROR,
                                    &json!({"code": code, "batchId": batch, "message": "refused"}),
                                    &[],
                                )),
                            }
                        }
                        PROBE => replies.push(wire::encode(PROBE_OK, &json!({"headSeq": room.head_seq}), &[])),
                        _ => {}
                    }
                }
                for reply in replies {
                    if sink.send(WsMessage::Binary(reply)).await.is_err() {
                        return;
                    }
                }
            }
            relayed = live.recv() => match relayed {
                Ok((from, frame)) if from != conn => {
                    if sink.send(WsMessage::Binary(frame)).await.is_err() {
                        return;
                    }
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            },
        }
    }
}

type Headers = HashMap<String, String>;

async fn read_request(
    stream: &mut TcpStream,
) -> std::io::Result<(String, String, Headers, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default().to_string();
    let mut headers = Headers::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    Ok((method, target, headers, body))
}

async fn respond(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(&str, String)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.shutdown().await
}

fn query_param(target: &str, key: &str) -> Option<String> {
    target
        .split_once('?')?
        .1
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.to_string())
}
