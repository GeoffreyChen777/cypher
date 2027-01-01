//! The connection actor: dial, hello/state handshake, push/ack, presence,
//! probe liveness and reconnect, plus the HTTPS fallback sync.

use super::frames::{CAPS, ClientFrame, ServerFrame};
use super::*;

pub(super) struct Actor {
    pub(super) doc: Arc<Mutex<RegistryDoc>>,
    pub(super) device_id: String,
    pub(super) connector: Arc<dyn TextConnector>,
    pub(super) tuning: RegistryTuning,
    pub(super) events: broadcast::Sender<RegistryEvent>,
    pub(super) presence_mode_tx: watch::Sender<PresenceMode>,
    pub(super) shutdown: watch::Receiver<bool>,
    pub(super) nudge_rx: mpsc::Receiver<()>,
    pub(super) probe_rx: mpsc::Receiver<()>,
    pub(super) redial_rx: mpsc::Receiver<()>,
    pub(super) presence_rx: mpsc::Receiver<(i64, Option<serde_json::Value>)>,
    pub(super) notify_rx: mpsc::Receiver<NotifyRequest>,
    pub(super) notify_waiters: HashMap<String, oneshot::Sender<NotifyReply>>,
    pub(super) presence: Arc<Mutex<PresenceState>>,
    pub(super) stats: Arc<Stats>,
    pub(super) transport: Option<Arc<dyn RegistryTransport>>,
    pub(super) sync_busy: Arc<std::sync::atomic::AtomicBool>,
    pub(super) sync_again: Arc<std::sync::atomic::AtomicBool>,
    pub(super) sync_tx: mpsc::Sender<()>,
    pub(super) sync_rx: mpsc::Receiver<()>,
    /// C1: the HTTPS pull beside a dial waits until the dial has had
    /// [`crate::hedge::HEDGE_DELAY`] to join.
    pub(super) hedge: crate::hedge::Hedge,
    /// The last session ended on its probe deadline: the socket stayed open
    /// but stopped answering. The reconnect then pulls at once.
    pub(super) stalled: bool,
    /// Optional private wake channel for isolated tests; production subscribes
    /// to `cypher_net::wake::subscribe()`.
    pub(super) wake: Option<broadcast::Receiver<()>>,
}

/// Drain every buffered or lagged notification from a broadcast receiver so
/// only events published AFTER this point fire.
fn drain_broadcast(rx: &mut broadcast::Receiver<()>) {
    while matches!(
        rx.try_recv(),
        Ok(()) | Err(broadcast::error::TryRecvError::Lagged(_))
    ) {}
}

enum SessionEnd {
    /// Transport died / probe deadline / requested redial: back off, redial.
    Reconnect,
    /// System suspend/resume while in steady state: reconnect on fresh backoff
    /// with hedged catch-up (`stalled = false`), avoiding an unhedged HTTP pull
    /// alongside the post-wake WebSocket dial.
    WakeReconnect,
    /// Shutdown requested: stop the actor.
    Stop,
}

/// How a backoff wait ended.
enum Waited {
    Elapsed,
    /// System wake: redial NOW on fresh backoff.
    Woke,
    /// A sibling socket dialed: the network may be back, so redial now, but
    /// on the backoff this client has earned (as the chat2 client does) — a
    /// sibling that flaps must not pace this room's dials.
    Online,
    Shutdown,
}

