//! The host relay: this device serving its full RPC surface through its own
//! DeviceRoom, one virtual connection per remote client.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use cypher_trust::noise::{Accepting, Session};

use super::frames::{
    DeviceFrameHeader, decode_device_frame, encode_device_frame, relay_error_code,
};
use super::trust::{
    CHANNEL_FAILED, HANDSHAKE_FAILED, HELLO, NOISE_KIND, NoTrust, PLAINTEXT_REFUSED, PeerTrust,
    RECEIVE_ONLY, REFUSED, REPLY, SECURE_KIND, UNTRUSTED_DEVICE, noise_payload,
};
use super::{
    BOTS_NUDGE_KIND, NUDGE_KIND, NudgeHandler, PING_INTERVAL, RELAY_KIND, RPC_KIND, SILENCE_LEASE,
    TokenSource, device_room_ws_url, token_changed,
};
use crate::{ClientFrame, RpcService, ServerFrame, lock, serve_connection};

pub struct HostRelayConfig {
    /// Edge base URL (`http(s)://…`; rewritten to `ws(s)` for the socket).
    pub edge_url: String,
    pub device_id: String,
    pub token: Arc<dyn TokenSource>,
    /// Reconnect delay after a session ends (a small jitter is added).
    pub retry: Duration,
    /// Device trust: which clients may open a Noise session, and whether
    /// plaintext and unpaired clients are refused.
    pub trust: Arc<dyn PeerTrust>,
    /// Called with the bot room id of every bot network nudge; `None`
    /// skips them like any unknown stream kind.
    pub on_bots_nudge: Option<NudgeHandler>,
    /// Called each time the host socket (re)joins the DeviceRoom: what was
    /// nudged while it was away, or into a socket that died unseen, may be
    /// waiting.
    pub on_join: Option<JoinHandler>,
}

/// See [`HostRelayConfig::on_join`].
pub type JoinHandler = Arc<dyn Fn() + Send + Sync>;

impl HostRelayConfig {
    pub fn new(
        edge_url: impl Into<String>,
        device_id: impl Into<String>,
        token: Arc<dyn TokenSource>,
    ) -> Self {
        Self {
            edge_url: edge_url.into(),
            device_id: device_id.into(),
            token,
            retry: HOST_RETRY_CAP,
            trust: Arc::new(NoTrust),
            on_bots_nudge: None,
            on_join: None,
        }
    }

    /// Call `handler` on every host join.
    pub fn with_on_join(mut self, handler: JoinHandler) -> Self {
        self.on_join = Some(handler);
        self
    }

    /// Hand bot network nudges to `handler`.
    pub fn with_bots_nudge(mut self, handler: NudgeHandler) -> Self {
        self.on_bots_nudge = Some(handler);
        self
    }

    pub fn with_trust(mut self, trust: Arc<dyn PeerTrust>) -> Self {
        self.trust = trust;
        self
    }
}

/// The host end of the relay: one outbound WebSocket to our own DeviceRoom DO, serving
/// `service` to every client conn through virtual string-frame connections. Immortal
/// supervisor: quiet while signed out, reconnects with backoff when the socket drops
/// (including the 4409 "superseded by new host connection" close — the newest host wins,
/// so the superseded process backs off and retries, mirroring zeron's DeviceRoomHost).
pub struct HostRelay {
    task: tokio::task::JoinHandle<()>,
}

impl HostRelay {
    pub fn spawn(
        config: HostRelayConfig,
        service: Arc<dyn RpcService>,
        on_nudge: NudgeHandler,
    ) -> Self {
        let task = tokio::spawn(async move {
            let wake = cypher_net::wake::subscribe();
            let online = cypher_net::wake::subscribe_online();
            let on_bots_nudge = config.on_bots_nudge.clone();
            let on_join = config.on_join.clone();
            let trust = config.trust.clone();
            let device_id = config.device_id.clone();
            run_host_relay(config, wake, online, jitter, move |url| {
                let service = service.clone();
                let on_nudge = on_nudge.clone();
                let on_bots_nudge = on_bots_nudge.clone();
                let on_join = on_join.clone();
                let trust = trust.clone();
                let device_id = device_id.clone();
                async move {
                    host_session(
                        &url,
                        &service,
                        &on_nudge,
                        on_bots_nudge.as_ref(),
                        on_join.as_ref(),
                        &trust,
                        &device_id,
                    )
                    .await
                }
            })
            .await;
        });
        Self { task }
    }
}

impl Drop for HostRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Default error/rapid-close backoff cap for the host relay.
const HOST_RETRY_CAP: Duration = Duration::from_secs(60);

/// Extended backoff cap when the Edge rejects the host upgrade with HTTP 403
/// (persistent device-ownership refusal).
const HOST_FORBIDDEN_RETRY_CAP: Duration = Duration::from_secs(300);

