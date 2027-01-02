//! RegistryClient — WebSocket transport for the workspace registry
//! (docs/design/registry-sync.md): hello/cursor handshake, push/ack for pending op
//! batches, merged-row broadcasts, presence beats, probe/redial liveness, and
//! reconnect with exponential backoff.
//!
//! The client owns no row semantics: everything applies through the shared
//! [`cypher_doc::RegistryDoc`] under a lock. Wire frames are JSON text —
//! byte-compatible with `apps/edge/src/registry/registry-room.ts`.
//!
//! Liveness discipline: the transport-level text ping elicits a runtime
//! auto-pong that proves NOTHING about the DO, so room-level health is judged
//! only by protocol frames — a probe that goes unanswered past its deadline
//! tears the session down for a fresh dial.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use cypher_doc::{PendingBatch, RegistryDoc, RegistryRow, StateOutcome};

use crate::types::{RoomStatsSnapshot, StaticUrl, SyncError, UrlProvider};
mod actor;
pub mod frames;

use actor::Actor;
use frames::E2eHead;

use crate::{lock, now_ms};

/// Text `"ping"` keepalive interval (answered by the DO auto-response pair
/// without waking it — transport liveness only).
const PING_INTERVAL: Duration = Duration::from_secs(15);
/// Transport silence lease: pongs count, so a healthy socket never trips this.
const SILENCE_LEASE: Duration = Duration::from_secs(45);
/// Bound on a single WebSocket write (`sink.send`). Strictly shorter than
/// [`SILENCE_LEASE`] so a blackholed/zero-window uplink fails promptly instead
/// of stalling the pump indefinitely.
const WRITE_TIMEOUT: Duration = Duration::from_secs(20);
/// Short bound for sending a graceful Close frame during pipe teardown.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// Bound on one dial attempt (URL fetch + WS handshake).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// The server must answer a hello with `state` within this deadline.
const HELLO_DEADLINE: Duration = Duration::from_secs(15);
/// A probe's `probe-ok` (or any other protocol frame) must arrive within this
/// deadline, or the session is torn down for a fresh socket.
const PROBE_DEADLINE: Duration = Duration::from_secs(10);
/// Presence entries older than this are treated as expired in legacy mode
/// (mirrors the EphemeralStore's 30s TTL the old workspace room used).
const PRESENCE_TTL: Duration = Duration::from_secs(30);
/// Safety TTL for peer presence when `conn_presence` is active and no legacy
/// peers are connected (W3-5: 120s safety beats, immediate `presence_gone` on
/// disconnect, 180s fallback ceiling).
const CONN_PRESENCE_TTL: Duration = Duration::from_secs(180);
const BACKOFF_BASE: Duration = Duration::from_millis(250);
const BACKOFF_CAP: Duration = Duration::from_secs(30);
/// A joined session must stay up this long before its end resets the dial
/// backoff (G1a, matching `chat_client`). A session that dies right after
/// joining otherwise redialed every [`BACKOFF_BASE`] forever.
const HEALTHY_SESSION: Duration = Duration::from_secs(30);
const HTTP_SYNC_TIMEOUT: Duration = Duration::from_secs(30);
/// Registry pulls are JSON and buffered in memory. Raised to 32 MiB as a
/// safety fallback for older Edges that ignore `paged=1` and return the full
/// table in one response.
const MAX_HTTP_PULL_BYTES: usize = 32 * 1024 * 1024;
/// Default soft per-page byte budget requested from `GET /rows?paged=1`.
const DEFAULT_HTTP_PAGE_BYTES: usize = 1024 * 1024;

/// Quiet-room probe cadence default. The workspace registry is one room per
/// engine, so a fixed 15min cadence costs ~100 DO wakes/day total.
const PROBE_QUIET_DEFAULT: Duration = Duration::from_secs(900);
/// Minimum protocol-frame silence before a manual/focus `probe()` hint is
/// honored.
pub(crate) const FOCUS_PROBE_QUIET_DEFAULT: Duration = Duration::from_secs(30);

