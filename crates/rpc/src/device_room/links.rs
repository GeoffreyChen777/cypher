//! The client end: links to peer devices' relays, dialed lazily and cached
//! per device id.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use cypher_trust::noise::{Initiator, Session};

use super::frames::{
    DeviceFrameHeader, decode_device_frame, encode_device_frame, relay_error_code,
};
use super::trust::{
    HELLO, NOISE_KIND, NoTrust, PeerTrust, RECEIVE_ONLY_MESSAGE, REFUSED, REPLY, SECURE_KIND,
    noise_payload, refusal_message,
};
use super::{
    CLOSE_TIMEOUT, HOST_OFFLINE, PING_INTERVAL, RELAY_KIND, RPC_KIND, SILENCE_LEASE, TokenSource,
    WRITE_TIMEOUT, device_room_ws_url, token_changed,
};
use crate::{RpcClient, RpcError, lock};

/// In-call dial attempts (see [`LinkCache::client`]), spaced by
/// [`LinkCacheConfig::dial_retry_spacing`].
const DIAL_ATTEMPTS: u32 = 3;

/// The client end: one WebSocket to a peer device's relay carrying a single RPC stream,
/// exposed as an ordinary [`RpcClient`]. `host_offline` / `host_closed` relay frames (and
/// socket drops) mark the link down — in-flight calls fail with [`RpcError::Closed`] and
/// [`LinkCache`] evicts the entry so the next call re-dials.
pub struct DeviceLink {
    client: Arc<RpcClient>,
    closed_rx: watch::Receiver<Option<String>>,
    pump: tokio::task::JoinHandle<()>,
    /// Runs inside a Noise session.
    secure: bool,
}

/// How long a client waits for the host's handshake answer.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

type WsSink = futures::stream::SplitSink<cypher_net::dial::WsStream, WsMessage>;
type WsSource = futures::stream::SplitStream<cypher_net::dial::WsStream>;

#[derive(Clone, Copy)]
struct LinkTimeouts {
    handshake_timeout: Duration,
    ping_interval: Duration,
    silence_lease: Duration,
    write_timeout: Duration,
    close_timeout: Duration,
}

impl Default for LinkTimeouts {
    fn default() -> Self {
        Self {
            handshake_timeout: HANDSHAKE_TIMEOUT,
            ping_interval: PING_INTERVAL,
            silence_lease: SILENCE_LEASE,
            write_timeout: WRITE_TIMEOUT,
            close_timeout: CLOSE_TIMEOUT,
        }
    }
}

impl DeviceLink {
    /// A plaintext link (no device trust).
    pub async fn connect(url: &str) -> Result<Self, RpcError> {
        Self::connect_to(url, "", &NoTrust).await
    }

    /// A link to `host_device_id`. When the host is in this device's trust
    /// group the RPC stream runs inside a Noise session; otherwise it is
    /// plaintext, which "Only paired devices" refuses.
    pub async fn connect_to(
        url: &str,
        host_device_id: &str,
        trust: &dyn PeerTrust,
    ) -> Result<Self, RpcError> {
        Self::connect_to_with_timeouts(url, host_device_id, trust, LinkTimeouts::default()).await
    }

    async fn connect_to_with_timeouts(
        url: &str,
        host_device_id: &str,
        trust: &dyn PeerTrust,
        timeouts: LinkTimeouts,
    ) -> Result<Self, RpcError> {
        if let Some(refusal) = policy_refusal(trust, host_device_id) {
            return Err(RpcError::Transport(refusal));
        }
        let secure = trust.local_keys().zip(trust.peer_key(host_device_id));
        let ws = cypher_net::dial::connect_ws(url)
            .await
            .map_err(|e| RpcError::Transport(format!("device room unreachable: {e}")))?;
        let (mut sink, mut stream) = ws.split();
        let session = match secure {
            Some((keys, host_key)) => Some(
                handshake_with_timeout(
                    &mut sink,
                    &mut stream,
                    &keys,
                    host_device_id,
                    &host_key,
                    timeouts.handshake_timeout,
                )
                .await?,
            ),
            None => None,
        };
        let secure = session.is_some();
        let (out_tx, out_rx) = mpsc::channel::<String>(256);
        let (in_tx, in_rx) = mpsc::channel::<String>(256);
        let (closed_tx, closed_rx) = watch::channel::<Option<String>>(None);
        let pump = tokio::spawn(async move {
            let reason = pump_with_timeouts(sink, stream, out_rx, in_tx, session, timeouts).await;
            // Dropping in_tx ends the RpcClient reader → pending calls fail Closed.
            let _ = closed_tx.send(Some(reason));
        });

        Ok(Self {
            client: Arc::new(RpcClient::new(out_tx, in_rx)),
            closed_rx,
            pump,
            secure,
        })
    }