impl Actor {
    pub(super) async fn run(mut self, ready: oneshot::Sender<Result<(), SyncError>>) {
        let mut ready = Some(ready);
        let mut backoff = BACKOFF_BASE;
        if self.transport.is_some() {
            if let Some(ready) = ready.take() {
                let _ = ready.send(Ok(()));
            }
            if self.cold() {
                // Nothing local to show: the pull beside the dial is the
                // fastest first row, and a never-synced room is rare.
                self.hedged_sync();
            } else {
                self.pull_or_hedge();
            }
        }
        // Suspend/resume and sibling-dial successes are EVENTS that end a
        // backoff wait immediately (`cypher_net::wake`) — without them a recovered
        // network still waited out the full accumulated delay.
        let mut wake = self.wake.take().unwrap_or_else(cypher_net::wake::subscribe);
        let mut online = cypher_net::wake::subscribe_online();
        let mut last_online_wake: Option<tokio::time::Instant> = None;
        loop {
            if *self.shutdown.borrow() {
                return;
            }
            let dial = self.connector.connect();
            tokio::pin!(dial);
            let deadline = tokio::time::sleep(CONNECT_TIMEOUT);
            tokio::pin!(deadline);
            self.hedge.dial();
            let dial = loop {
                let hedge_at = self.hedge.due_at();
                tokio::select! {
                    result = &mut dial => break Some(result),
                    _ = self.nudge_rx.recv() => self.hedged_sync(),
                    _ = self.sync_rx.recv() => self.hedged_sync(),
                    Some(req) = self.notify_rx.recv() => {
                        let _ = req.reply.send(Err(SyncError::Closed));
                    }
                    _ = crate::hedge::until(hedge_at) => self.hedged_sync(),
                    _ = &mut deadline => break None,
                    _ = self.shutdown.changed() => {
                        if *self.shutdown.borrow() {
                            return;
                        }
                    }
                }
            };
            let pipe = match dial {
                Some(Ok(pipe)) => pipe,
                Some(Err(err)) => {
                    if let Some(ready) = ready.take() {
                        let _ = ready.send(Err(err));
                        return; // first join failed: caller owns the retry
                    }
                    tracing::warn!(error = %err, "registry dial failed; backing off");
                    self.hedged_sync();
                    match self
                        .wait_backoff(&mut wake, &mut online, backoff, true, &mut last_online_wake)
                        .await
                    {
                        Waited::Shutdown => return,
                        Waited::Woke => {
                            backoff = BACKOFF_BASE;
                            last_online_wake = None;
                        }
                        Waited::Online | Waited::Elapsed => {
                            backoff = (backoff * 2).min(BACKOFF_CAP)
                        }
                    }
                    continue;
                }
                None => {
                    if let Some(ready) = ready.take() {
                        let _ = ready.send(Err(SyncError::WebSocket("connect timeout".into())));
                        return;
                    }
                    tracing::warn!("registry dial timed out; backing off");
                    self.hedged_sync();
                    match self
                        .wait_backoff(&mut wake, &mut online, backoff, true, &mut last_online_wake)
                        .await
                    {
                        Waited::Shutdown => return,
                        Waited::Woke => {
                            backoff = BACKOFF_BASE;
                            last_online_wake = None;
                        }
                        Waited::Online | Waited::Elapsed => {
                            backoff = (backoff * 2).min(BACKOFF_CAP)
                        }
                    }
                    continue;
                }
            };

            let session_started = tokio::time::Instant::now();
            match self.run_session(pipe, &mut ready, &mut wake).await {
                SessionEnd::Stop => {
                    self.reset_presence_mode();
                    self.fail_notify_waiters();
                    return;
                }
                end @ (SessionEnd::Reconnect | SessionEnd::WakeReconnect) => {
                    let woke = matches!(end, SessionEnd::WakeReconnect);
                    lock(&self.doc).mark_disconnected();
                    let joined = self
                        .stats
                        .connected
                        .swap(false, std::sync::atomic::Ordering::Relaxed);
                    self.stats
                        .notify_supported
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    self.reset_presence_mode();
                    self.fail_notify_waiters();
                    self.stats
                        .disconnects
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    self.stats
                        .trust_head
                        .store(NO_TRUST_HEAD, std::sync::atomic::Ordering::Relaxed);
                    *lock(&self.stats.trust_e2e_head) = None;
                    let _ = self.events.send(RegistryEvent::Disconnected);
                    if ready.is_some() {
                        // Handshake failed on the very first session.
                        if let Some(ready) = ready.take() {
                            let _ = ready
                                .send(Err(SyncError::Protocol("registry handshake failed".into())));
                        }
                        return;
                    }
                    let stalled = if woke {
                        self.stalled = false;
                        false
                    } else {
                        std::mem::take(&mut self.stalled)
                    };
                    // Only a session that stayed up (or was closed by a system
                    // wake) resets the backoff (G1a): one that dies right after
                    // every join otherwise redialed every 250ms forever.
                    if woke || (joined && session_started.elapsed() >= HEALTHY_SESSION) {
                        backoff = BACKOFF_BASE;
                        if woke {
                            last_online_wake = None;
                        }
                    }
                    if joined && !stalled {
                        // C1: the next session's `state` carries the rows;
                        // pull only if it has not joined in time.
                        self.pull_or_hedge();
                    } else {
                        // A session that never joined is a failed dial; one
                        // whose socket stalled recovers over HTTPS at once.
                        self.hedged_sync();
                    }
                    match self
                        .wait_backoff(
                            &mut wake,
                            &mut online,
                            backoff,
                            !joined,
                            &mut last_online_wake,
                        )
                        .await
                    {
                        Waited::Shutdown => return,
                        Waited::Woke => {
                            backoff = BACKOFF_BASE;
                            last_online_wake = None;
                        }
                        Waited::Online | Waited::Elapsed => {
                            backoff = (backoff * 2).min(BACKOFF_CAP)
                        }
                    }
                }
            }
        }
    }