/// Per-client tuning.
#[derive(Clone, Copy, Debug)]
pub struct RegistryTuning {
    /// Send a liveness probe after this much protocol-frame silence.
    pub probe_quiet: Duration,
    /// Minimum protocol-frame silence before a manual/focus `probe()` hint
    /// sends a `probe` frame (default 30s).
    pub focus_probe_quiet: Duration,
    /// Bound one HTTPS push/pull operation so a stalled socket cannot wedge
    /// the single-flight gate forever.
    pub http_timeout: Duration,
}

impl Default for RegistryTuning {
    fn default() -> Self {
        Self {
            probe_quiet: PROBE_QUIET_DEFAULT,
            focus_probe_quiet: FOCUS_PROBE_QUIET_DEFAULT,
            http_timeout: HTTP_SYNC_TIMEOUT,
        }
    }
}

/// Connection-derived presence mode negotiated on the live registry session
/// (`hello.caps: ["conn_presence"]`, W3-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresenceMode {
    /// True while connected to a Wave 3 room that answered `connPresence: true`.
    /// False while disconnected or against an older Edge.
    pub conn_presence: bool,
    /// True while any other connected peer lacks `conn_presence`, or while
    /// disconnected / talking to an older Edge.
    pub legacy_peers: bool,
}

impl Default for PresenceMode {
    fn default() -> Self {
        Self {
            conn_presence: false,
            legacy_peers: true,
        }
    }
}

impl PresenceMode {
    /// True iff connection-derived presence is actively relaxing beat/freshness
    /// timers (120s beat / 180s safety TTL): requires a Wave 3 room AND no
    /// legacy peers connected.
    pub fn is_relaxed(self) -> bool {
        self.conn_presence && !self.legacy_peers
    }
}

/// Connection/sync lifecycle notifications (best-effort broadcast).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryEvent {
    /// Joined (or re-joined); the hello state has been applied.
    Connected,
    /// The connection dropped; the client is backing off before redialing.
    Disconnected,
    /// Rows/acks were applied to the doc — republish and persist.
    Applied,
    /// A remote device's presence beat arrived.
    Presence,
    /// A remote device's last ready socket closed (`conn_presence`, W3-5).
    PresenceGone { device: String, at: i64 },
    /// The session's `conn_presence` / `legacyPeers` mode changed (W3-5).
    PresenceMode(PresenceMode),
    /// The room reported the user's trust chain length (and, on T2-capable
    /// rooms with `e2e1`, the E2E head): in the join's `state` (right after
    /// [`Self::Connected`]) or in a `trust` frame after a chain or key-record
    /// change. A session that never sends this is on a room without
    /// chain-head pushes. See [`RegistryClient::trust_head`] and
    /// [`RegistryClient::trust_e2e_head`].
    Trust { length: u64, e2e: Option<E2eHead> },
}

/// Query parameters for `GET /registry/:org/rows`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistryPullQuery {
    /// Delta cursor (`None` asks for a full snapshot).
    pub since: Option<u64>,
    /// Request paginated responses (`paged=1`).
    pub paged: bool,
    /// Keyset cursor for `full=true` pagination (`(kind, id)`).
    pub after_kind: Option<String>,
    pub after_id: Option<String>,
    /// Soft per-page byte budget (`maxBytes`).
    pub max_bytes: Option<usize>,
    /// Optional row cap (`maxRows`).
    pub max_rows: Option<usize>,
    /// Whether to piggyback an HTTP presence beat (`beat=1`).
    pub beat: bool,
}

/// Plain-HTTPS pull/push transport used when the WebSocket is unavailable or
/// when the server hands off an oversized `hello` via `state_paged`.
pub trait RegistryTransport: Send + Sync + 'static {
    fn fetch(&self, since: u64) -> BoxFuture<'static, Result<String, SyncError>>;

    fn fetch_page(
        &self,
        query: RegistryPullQuery,
    ) -> BoxFuture<'static, Result<String, SyncError>> {
        self.fetch(query.since.unwrap_or(0))
    }

    fn push(&self, body: String) -> BoxFuture<'static, Result<String, SyncError>>;
}

pub(crate) struct TextPipe {
    pub(crate) tx: mpsc::Sender<String>,
    pub(crate) rx: mpsc::Receiver<String>,
    _pump: Option<crate::AbortOnDrop>,
}