    pub fn client(&self) -> Arc<RpcClient> {
        self.client.clone()
    }

    pub fn is_closed(&self) -> bool {
        self.closed_rx.borrow().is_some()
    }

    /// Whether the link runs inside a Noise session.
    pub fn is_secure(&self) -> bool {
        self.secure
    }

    /// Watch that resolves to `Some(reason)` when the link drops.
    pub fn closed(&self) -> watch::Receiver<Option<String>> {
        self.closed_rx.clone()
    }
}

impl Drop for DeviceLink {
    fn drop(&mut self) {
        self.pump.abort();
    }
}

/// Why this device's own trust policy forbids a link to `host_device_id`,
/// before anything is dialed: it is receive-only, or it only uses paired
/// devices and the host isn't one. `None` when it may dial.
fn policy_refusal(trust: &dyn PeerTrust, host_device_id: &str) -> Option<String> {
    if trust.local_receive_only() {
        return Some(RECEIVE_ONLY_MESSAGE.into());
    }
    let paired = trust.local_keys().is_some() && trust.peer_key(host_device_id).is_some();
    (!paired && trust.require_paired()).then(|| {
        format!(
            "Device {host_device_id} isn't paired with this device, and this device only uses paired devices. Pair it in Settings → Devices."
        )
    })
}

/// Run the client's half of the Noise handshake on a fresh socket.
async fn handshake_with_timeout<S, R>(
    sink: &mut S,
    stream: &mut R,
    keys: &cypher_trust::DeviceKeys,
    host_device_id: &str,
    host_key: &[u8; 32],
    timeout: Duration,
) -> Result<Session, RpcError>
where
    S: futures::Sink<WsMessage, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
    R: futures::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let failed = |e: cypher_trust::TrustError| {
        RpcError::Transport(format!("secure connection to {host_device_id} failed: {e}"))
    };
    let (initiator, first) = Initiator::start(keys, host_device_id, host_key).map_err(failed)?;
    let header = DeviceFrameHeader::new(NOISE_KIND, NOISE_KIND);
    let frame = encode_device_frame(&header, &noise_payload(HELLO, &first))?;
    let reply = tokio::time::timeout(timeout, async {
        sink.send(WsMessage::Binary(frame))
            .await
            .map_err(|e| RpcError::Transport(format!("device room unreachable: {e}")))?;
        while let Some(message) = stream.next().await {
            let Ok(WsMessage::Binary(bytes)) = message else {
                if message.is_err() {
                    break;
                }
                continue;
            };
            match decode_device_frame(&bytes) {
                Ok((header, payload)) if header.k == RELAY_KIND => {
                    let code = relay_error_code(&payload).unwrap_or_else(|| "relay error".into());
                    return Err(RpcError::Transport(code));
                }
                Ok((header, payload)) if header.k == NOISE_KIND => return Ok(payload),
                _ => {}
            }
        }
        Err(RpcError::Transport(
            "device room closed during the handshake".into(),
        ))
    })
    .await
    .map_err(|_| {
        RpcError::Transport(format!(
            "Device {host_device_id} did not answer the secure handshake. It may need a Cypher update."
        ))
    })??;
    match reply.split_first() {
        Some((&REPLY, message)) => initiator.finish(message).map_err(failed),
        Some((&REFUSED, reason)) => Err(RpcError::Transport(refusal_message(
            host_device_id,
            &String::from_utf8_lossy(reason),
        ))),
        _ => Err(RpcError::Transport(format!(
            "secure connection to {host_device_id} failed: malformed handshake reply"
        ))),
    }
}