    /// The local copy has never synced (the hello carries no cursor).
    fn cold(&self) -> bool {
        let doc = lock(&self.doc);
        doc.cursor() == 0 && doc.pending_len() == 0 && doc.generation() == 0
    }

    /// A connect after start or after a joined session: pull at once when a
    /// local write is waiting to be sent, else hedge the next dial.
    fn pull_or_hedge(&mut self) {
        if lock(&self.doc).pending_len() > 0 {
            self.hedged_sync();
        } else {
            self.hedge.arm();
        }
    }

    /// Run the HTTPS cycle now; it stands in for this connect's hedge.
    fn hedged_sync(&mut self) {
        self.hedge.cancel();
        self.spawn_offline_sync();
    }

    /// Flush pending registry ops and then pull the server delta over HTTPS.
    /// The server applies the same LWW/sequence semantics as the WS path.
    fn spawn_offline_sync(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(transport) = self.transport.clone() else {
            return;
        };
        if self.sync_busy.swap(true, Relaxed) {
            self.sync_again.store(true, Relaxed);
            return;
        }
        let doc = self.doc.clone();
        let events = self.events.clone();
        let presence = self.presence.clone();
        let stats = self.stats.clone();
        let busy = self.sync_busy.clone();
        let sync_again = self.sync_again.clone();
        let sync_tx = self.sync_tx.clone();
        let http_timeout = self.tuning.http_timeout;
        tokio::spawn(async move {
            let batches: Vec<PendingBatch> = lock(&doc).take_pushable();
            let mut push_failed = false;
            for batch in batches {
                let body = serde_json::json!({
                    "batch": batch.batch,
                    "ops": batch.ops
                })
                .to_string();
                match tokio::time::timeout(http_timeout, transport.push(body)).await {
                    Err(_) => {
                        tracing::debug!("registry HTTPS push timed out");
                        push_failed = true;
                        break;
                    }
                    Ok(Err(err)) => {
                        tracing::debug!(error = %err, "registry HTTPS push failed");
                        push_failed = true;
                        break;
                    }
                    Ok(Ok(ack)) => match serde_json::from_str::<serde_json::Value>(&ack) {
                        Ok(value) => {
                            if let (Some(batch), Some(seq)) =
                                (value["batch"].as_str(), value["seq"].as_u64())
                            {
                                lock(&doc).ack_batch(batch, seq);
                                stats.last_ack_ms.store(now_ms(), Relaxed);
                                let _ = events.send(RegistryEvent::Applied);
                            } else {
                                tracing::debug!("registry HTTPS push ACK missing batch/seq");
                                push_failed = true;
                                break;
                            }
                        }
                        Err(err) => {
                            tracing::debug!(error = %err, "registry HTTPS push ACK malformed");
                            push_failed = true;
                            break;
                        }
                    },
                }
            }
            if push_failed {
                lock(&doc).mark_disconnected();
            }
            let since = lock(&doc).cursor();
            match tokio::time::timeout(http_timeout, transport.fetch(since)).await {
                Err(_) => tracing::debug!("registry HTTPS pull timed out"),
                Ok(Err(err)) => tracing::debug!(error = %err, "registry HTTPS pull failed"),
                Ok(Ok(body)) => {
                    if body.len() > MAX_HTTP_PULL_BYTES {
                        tracing::warn!(
                            bytes = body.len(),
                            "registry HTTPS pull response too large"
                        );
                        // Keep the single-flight cleanup below on all paths.
                    }
                    if body.len() <= MAX_HTTP_PULL_BYTES {
                        #[derive(Deserialize)]
                        #[serde(rename_all = "camelCase")]
                        struct PullBody {
                            seq: u64,
                            full: bool,
                            gc_floor: u64,
                            rows: Vec<RegistryRow>,
                            #[serde(default)]
                            presence: HashMap<String, i64>,
                        }
                        match serde_json::from_str::<PullBody>(&body) {
                            Ok(pull) => {
                                let mut registry = lock(&doc);
                                registry.apply_state(pull.seq, pull.full, pull.gc_floor, pull.rows);
                                drop(registry);
                                let now = tokio::time::Instant::now();
                                let mut map = lock(&presence);
                                for (device, at) in pull.presence {
                                    map.gone.remove(&device);
                                    map.live.insert(device, (at, now));
                                }
                                stats.server_known.store(true, Relaxed);
                                stats.last_pushed_ms.store(now_ms(), Relaxed);
                                let _ = events.send(RegistryEvent::Applied);
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "registry HTTPS pull body malformed")
                            }
                        }
                    }
                }
            }
            busy.store(false, Relaxed);
            if sync_again.swap(false, Relaxed) {
                let _ = sync_tx.try_send(());
            }
        });
    }

    /// Sleep out one backoff, cut short by system wake, a sibling dial
    /// success, or shutdown — never by a nudge.
    ///
    /// A local write (`nudge`) or an HTTPS cycle asking to run again
    /// (`sync_rx`) is served HERE, over HTTPS, and the wait goes on to its
    /// deadline. Both used to END the wait, and the loop then redialed at
    /// once without growing the backoff: with the Edge refusing, a dial that
    /// fails faster than the HTTPS cycle finds that cycle still running, sets
    /// `sync_again`, the cycle's end signals `sync_rx`, the wait ends, and
    /// the next dial does the same — hundreds of dials a second (agy round 8,
    /// step 2b), each registry write re-arming it.
    async fn wait_backoff(
        &mut self,
        wake: &mut tokio::sync::broadcast::Receiver<()>,
        online: &mut tokio::sync::broadcast::Receiver<()>,
        wait: Duration,
        dial_failed: bool,
        last_online_wake: &mut Option<tokio::time::Instant>,
    ) -> Waited {
        // Drain stale events: only wakes/successes DURING this wait count,
        // or our own last dial would cut every wait to zero.
        drain_broadcast(wake);
        drain_broadcast(online);
        let deadline = tokio::time::sleep(crate::backoff::jitter_backoff(wait));
        tokio::pin!(deadline);
        let mut wake_enabled = true;
        let mut online_enabled = dial_failed;
        loop {
            tokio::select! {
                _ = &mut deadline => return Waited::Elapsed,
                res = wake.recv(), if wake_enabled => match res {
                    Ok(()) | Err(broadcast::error::RecvError::Lagged(_)) => return Waited::Woke,
                    Err(broadcast::error::RecvError::Closed) => {
                        wake_enabled = false;
                    }
                },
                res = online.recv(), if online_enabled => match res {
                    Ok(()) | Err(broadcast::error::RecvError::Lagged(_)) => {
                        let now = tokio::time::Instant::now();
                        if last_online_wake.is_none_or(|at| {
                            now.saturating_duration_since(at)
                                >= crate::backoff::ONLINE_WAKE_MIN_INTERVAL
                        }) {
                            *last_online_wake = Some(now);
                            return Waited::Online;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        online_enabled = false;
                    }
                },
                Some(()) = self.nudge_rx.recv() => self.hedged_sync(),
                Some(()) = self.sync_rx.recv() => self.hedged_sync(),
                Some(req) = self.notify_rx.recv() => {
                    let _ = req.reply.send(Err(SyncError::Closed));
                }
                changed = self.shutdown.changed() => {
                    if changed.is_err() || *self.shutdown.borrow() {
                        return Waited::Shutdown;
                    }
                }
            }
        }
    }

    async fn run_session(
        &mut self,
        mut pipe: TextPipe,
        ready: &mut Option<oneshot::Sender<Result<(), SyncError>>>,
        wake: &mut broadcast::Receiver<()>,
    ) -> SessionEnd {
        use std::sync::atomic::Ordering::Relaxed;

        // ── hello / state handshake ─────────────────────────────────────────
        let cursor = {
            let doc = lock(&self.doc);
            let cursor = doc.cursor();
            if cursor == 0 && doc.pending_len() == 0 && doc.generation() == 0 {
                None
            } else {
                Some(cursor)
            }
        };
        let hello = serde_json::to_string(&ClientFrame::Hello {
            cursor,
            device: &self.device_id,
            caps: CAPS,
        })
        .expect("hello serializes");
        if pipe.tx.send(hello).await.is_err() {
            return SessionEnd::Reconnect;
        }
        let state = {
            let state_wait = tokio::time::timeout(HELLO_DEADLINE, async {
                loop {
                    match pipe.rx.recv().await {
                        Some(text) => match serde_json::from_str::<ServerFrame>(&text) {
                            Ok(frame @ ServerFrame::State { .. }) => return Some(frame),
                            Ok(_) => continue, // stale broadcast before our state
                            Err(err) => {
                                tracing::warn!(error = %err, "registry: bad frame during handshake");
                                return None;
                            }
                        },
                        None => None?,
                    }
                }
            });
            tokio::pin!(state_wait);
            loop {
                let hedge_at = self.hedge.due_at();
                tokio::select! {
                    state = &mut state_wait => break state,
                    _ = crate::hedge::until(hedge_at) => self.hedged_sync(),
                }
            }
        };
        let Ok(Some(ServerFrame::State {
            seq,
            full,
            gc_floor,
            rows,
            presence,
            trust,
            clients,
            notify,
            conn_presence,
            legacy_peers,
        })) = state
        else {
            tracing::warn!("registry: no state frame within deadline");
            return SessionEnd::Reconnect;
        };
        // Joined: the rows came with `state`.
        self.hedge.cancel();
        {
            let mut doc = lock(&self.doc);
            let outcome = doc.apply_state(seq, full, gc_floor, rows);
            if full {
                self.stats.full_resyncs.fetch_add(1, Relaxed);
            }
            if outcome == StateOutcome::Reseeded {
                tracing::info!("registry: server behind local state; re-seeding");
            }
        }
        let mode = PresenceMode {
            conn_presence,
            legacy_peers: if conn_presence { legacy_peers } else { true },
        };
        {
            let now = tokio::time::Instant::now();
            let mut map = lock(&self.presence);
            if conn_presence {
                map.live.clear();
            }
            for (device, at) in presence {
                map.gone.remove(&device);
                map.live.insert(device, (at, now));
            }
        }
        // Before `connected`: a reader that sees the session joined also sees
        // its head and negotiated capabilities.
        self.presence_mode_tx.send_replace(mode);
        self.stats
            .trust_head
            .store(trust.map_or(NO_TRUST_HEAD, |head| head.length), Relaxed);
        *lock(&self.stats.trust_e2e_head) = trust.and_then(|head| head.e2e);
        self.stats.notify_supported.store(notify, Relaxed);
        if clients.is_some() {
            *lock(&self.stats.clients) = clients;
        }
        self.stats.connected.store(true, Relaxed);
        self.stats.server_known.store(true, Relaxed);
        self.stats.last_pushed_ms.store(now_ms(), Relaxed);
        if ready.is_none() {
            self.stats.rejoins.fetch_add(1, Relaxed);
        }
        if let Some(ready) = ready.take() {
            let _ = ready.send(Ok(()));
        }
        let _ = self.events.send(RegistryEvent::Connected);
        let _ = self.events.send(RegistryEvent::PresenceMode(mode));
        if let Some(head) = trust {
            let _ = self.events.send(RegistryEvent::Trust {
                length: head.length,
                e2e: head.e2e,
            });
        }
        let _ = self.events.send(RegistryEvent::Applied);

        // Anything pending (offline writes, reseeds, migration) pushes now.
        if !self.push_pending(&mut pipe).await {
            return SessionEnd::Reconnect;
        }

        // ── steady state ────────────────────────────────────────────────────
        // Drain stale wake notifications right before entering steady state so
        // a wake that already triggered this dial cannot kill the fresh session.
        drain_broadcast(wake);
        let mut wake_enabled = true;
        let mut last_frame = tokio::time::Instant::now();
        let mut probe_deadline: Option<tokio::time::Instant> = None;
        loop {
            let quiet_probe_at = last_frame + self.tuning.probe_quiet;
            let deadline_at = probe_deadline
                .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(86_400));
            tokio::select! {
                frame = pipe.rx.recv() => {
                    let Some(text) = frame else {
                        return SessionEnd::Reconnect;
                    };
                    last_frame = tokio::time::Instant::now();
                    probe_deadline = None;
                    if !self.handle_frame(&text) {
                        return SessionEnd::Reconnect;
                    }
                }
                _ = self.nudge_rx.recv() => {
                    // Joined: the socket carries the write, and nothing else
                    // does. The HTTPS cycle that used to run beside it cost a
                    // full billable Durable Object request per mutation (a WS
                    // message bills at 20:1), and it bought no safety the
                    // socket does not already provide — SILENCE_LEASE tears
                    // down a wedged session inside 45s, and a gap in the row
                    // sequence redials through the probe path. The HTTPS
                    // transport stays exactly where it is needed: dialing,
                    // backoff waits, and every offline branch below.
                    if !self.push_pending(&mut pipe).await {
                        return SessionEnd::Reconnect;
                    }
                }
                _ = self.sync_rx.recv() => {
                    // An overlapping offline cycle finished. Anything it left
                    // queued belongs on the socket now, not on a second pull
                    // (chat2's rule, chat_client.rs: once joined, queued
                    // writes take one path).
                    if !self.push_pending(&mut pipe).await {
                        return SessionEnd::Reconnect;
                    }
                }
                beat = self.presence_rx.recv() => {
                    if let Some((at, activity)) = beat {
                        let frame = serde_json::to_string(&ClientFrame::Presence {
                            at,
                            activity: activity.as_ref(),
                        })
                        .expect("presence serializes");
                        match pipe.tx.try_send(frame) {
                            Ok(()) => {}
                            Err(mpsc::error::TrySendError::Full(_)) => {
                                tracing::debug!(
                                    "registry: outbound queue full; dropping best-effort presence beat"
                                );
                            }
                            Err(mpsc::error::TrySendError::Closed(_)) => {
                                return SessionEnd::Reconnect;
                            }
                        }
                    }
                }
                req = self.notify_rx.recv() => {
                    if let Some(req) = req {
                        if !self.stats.notify_supported.load(Relaxed) {
                            let _ = req.reply.send(Err(SyncError::Closed));
                        } else {
                            self.notify_waiters.retain(|_, tx| !tx.is_closed());
                            let frame = serde_json::to_string(&ClientFrame::Notify {
                                id: &req.id,
                                path: &req.path,
                                body: &req.body,
                            })
                            .expect("notify serializes");
                            self.notify_waiters.insert(req.id, req.reply);
                            if pipe.tx.send(frame).await.is_err() {
                                return SessionEnd::Reconnect;
                            }
                        }
                    }
                }
                _ = self.probe_rx.recv() => {
                    if probe_deadline.is_none()
                        && last_frame.elapsed() >= self.tuning.focus_probe_quiet
                        && !self.send_probe(&mut pipe, &mut probe_deadline).await
                    {
                        return SessionEnd::Reconnect;
                    }
                }
                res = wake.recv(), if wake_enabled => match res {
                    Ok(()) | Err(broadcast::error::RecvError::Lagged(_)) => {
                        tracing::info!("registry: system wake; reconnecting with hedged catch-up");
                        return SessionEnd::WakeReconnect;
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        wake_enabled = false;
                    }
                },
                _ = self.redial_rx.recv() => {
                    tracing::info!("registry: redial requested");
                    return SessionEnd::Reconnect;
                }
                _ = tokio::time::sleep_until(quiet_probe_at) => {
                    if !self.send_probe(&mut pipe, &mut probe_deadline).await {
                        return SessionEnd::Reconnect;
                    }
                    // Don't re-arm the quiet timer against the same silence.
                    last_frame = tokio::time::Instant::now();
                }
                _ = tokio::time::sleep_until(deadline_at) => {
                    tracing::warn!("registry: probe unanswered past deadline; redialing");
                    self.stalled = true;
                    return SessionEnd::Reconnect;
                }
                _ = self.shutdown.changed() => {
                    if *self.shutdown.borrow() {
                        return SessionEnd::Stop;
                    }
                }
            }
        }
    }

    async fn send_probe(
        &self,
        pipe: &mut TextPipe,
        probe_deadline: &mut Option<tokio::time::Instant>,
    ) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        self.stats.probes.fetch_add(1, Relaxed);
        let frame = serde_json::to_string(&ClientFrame::Probe).expect("probe serializes");
        if pipe.tx.send(frame).await.is_err() {
            return false;
        }
        if probe_deadline.is_none() {
            *probe_deadline = Some(tokio::time::Instant::now() + PROBE_DEADLINE);
        }
        true
    }

    async fn push_pending(&self, pipe: &mut TextPipe) -> bool {
        let batches: Vec<PendingBatch> = lock(&self.doc).take_pushable();
        for batch in batches {
            let frame = serde_json::to_string(&ClientFrame::Push {
                batch: &batch.batch,
                ops: &batch.ops,
            })
            .expect("push serializes");
            if pipe.tx.send(frame).await.is_err() {
                return false;
            }
        }
        true
    }

    /// Reset connection-derived presence mode on disconnect.
    fn reset_presence_mode(&self) {
        let prev = *self.presence_mode_tx.borrow();
        let next = PresenceMode::default();
        if prev != next {
            self.presence_mode_tx.send_replace(next);
            let _ = self.events.send(RegistryEvent::PresenceMode(next));
        }
    }

    /// Fail every in-flight and queued `notify` waiter immediately so callers
    /// fall back to HTTP without waiting out their request timeouts.
    fn fail_notify_waiters(&mut self) {
        for (_, reply) in self.notify_waiters.drain() {
            let _ = reply.send(Err(SyncError::Closed));
        }
        while let Ok(req) = self.notify_rx.try_recv() {
            let _ = req.reply.send(Err(SyncError::Closed));
        }
    }

    /// Apply one inbound protocol frame. False = protocol breakdown, redial.
    fn handle_frame(&mut self, text: &str) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let frame = match serde_json::from_str::<ServerFrame>(text) {
            Ok(frame) => frame,
            Err(err) => {
                tracing::warn!(error = %err, "registry: unparseable frame");
                return false;
            }
        };
        match frame {
            ServerFrame::Rows { seq, rows } => {
                let contiguous = lock(&self.doc).apply_rows(seq, rows);
                self.stats.last_pushed_ms.store(now_ms(), Relaxed);
                let _ = self.events.send(RegistryEvent::Applied);
                if !contiguous {
                    // The frame itself is useful, but the cursor held at the
                    // last contiguous row. Reconnect so the next hello
                    // backfills the missing sequence range.
                    tracing::warn!(seq, "registry: broadcast seq gap; resyncing");
                    return false;
                }
            }
            ServerFrame::Ack { batch, seq, .. } => {
                lock(&self.doc).ack_batch(&batch, seq);
                self.stats.last_ack_ms.store(now_ms(), Relaxed);
                let _ = self.events.send(RegistryEvent::Applied);
            }
            ServerFrame::Presence { device, at } => {
                let mut map = lock(&self.presence);
                map.gone.remove(&device);
                map.live.insert(device, (at, tokio::time::Instant::now()));
                drop(map);
                let _ = self.events.send(RegistryEvent::Presence);
            }
            ServerFrame::PresenceGone { device, at } => {
                let mut map = lock(&self.presence);
                map.live.remove(&device);
                map.gone.insert(device.clone(), at);
                drop(map);
                let _ = self.events.send(RegistryEvent::PresenceGone { device, at });
            }
            ServerFrame::PresenceMode { legacy_peers } => {
                let mode = PresenceMode {
                    conn_presence: true,
                    legacy_peers,
                };
                self.presence_mode_tx.send_replace(mode);
                let _ = self.events.send(RegistryEvent::PresenceMode(mode));
            }
            ServerFrame::ProbeOk { .. } => {
                self.stats.last_pushed_ms.store(now_ms(), Relaxed);
            }
            ServerFrame::State {
                seq,
                full,
                gc_floor,
                rows,
                presence,
                trust,
                clients,
                notify,
                conn_presence,
                legacy_peers,
            } => {
                let mode = PresenceMode {
                    conn_presence,
                    legacy_peers: if conn_presence { legacy_peers } else { true },
                };
                self.presence_mode_tx.send_replace(mode);
                self.stats.notify_supported.store(notify, Relaxed);
                if clients.is_some() {
                    *lock(&self.stats.clients) = clients;
                }
                // Servers only send state as a hello answer, but applying a
                // late duplicate is harmless and simpler than special-casing.
                if let Some(head) = trust {
                    self.stats.trust_head.store(head.length, Relaxed);
                    *lock(&self.stats.trust_e2e_head) = head.e2e;
                    let _ = self.events.send(RegistryEvent::Trust {
                        length: head.length,
                        e2e: head.e2e,
                    });
                }
                let mut doc = lock(&self.doc);
                doc.apply_state(seq, full, gc_floor, rows);
                drop(doc);
                self.stats.server_known.store(true, Relaxed);
                let now = tokio::time::Instant::now();
                let mut map = lock(&self.presence);
                if conn_presence {
                    map.live.clear();
                }
                for (device, at) in presence {
                    map.gone.remove(&device);
                    map.live.insert(device, (at, now));
                }
                drop(map);
                let _ = self.events.send(RegistryEvent::PresenceMode(mode));
                let _ = self.events.send(RegistryEvent::Applied);
            }
            ServerFrame::Error { code, message } => {
                self.stats.rejected.fetch_add(1, Relaxed);
                tracing::warn!(code, message, "registry: server rejected a frame");
            }
            ServerFrame::Notified { id, status, body } => {
                if let Some(reply) = self.notify_waiters.remove(&id) {
                    let _ = reply.send(Ok((status, body)));
                }
            }
            ServerFrame::Trust { length, e2e } => {
                self.stats.trust_head.store(length, Relaxed);
                if e2e.is_some() {
                    *lock(&self.stats.trust_e2e_head) = e2e;
                }
                let _ = self.events.send(RegistryEvent::Trust { length, e2e });
            }
        }
        true
    }
}
