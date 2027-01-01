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
    TokenSource, WRITE_TIMEOUT, device_room_ws_url, token_changed,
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

/// Outbound queue capacity for virtual-connection RPC frames.
const OUT_CHANNEL_CAP: usize = 256;

/// Outbound queue capacity for host-generated control/refusal frames (`REPLY`,
/// `REFUSED`, `refuse_plaintext`). Separate from `OUT_CHANNEL_CAP` so heavy RPC
/// data traffic cannot block or starve handshakes and refusals.
const CTRL_CHANNEL_CAP: usize = 128;

#[derive(Clone, Copy)]
struct HostSessionTimeouts {
    ping_interval: Duration,
    silence_lease: Duration,
    write_timeout: Duration,
}

impl Default for HostSessionTimeouts {
    fn default() -> Self {
        Self {
            ping_interval: PING_INTERVAL,
            silence_lease: SILENCE_LEASE,
            write_timeout: WRITE_TIMEOUT,
        }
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
    host_session_with_timeouts(
        url,
        service,
        on_nudge,
        on_bots_nudge,
        on_join,
        trust,
        device_id,
        HostSessionTimeouts::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn host_session_with_timeouts(
    url: &str,
    service: &Arc<dyn RpcService>,
    on_nudge: &NudgeHandler,
    on_bots_nudge: Option<&NudgeHandler>,
    on_join: Option<&JoinHandler>,
    trust: &Arc<dyn PeerTrust>,
    device_id: &str,
    timeouts: HostSessionTimeouts,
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
    // Separate control and data outbound queues: per-conn RPC pumps funnel
    // through `out_tx`, while host-generated handshake/refusal frames use
    // `ctrl_tx` via non-blocking `try_send` and preempt bulk traffic in the
    // writer.
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<Vec<u8>>(CTRL_CHANNEL_CAP);
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(OUT_CHANNEL_CAP);
    let host = Host {
        service: service.clone(),
        ctrl_tx,
        out_tx,
        on_nudge: on_nudge.clone(),
        on_bots_nudge: on_bots_nudge.cloned(),
        trust: trust.clone(),
        device_id: device_id.to_string(),
    };
    drive_host_session(ws, host, ctrl_rx, out_rx, timeouts).await;
    Ok(())
}

async fn drive_host_session<S>(
    ws: tokio_tungstenite::WebSocketStream<S>,
    host: Host,
    mut ctrl_rx: mpsc::Receiver<Vec<u8>>,
    mut out_rx: mpsc::Receiver<Vec<u8>>,
    timeouts: HostSessionTimeouts,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut stream) = ws.split();
    let mut conns: HashMap<String, VirtualConn> = HashMap::new();

    // Writer and reader run as concurrent futures inside one `tokio::select!`:
    // - outbound backpressure on `sink.send` never blocks inbound reads or the
    //   silence lease, and each write is bounded by `timeouts.write_timeout`;
    // - exiting either half (or dropping `host_session` on sign-out) cancels
    //   the other immediately with zero spawned tasks leaked and clears `conns`.
    let writer = async move {
        let mut ping = tokio::time::interval(timeouts.ping_interval);
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ping.tick().await; // consume the immediate first tick
        loop {
            let (msg, kind) = tokio::select! {
                biased;
                _ = ping.tick() => (WsMessage::Text("ping".into()), "keepalive"),
                frame = ctrl_rx.recv() => match frame {
                    Some(bytes) => (WsMessage::Binary(bytes), "control frame"),
                    None => break,
                },
                frame = out_rx.recv() => match frame {
                    Some(bytes) => (WsMessage::Binary(bytes), "outbound frame"),
                    None => break,
                },
            };
            match tokio::time::timeout(timeouts.write_timeout, sink.send(msg)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::warn!(
                        error = %err,
                        kind,
                        "device-room: host write failed; reconnecting"
                    );
                    break;
                }
                Err(_) => {
                    tracing::warn!(
                        kind,
                        timeout_ms = timeouts.write_timeout.as_millis() as u64,
                        "device-room: host write timed out; reconnecting"
                    );
                    break;
                }
            }
        }
    };

    let reader = async {
        let mut last_rx = tokio::time::Instant::now();
        loop {
            let lease_deadline = last_rx + timeouts.silence_lease;
            let message = tokio::select! {
                message = stream.next() => message,
                _ = tokio::time::sleep_until(lease_deadline) => {
                    tracing::warn!("device-room: host socket silent past lease; reconnecting");
                    break;
                }
            };
            match message {
                Some(Ok(WsMessage::Binary(bytes))) => {
                    last_rx = tokio::time::Instant::now();
                    if !host.handle_frame(&bytes, &mut conns).await {
                        break;
                    }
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
            }
        }
    };

    tokio::select! {
        _ = writer => {}
        _ = reader => {}
    }

    // Dropping the conns aborts every per-client dispatch loop (terminals etc. reaped).
    conns.clear();
}

/// What a host session needs to answer client frames.
struct Host {
    service: Arc<dyn RpcService>,
    ctrl_tx: mpsc::Sender<Vec<u8>>,
    out_tx: mpsc::Sender<Vec<u8>>,
    on_nudge: NudgeHandler,
    on_bots_nudge: Option<NudgeHandler>,
    trust: Arc<dyn PeerTrust>,
    device_id: String,
}

impl Host {
    /// Queue a host-generated control/refusal frame without awaiting. Returns
    /// `false` when the control queue is full or closed so the session tears
    /// down and reconnects instead of deadlocking behind a stalled writer.
    fn send(&self, to: &str, kind: &str, payload: &[u8]) -> bool {
        let header = DeviceFrameHeader::new(kind, kind).with_to(to);
        let frame = match encode_device_frame(&header, payload) {
            Ok(frame) => frame,
            Err(err) => {
                tracing::error!(error = %err, "device-room: frame encode failed");
                return true;
            }
        };
        match self.ctrl_tx.try_send(frame) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!(
                    conn = %to,
                    kind,
                    "device-room: host control queue full; closing session to reconnect"
                );
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                tracing::warn!(
                    conn = %to,
                    kind,
                    "device-room: host control queue closed; closing session to reconnect"
                );
                false
            }
        }
    }