/// Move RPC frames between the socket and the client until the link drops;
/// returns why. With a session, frames are sealed both ways and a plaintext
/// frame from the relay is never accepted.
async fn pump_with_timeouts(
    mut sink: WsSink,
    mut stream: WsSource,
    mut out_rx: mpsc::Receiver<String>,
    in_tx: mpsc::Sender<String>,
    session: Option<Session>,
    timeouts: LinkTimeouts,
) -> String {
    let writer_session = session.map(|s| Arc::new(Mutex::new(s)));
    let reader_session = writer_session.clone();

    let writer = async move {
        let mut ping = tokio::time::interval(timeouts.ping_interval);
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ping.tick().await; // consume the immediate first tick
        loop {
            tokio::select! {
                biased;
                _ = ping.tick() => {
                    match tokio::time::timeout(
                        timeouts.write_timeout,
                        sink.send(WsMessage::Text("ping".into())),
                    )
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => return "connection lost".to_string(),
                        Err(_) => {
                            tracing::warn!(
                                timeout_ms = timeouts.write_timeout.as_millis() as u64,
                                "device-room: link keepalive write timed out"
                            );
                            return "write timeout".to_string();
                        }
                    }
                }
                frame = out_rx.recv() => match frame {
                    Some(text) => {
                        let frames = match writer_session.as_ref() {
                            Some(session) => match lock(session).seal(text.as_bytes()) {
                                Ok(fragments) => fragments
                                    .into_iter()
                                    .map(|fragment| (SECURE_KIND, fragment))
                                    .collect(),
                                Err(err) => {
                                    tracing::error!(error = %err, "device-room: seal failed");
                                    return "secure channel failed".to_string();
                                }
                            },
                            None => vec![(RPC_KIND, text.into_bytes())],
                        };
                        for (kind, payload) in frames {
                            let header = DeviceFrameHeader::new(RPC_KIND, kind);
                            let encoded = match encode_device_frame(&header, &payload) {
                                Ok(bytes) => bytes,
                                Err(err) => {
                                    tracing::error!(error = %err, "device-room: frame encode failed");
                                    continue;
                                }
                            };
                            match tokio::time::timeout(
                                timeouts.write_timeout,
                                sink.send(WsMessage::Binary(encoded)),
                            )
                            .await
                            {
                                Ok(Ok(())) => {}
                                Ok(Err(_)) => return "connection lost".to_string(),
                                Err(_) => {
                                    tracing::warn!(
                                        timeout_ms = timeouts.write_timeout.as_millis() as u64,
                                        "device-room: link write timed out"
                                    );
                                    return "write timeout".to_string();
                                }
                            }
                        }
                    }
                    None => {
                        let _ = tokio::time::timeout(
                            timeouts.close_timeout,
                            sink.send(WsMessage::Close(None)),
                        )
                        .await;
                        return "closed".to_string();
                    }
                }
            }
        }
    };

    let reader = async move {
        let mut last_rx = tokio::time::Instant::now();
        loop {
            let lease_deadline = last_rx + timeouts.silence_lease;
            let message = tokio::select! {
                message = stream.next() => message,
                _ = tokio::time::sleep_until(lease_deadline) => {
                    tracing::warn!("device-room: link silent past lease");
                    return "silent past lease".to_string();
                }
            };
            match message {
                Some(Ok(WsMessage::Binary(bytes))) => {
                    last_rx = tokio::time::Instant::now();
                    let text = match decode_device_frame(&bytes) {
                        Ok((header, payload)) if header.k == RELAY_KIND => {
                            // host_offline / host_closed: surface as link-down.
                            let code =
                                relay_error_code(&payload).unwrap_or_else(|| "relay error".into());
                            tracing::info!(%code, "device-room: link down");
                            return code;
                        }
                        Ok((header, payload)) if header.k == SECURE_KIND => {
                            match reader_session.as_ref() {
                                Some(session) => match lock(session).open(&payload) {
                                    Ok(Some(message)) => {
                                        String::from_utf8_lossy(&message).into_owned()
                                    }
                                    Ok(None) => continue,
                                    Err(err) => {
                                        tracing::warn!(error = %err, "device-room: secure frame refused");
                                        return "secure channel failed".to_string();
                                    }
                                },
                                None => continue,
                            }
                        }
                        Ok((header, payload)) if header.k == RPC_KIND => match reader_session {
                            None => String::from_utf8_lossy(&payload).into_owned(),
                            Some(_) => {
                                tracing::warn!(
                                    "device-room: dropping a plaintext frame on a secure link"
                                );
                                continue;
                            }
                        },
                        Ok((header, payload)) if header.k == NOISE_KIND => {
                            if payload.first() == Some(&REFUSED) {
                                return String::from_utf8_lossy(&payload[1..]).into_owned();
                            }
                            continue;
                        }
                        Ok(_) => continue,
                        Err(err) => {
                            tracing::warn!(error = %err, "device-room: malformed frame");
                            continue;
                        }
                    };
                    let send_deadline = last_rx + timeouts.silence_lease;
                    tokio::select! {
                        sent = in_tx.send(text) => {
                            if sent.is_err() {
                                return "client dropped".to_string();
                            }
                        }
                        _ = tokio::time::sleep_until(send_deadline) => {
                            tracing::warn!("device-room: link inbound consumer stalled past lease");
                            return "silent past lease".to_string();
                        }
                    }
                }
                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => {
                    return "connection lost".to_string();
                }
                // Text "pong" / control frames: proof of life for the lease.
                Some(Ok(_)) => last_rx = tokio::time::Instant::now(),
            }
        }
    };

    tokio::select! {
        reason = writer => reason,
        reason = reader => reason,
    }
}