/// Floor for host-relay rejoins after a clean/healthy session end — the DO
/// evicting an idle host must not leave a multi-second unreachable window.
const HOST_REJOIN_MIN: Duration = Duration::from_millis(250);

/// A session that lasted at least this long counts as healthy: its end is the
/// DO's lifecycle, not our failure, so the rejoin does not escalate.
const HOST_HEALTHY_SESSION: Duration = Duration::from_secs(30);

#[derive(Debug)]
enum HostSessionError {
    /// Edge rejected the WebSocket upgrade with HTTP 403 (ownership refusal).
    Forbidden(String),
    Transport(String),
}

impl std::fmt::Display for HostSessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forbidden(msg) | Self::Transport(msg) => f.write_str(msg),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostAttemptOutcome {
    Closed,
    Error,
    Forbidden,
}

fn next_host_delay(
    current: Duration,
    healthy: bool,
    outcome: HostAttemptOutcome,
    retry_cap: Duration,
) -> Duration {
    let cap = match outcome {
        HostAttemptOutcome::Forbidden => retry_cap.max(HOST_FORBIDDEN_RETRY_CAP),
        HostAttemptOutcome::Closed | HostAttemptOutcome::Error => retry_cap,
    };
    if healthy && outcome != HostAttemptOutcome::Forbidden {
        HOST_REJOIN_MIN.min(cap)
    } else {
        current.saturating_mul(2).min(cap)
    }
}

fn drain_broadcast(rx: &mut tokio::sync::broadcast::Receiver<()>) {
    while matches!(
        rx.try_recv(),
        Ok(()) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
    ) {}
}

async fn run_host_relay<F, Fut>(
    config: HostRelayConfig,
    mut wake: tokio::sync::broadcast::Receiver<()>,
    mut online: tokio::sync::broadcast::Receiver<()>,
    jitter_fn: fn() -> Duration,
    mut run_session: F,
) where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<(), HostSessionError>>,
{
    let mut token_changes = config.token.subscribe();
    // Fast-rejoin bookkeeping: the edge DO periodically ends healthy host
    // sessions (hibernation/deploys). A session that stayed up for at least
    // `HOST_HEALTHY_SESSION` rejoins near-instantly; rapid closes (including
    // `4409` superseded loops) and errors walk exponential backoff up to the
    // configured retry cap (or `HOST_FORBIDDEN_RETRY_CAP` on HTTP 403).
    let mut delay = HOST_REJOIN_MIN;
    let mut wake_enabled = true;
    let mut online_channel_open = true;
    loop {
        let mut online_enabled = false;
        let wait = if let Some(token) = config.token.token().await {
            let url = device_room_ws_url(&config.edge_url, &config.device_id, "host", None, &token);
            let started = tokio::time::Instant::now();
            let outcome = {
                let session = run_session(url);
                tokio::pin!(session);
                loop {
                    tokio::select! {
                        outcome = &mut session => break outcome,
                        _ = token_changed(&mut token_changes) => {
                            // Token rotations keep a healthy socket alive. Sign-out is
                            // different: dropping the session closes the authenticated
                            // socket and every virtual RPC connection immediately.
                            if config.token.token().await.is_none() {
                                tracing::info!(
                                    "device-room: credentials removed; closing host session"
                                );
                                break Ok(());
                            }
                        }
                    }
                }
            };
            let healthy = started.elapsed() >= HOST_HEALTHY_SESSION;
            match outcome {
                Ok(()) => {
                    tracing::info!("device-room: host session ended; reconnecting");
                    delay =
                        next_host_delay(delay, healthy, HostAttemptOutcome::Closed, config.retry);
                    online_enabled = online_channel_open;
                }
                Err(HostSessionError::Forbidden(err)) => {
                    tracing::warn!(error = %err, "device-room: host session forbidden");
                    delay =
                        next_host_delay(delay, false, HostAttemptOutcome::Forbidden, config.retry);
                }
                Err(HostSessionError::Transport(err)) => {
                    tracing::warn!(error = %err, "device-room: host session failed");
                    delay =
                        next_host_delay(delay, healthy, HostAttemptOutcome::Error, config.retry);
                    online_enabled = online_channel_open;
                }
            }
            delay
        } else {
            // Signed out: poll for credentials at the configured pace.
            delay = HOST_REJOIN_MIN;
            config.retry
        };
        // Drain stale online events (our own dial success notifies too) so
        // only sibling successes DURING this wait cut it short.
        drain_broadcast(&mut online);
        let sleep = tokio::time::sleep(wait + jitter_fn());
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                _ = &mut sleep => break,
                // Wake = redial NOW on fresh backoff (the old socket died with suspend).
                res = wake.recv(), if wake_enabled => match res {
                    Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        delay = HOST_REJOIN_MIN;
                        break;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        wake_enabled = false;
                    }
                },
                // A sibling dial succeeded = the network may be back; retry
                // immediately WITHOUT resetting earned `delay` (matching
                // `ChatClient`'s `Waited::Online` rule).
                res = online.recv(), if online_enabled => match res {
                    Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        break;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        online_channel_open = false;
                        online_enabled = false;
                    }
                },
                _ = token_changed(&mut token_changes) => {
                    delay = HOST_REJOIN_MIN;
                    break;
                }
            }
        }
    }
}