impl TextPipe {
    #[cfg(test)]
    pub(crate) fn new(tx: mpsc::Sender<String>, rx: mpsc::Receiver<String>) -> Self {
        Self {
            tx,
            rx,
            _pump: None,
        }
    }

    pub(crate) fn with_pump(
        tx: mpsc::Sender<String>,
        rx: mpsc::Receiver<String>,
        pump: tokio::task::AbortHandle,
    ) -> Self {
        Self {
            tx,
            rx,
            _pump: Some(crate::AbortOnDrop::new(pump)),
        }
    }
}

pub(crate) trait TextConnector: Send + Sync + 'static {
    fn connect(&self) -> BoxFuture<'static, Result<TextPipe, SyncError>>;
}

struct WsTextConnector {
    url: Arc<dyn UrlProvider>,
}

impl TextConnector for WsTextConnector {
    fn connect(&self) -> BoxFuture<'static, Result<TextPipe, SyncError>> {
        let provider = self.url.clone();
        Box::pin(async move {
            let url = provider.url().await?;
            let ws = cypher_net::dial::connect_ws(&url)
                .await
                .map_err(|e| SyncError::WebSocket(e.to_string()))?;
            let (out_tx, out_rx) = mpsc::channel(64);
            let (in_tx, in_rx) = mpsc::channel(64);
            let pump_task = tokio::spawn(pump(ws, out_rx, in_tx));
            Ok(TextPipe::with_pump(out_tx, in_rx, pump_task.abort_handle()))
        })
    }
}

#[derive(Clone, Copy)]
struct PumpTimeouts {
    ping_interval: Duration,
    silence_lease: Duration,
    write_timeout: Duration,
    close_timeout: Duration,
}

/// Shuttle text frames between the WebSocket and the actor's channels, plus
/// the ping keepalive and the transport silence lease.
async fn pump<S>(
    ws: WebSocketStream<S>,
    out_rx: mpsc::Receiver<String>,
    in_tx: mpsc::Sender<String>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    pump_with_timeouts(
        ws,
        out_rx,
        in_tx,
        PumpTimeouts {
            ping_interval: PING_INTERVAL,
            silence_lease: SILENCE_LEASE,
            write_timeout: WRITE_TIMEOUT,
            close_timeout: CLOSE_TIMEOUT,
        },
    )
    .await;
}

async fn pump_with_timeouts<S>(
    ws: WebSocketStream<S>,
    mut out_rx: mpsc::Receiver<String>,
    in_tx: mpsc::Sender<String>,
    timeouts: PumpTimeouts,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut stream) = ws.split();
    let writer = async move {
        let mut ping = tokio::time::interval(timeouts.ping_interval);
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ping.tick().await;
        loop {
            let (msg, is_close) = tokio::select! {
                biased;
                _ = ping.tick() => (WsMessage::Text("ping".into()), false),
                frame = out_rx.recv() => match frame {
                    Some(text) => (WsMessage::Text(text), false),
                    None => (WsMessage::Close(None), true),
                },
            };
            let limit = if is_close {
                timeouts.close_timeout
            } else {
                timeouts.write_timeout
            };
            match tokio::time::timeout(limit, sink.send(msg)).await {
                Ok(Ok(())) if !is_close => {}
                Ok(Ok(())) => break,
                Ok(Err(err)) => {
                    if !is_close {
                        tracing::warn!(error = %err, "registry socket write failed; treating as dead");
                    }
                    break;
                }
                Err(_) => {
                    if !is_close {
                        tracing::warn!(
                            timeout_ms = limit.as_millis() as u64,
                            "registry socket write timed out; treating as dead"
                        );
                    }
                    break;
                }
            }
        }
    };
    let reader = async move {
        let mut last_rx = tokio::time::Instant::now();
        loop {
            let lease_deadline = last_rx + timeouts.silence_lease;
            let frame = tokio::select! {
                frame = stream.next() => frame,
                _ = tokio::time::sleep_until(lease_deadline) => {
                    tracing::warn!("registry socket silent past lease; treating as dead");
                    break;
                }
            };
            match frame {
                Some(Ok(WsMessage::Text(text))) => {
                    last_rx = tokio::time::Instant::now();
                    let text = text.to_string();
                    if text != "pong" {
                        let send_deadline = last_rx + timeouts.silence_lease;
                        tokio::select! {
                            sent = in_tx.send(text) => {
                                if sent.is_err() {
                                    break;
                                }
                            }
                            _ = tokio::time::sleep_until(send_deadline) => {
                                tracing::warn!("registry inbound consumer stalled past lease; treating as dead");
                                break;
                            }
                        }
                    }
                }
                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {
                    last_rx = tokio::time::Instant::now();
                }
            }
        }
    };
    tokio::select! {
        _ = writer => {}
        _ = reader => {}
    }
}