pub struct LinkCacheConfig {
    pub edge_url: String,
    pub token: Arc<dyn TokenSource>,
    /// Exponential dial cooldown after failures (base, cap) — a dead peer must not be
    /// redialed at full cadence; callers fail fast in between (zeron peers.ts behavior).
    pub cooldown_base: Duration,
    pub cooldown_max: Duration,
    /// The cooldown once the relay itself answered `host_offline` twice in a
    /// row while the peer's presence was stale (D1, `docs/design/do-cost.md`):
    /// such a peer is dialed once per this interval, one attempt each time,
    /// until something says it may be back (its presence beat via
    /// [`LinkCache::reset_cooldown`], a system wake, a token change). A
    /// network error never reaches it: it keeps [`Self::cooldown_max`].
    pub cooldown_offline_max: Duration,
    /// Readiness probe budget: the relay accepts client joins even when the host is
    /// offline, so a `ListHarnesses` round-trip proves the path before caching.
    pub probe_timeout: Duration,
    /// Spacing multiplier between the in-call dial attempts: 1.5s, then 3s by
    /// default, about 4.5s of cover and several times the host's
    /// post-eviction rejoin window.
    pub dial_retry_spacing: Duration,
    /// Device trust: which hosts get a Noise session, and whether unpaired
    /// hosts are refused.
    pub trust: Arc<dyn PeerTrust>,
}

impl LinkCacheConfig {
    pub fn new(edge_url: impl Into<String>, token: Arc<dyn TokenSource>) -> Self {
        // Interactive remote control (remote folders, terminals, accounts) rides
        // this cache: one blip must cost seconds, not minutes. The old zeron
        // 15s→5min curve punished a single failed dial with a 5-minute refusal;
        // here the first failure backs off 5s and even a dead peer is re-probed
        // within a minute. A generous probe budget keeps a slow-waking laptop
        // (radio up, engine still thawing) from counting as a failure.
        Self {
            edge_url: edge_url.into(),
            token,
            cooldown_base: Duration::from_secs(5),
            cooldown_max: Duration::from_secs(60),
            cooldown_offline_max: Duration::from_secs(600),
            probe_timeout: Duration::from_secs(10),
            dial_retry_spacing: Duration::from_millis(1500),
            trust: Arc::new(NoTrust),
        }
    }

    pub fn with_trust(mut self, trust: Arc<dyn PeerTrust>) -> Self {
        self.trust = trust;
        self
    }
}

/// A failure streak whose cooldown ended this long ago with no new failure
/// decays to zero — a blip an hour ago must not escalate today's first retry
/// up the backoff curve. Counted from the cooldown's end, so a peer held for
/// [`LinkCacheConfig::cooldown_offline_max`] does not decay by waiting it out.
const FAILURE_DECAY: Duration = Duration::from_secs(600);

/// Whether a peer's presence is fresh (the engine's workspace view). Without
/// one, presence counts as stale and the relay's answer decides.
pub type PresenceCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

#[derive(Default)]
struct DialState {
    failures: u32,
    last_failure: Option<Instant>,
    cooldown_until: Option<Instant>,
    /// The last sequence ended on the relay's own `host_offline` while the
    /// peer's presence was stale: the next sequence is one dial.
    offline: bool,
}

/// Why one dial attempt failed.
struct DialFailure {
    error: RpcError,
    /// The relay answered `host_offline`: the room has no host socket. Not a
    /// network error, which says nothing about the peer.
    host_offline: bool,
}

impl From<RpcError> for DialFailure {
    fn from(error: RpcError) -> Self {
        Self {
            error,
            host_offline: false,
        }
    }
}

/// Lazily-dialed, cached peer links keyed by device id — the Rust twin of zeron's
/// `Peers`. Cache hits never wait behind an in-flight dial; dials to the same device are
/// serialized per device (a global lock would head-of-line-block healthy peers); links
/// self-evict when the transport drops; a failed RPC should call [`LinkCache::invalidate`]
/// so the next call re-dials.
pub struct LinkCache {
    config: LinkCacheConfig,
    revoked: AtomicBool,
    links: Mutex<HashMap<String, Arc<DeviceLink>>>,
    dial_state: Mutex<HashMap<String, DialState>>,
    dial_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    presence: Mutex<Option<PresenceCheck>>,
}

impl LinkCache {
    /// Secret-bearing control requests require TLS, except for a loopback
    /// relay used by local development/tests. This is transport encryption,
    /// not E2EE: the authenticated relay remains part of the trust boundary.
    pub fn credential_transport_allowed(&self) -> bool {
        credential_transport_allowed(&self.config.edge_url)
    }