fn jitter() -> Duration {
    // Cheap decorrelation without a rand dependency.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    Duration::from_millis(u64::from(nanos) % 2_000)
}

/// One per-client virtual connection: `in_tx` feeds the ndjson dispatch loop
/// ([`serve_connection`]); its replies are pumped back as `{to: connId}` frames,
/// sealed when the client opened a Noise session.
///
/// Teardown is by channel closure, NOT task abort: dropping `in_tx` ends the dispatch
/// loop, which aborts its in-flight request tasks (streams included); their reply senders
/// drop and the pump task drains out. Aborting the dispatch loop directly would strand
/// the request tasks it spawned.
struct VirtualConn {
    in_tx: mpsc::Sender<String>,
    session: Option<Arc<std::sync::Mutex<Session>>>,
    /// The device id and Noise key a sealed session's client proved.
    client: Option<(String, [u8; 32])>,
}

fn make_virtual_conn(
    service: Arc<dyn RpcService>,
    conn_id: String,
    host_out: mpsc::Sender<Vec<u8>>,
    session: Option<Arc<std::sync::Mutex<Session>>>,
) -> VirtualConn {
    let (in_tx, in_rx) = mpsc::channel::<String>(256);
    let (srv_out_tx, mut srv_out_rx) = mpsc::channel::<String>(256);
    // A conn without a Noise session: every call it makes is marked, so
    // the engine can refuse encrypted chats' content on it.
    let service: Arc<dyn RpcService> = match &session {
        Some(_) => service,
        None => Arc::new(crate::PlaintextLink(service)),
    };
    tokio::spawn(serve_connection(service, srv_out_tx, in_rx));
    let sealing = session.clone();
    tokio::spawn(async move {
        while let Some(text) = srv_out_rx.recv().await {
            let payloads = match &sealing {
                Some(session) => match lock(session).seal(text.as_bytes()) {
                    Ok(fragments) => fragments.into_iter().map(|f| (SECURE_KIND, f)).collect(),
                    Err(err) => {
                        tracing::error!(error = %err, "device-room: seal failed; closing conn");
                        break;
                    }
                },
                None => vec![(RPC_KIND, text.into_bytes())],
            };
            for (kind, payload) in payloads {
                let header = DeviceFrameHeader::new(RPC_KIND, kind).with_to(conn_id.clone());
                match encode_device_frame(&header, &payload) {
                    Ok(frame) => {
                        if host_out.send(frame).await.is_err() {
                            return; // relay socket gone
                        }
                    }
                    Err(err) => tracing::error!(error = %err, "device-room: frame encode failed"),
                }
            }
        }
    });
    VirtualConn {
        in_tx,
        session,
        client: None,
    }
}