// ── stats (RoomStatsSnapshot-compatible so SyncStatus/`cypher sync` render it) ─

#[derive(Default)]
struct Stats {
    connected: std::sync::atomic::AtomicBool,
    server_known: std::sync::atomic::AtomicBool,
    /// True while the current session negotiated `notify: true` in `state` (N2).
    notify_supported: std::sync::atomic::AtomicBool,
    last_pushed_ms: std::sync::atomic::AtomicI64,
    last_ack_ms: std::sync::atomic::AtomicI64,
    rejoins: std::sync::atomic::AtomicU64,
    probes: std::sync::atomic::AtomicU64,
    full_resyncs: std::sync::atomic::AtomicU64,
    disconnects: std::sync::atomic::AtomicU64,
    rejected: std::sync::atomic::AtomicU64,
    /// The current session's trust chain length; [`NO_TRUST_HEAD`] while not
    /// joined or when the room has not reported one.
    trust_head: std::sync::atomic::AtomicU64,
    /// The current session's E2E head (`state.trust.e2e` / `trust.e2e`);
    /// `None` while not joined or on an older room without T2.
    trust_e2e_head: Mutex<Option<E2eHead>>,
    /// The last `state.clients` (devices seen, with caps).
    clients: Mutex<Option<Vec<cypher_e2e::policy::ClientSeen>>>,
}

const NO_TRUST_HEAD: u64 = u64::MAX;

impl Stats {
    fn snapshot(&self) -> RoomStatsSnapshot {
        use std::sync::atomic::Ordering::Relaxed;
        RoomStatsSnapshot {
            connected: self.connected.load(Relaxed),
            server_known: self.server_known.load(Relaxed),
            last_pushed_ms: self.last_pushed_ms.load(Relaxed),
            last_ack_ms: self.last_ack_ms.load(Relaxed),
            rejoins: self.rejoins.load(Relaxed),
            probes: self.probes.load(Relaxed),
            full_resyncs: self.full_resyncs.load(Relaxed),
            disconnects: self.disconnects.load(Relaxed),
            rejected: self.rejected.load(Relaxed),
        }
    }
}

// ── the client ──────────────────────────────────────────────────────────────

pub(super) type NotifyReply = Result<(u16, serde_json::Value), SyncError>;

pub(super) struct NotifyRequest {
    pub(super) id: String,
    pub(super) path: String,
    pub(super) body: serde_json::Value,
    pub(super) reply: oneshot::Sender<NotifyReply>,
}

#[derive(Default)]
pub(super) struct PresenceState {
    /// `device -> (peer-reported epoch ms, local monotonic instant observed)`
    pub(super) live: HashMap<String, (i64, tokio::time::Instant)>,
    /// Devices explicitly reported offline via `presence_gone` (`device -> at`),
    /// cleared as soon as a subsequent `presence` or `state` reports them live.
    pub(super) gone: HashMap<String, i64>,
}