    pub fn new(config: LinkCacheConfig) -> Arc<Self> {
        let cache = Arc::new(Self {
            config,
            revoked: AtomicBool::new(false),
            links: Mutex::new(HashMap::new()),
            dial_state: Mutex::new(HashMap::new()),
            dial_locks: Mutex::new(HashMap::new()),
            presence: Mutex::new(None),
        });
        // Wake = every cached link is half-open and every cooldown is moot
        // (the failures belonged to the pre-suspend network). Drop them so the
        // next call redials immediately with fresh credentials. Skipped
        // outside a runtime (sync unit tests).
        if tokio::runtime::Handle::try_current().is_ok() {
            let weak = Arc::downgrade(&cache);
            tokio::spawn(async move {
                let mut wake = cypher_net::wake::subscribe();
                let mut token_changes = weak
                    .upgrade()
                    .and_then(|cache| cache.config.token.subscribe());
                loop {
                    tokio::select! {
                        result = wake.recv() => {
                            if result.is_err() { return; }
                            let Some(cache) = weak.upgrade() else { return };
                            lock(&cache.links).clear();
                            lock(&cache.dial_state).clear();
                            tracing::info!("peer: links + cooldowns cleared after wake");
                        }
                        _ = token_changed(&mut token_changes) => {
                            let Some(cache) = weak.upgrade() else { return };
                            let signed_out = cache.config.token.token().await.is_none();
                            if signed_out {
                                // Cached clients were authenticated when their sockets
                                // opened. Revocation must close them even though the
                                // server has not independently reaped those sockets yet.
                                cache.revoked.store(true, Ordering::Release);
                                lock(&cache.links).clear();
                            } else {
                                cache.revoked.store(false, Ordering::Release);
                            }
                            lock(&cache.dial_state).clear();
                            if signed_out {
                                tracing::info!("peer: credentials removed; links closed");
                            } else {
                                tracing::info!("peer: dial cooldowns cleared after token refresh");
                            }
                        }
                    }
                }
            });
        }
        cache
    }

    /// A live `RpcClient` to `device_id`'s engine (dialed + cached on first use).
    /// Transient dial failures retry in place a couple of times before
    /// surfacing: the host relay's DO periodically ends its session and
    /// rejoins within ~a second, and a user-facing call landing in that
    /// window should ride over it, not error.
    pub async fn client(self: &Arc<Self>, device_id: &str) -> Result<Arc<RpcClient>, RpcError> {
        if self.revoked.load(Ordering::Acquire) {
            return Err(RpcError::Transport("not signed in".into()));
        }
        // Fast path outside any lock.
        if let Some(link) = self.cached(device_id) {
            return Ok(link.client());
        }
        // A link this device's own policy forbids is not a failed dial:
        // nothing was tried and trying again changes nothing. Answer at once,
        // with no retries, no cooldown and no "dialing" in the log. A
        // receive-only device with a view onto another device's session
        // used to run the three in-call attempts for every request, about
        // 25 "dialing" lines a minute for as long as the view stayed open.
        if let Some(refusal) = policy_refusal(self.config.trust.as_ref(), device_id) {
            return Err(RpcError::Transport(refusal));
        }
        let dial_lock = {
            let mut locks = lock(&self.dial_locks);
            // The map only ever grew (one entry per peer ever dialed); prune
            // idle locks once it's clearly beyond any real org's device count.
            if locks.len() > 64 {
                locks.retain(|_, l| Arc::strong_count(l) > 1);
            }
            locks.entry(device_id.to_string()).or_default().clone()
        };
        let _guard = dial_lock.lock().await;
        // Re-check under the per-device lock: a concurrent dial may have won.
        if let Some(link) = self.cached(device_id) {
            return Ok(link.client());
        }
        if let Some(message) = self.cooling(device_id) {
            return Err(RpcError::Transport(message));
        }
        // A peer the relay last reported hostless, whose presence is still
        // stale, gets one dial: the in-call retries exist to ride over the
        // host's own rejoin window, and that window has long passed (D1).
        let attempts = if self.known_offline(device_id) {
            1
        } else {
            DIAL_ATTEMPTS
        };
        let mut last_err = None;
        for attempt in 0..attempts {
            if attempt > 0 {
                tokio::time::sleep(self.config.dial_retry_spacing * attempt).await;
            }
            match self.dial(device_id).await {
                Ok(link) => {
                    lock(&self.dial_state).remove(device_id);
                    let mut links = lock(&self.links);
                    if self.revoked.load(Ordering::Acquire) {
                        return Err(RpcError::Transport("not signed in".into()));
                    }
                    links.insert(device_id.to_string(), link.clone());
                    drop(links);
                    self.spawn_evictor(device_id.to_string(), &link);
                    tracing::info!(device = %device_id, "peer: connected via device room");
                    return Ok(link.client());
                }
                Err(failure) => {
                    tracing::debug!(device = %device_id, attempt, error = %failure.error, "peer: dial attempt failed");
                    last_err = Some(failure);
                }
            }
        }
        // Only the exhausted sequence counts as ONE failure on the cooldown
        // curve — the in-call retries must not escalate it by themselves.
        let host_offline = last_err.as_ref().is_some_and(|f| f.host_offline);
        self.note_failure(device_id, host_offline && !self.presence_fresh(device_id));
        Err(last_err.map_or(RpcError::Closed, |f| f.error))
    }