/// One relay session: connect as host, serve RPC per client conn, until the socket drops.
async fn host_session(
    url: &str,
    service: &Arc<dyn RpcService>,
    on_nudge: &NudgeHandler,
    on_bots_nudge: Option<&NudgeHandler>,
    on_join: Option<&JoinHandler>,
    trust: &Arc<dyn PeerTrust>,
    device_id: &str,
) -> Result<(), HostSessionError> {
    let ws = cypher_net::dial::connect_ws(url)
        .await
        .map_err(|e| match &e {
            tokio_tungstenite::tungstenite::Error::Http(resp)
                if resp.status() == tokio_tungstenite::tungstenite::http::StatusCode::FORBIDDEN =>
            {
                HostSessionError::Forbidden(format!("device room forbidden (HTTP 403): {e}"))
            }
            _ => HostSessionError::Transport(format!("device room unreachable: {e}")),
        })?;
    tracing::info!("device-room: host connected");
    if let Some(on_join) = on_join {
        on_join();
    }
    let (mut sink, mut stream) = ws.split();
    // All writers (per-conn pumps) funnel through one outbound queue → one socket writer.
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(256);
    let host = Host {
        service: service.clone(),
        out_tx,
        on_nudge: on_nudge.clone(),
        on_bots_nudge: on_bots_nudge.cloned(),
        trust: trust.clone(),
        device_id: device_id.to_string(),
    };
    let mut conns: HashMap<String, VirtualConn> = HashMap::new();
    let mut ping = tokio::time::interval(PING_INTERVAL);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping.tick().await; // consume the immediate first tick
    let mut last_rx = tokio::time::Instant::now();

    loop {
        tokio::select! {
            frame = out_rx.recv() => match frame {
                Some(bytes) => {
                    if sink.send(WsMessage::Binary(bytes)).await.is_err() {
                        break;
                    }
                }
                None => break, // unreachable: we hold out_tx
            },
            message = stream.next() => match message {
                Some(Ok(WsMessage::Binary(bytes))) => {
                    last_rx = tokio::time::Instant::now();
                    host.handle_frame(&bytes, &mut conns).await;
                }
                Some(Ok(WsMessage::Close(frame))) => {
                    if let Some(frame) = frame {
                        tracing::info!(code = %frame.code, reason = %frame.reason,
                            "device-room: host socket closed by relay");
                    }
                    break;
                }
                Some(Err(_)) | None => break,
                // Text "pong" / control frames: proof of life for the lease.
                Some(Ok(_)) => last_rx = tokio::time::Instant::now(),
            },
            _ = ping.tick() => {
                if let Err(err) = sink.send(WsMessage::Text("ping".into())).await {
                    // The usual way a silently-reaped uplink surfaces: reads
                    // saw nothing, the keepalive write is what finds the body.
                    tracing::warn!(error = %err, "device-room: host keepalive failed; reconnecting");
                    break;
                }
            }
            _ = tokio::time::sleep_until(last_rx + SILENCE_LEASE) => {
                tracing::warn!("device-room: host socket silent past lease; reconnecting");
                break;
            }
        }
    }
    // Dropping the conns aborts every per-client dispatch loop (terminals etc. reaped).
    conns.clear();
    Ok(())
}

/// What a host session needs to answer client frames.
struct Host {
    service: Arc<dyn RpcService>,
    out_tx: mpsc::Sender<Vec<u8>>,
    on_nudge: NudgeHandler,
    on_bots_nudge: Option<NudgeHandler>,
    trust: Arc<dyn PeerTrust>,
    device_id: String,
}

impl Host {
    async fn send(&self, to: &str, kind: &str, payload: &[u8]) {
        let header = DeviceFrameHeader::new(kind, kind).with_to(to);
        match encode_device_frame(&header, payload) {
            Ok(frame) => {
                let _ = self.out_tx.send(frame).await;
            }
            Err(err) => tracing::error!(error = %err, "device-room: frame encode failed"),
        }
    }

    async fn refuse(&self, to: &str, reason: &str) {
        self.send(to, NOISE_KIND, &noise_payload(REFUSED, reason.as_bytes()))
            .await;
    }