/// A live registry-room membership for one [`RegistryDoc`].
///
/// Owns a background actor that keeps the doc converged with the room. The
/// engine host mutates the doc under its own lock and calls [`Self::nudge`]
/// to push; server frames apply through the same lock.
pub struct RegistryClient {
    doc: Arc<Mutex<RegistryDoc>>,
    events: broadcast::Sender<RegistryEvent>,
    presence_mode: watch::Receiver<PresenceMode>,
    shutdown: watch::Sender<bool>,
    nudge: mpsc::Sender<()>,
    probe: mpsc::Sender<()>,
    redial: mpsc::Sender<()>,
    presence_out: mpsc::Sender<(i64, Option<serde_json::Value>)>,
    notify_out: mpsc::Sender<NotifyRequest>,
    notify_seq: std::sync::atomic::AtomicU64,
    presence: Arc<Mutex<PresenceState>>,
    stats: Arc<Stats>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl RegistryClient {
    /// Connect (fixed URL — dev/tests).
    pub async fn connect(
        url: &str,
        doc: Arc<Mutex<RegistryDoc>>,
        device_id: &str,
    ) -> Result<Self, SyncError> {
        Self::connect_via(Arc::new(StaticUrl(url.to_string())), doc, device_id).await
    }

    /// Connect with a per-dial URL provider (fresh `?token=` every attempt).
    /// Resolves once the initial hello/state handshake lands; a first-attempt
    /// failure is returned as `Err` (callers own the initial-join retry, same
    /// contract as `ChatClient`). After that the client reconnects itself.
    pub(crate) async fn connect_via(
        provider: Arc<dyn UrlProvider>,
        doc: Arc<Mutex<RegistryDoc>>,
        device_id: &str,
    ) -> Result<Self, SyncError> {
        Self::connect_via_tuned(provider, doc, device_id, RegistryTuning::default()).await
    }

    pub async fn connect_via_tuned(
        provider: Arc<dyn UrlProvider>,
        doc: Arc<Mutex<RegistryDoc>>,
        device_id: &str,
        tuning: RegistryTuning,
    ) -> Result<Self, SyncError> {
        let connector = Arc::new(WsTextConnector { url: provider });
        Self::connect_with_tuned(connector, doc, device_id, tuning).await
    }

    /// Start local-first with an HTTPS pull/push path alongside WebSocket.
    pub async fn connect_via_transport(
        provider: Arc<dyn UrlProvider>,
        doc: Arc<Mutex<RegistryDoc>>,
        device_id: &str,
        transport: Arc<dyn RegistryTransport>,
    ) -> Result<Self, SyncError> {
        let connector = Arc::new(WsTextConnector { url: provider });
        Self::connect_with_transport(
            connector,
            doc,
            device_id,
            RegistryTuning::default(),
            Some(transport),
        )
        .await
    }

    /// Tunable variant used by the engine's long-lived registry supervisor.
    pub async fn connect_via_transport_tuned(
        provider: Arc<dyn UrlProvider>,
        doc: Arc<Mutex<RegistryDoc>>,
        device_id: &str,
        tuning: RegistryTuning,
        transport: Arc<dyn RegistryTransport>,
    ) -> Result<Self, SyncError> {
        let connector = Arc::new(WsTextConnector { url: provider });
        Self::connect_with_transport(connector, doc, device_id, tuning, Some(transport)).await
    }

    pub(crate) async fn connect_with_tuned(
        connector: Arc<dyn TextConnector>,
        doc: Arc<Mutex<RegistryDoc>>,
        device_id: &str,
        tuning: RegistryTuning,
    ) -> Result<Self, SyncError> {
        Self::connect_with_transport(connector, doc, device_id, tuning, None).await
    }

    pub(crate) async fn connect_with_transport(
        connector: Arc<dyn TextConnector>,
        doc: Arc<Mutex<RegistryDoc>>,
        device_id: &str,
        tuning: RegistryTuning,
        transport: Option<Arc<dyn RegistryTransport>>,
    ) -> Result<Self, SyncError> {
        Self::connect_with_transport_and_wake(connector, doc, device_id, tuning, transport, None)
            .await
    }

    pub(crate) async fn connect_with_transport_and_wake(
        connector: Arc<dyn TextConnector>,
        doc: Arc<Mutex<RegistryDoc>>,
        device_id: &str,
        tuning: RegistryTuning,
        transport: Option<Arc<dyn RegistryTransport>>,
        wake: Option<broadcast::Receiver<()>>,
    ) -> Result<Self, SyncError> {
        let (events, _) = broadcast::channel(256);
        let (presence_mode_tx, presence_mode_rx) = watch::channel(PresenceMode::default());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (ready_tx, ready_rx) = oneshot::channel();
        let (nudge_tx, nudge_rx) = mpsc::channel(1);
        let (probe_tx, probe_rx) = mpsc::channel(1);
        let (redial_tx, redial_rx) = mpsc::channel(1);
        let (sync_tx, sync_rx) = mpsc::channel(1);
        let (presence_tx, presence_rx) = mpsc::channel(4);
        let (notify_tx, notify_rx) = mpsc::channel(64);
        let presence = Arc::new(Mutex::new(PresenceState::default()));
        let stats = Arc::new(Stats {
            trust_head: std::sync::atomic::AtomicU64::new(NO_TRUST_HEAD),
            trust_e2e_head: Mutex::new(None),
            clients: Mutex::new(None),
            ..Stats::default()
        });

        let actor = Actor {
            doc: doc.clone(),
            device_id: device_id.to_string(),
            connector,
            tuning,
            events: events.clone(),
            presence_mode_tx,
            shutdown: shutdown_rx,
            nudge_rx,
            probe_rx,
            redial_rx,
            presence_rx,
            notify_rx,
            notify_waiters: HashMap::new(),
            presence: presence.clone(),
            stats: stats.clone(),
            transport,
            sync_busy: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            sync_again: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            sync_tx,
            sync_rx,
            hedge: crate::hedge::Hedge::default(),
            stalled: false,
            wake,
        };
        let task = tokio::spawn(actor.run(ready_tx));

        match ready_rx.await {
            Ok(Ok(())) => Ok(Self {
                doc,
                events,
                presence_mode: presence_mode_rx,
                shutdown: shutdown_tx,
                nudge: nudge_tx,
                probe: probe_tx,
                redial: redial_tx,
                presence_out: presence_tx,
                notify_out: notify_tx,
                notify_seq: std::sync::atomic::AtomicU64::new(0),
                presence,
                stats,
                task: Some(task),
            }),
            Ok(Err(err)) => {
                task.abort();
                Err(err)
            }
            Err(_) => {
                task.abort();
                Err(SyncError::Closed)
            }
        }
    }

    pub fn doc(&self) -> &Arc<Mutex<RegistryDoc>> {
        &self.doc
    }

    pub fn events(&self) -> broadcast::Receiver<RegistryEvent> {
        self.events.subscribe()
    }

    /// Local writes were enqueued — push pending batches now.
    pub fn nudge(&self) {
        // Every actor phase handles this wake, including offline/backoff.
        // A second signal on sync_rx scheduled another HTTP pull for the same
        // mutation. That channel is only for a genuinely overlapping HTTP cycle.
        let _ = self.nudge.try_send(());
    }

    /// Publish this device's presence beat (epoch ms), optionally carrying the
    /// viewport's activity refresh so it costs no request of its own.
    pub fn set_presence(&self, at: i64) {
        let _ = self.presence_out.try_send((at, None));
    }

    /// Presence beat plus a piggybacked activity refresh.
    pub fn set_presence_with_activity(&self, at: i64, activity: serde_json::Value) {
        let _ = self.presence_out.try_send((at, Some(activity)));
    }

    /// Send a presence beat carrying `activity` NOW, for a viewport transition
    /// that must reach the room promptly rather than on the next 15s beat.
    ///
    /// `false` when there is no live session to carry it (or its queue is
    /// full), so the caller can fall back to a request of its own. A frame
    /// accepted here can still be lost if the socket dies right after; the
    /// next regular beat re-carries the same pending activity, so that costs
    /// at most one beat interval of staleness, never a lost transition.
    pub fn beat_with_activity_now(&self, at: i64, activity: serde_json::Value) -> bool {
        self.stats
            .connected
            .load(std::sync::atomic::Ordering::Relaxed)
            && self.presence_out.try_send((at, Some(activity))).is_ok()
    }

    /// Send a notification `event` or `activity` report over the live registry
    /// WebSocket (N2, 20:1 billing). Returns an error immediately when
    /// disconnected or when the room did not advertise `notify: true` in its
    /// `state` frame, and fails in-flight waiters immediately if the socket
    /// drops so callers fall back to HTTP cleanly.
    pub async fn notify(
        &self,
        path: &str,
        body: &serde_json::Value,
        timeout: Duration,
    ) -> Result<(u16, serde_json::Value), SyncError> {
        use std::sync::atomic::Ordering::Relaxed;
        if !self.stats.connected.load(Relaxed) || !self.stats.notify_supported.load(Relaxed) {
            return Err(SyncError::Closed);
        }
        let id = format!("n-{}", self.notify_seq.fetch_add(1, Relaxed) + 1);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.notify_out
            .try_send(NotifyRequest {
                id,
                path: path.to_string(),
                body: body.clone(),
                reply: reply_tx,
            })
            .map_err(|_| SyncError::Closed)?;
        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(SyncError::Closed),
            Err(_) => Err(SyncError::Protocol("registry notify timed out".into())),
        }
    }