    /// Tell the cache whether a peer's presence is fresh (D1). The engine
    /// installs its workspace presence view; without one every peer counts
    /// as stale, so only the relay's `host_offline` answer decides.
    pub fn set_presence_check(&self, check: PresenceCheck) {
        *lock(&self.presence) = Some(check);
    }

    fn presence_fresh(&self, device_id: &str) -> bool {
        let check = lock(&self.presence).clone();
        check.is_some_and(|fresh| fresh(device_id))
    }

    /// The last sequence ended on a relay `host_offline` with stale presence,
    /// and presence is still stale.
    fn known_offline(&self, device_id: &str) -> bool {
        let offline = lock(&self.dial_state)
            .get(device_id)
            .is_some_and(|entry| entry.offline);
        offline && !self.presence_fresh(device_id)
    }

    /// Drop a cached link after a failed RPC so the next call re-dials.
    pub fn invalidate(&self, device_id: &str) {
        lock(&self.links).remove(device_id);
    }

    /// Close every authenticated peer socket. Future dials still consult the
    /// live token provider and therefore remain disabled while signed out.
    pub fn disconnect_all(&self) {
        self.revoked.store(true, Ordering::Release);
        lock(&self.links).clear();
        lock(&self.dial_state).clear();
    }

    /// Data-driven cooldown reset: called when out-of-band evidence says the
    /// peer is alive again (fresh workspace presence heartbeat). The next call
    /// dials immediately instead of waiting out the backoff window.
    pub fn reset_cooldown(&self, device_id: &str) {
        if lock(&self.dial_state).remove(device_id).is_some() {
            tracing::info!(device = %device_id, "peer: cooldown cleared (peer is alive)");
        }
    }

    fn cached(&self, device_id: &str) -> Option<Arc<DeviceLink>> {
        let mut links = lock(&self.links);
        // A plaintext link dialed before the host joined this device's trust
        // group is replaced by a sealed one as soon as its key is known.
        let upgradable = |link: &DeviceLink| {
            !link.is_secure()
                && self.config.trust.local_keys().is_some()
                && self.config.trust.peer_key(device_id).is_some()
        };
        match links.get(device_id) {
            Some(link) if !link.is_closed() && !upgradable(link) => Some(link.clone()),
            Some(_) => {
                links.remove(device_id);
                None
            }
            None => None,
        }
    }

    fn cooling(&self, device_id: &str) -> Option<String> {
        let state = lock(&self.dial_state);
        let entry = state.get(device_id)?;
        let until = entry.cooldown_until?;
        let now = Instant::now();
        if now >= until {
            return None;
        }
        Some(format!(
            "peer {device_id}: unreachable (backing off after {} failed dials; retrying in ~{}s)",
            entry.failures,
            (until - now).as_secs().max(1)
        ))
    }

    /// Count one failed sequence. `offline`: the relay answered
    /// `host_offline` and the peer's presence is stale.
    fn note_failure(&self, device_id: &str, offline: bool) {
        let mut state = lock(&self.dial_state);
        let entry = state.entry(device_id.to_string()).or_default();
        // Stale streaks restart the curve rather than escalating it.
        let decayed = entry
            .cooldown_until
            .or(entry.last_failure)
            .is_some_and(|at| at.elapsed() > FAILURE_DECAY);
        if decayed {
            entry.failures = 0;
            entry.offline = false;
        }
        entry.last_failure = Some(Instant::now());
        entry.failures += 1;
        // The first failure keeps today's short cooldown whatever the cause:
        // it covers the host's own rejoin and a restart. A second offline
        // answer in a row means the device is away; hold it at the offline
        // cap until its presence returns.
        let backoff = if offline && entry.offline {
            self.config.cooldown_offline_max
        } else {
            self.config
                .cooldown_base
                .saturating_mul(1u32 << (entry.failures - 1).min(16))
                .min(self.config.cooldown_max)
        };
        entry.offline = offline;
        entry.cooldown_until = Some(Instant::now() + backoff);
    }