    async fn handle_frame(&self, bytes: &[u8], conns: &mut HashMap<String, VirtualConn>) {
        let (header, payload) = match decode_device_frame(bytes) {
            Ok(frame) => frame,
            Err(err) => {
                tracing::warn!(error = %err, "device-room: malformed frame — skipping");
                return;
            }
        };
        if header.k == RELAY_KIND {
            // Relay control: a client went away (`client_closed` carries `from`; a bounced
            // `client_gone` carries `to`) — tear down that conn's RPC server.
            let code = relay_error_code(&payload).unwrap_or_default();
            if let Some(conn_id) = header.from.as_deref().or(header.to.as_deref()) {
                tracing::debug!(conn = %conn_id, %code, "device-room: client conn torn down");
                conns.remove(conn_id);
            }
            return;
        }
        if header.k == NUDGE_KIND {
            // Durable command nudge (§7): open the chat doc so drain fires.
            #[derive(Deserialize)]
            struct Nudge {
                #[serde(rename = "chatId")]
                chat_id: Option<String>,
            }
            match serde_json::from_slice::<Nudge>(&payload) {
                Ok(Nudge {
                    chat_id: Some(chat_id),
                }) => (self.on_nudge)(chat_id),
                _ => tracing::warn!("device-room: malformed nudge — ignoring"),
            }
            return;
        }
        if header.k == BOTS_NUDGE_KIND {
            // Bot network nudge: the bot's host pulls that room's inbox.
            #[derive(Deserialize)]
            struct BotsNudge {
                #[serde(rename = "botRoomId")]
                bot_room_id: Option<String>,
            }
            match (
                serde_json::from_slice::<BotsNudge>(&payload),
                &self.on_bots_nudge,
            ) {
                (
                    Ok(BotsNudge {
                        bot_room_id: Some(room),
                    }),
                    Some(handler),
                ) => handler(room),
                (Ok(_), None) => {}
                _ => tracing::warn!("device-room: malformed bots nudge — ignoring"),
            }
            return;
        }
        let Some(from) = header.from else {
            return;
        };
        match header.k.as_str() {
            NOISE_KIND => self.hello(&from, &payload, conns).await,
            SECURE_KIND => {
                let Some(conn) = conns.get(&from) else {
                    // A sealed frame for a session this host doesn't hold: the
                    // client opened it with a host session that has ended (this
                    // device re-joined the relay, or restarted) while the
                    // client's own socket stayed up. Dropping the frame would
                    // leave the client calling into a link that can never
                    // answer; the refusal makes it dial a fresh session.
                    tracing::info!(conn = %from, "device-room: sealed frame for a session this host doesn't hold; asking the client to reconnect");
                    self.refuse(&from, CHANNEL_FAILED).await;
                    return;
                };
                let Some(session) = &conn.session else { return };
                if self.trust.require_paired()
                    && !conn
                        .client
                        .as_ref()
                        .is_some_and(|(id, key)| self.trust.is_known_member(id, key))
                {
                    tracing::warn!(conn = %from, "device-room: closing a session whose device left the trust group");
                    conns.remove(&from);
                    self.refuse(&from, UNTRUSTED_DEVICE).await;
                    return;
                }
                if conn
                    .client
                    .as_ref()
                    .is_some_and(|(id, _)| self.trust.is_receive_only(id))
                {
                    tracing::warn!(conn = %from, "device-room: closing a session whose device became receive-only");
                    conns.remove(&from);
                    self.refuse(&from, RECEIVE_ONLY).await;
                    return;
                }
                let opened = lock(session).open(&payload);
                match opened {
                    Ok(Some(message)) => {
                        let text = String::from_utf8_lossy(&message).into_owned();
                        if conn.in_tx.send(text).await.is_err() {
                            tracing::warn!("device-room: virtual conn dispatch loop gone");
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(conn = %from, error = %err, "device-room: secure frame refused; closing conn");
                        conns.remove(&from);
                        self.refuse(&from, CHANNEL_FAILED).await;
                    }
                }
            }
            RPC_KIND => {
                if conns.get(&from).is_some_and(|conn| conn.session.is_some()) {
                    tracing::warn!(conn = %from, "device-room: dropping a plaintext frame on a secure conn");
                    return;
                }
                if !conns.contains_key(&from) {
                    self.trust.refresh().await;
                }
                if self.trust.require_paired() {
                    conns.remove(&from);
                    self.refuse_plaintext(&from, &payload).await;
                    return;
                }
                let conn = conns.entry(from.clone()).or_insert_with(|| {
                    make_virtual_conn(self.service.clone(), from, self.out_tx.clone(), None)
                });
                let text = String::from_utf8_lossy(&payload).into_owned();
                if conn.in_tx.send(text).await.is_err() {
                    tracing::warn!("device-room: virtual conn dispatch loop gone");
                }
            }
            _ => {} // future stream kinds (term, tunnel)
        }
    }

    /// The first handshake message: authenticate the client against the
    /// trust group and open a sealed connection.
    async fn hello(&self, from: &str, payload: &[u8], conns: &mut HashMap<String, VirtualConn>) {
        let Some((&HELLO, message)) = payload.split_first() else {
            return;
        };
        let Some(keys) = self.trust.local_keys() else {
            self.refuse(from, HANDSHAKE_FAILED).await;
            return;
        };
        let accepting = match Accepting::read(&keys, &self.device_id, message) {
            Ok(accepting) => accepting,
            Err(err) => {
                tracing::warn!(conn = %from, error = %err, "device-room: handshake refused");
                self.refuse(from, HANDSHAKE_FAILED).await;
                return;
            }
        };
        self.trust.refresh().await;
        let member = self
            .trust
            .is_member(&accepting.client_id, &accepting.client_key)
            .await;
        if !member {
            if self.trust.require_paired() {
                tracing::warn!(conn = %from, client = %accepting.client_id,
                    "device-room: refusing a device outside the trust group");
                self.refuse(from, UNTRUSTED_DEVICE).await;
                return;
            }
            tracing::info!(conn = %from, client = %accepting.client_id,
                "device-room: secure session from a device outside the trust group");
        }
        if member && self.trust.is_receive_only(&accepting.client_id) {
            tracing::warn!(conn = %from, client = %accepting.client_id,
                "device-room: refusing a receive-only device");
            self.refuse(from, RECEIVE_ONLY).await;
            return;
        }
        let client = accepting.client_id.clone();
        let client_key = accepting.client_key;
        match accepting.accept() {
            Ok((reply, session)) => {
                let session = Arc::new(std::sync::Mutex::new(session));
                let mut conn = make_virtual_conn(
                    self.service.clone(),
                    from.to_string(),
                    self.out_tx.clone(),
                    Some(session),
                );
                conn.client = Some((client.clone(), client_key));
                conns.insert(from.to_string(), conn);
                self.send(from, NOISE_KIND, &noise_payload(REPLY, &reply))
                    .await;
                tracing::info!(conn = %from, %client, member, "device-room: secure session open");
            }
            Err(err) => {
                tracing::warn!(conn = %from, error = %err, "device-room: handshake failed");
                self.refuse(from, HANDSHAKE_FAILED).await;
            }
        }
    }

    /// A plaintext client on a host that only accepts paired devices: answer
    /// each request with an error, so it fails fast instead of timing out.
    async fn refuse_plaintext(&self, from: &str, payload: &[u8]) {
        for line in String::from_utf8_lossy(payload).lines() {
            let Ok(frame) = serde_json::from_str::<ClientFrame>(line.trim()) else {
                continue;
            };
            if frame.method.is_none() {
                continue;
            }
            let reply = ServerFrame {
                id: frame.id,
                err: Some(PLAINTEXT_REFUSED.into()),
                ..Default::default()
            };
            if let Ok(text) = serde_json::to_string(&reply) {
                self.send(from, RPC_KIND, text.as_bytes()).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::{broadcast, watch};
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};

    use super::*;
    use crate::{RpcError, RpcReply, StaticToken};

    struct NoopService;

    #[async_trait]
    impl RpcService for NoopService {
        async fn handle(
            &self,
            method: &str,
            _params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            Err(RpcError::UnknownMethod(method.into()))
        }
    }

    struct SwitchableToken {
        value: Mutex<Option<String>>,
        changes: watch::Sender<u64>,
    }

    impl SwitchableToken {
        fn new(initial: Option<&str>) -> Arc<Self> {
            let (changes, _) = watch::channel(0);
            Arc::new(Self {
                value: Mutex::new(initial.map(str::to_string)),
                changes,
            })
        }

        fn replace(&self, token: &str) {
            *self.value.lock().unwrap() = Some(token.to_string());
            self.changes.send_modify(|v| *v = v.wrapping_add(1));
        }
    }

    #[async_trait]
    impl TokenSource for SwitchableToken {
        async fn token(&self) -> Option<String> {
            self.value.lock().unwrap().clone()
        }

        fn subscribe(&self) -> Option<watch::Receiver<u64>> {
            Some(self.changes.subscribe())
        }
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    /// Hold a scripted session open for `hold` on a paused clock without using
    /// `sleep(` (test sleep lint).
    async fn hold_for(hold: Duration) {
        if hold.is_zero() {
            return;
        }
        let deadline = tokio::time::Instant::now() + hold;
        let _ = tokio::time::timeout_at(deadline, std::future::pending::<()>()).await;
    }

    fn zero_jitter() -> Duration {
        Duration::ZERO
    }

    #[test]
    fn default_retry_cap_is_60s() {
        let cfg = HostRelayConfig::new(
            "http://127.0.0.1:1",
            "dev-a",
            Arc::new(StaticToken("tok".into())),
        );
        assert_eq!(cfg.retry, Duration::from_secs(60));
    }

    /// Rapid `Ok(())` closes (such as 4409 superseded loops) must NOT reset
    /// backoff: they double up to the 60s cap just like errors, and only a
    /// healthy session (`>= 30s`) resets backoff back to `HOST_REJOIN_MIN`.
    #[tokio::test(start_paused = true)]
    async fn rapid_ok_and_4409_closes_escalate_to_60s_and_healthy_session_resets() {
        let (_wake_tx, wake_rx) = broadcast::channel(4);
        let (_online_tx, online_rx) = broadcast::channel(4);
        let script = Arc::new(Mutex::new(VecDeque::from([
            // 9 rapid Ok(()) closes (< 30s): delays 500ms, 1s, 2s, 4s, 8s, 16s, 32s, 60s, 60s
            (Duration::ZERO, Ok(())),
            (Duration::ZERO, Ok(())),
            (Duration::ZERO, Ok(())),
            (Duration::ZERO, Ok(())),
            (Duration::ZERO, Ok(())),
            (Duration::ZERO, Ok(())),
            (Duration::ZERO, Ok(())),
            (Duration::ZERO, Ok(())),
            (Duration::ZERO, Ok(())),
            // 10th attempt: healthy session (>= 30s) ending in Ok(()) -> resets to 250ms
            (HOST_HEALTHY_SESSION, Ok(())),
            // 11th attempt: healthy session (>= 30s) ending in Transport error -> resets to 250ms
            (
                HOST_HEALTHY_SESSION,
                Err(HostSessionError::Transport("late drop".into())),
            ),
            // 12th attempt: park forever
            (Duration::from_secs(86_400), Ok(())),
        ])));
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_task = attempts.clone();
        let script_task = script.clone();

        let cfg = HostRelayConfig::new(
            "http://127.0.0.1:1",
            "dev-a",
            Arc::new(StaticToken("tok".into())),
        );
        let task = tokio::spawn(run_host_relay(
            cfg,
            wake_rx,
            online_rx,
            zero_jitter,
            move |_url| {
                let attempts = attempts_task.clone();
                let script = script_task.clone();
                async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    let (hold, outcome) = script
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or((Duration::from_secs(86_400), Ok(())));
                    hold_for(hold).await;
                    outcome
                }
            },
        ));

        settle().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        let expected_waits = [
            Duration::from_millis(500),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            Duration::from_secs(8),
            Duration::from_secs(16),
            Duration::from_secs(32),
            Duration::from_secs(60),
            Duration::from_secs(60),
        ];
        for (idx, wait) in expected_waits.into_iter().enumerate() {
            let expected_before = idx + 1;
            tokio::time::advance(wait - Duration::from_millis(1)).await;
            settle().await;
            assert_eq!(
                attempts.load(Ordering::SeqCst),
                expected_before,
                "must not fire before wait {wait:?} (step {idx})"
            );
            tokio::time::advance(Duration::from_millis(1)).await;
            settle().await;
            assert_eq!(
                attempts.load(Ordering::SeqCst),
                expected_before + 1,
                "must fire at wait {wait:?} (step {idx})"
            );
        }

        // Attempt 10 runs for HOST_HEALTHY_SESSION (30s) then ends Ok(()),
        // resetting delay to HOST_REJOIN_MIN (250ms).
        tokio::time::advance(HOST_HEALTHY_SESSION).await;
        settle().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 10);
        tokio::time::advance(HOST_REJOIN_MIN - Duration::from_millis(1)).await;
        settle().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 10);
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            11,
            "healthy Ok(()) session resets backoff to HOST_REJOIN_MIN"
        );

        // Attempt 11 runs for HOST_HEALTHY_SESSION (30s) then ends Err,
        // resetting delay to HOST_REJOIN_MIN (250ms) too.
        tokio::time::advance(HOST_HEALTHY_SESSION).await;
        settle().await;
        tokio::time::advance(HOST_REJOIN_MIN).await;
        settle().await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            12,
            "healthy Err session resets backoff to HOST_REJOIN_MIN"
        );