    fn refuse(&self, to: &str, reason: &str) -> bool {
        self.send(to, NOISE_KIND, &noise_payload(REFUSED, reason.as_bytes()))
    }

    /// Handle one inbound relay frame. Returns `false` if the session itself
    /// must terminate and reconnect (e.g., control channel overflow/closure).
    async fn handle_frame(&self, bytes: &[u8], conns: &mut HashMap<String, VirtualConn>) -> bool {
        let (header, payload) = match decode_device_frame(bytes) {
            Ok(frame) => frame,
            Err(err) => {
                tracing::warn!(error = %err, "device-room: malformed frame — skipping");
                return true;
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
            return true;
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
            return true;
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
            return true;
        }
        let Some(from) = header.from else {
            return true;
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
                    return self.refuse(&from, CHANNEL_FAILED);
                };
                let Some(session) = &conn.session else {
                    return true;
                };
                if self.trust.require_paired()
                    && !conn
                        .client
                        .as_ref()
                        .is_some_and(|(id, key)| self.trust.is_known_member(id, key))
                {
                    tracing::warn!(conn = %from, "device-room: closing a session whose device left the trust group");
                    conns.remove(&from);
                    return self.refuse(&from, UNTRUSTED_DEVICE);
                }
                if conn
                    .client
                    .as_ref()
                    .is_some_and(|(id, _)| self.trust.is_receive_only(id))
                {
                    tracing::warn!(conn = %from, "device-room: closing a session whose device became receive-only");
                    conns.remove(&from);
                    return self.refuse(&from, RECEIVE_ONLY);
                }
                let opened = lock(session).open(&payload);
                match opened {
                    Ok(Some(message)) => {
                        let text = String::from_utf8_lossy(&message).into_owned();
                        match conn.in_tx.try_send(text) {
                            Ok(()) => true,
                            Err(mpsc::error::TrySendError::Full(_)) => {
                                tracing::warn!(
                                    conn = %from,
                                    "device-room: client inbound queue full; closing congested conn"
                                );
                                conns.remove(&from);
                                self.refuse(&from, CHANNEL_FAILED)
                            }
                            Err(mpsc::error::TrySendError::Closed(_)) => {
                                tracing::warn!(
                                    conn = %from,
                                    "device-room: virtual conn dispatch loop gone; removing conn"
                                );
                                conns.remove(&from);
                                true
                            }
                        }
                    }
                    Ok(None) => true,
                    Err(err) => {
                        tracing::warn!(conn = %from, error = %err, "device-room: secure frame refused; closing conn");
                        conns.remove(&from);
                        self.refuse(&from, CHANNEL_FAILED)
                    }
                }
            }
            RPC_KIND => {
                if conns.get(&from).is_some_and(|conn| conn.session.is_some()) {
                    tracing::warn!(conn = %from, "device-room: dropping a plaintext frame on a secure conn");
                    return true;
                }
                if !conns.contains_key(&from) {
                    self.trust.refresh().await;
                }
                if self.trust.require_paired() {
                    conns.remove(&from);
                    return self.refuse_plaintext(&from, &payload);
                }
                let text = String::from_utf8_lossy(&payload).into_owned();
                let send_result = {
                    let conn = conns.entry(from.clone()).or_insert_with(|| {
                        make_virtual_conn(
                            self.service.clone(),
                            from.clone(),
                            self.out_tx.clone(),
                            None,
                        )
                    });
                    conn.in_tx.try_send(text)
                };
                match send_result {
                    Ok(()) => true,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        tracing::warn!(
                            conn = %from,
                            "device-room: plaintext client inbound queue full; closing congested conn"
                        );
                        conns.remove(&from);
                        self.refuse(&from, CHANNEL_FAILED)
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        tracing::warn!(
                            conn = %from,
                            "device-room: virtual conn dispatch loop gone; removing conn"
                        );
                        conns.remove(&from);
                        true
                    }
                }
            }
            _ => true, // future stream kinds (term, tunnel)
        }
    }

    /// The first handshake message: authenticate the client against the
    /// trust group and open a sealed connection.
    async fn hello(
        &self,
        from: &str,
        payload: &[u8],
        conns: &mut HashMap<String, VirtualConn>,
    ) -> bool {
        let Some((&HELLO, message)) = payload.split_first() else {
            return true;
        };
        let Some(keys) = self.trust.local_keys() else {
            return self.refuse(from, HANDSHAKE_FAILED);
        };
        let accepting = match Accepting::read(&keys, &self.device_id, message) {
            Ok(accepting) => accepting,
            Err(err) => {
                tracing::warn!(conn = %from, error = %err, "device-room: handshake refused");
                return self.refuse(from, HANDSHAKE_FAILED);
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
                return self.refuse(from, UNTRUSTED_DEVICE);
            }
            tracing::info!(conn = %from, client = %accepting.client_id,
                "device-room: secure session from a device outside the trust group");
        }
        if member && self.trust.is_receive_only(&accepting.client_id) {
            tracing::warn!(conn = %from, client = %accepting.client_id,
                "device-room: refusing a receive-only device");
            return self.refuse(from, RECEIVE_ONLY);
        }
        let client = accepting.client_id.clone();
        let client_key = accepting.client_key;
        match accepting.accept() {
            Ok((reply, session)) => {
                // Enqueue REPLY before spawning/inserting VirtualConn so a full
                // control channel leaves no half-initialized connection behind.
                if !self.send(from, NOISE_KIND, &noise_payload(REPLY, &reply)) {
                    return false;
                }
                let session = Arc::new(std::sync::Mutex::new(session));
                let mut conn = make_virtual_conn(
                    self.service.clone(),
                    from.to_string(),
                    self.out_tx.clone(),
                    Some(session),
                );
                conn.client = Some((client.clone(), client_key));
                conns.insert(from.to_string(), conn);
                tracing::info!(conn = %from, %client, member, "device-room: secure session open");
                true
            }
            Err(err) => {
                tracing::warn!(conn = %from, error = %err, "device-room: handshake failed");
                self.refuse(from, HANDSHAKE_FAILED)
            }
        }
    }

    /// A plaintext client on a host that only accepts paired devices: answer
    /// each request with an error, so it fails fast instead of timing out.
    fn refuse_plaintext(&self, from: &str, payload: &[u8]) -> bool {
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
            if let Ok(text) = serde_json::to_string(&reply)
                && !self.send(from, RPC_KIND, text.as_bytes())
            {
                return false;
            }
        }
        true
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

    /// RPC service that supports a large streaming flood (`BigFlood`) and a
    /// fast unary `Echo` for backpressure/reconnection regression tests.
    struct FloodAndEchoService;

    #[async_trait]
    impl RpcService for FloodAndEchoService {
        async fn handle(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            match method {
                "BigFlood" => {
                    let count =
                        params.get("count").and_then(|v| v.as_u64()).unwrap_or(2000) as usize;
                    let chunk = "x".repeat(64 * 1024);
                    let stream = futures::stream::iter(
                        (0..count).map(move |i| serde_json::json!({ "seq": i, "pad": chunk })),
                    )
                    .boxed();
                    Ok(RpcReply::Stream(stream))
                }
                "Echo" => Ok(RpcReply::Value(params)),
                _ => Err(RpcError::UnknownMethod(method.into())),
            }
        }
    }

    struct StaticHostTrust {
        keys: Arc<cypher_trust::DeviceKeys>,
        member: (String, [u8; 32]),
    }

    #[async_trait]
    impl PeerTrust for StaticHostTrust {
        fn local_keys(&self) -> Option<Arc<cypher_trust::DeviceKeys>> {
            Some(self.keys.clone())
        }

        fn peer_key(&self, device_id: &str) -> Option<[u8; 32]> {
            (device_id == self.member.0).then_some(self.member.1)
        }

        async fn is_member(&self, device_id: &str, key: &[u8; 32]) -> bool {
            self.is_known_member(device_id, key)
        }

        fn require_paired(&self) -> bool {
            false
        }

        fn is_known_member(&self, device_id: &str, key: &[u8; 32]) -> bool {
            device_id == self.member.0 && key == &self.member.1
        }
    }

    fn client_rpc_frame(from: &str, id: u64, method: &str, params: serde_json::Value) -> Vec<u8> {
        let mut header = DeviceFrameHeader::new(RPC_KIND, RPC_KIND);
        header.from = Some(from.to_string());
        let body = serde_json::to_string(&ClientFrame {
            id,
            method: Some(method.to_string()),
            params,
            cancel: false,
        })
        .unwrap();
        encode_device_frame(&header, body.as_bytes()).unwrap()
    }

    fn unknown_secure_frame(from: &str) -> Vec<u8> {
        let mut header = DeviceFrameHeader::new(RPC_KIND, SECURE_KIND);
        header.from = Some(from.to_string());
        encode_device_frame(&header, b"stale-ciphertext").unwrap()
    }

    fn invalid_hello_frame(from: &str) -> Vec<u8> {
        let mut header = DeviceFrameHeader::new(NOISE_KIND, NOISE_KIND);
        header.from = Some(from.to_string());
        encode_device_frame(&header, &noise_payload(HELLO, b"bad-handshake")).unwrap()
    }

    async fn wait_for_full<T>(tx: &mpsc::Sender<T>) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while tx.capacity() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("channel should saturate under backpressure");
    }

    /// Issue #161 regression: when a stalled relay stops reading and a
    /// VirtualConn fills `out_tx` (all 256 slots), injecting `SECURE_KIND` (unknown
    /// conn) and `HELLO` frames (triggering `Host::refuse` / `Host::send`) must
    /// NOT deadlock `host_session`. When the server later closes, the session
    /// exits promptly and a subsequent session reconnects and serves RPC normally.
    #[tokio::test]
    async fn issue_161_backpressure_with_inbound_control_frames_does_not_deadlock_and_reconnects() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (out_full_tx, out_full_rx) = tokio::sync::oneshot::channel::<()>();
        let (ctrl_processed_tx, ctrl_processed_rx) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            // Connection 1: stop reading from the WS stream so TCP send buffer
            // and `out_tx` saturate completely.
            let (s1, _) = listener.accept().await.unwrap();
            let ws1 = tokio_tungstenite::accept_async(s1).await.unwrap();
            let (mut server_sink1, _server_stream1_unread) = ws1.split();
            server_sink1
                .send(WsMessage::Binary(client_rpc_frame(
                    "flood-client",
                    1,
                    "BigFlood",
                    serde_json::json!({}),
                )))
                .await
                .unwrap();

            // Wait until the host's `out_tx` is provably 256/256 full.
            out_full_rx.await.unwrap();

            // Inject inbound frames that invoke `Host::refuse` / `Host::hello` -> `Host::send`.
            server_sink1
                .send(WsMessage::Binary(unknown_secure_frame("stale-client")))
                .await
                .unwrap();
            server_sink1
                .send(WsMessage::Binary(invalid_hello_frame("new-client")))
                .await
                .unwrap();

            // Wait until the host's reader processed both control frames without blocking.
            ctrl_processed_rx.await.unwrap();

            // Close the stalled socket; reader must observe Close and exit immediately.
            let _ = server_sink1.send(WsMessage::Close(None)).await;
            drop((server_sink1, _server_stream1_unread));

            // Connection 2: verify a fresh host session reconnects and serves Echo RPC.
            let (s2, _) = listener.accept().await.unwrap();
            let mut ws2 = tokio_tungstenite::accept_async(s2).await.unwrap();
            ws2.send(WsMessage::Binary(client_rpc_frame(
                "good-client",
                7,
                "Echo",
                serde_json::json!({ "recovered": true }),
            )))
            .await
            .unwrap();
            let reply = tokio::time::timeout(Duration::from_secs(3), async {
                while let Some(msg) = ws2.next().await {
                    if let Ok(WsMessage::Binary(bytes)) = msg {
                        let (hdr, payload) = decode_device_frame(&bytes).unwrap();
                        if hdr.to.as_deref() == Some("good-client") && hdr.k == RPC_KIND {
                            return serde_json::from_slice::<ServerFrame>(&payload).unwrap();
                        }
                    }
                }
                panic!("host closed before answering Echo");
            })
            .await
            .expect("reconnected host should answer Echo promptly");
            assert_eq!(reply.id, 7);
            assert_eq!(reply.ok, Some(serde_json::json!({ "recovered": true })));
            let _ = ws2.close(None).await;
        });

        let url = format!("ws://{addr}/device/dev-a/ws?role=host&token=tok");
        let service: Arc<dyn RpcService> = Arc::new(FloodAndEchoService);
        let on_nudge: NudgeHandler = Arc::new(|_| {});
        let trust: Arc<dyn PeerTrust> = Arc::new(NoTrust);

        // Session 1 via `drive_host_session` so we can observe `out_tx` and `ctrl_tx` capacity.
        let ws1 = cypher_net::dial::connect_ws(&url).await.unwrap();
        let (ctrl_tx, ctrl_rx) = mpsc::channel::<Vec<u8>>(CTRL_CHANNEL_CAP);
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(OUT_CHANNEL_CAP);
        let ctrl_probe = ctrl_tx.clone();
        let out_probe = out_tx.clone();
        let host = Host {
            service: service.clone(),
            ctrl_tx,
            out_tx,
            on_nudge: on_nudge.clone(),
            on_bots_nudge: None,
            trust: trust.clone(),
            device_id: "dev-a".to_string(),
        };
        let session1 = tokio::spawn(drive_host_session(
            ws1,
            host,
            ctrl_rx,
            out_rx,
            HostSessionTimeouts {
                ping_interval: Duration::from_secs(30),
                silence_lease: Duration::from_secs(30),
                write_timeout: Duration::from_secs(30),
            },
        ));

        wait_for_full(&out_probe).await;
        out_full_tx.send(()).unwrap();

        tokio::time::timeout(Duration::from_secs(3), async {
            while ctrl_probe.capacity() > CTRL_CHANNEL_CAP - 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("reader must queue both control frames despite full out_tx");
        ctrl_processed_tx.send(()).unwrap();

        tokio::time::timeout(Duration::from_secs(3), session1)
            .await
            .expect("host_session must exit promptly on Close instead of deadlocking")
            .unwrap();

        // Session 2: reconnect via `host_session_with_timeouts`.
        tokio::time::timeout(
            Duration::from_secs(3),
            host_session_with_timeouts(
                &url,
                &service,
                &on_nudge,
                None,
                None,
                &trust,
                "dev-a",
                HostSessionTimeouts::default(),
            ),
        )
        .await
        .expect("reconnected host_session should finish cleanly")
        .unwrap();

        server.await.unwrap();
    }

    /// Overflowing `ctrl_tx` while the writer is stalled behind TCP backpressure
    /// tears down the session immediately (instead of deadlocking or waiting for
    /// long write/silence timeouts).
    #[tokio::test]
    async fn ctrl_channel_overflow_under_stalled_writer_exits_session_immediately() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (out_full_tx, out_full_rx) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(s).await.unwrap();
            let (mut server_sink, _server_stream_unread) = ws.split();
            server_sink
                .send(WsMessage::Binary(client_rpc_frame(
                    "flood-client",
                    1,
                    "BigFlood",
                    serde_json::json!({}),
                )))
                .await
                .unwrap();
            out_full_rx.await.unwrap();
            for i in 0..=CTRL_CHANNEL_CAP {
                let frame = unknown_secure_frame(&format!("stale-{i}"));
                if server_sink.send(WsMessage::Binary(frame)).await.is_err() {
                    break;
                }
            }
            // Hold the socket open so only `ctrl_tx` overflow can exit the host.
            hold_for(Duration::from_secs(10)).await;
        });

        let url = format!("ws://{addr}/device/dev-a/ws?role=host&token=tok");
        let ws = cypher_net::dial::connect_ws(&url).await.unwrap();
        let (ctrl_tx, ctrl_rx) = mpsc::channel::<Vec<u8>>(CTRL_CHANNEL_CAP);
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(OUT_CHANNEL_CAP);
        let out_probe = out_tx.clone();
        let host = Host {
            service: Arc::new(FloodAndEchoService),
            ctrl_tx,
            out_tx,
            on_nudge: Arc::new(|_| {}),
            on_bots_nudge: None,
            trust: Arc::new(NoTrust),
            device_id: "dev-a".to_string(),
        };
        let session = tokio::spawn(drive_host_session(
            ws,
            host,
            ctrl_rx,
            out_rx,
            HostSessionTimeouts {
                ping_interval: Duration::from_secs(60),
                silence_lease: Duration::from_secs(60),
                write_timeout: Duration::from_secs(60),
            },
        ));

        wait_for_full(&out_probe).await;
        out_full_tx.send(()).unwrap();

        tokio::time::timeout(Duration::from_secs(3), session)
            .await
            .expect("ctrl_tx overflow must tear down session immediately")
            .unwrap();
        server.abort();
    }

    /// If `ctrl_tx` is full when `Host::hello` tries to enqueue `REPLY`, `hello`
    /// must return `false` without leaving a half-initialized `VirtualConn` in `conns`.
    #[tokio::test]
    async fn hello_leaves_no_virtual_conn_when_ctrl_queue_is_full() {
        let host_keys = Arc::new(cypher_trust::DeviceKeys::generate("dev-host"));
        let client_keys = cypher_trust::DeviceKeys::generate("dev-client");
        let trust: Arc<dyn PeerTrust> = Arc::new(StaticHostTrust {
            keys: host_keys.clone(),
            member: ("dev-client".to_string(), client_keys.dh_public()),
        });
        let (_initiator, first) =
            cypher_trust::noise::Initiator::start(&client_keys, "dev-host", &host_keys.dh_public())
                .unwrap();
        let hello_payload = noise_payload(HELLO, &first);

        let (ctrl_tx, _ctrl_rx) = mpsc::channel::<Vec<u8>>(1);
        ctrl_tx.try_send(vec![0u8; 4]).unwrap(); // fill ctrl_tx completely
        let (out_tx, _out_rx) = mpsc::channel::<Vec<u8>>(4);
        let host = Host {
            service: Arc::new(NoopService),
            ctrl_tx,
            out_tx,
            on_nudge: Arc::new(|_| {}),
            on_bots_nudge: None,
            trust,
            device_id: "dev-host".to_string(),
        };
        let mut conns = HashMap::new();
        let keep_alive = host.hello("conn-1", &hello_payload, &mut conns).await;
        assert!(!keep_alive, "full ctrl_tx must signal session teardown");
        assert!(
            conns.is_empty(),
            "failed REPLY enqueue must not leave a half-initialized VirtualConn"
        );
    }

    /// A stalled uplink write (peer stops reading and never closes) exits
    /// `host_session` within `write_timeout`, far earlier than `silence_lease`.
    #[tokio::test]
    async fn host_session_exits_within_write_timeout_when_uplink_stalls() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(s).await.unwrap();
            let (mut server_sink, _server_stream_unread) = ws.split();
            server_sink
                .send(WsMessage::Binary(client_rpc_frame(
                    "flood-client",
                    1,
                    "BigFlood",
                    serde_json::json!({}),
                )))
                .await
                .unwrap();
            hold_for(Duration::from_secs(30)).await;
        });

        let url = format!("ws://{addr}/device/dev-a/ws?role=host&token=tok");
        let service: Arc<dyn RpcService> = Arc::new(FloodAndEchoService);
        let on_nudge: NudgeHandler = Arc::new(|_| {});
        let trust: Arc<dyn PeerTrust> = Arc::new(NoTrust);

        let result = tokio::time::timeout(
            Duration::from_secs(3),
            host_session_with_timeouts(
                &url,
                &service,
                &on_nudge,
                None,
                None,
                &trust,
                "dev-a",
                HostSessionTimeouts {
                    ping_interval: Duration::from_secs(30),
                    silence_lease: Duration::from_secs(30),
                    write_timeout: Duration::from_millis(150),
                },
            ),
        )
        .await
        .expect("host_session must exit on write_timeout well before 30s silence_lease");
        assert!(result.is_ok(), "expected Ok(()), got {result:?}");
        server.abort();
    }

    /// Even while outbound writes are completely backed up, a silent peer with
    /// no pongs triggers `SILENCE_LEASE` independently in the reader.
    #[tokio::test]
    async fn host_session_exits_on_silence_lease_under_outbound_backpressure() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(s).await.unwrap();
            let (mut server_sink, _server_stream_unread) = ws.split();
            server_sink
                .send(WsMessage::Binary(client_rpc_frame(
                    "flood-client",
                    1,
                    "BigFlood",
                    serde_json::json!({}),
                )))
                .await
                .unwrap();
            hold_for(Duration::from_secs(30)).await;
        });

        let url = format!("ws://{addr}/device/dev-a/ws?role=host&token=tok");
        let service: Arc<dyn RpcService> = Arc::new(FloodAndEchoService);
        let on_nudge: NudgeHandler = Arc::new(|_| {});
        let trust: Arc<dyn PeerTrust> = Arc::new(NoTrust);

        let result = tokio::time::timeout(
            Duration::from_secs(3),
            host_session_with_timeouts(
                &url,
                &service,
                &on_nudge,
                None,
                None,
                &trust,
                "dev-a",
                HostSessionTimeouts {
                    ping_interval: Duration::from_secs(30),
                    silence_lease: Duration::from_millis(150),
                    write_timeout: Duration::from_secs(30),
                },
            ),
        )
        .await
        .expect("reader silence_lease must fire even while writer is blocked on sink.send");
        assert!(result.is_ok(), "expected Ok(()), got {result:?}");
        server.abort();
    }

    /// Under a full `out_tx` (256 bulk frames), `biased;` writer priority
    /// delivers both `ctrl_rx` frames and `"ping"` keepalives ahead of queued
    /// bulk data frames.
    #[tokio::test]
    async fn writer_prioritizes_ping_and_ctrl_over_saturated_out_queue() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();

            // First frame must be the control frame, preempting all 256 queued bulk frames.
            let first = tokio::time::timeout(Duration::from_secs(3), ws.next())
                .await
                .expect("first frame should arrive")
                .unwrap()
                .unwrap();
            let WsMessage::Binary(first_bytes) = first else {
                panic!("expected binary control frame first, got {first:?}");
            };
            let (hdr, _) = decode_device_frame(&first_bytes).unwrap();
            assert_eq!(hdr.k, NOISE_KIND, "ctrl frame must preempt full out_tx");
            assert_eq!(hdr.to.as_deref(), Some("priority-client"));

            // Pause briefly so the 10ms ping timer becomes ready while bulk frames remain queued.
            hold_for(Duration::from_millis(40)).await;

            // Keep reading until we see a text "ping"; it must arrive before all 256 bulk frames.
            let mut bulk_before_ping = 0usize;
            let saw_ping = tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(msg) = ws.next().await {
                    match msg.unwrap() {
                        WsMessage::Text(text) if text == "ping" => return true,
                        WsMessage::Binary(_) => bulk_before_ping += 1,
                        _ => {}
                    }
                }
                false
            })
            .await
            .expect("ping should arrive promptly");
            assert!(saw_ping, "expected text ping keepalive");
            assert!(
                bulk_before_ping < OUT_CHANNEL_CAP,
                "ping must preempt remaining queued bulk frames, saw {bulk_before_ping} of {OUT_CHANNEL_CAP}"
            );
            let _ = ws.close(None).await;
        });

        let url = format!("ws://{addr}/device/dev-a/ws?role=host&token=tok");
        let ws = cypher_net::dial::connect_ws(&url).await.unwrap();
        let (ctrl_tx, ctrl_rx) = mpsc::channel::<Vec<u8>>(CTRL_CHANNEL_CAP);
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(OUT_CHANNEL_CAP);

        // Pre-fill all 256 slots of `out_tx` with 128 KiB frames (32 MiB total) so
        // even large Linux loopback TCP buffers cannot swallow them all at once,
        // then enqueue one control frame.
        let bulk_payload = vec![b'b'; 128 * 1024];
        for i in 0..OUT_CHANNEL_CAP {
            let hdr = DeviceFrameHeader::new(RPC_KIND, RPC_KIND).with_to(format!("bulk-{i}"));
            let frame = encode_device_frame(&hdr, &bulk_payload).unwrap();
            out_tx.try_send(frame).unwrap();
        }
        let ctrl_hdr = DeviceFrameHeader::new(NOISE_KIND, NOISE_KIND).with_to("priority-client");
        let ctrl_frame = encode_device_frame(
            &ctrl_hdr,
            &noise_payload(REFUSED, CHANNEL_FAILED.as_bytes()),
        )
        .unwrap();
        ctrl_tx.try_send(ctrl_frame).unwrap();

        let host = Host {
            service: Arc::new(NoopService),
            ctrl_tx,
            out_tx,
            on_nudge: Arc::new(|_| {}),
            on_bots_nudge: None,
            trust: Arc::new(NoTrust),
            device_id: "dev-a".to_string(),
        };
        tokio::time::timeout(
            Duration::from_secs(5),
            drive_host_session(
                ws,
                host,
                ctrl_rx,
                out_rx,
                HostSessionTimeouts {
                    ping_interval: Duration::from_millis(10),
                    silence_lease: Duration::from_secs(10),
                    write_timeout: Duration::from_secs(10),
                },
            ),
        )
        .await
        .expect("session should exit after server closes");
        server.await.unwrap();
    }

    /// Flooding one client's inbound queue (`conn.in_tx`, cap 256) evicts only
    /// that congested client with a `CHANNEL_FAILED` refusal while keeping the
    /// host session and all other healthy clients operational (both plaintext
    /// `RPC_KIND` and sealed `SECURE_KIND`).
    #[tokio::test]
    async fn inbound_flood_from_one_client_evicts_only_that_client() {
        let host_keys = Arc::new(cypher_trust::DeviceKeys::generate("dev-host"));
        let client_keys = cypher_trust::DeviceKeys::generate("dev-client");
        let trust: Arc<dyn PeerTrust> = Arc::new(StaticHostTrust {
            keys: host_keys.clone(),
            member: ("dev-client".to_string(), client_keys.dh_public()),
        });
        let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<Vec<u8>>(CTRL_CHANNEL_CAP);
        let (out_tx, _out_rx) = mpsc::channel::<Vec<u8>>(OUT_CHANNEL_CAP);
        let host = Host {
            service: Arc::new(NoopService),
            ctrl_tx,
            out_tx,
            on_nudge: Arc::new(|_| {}),
            on_bots_nudge: None,
            trust,
            device_id: "dev-host".to_string(),
        };

        // Plaintext flood client with a stalled dispatch loop (in_rx never polled)
        // alongside a healthy client whose in_rx is actively read.
        let (flood_in_tx, _flood_in_rx_stalled) = mpsc::channel::<String>(256);
        let (good_in_tx, mut good_in_rx) = mpsc::channel::<String>(256);
        let mut conns = HashMap::new();
        conns.insert(
            "flood-plain".to_string(),
            VirtualConn {
                in_tx: flood_in_tx,
                session: None,
                client: None,
            },
        );
        conns.insert(
            "good-client".to_string(),
            VirtualConn {
                in_tx: good_in_tx,
                session: None,
                client: None,
            },
        );

        let flood_frame = client_rpc_frame("flood-plain", 1, "Echo", serde_json::json!({}));
        for _ in 0..256 {
            assert!(host.handle_frame(&flood_frame, &mut conns).await);
        }
        assert!(conns.contains_key("flood-plain"));
        // 257th frame hits `TrySendError::Full`: evict only `flood-plain`, keep session alive.
        assert!(host.handle_frame(&flood_frame, &mut conns).await);
        assert!(!conns.contains_key("flood-plain"));
        assert!(conns.contains_key("good-client"));

        let refusal = ctrl_rx
            .try_recv()
            .expect("evicted client should receive CHANNEL_FAILED refusal");
        let (hdr, payload) = decode_device_frame(&refusal).unwrap();
        assert_eq!(hdr.to.as_deref(), Some("flood-plain"));
        assert_eq!(hdr.k, NOISE_KIND);
        assert_eq!(payload, noise_payload(REFUSED, CHANNEL_FAILED.as_bytes()));

        // Healthy client still receives frames normally.
        let good_frame = client_rpc_frame("good-client", 2, "Echo", serde_json::json!({"ok": 1}));
        assert!(host.handle_frame(&good_frame, &mut conns).await);
        let delivered = good_in_rx.try_recv().expect("healthy client still works");
        assert!(delivered.contains("\"id\":2"));

        // Also verify sealed (`SECURE_KIND`) inbound queue overflow evicts only the flooded conn.
        let (initiator, first) =
            cypher_trust::noise::Initiator::start(&client_keys, "dev-host", &host_keys.dh_public())
                .unwrap();
        let accepting = Accepting::read(&host_keys, "dev-host", &first).unwrap();
        let (reply, host_session) = accepting.accept().unwrap();
        let mut client_session = initiator.finish(&reply).unwrap();

        let (sec_in_tx, _sec_in_rx_stalled) = mpsc::channel::<String>(256);
        conns.insert(
            "flood-secure".to_string(),
            VirtualConn {
                in_tx: sec_in_tx,
                session: Some(Arc::new(std::sync::Mutex::new(host_session))),
                client: Some(("dev-client".to_string(), client_keys.dh_public())),
            },
        );
        for i in 0..257 {
            let ct = client_session
                .seal(format!(r#"{{"id":{i},"method":"Echo"}}"#).as_bytes())
                .unwrap();
            let mut hdr = DeviceFrameHeader::new(RPC_KIND, SECURE_KIND);
            hdr.from = Some("flood-secure".to_string());
            let frame = encode_device_frame(&hdr, &ct[0]).unwrap();
            assert!(host.handle_frame(&frame, &mut conns).await);
        }
        assert!(!conns.contains_key("flood-secure"));
        assert!(conns.contains_key("good-client"));
        let sec_refusal = ctrl_rx
            .try_recv()
            .expect("evicted secure client should receive CHANNEL_FAILED refusal");
        let (hdr, payload) = decode_device_frame(&sec_refusal).unwrap();
        assert_eq!(hdr.to.as_deref(), Some("flood-secure"));
        assert_eq!(payload, noise_payload(REFUSED, CHANNEL_FAILED.as_bytes()));
    }
}