    async fn dial(&self, device_id: &str) -> Result<Arc<DeviceLink>, DialFailure> {
        // Fresh token on every attempt — an expired one is never reused.
        let token = self
            .config
            .token
            .token()
            .await
            .ok_or_else(|| RpcError::Transport("not signed in".into()))?;
        let conn_id = uuid::Uuid::new_v4().to_string();
        let url = device_room_ws_url(
            &self.config.edge_url,
            device_id,
            "client",
            Some(&conn_id),
            &token,
        );
        tracing::info!(device = %device_id, "peer: dialing via device room");
        let link = match DeviceLink::connect_to(&url, device_id, self.config.trust.as_ref()).await {
            Ok(link) => Arc::new(link),
            // A sealed link meets the relay's answer during the handshake.
            Err(RpcError::Transport(code)) if code == HOST_OFFLINE => {
                return Err(DialFailure {
                    error: RpcError::Transport(code),
                    host_offline: true,
                });
            }
            Err(err) => return Err(err.into()),
        };
        // Readiness probe: prove the host answers before caching (an offline host bounces
        // host_offline, which closes the link and fails this call fast).
        let client = link.client();
        let probe = client.call(crate::methods::LIST_HARNESSES, serde_json::json!({}));
        let answer = tokio::time::timeout(self.config.probe_timeout, probe)
            .await
            .map_err(|_| {
                RpcError::Transport(format!("peer {device_id}: readiness check timed out"))
            })?;
        if let Err(e) = answer {
            // An offline host bounces the probe with `host_offline`, which
            // closes the link; the reason lands a moment after the call fails.
            let mut closed = link.closed();
            let reason =
                tokio::time::timeout(Duration::from_millis(100), closed.wait_for(Option::is_some))
                    .await
                    .ok()
                    .and_then(|reason| reason.ok().and_then(|reason| reason.clone()));
            return Err(DialFailure {
                error: RpcError::Transport(format!(
                    "peer {device_id}: readiness check failed: {e}"
                )),
                host_offline: reason.as_deref() == Some(HOST_OFFLINE),
            });
        }
        Ok(link)
    }

    fn spawn_evictor(self: &Arc<Self>, device_id: String, link: &Arc<DeviceLink>) {
        let mut closed = link.closed();
        let cache = Arc::downgrade(self);
        let link_ptr = Arc::as_ptr(link) as usize;
        tokio::spawn(async move {
            loop {
                if closed.borrow().is_some() {
                    break;
                }
                if closed.changed().await.is_err() {
                    break;
                }
            }
            let Some(cache) = cache.upgrade() else { return };
            let mut links = lock(&cache.links);
            // Evict only if this exact link is still the cached one.
            if links
                .get(&device_id)
                .is_some_and(|l| Arc::as_ptr(l) as usize == link_ptr)
            {
                tracing::info!(device = %device_id, "peer: link dropped — evicting");
                links.remove(&device_id);
            }
        });
    }
}