    /// Current connection-derived presence mode negotiated on the live session
    /// (`conn_presence` / `legacyPeers`, W3-5).
    pub fn presence_mode(&self) -> PresenceMode {
        *self.presence_mode.borrow()
    }

    /// Watch transitions of the negotiated [`PresenceMode`] (W3-5).
    pub fn watch_presence_mode(&self) -> watch::Receiver<PresenceMode> {
        let mut rx = self.presence_mode.clone();
        let _ = rx.borrow_and_update();
        rx
    }

    /// Remote devices' live presence beats within the active TTL (`180s` when
    /// `conn_presence` is active without legacy peers, `30s` otherwise),
    /// device → beat epoch ms.
    pub fn presence(&self) -> HashMap<String, i64> {
        let ttl = if self.presence_mode().is_relaxed() {
            CONN_PRESENCE_TTL
        } else {
            PRESENCE_TTL
        };
        let now = tokio::time::Instant::now();
        lock(&self.presence)
            .live
            .iter()
            .filter(|(_, (_, seen))| now.duration_since(*seen) < ttl)
            .map(|(device, (at, _))| (device.clone(), *at))
            .collect()
    }

    /// True iff `device` was explicitly reported disconnected via
    /// `presence_gone` and has not since reported live again.
    pub fn is_peer_gone(&self, device: &str) -> bool {
        lock(&self.presence).gone.contains_key(device)
    }