        task.abort();
    }

    /// Persistent HTTP 403 ownership refusal escalates up to the 300s cap and
    /// is not cut short by sibling `online` wakes, while `token_changed` still
    /// wakes immediately and resets backoff.
    #[tokio::test(start_paused = true)]
    async fn http_403_refusal_escalates_to_300s_cap_and_ignores_online_wakes() {
        let (_wake_tx, wake_rx) = broadcast::channel(4);
        let (online_tx, online_rx) = broadcast::channel(4);
        let token = SwitchableToken::new(Some("tok-1"));
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_task = attempts.clone();

        let cfg = HostRelayConfig::new("http://127.0.0.1:1", "dev-a", token.clone());
        let task = tokio::spawn(run_host_relay(
            cfg,
            wake_rx,
            online_rx,
            zero_jitter,
            move |_url| {
                let attempts = attempts_task.clone();
                async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    Err(HostSessionError::Forbidden("403 forbidden".into()))
                }
            },
        ));

        settle().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        let expected_waits = [
            Duration::from_millis(500),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            Duration::from_secs(8),
            Duration::from_secs(16),
            Duration::from_secs(32),
            Duration::from_secs(64),
            Duration::from_secs(128),
            Duration::from_secs(256),
            Duration::from_secs(300),
        ];
        for (idx, wait) in expected_waits.into_iter().enumerate() {
            tokio::time::advance(wait - Duration::from_millis(1)).await;
            settle().await;
            assert_eq!(attempts.load(Ordering::SeqCst), idx + 1);
            tokio::time::advance(Duration::from_millis(1)).await;
            settle().await;
            assert_eq!(attempts.load(Ordering::SeqCst), idx + 2);
        }

        // Now parked in a 300s wait: sibling `online` must NOT wake a 403 wait.
        tokio::time::advance(Duration::from_secs(10)).await;
        settle().await;
        let before_online = attempts.load(Ordering::SeqCst);
        let _ = online_tx.send(());
        settle().await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            before_online,
            "sibling online wake must not cut short HTTP 403 backoff"
        );

        // A token refresh wakes immediately and resets backoff to HOST_REJOIN_MIN,
        // so the next 403 waits 500ms rather than 300s.
        token.replace("tok-2");
        settle().await;
        assert_eq!(attempts.load(Ordering::SeqCst), before_online + 1);
        tokio::time::advance(Duration::from_millis(500)).await;
        settle().await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            before_online + 2,
            "token_changed resets delay to HOST_REJOIN_MIN"
        );

        task.abort();
    }

    /// `online.recv()` wakes immediately to retry WITHOUT resetting earned
    /// `delay`, whereas `wake.recv()` and `token_changed` both wake immediately
    /// AND reset `delay = HOST_REJOIN_MIN`.
    #[tokio::test(start_paused = true)]
    async fn online_preserves_earned_delay_while_wake_and_token_reset_it() {
        let (wake_tx, wake_rx) = broadcast::channel(4);
        let (online_tx, online_rx) = broadcast::channel(4);
        let token = SwitchableToken::new(Some("tok-1"));
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_task = attempts.clone();

        let cfg = HostRelayConfig::new("http://127.0.0.1:1", "dev-a", token.clone());
        let task = tokio::spawn(run_host_relay(
            cfg,
            wake_rx,
            online_rx,
            zero_jitter,
            move |_url| {
                let attempts = attempts_task.clone();
                async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    Err(HostSessionError::Transport("unreachable".into()))
                }
            },
        ));

        settle().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        // Walk 500ms -> 1s -> 2s -> now parked in a 4s wait (attempt 4 ran).
        for wait in [
            Duration::from_millis(500),
            Duration::from_secs(1),
            Duration::from_secs(2),
        ] {
            tokio::time::advance(wait).await;
            settle().await;
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 4);

        // `online` wakes immediately during the 4s wait, WITHOUT resetting delay.
        tokio::time::advance(Duration::from_millis(100)).await;
        settle().await;
        online_tx.send(()).unwrap();
        settle().await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            5,
            "online wakes immediately"
        );

        // Attempt 5 also failed -> delay doubled from earned 4s to 8s (NOT 500ms!).
        tokio::time::advance(Duration::from_secs(7)).await;
        settle().await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            5,
            "online must preserve earned delay so next failure waits 8s"
        );

        // Now `wake` fires during the 8s wait -> wakes immediately AND resets delay.
        wake_tx.send(()).unwrap();
        settle().await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            6,
            "wake retries immediately"
        );

        // Attempt 6 failed after reset -> next wait is 500ms (HOST_REJOIN_MIN * 2).
        tokio::time::advance(Duration::from_millis(499)).await;
        settle().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 6);
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            7,
            "wake reset earned delay back to HOST_REJOIN_MIN"
        );

        // Escalate again (1s, 2s -> parked at 4s), then fire `token_changed`.
        tokio::time::advance(Duration::from_secs(1)).await;
        settle().await;
        tokio::time::advance(Duration::from_secs(2)).await;
        settle().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 9);

        token.replace("tok-2");
        settle().await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            10,
            "token_changed wakes immediately"
        );
        tokio::time::advance(Duration::from_millis(500)).await;
        settle().await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            11,
            "token_changed reset earned delay back to HOST_REJOIN_MIN"
        );

        task.abort();
    }

    /// Real local TCP/WS server verifies `host_session` classifies an HTTP 403
    /// upgrade rejection as `HostSessionError::Forbidden` and a 4409 supersede
    /// close frame as `Ok(())`.
    #[tokio::test]
    async fn real_ws_server_classifies_http_403_as_forbidden_and_4409_close_as_ok() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            // Connection 1: respond with HTTP 403 Forbidden.
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = s1.read(&mut buf).await;
            s1.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            let _ = s1.shutdown().await;

            // Connection 2: accept WS upgrade and immediately send 4409 Close.
            let (s2, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(s2).await.unwrap();
            let _ = ws
                .send(WsMessage::Close(Some(CloseFrame {
                    code: CloseCode::Library(4409),
                    reason: "superseded".into(),
                })))
                .await;
            let _ = ws.close(None).await;
        });

        let url = format!("ws://{addr}/device/dev-a/ws?role=host&token=tok");
        let service: Arc<dyn RpcService> = Arc::new(NoopService);
        let on_nudge: NudgeHandler = Arc::new(|_| {});
        let trust: Arc<dyn PeerTrust> = Arc::new(NoTrust);

        let first = host_session(&url, &service, &on_nudge, None, None, &trust, "dev-a").await;
        assert!(
            matches!(first, Err(HostSessionError::Forbidden(_))),
            "expected HTTP 403 to map to HostSessionError::Forbidden, got {first:?}"
        );

        let second = host_session(&url, &service, &on_nudge, None, None, &trust, "dev-a").await;
        assert!(
            second.is_ok(),
            "expected 4409 WS close to return Ok(()), got {second:?}"
        );

        server.await.unwrap();
    }
}