pub(super) fn credential_transport_allowed(base: &str) -> bool {
    let Ok(url) = url::Url::parse(base) else {
        return false;
    };
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    matches!(url.scheme(), "https" | "wss")
        || (matches!(url.scheme(), "http" | "ws")
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::net::TcpListener;

    use super::*;

    struct PendingSink;

    impl futures::Sink<WsMessage> for PendingSink {
        type Error = tokio_tungstenite::tungstenite::Error;

        fn poll_ready(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }

        fn start_send(self: Pin<&mut Self>, _item: WsMessage) -> Result<(), Self::Error> {
            Ok(())
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }

        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Result<(), Self::Error>> {
            Poll::Pending
        }
    }

    /// A stalled `HELLO` write during `handshake_with_timeout` must be bounded
    /// by `HANDSHAKE_TIMEOUT` instead of hanging forever.
    #[tokio::test(start_paused = true)]
    async fn handshake_write_stall_is_bounded_by_handshake_timeout() {
        let client_keys = cypher_trust::DeviceKeys::generate("client-1");
        let host_keys = cypher_trust::DeviceKeys::generate("host-1");
        let host_pub = host_keys.dh_public();
        let mut sink = PendingSink;
        let mut stream =
            futures::stream::pending::<Result<WsMessage, tokio_tungstenite::tungstenite::Error>>();

        let fut = handshake_with_timeout(
            &mut sink,
            &mut stream,
            &client_keys,
            "host-1",
            &host_pub,
            HANDSHAKE_TIMEOUT,
        );
        tokio::pin!(fut);

        // Advance right up to 1ms before timeout: handshake is still pending.
        let before =
            tokio::time::timeout(HANDSHAKE_TIMEOUT - Duration::from_millis(1), &mut fut).await;
        assert!(
            before.is_err(),
            "must not time out before HANDSHAKE_TIMEOUT"
        );

        // Crossing HANDSHAKE_TIMEOUT fails the stalled write with the handshake timeout error.
        let err = tokio::time::timeout(Duration::from_millis(5), &mut fut)
            .await
            .expect("handshake write stall must fail at HANDSHAKE_TIMEOUT")
            .err()
            .expect("expected timeout error");
        assert!(
            err.to_string()
                .contains("did not answer the secure handshake"),
            "unexpected error: {err}"
        );
    }

    /// When the relay stops reading and the TCP write buffer fills, `DeviceLink`
    /// disconnects within `write_timeout` (well before `silence_lease`).
    #[tokio::test]
    async fn device_link_disconnects_within_write_timeout_when_uplink_stalls() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(s).await.unwrap();
            let (_sink, _stream_unread) = ws.split();
            let _ =
                tokio::time::timeout(Duration::from_secs(30), std::future::pending::<()>()).await;
        });

        let url = format!("ws://{addr}/device/dev-a/ws?role=client&token=tok");
        let link = DeviceLink::connect_to_with_timeouts(
            &url,
            "",
            &NoTrust,
            LinkTimeouts {
                handshake_timeout: HANDSHAKE_TIMEOUT,
                ping_interval: Duration::from_secs(30),
                silence_lease: Duration::from_secs(30),
                write_timeout: Duration::from_millis(150),
                close_timeout: Duration::from_millis(100),
            },
        )
        .await
        .unwrap();

        let client = link.client();
        let pad = "z".repeat(128 * 1024);
        let flooder = tokio::spawn(async move {
            let mut calls = Vec::new();
            for _ in 0..256 {
                let c = client.clone();
                let p = pad.clone();
                calls.push(tokio::spawn(async move {
                    let _ = c.call("Flood", serde_json::json!({ "pad": p })).await;
                }));
            }
            for task in calls {
                let _ = task.await;
            }
        });

        let mut closed = link.closed();
        let reason = tokio::time::timeout(Duration::from_secs(3), closed.wait_for(Option::is_some))
            .await
            .expect("DeviceLink must close on write_timeout well before 30s silence_lease")
            .unwrap()
            .clone();
        assert_eq!(reason.as_deref(), Some("write timeout"));

        flooder.abort();
        server.abort();
    }

    /// End-to-end check that dropping a subscription receiver while both
    /// outbound writes and inbound stream items are heavily backed up does NOT
    /// deadlock `RpcClient::reader` against `links.rs::pump`.
    #[tokio::test]
    async fn dropped_subscription_under_bidirectional_backpressure_does_not_deadlock() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(s).await.unwrap();
            let (mut server_sink, mut server_stream) = ws.split();

            // Read the initial subscribe request to learn its id, then stop
            // reading so client outbound writes saturate the TCP buffer.
            let first = server_stream.next().await.unwrap().unwrap();
            let WsMessage::Binary(bytes) = first else {
                panic!("expected binary subscribe frame");
            };
            let (_, payload) = decode_device_frame(&bytes).unwrap();
            let req: crate::ClientFrame = serde_json::from_slice(&payload).unwrap();

            // Flood > 256 stream items back to the client while not reading
            // from `server_stream`, filling `in_tx` while client fills `out_tx`.
            for i in 0..400u64 {
                let item = serde_json::to_string(&crate::ServerFrame {
                    id: req.id,
                    item: Some(serde_json::json!({ "seq": i })),
                    ..Default::default()
                })
                .unwrap();
                let header = DeviceFrameHeader::new(RPC_KIND, RPC_KIND);
                let frame = encode_device_frame(&header, item.as_bytes()).unwrap();
                if server_sink.send(WsMessage::Binary(frame)).await.is_err() {
                    break;
                }
            }

            // Hold socket open without reading; client's write_timeout must still fire.
            let _ =
                tokio::time::timeout(Duration::from_secs(30), std::future::pending::<()>()).await;
            drop((server_sink, server_stream));
        });

        let url = format!("ws://{addr}/device/dev-a/ws?role=client&token=tok");
        let link = DeviceLink::connect_to_with_timeouts(
            &url,
            "",
            &NoTrust,
            LinkTimeouts {
                handshake_timeout: HANDSHAKE_TIMEOUT,
                ping_interval: Duration::from_secs(30),
                silence_lease: Duration::from_secs(30),
                write_timeout: Duration::from_millis(150),
                close_timeout: Duration::from_millis(100),
            },
        )
        .await
        .unwrap();

        let client = link.client();
        let stream_rx = client
            .subscribe("StreamFlood", serde_json::json!({}))
            .await
            .unwrap();
        // Drop the stream consumer immediately so incoming items trigger `{id, cancel}`.
        drop(stream_rx);

        // Simultaneously flood outbound calls to saturate `out_tx` and TCP write buffer.
        let pad = "q".repeat(64 * 1024);
        let flooder = tokio::spawn({
            let client = client.clone();
            async move {
                let mut calls = Vec::new();
                for _ in 0..300 {
                    let c = client.clone();
                    let p = pad.clone();
                    calls.push(tokio::spawn(async move {
                        let _ = c.call("Flood", serde_json::json!({ "pad": p })).await;
                    }));
                }
                for task in calls {
                    let _ = task.await;
                }
            }
        });

        let mut closed = link.closed();
        let reason = tokio::time::timeout(Duration::from_secs(3), closed.wait_for(Option::is_some))
            .await
            .expect("reader and pump must not deadlock under bidirectional backpressure")
            .unwrap()
            .clone();
        assert_eq!(reason.as_deref(), Some("write timeout"));

        flooder.abort();
        server.abort();
    }
}