    /// Snapshot of peers explicitly marked offline via `presence_gone`
    /// (`device -> at` epoch ms).
    pub fn gone_peers(&self) -> HashMap<String, i64> {
        lock(&self.presence).gone.clone()
    }

    /// Liveness hint: probe the room if it has been frame-quiet for at least
    /// `RegistryTuning::focus_probe_quiet` (default 30s) and no probe is
    /// already in flight (deadline-checked).
    pub fn probe(&self) {
        let _ = self.probe.try_send(());
    }

    /// Escalation: tear the session down and dial a fresh socket.
    pub fn redial(&self) {
        let _ = self.redial.try_send(());
    }

    pub fn stats(&self) -> RoomStatsSnapshot {
        self.stats.snapshot()
    }

    /// The trust chain length the joined room last reported, `None` while
    /// not joined or on a room that does not push the chain head. Lets a
    /// subscriber that missed [`RegistryEvent::Trust`] catch up.
    pub fn trust_head(&self) -> Option<u64> {
        match self
            .stats
            .trust_head
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            NO_TRUST_HEAD => None,
            length => Some(length),
        }
    }

    /// The E2E head the joined room last reported (`state.trust.e2e` or
    /// `trust.e2e`), `None` while not joined or on a room without T2.
    pub fn trust_e2e_head(&self) -> Option<E2eHead> {
        *lock(&self.stats.trust_e2e_head)
    }

    /// The devices the room last reported seeing (`state.clients`, §8.2 of
    /// docs/design/e2e-chats.md), `None` from a room that doesn't send them.
    pub fn clients(&self) -> Option<Vec<cypher_e2e::policy::ClientSeen>> {
        lock(&self.stats.clients).clone()
    }

    /// Leave cleanly and stop the actor.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for RegistryClient {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[cfg(any(test, feature = "mock-server"))]
pub mod mock_server;

#[cfg(test)]
mod backoff_tests;
