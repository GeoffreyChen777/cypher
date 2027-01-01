//! The connection actor: dial, handshake, backfill, push/ack and reconnect, plus
//! the HTTPS pull fallback.

use super::*;

pub(super) struct Actor {
    pub(super) shared: Arc<Mutex<Shared>>,
    pub(super) sink: Arc<dyn ChatDocSink>,
    pub(super) fetcher: Arc<dyn CheckpointFetcher>,
    pub(super) device_id: String,
    pub(super) connector: Arc<dyn BinConnector>,
    pub(super) tuning: ChatTuning,
    pub(super) events: broadcast::Sender<ChatEvent>,
    pub(super) peer_state_tx: watch::Sender<ChatPeerState>,
    pub(super) shutdown: watch::Receiver<bool>,
    pub(super) nudge_rx: mpsc::Receiver<()>,
    pub(super) probe_rx: mpsc::Receiver<()>,
    pub(super) redial_rx: mpsc::Receiver<()>,
    pub(super) stream_rx: mpsc::Receiver<Vec<u8>>,
    pub(super) flags: Arc<Flags>,
    /// False until the first backfill of THIS client instance completes.
    /// (Continuity is instance-scoped: a host that restores an older doc
    /// snapshot must construct a fresh `ChatClient` — C3 wiring contract.)
    /// The first
    /// backfill must NOT exclude own rows: after a restart the pending queue
    /// is gone, and a restored-backup/copied-device doc may be missing its
    /// own post-backup writes — they exist only on the server. Loro
    /// re-import of rows the doc does hold is a no-op, so redownloading own
    /// bytes once is pure safety. Same-process reconnects have queue
    /// continuity and skip them (the reconnect-after-offline-work path the
    /// spec optimizes).
    pub(super) resumed: bool,
    /// Once per client instance, refetch rows from the checkpoint (or zero)
    /// when a restored cursor may have advanced over parked Loro operations.
    pub(super) cursor_amnesty_done: std::sync::atomic::AtomicBool,
    /// Optional plain-HTTPS bootstrap and recovery path.
    pub(super) transport: Option<Arc<dyn ChatTransport>>,
    /// Prevent overlapping pull cycles from racing one another.
    pub(super) http_sync_busy: Arc<std::sync::atomic::AtomicBool>,
    pub(super) http_sync_again: Arc<std::sync::atomic::AtomicBool>,
    pub(super) http_sync_tx: mpsc::Sender<()>,
    pub(super) http_sync_rx: mpsc::Receiver<()>,
    /// C1: the HTTPS pull beside a dial waits until the dial has had
    /// [`crate::hedge::HEDGE_DELAY`] to join.
    pub(super) hedge: crate::hedge::Hedge,
    /// The last session ended on a deadline: its socket stayed open but
    /// stopped delivering. The reconnect then recovers over HTTPS at once
    /// instead of hedging.
    pub(super) stalled: bool,
    /// The encrypted chat's sealing hook; `None` in a plaintext room.
    pub(super) cipher: Option<Arc<RoomCipher>>,
    /// This client's hold on its document's outbox. The actor and every
    /// HTTPS cycle it spawns keep a clone, so the next client of the same
    /// document loads the outbox only once all of them have stopped.
    pub(super) lease: Option<Arc<crate::OutboxLease>>,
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

/// Resolves once the client is shut down or dropped (its sender gone).
async fn stopped(mut shutdown: watch::Receiver<bool>) {
    loop {
        if *shutdown.borrow_and_update() {
            return;
        }
        if shutdown.changed().await.is_err() {
            return;
        }
    }
}

/// What the HTTPS path needs to seal and open an encrypted chat's frames.
pub(super) struct Sealing<'a> {
    pub(super) cipher: &'a RoomCipher,
    pub(super) device: &'a str,
    pub(super) flags: &'a Flags,
}

/// The room said it is a stub for an encrypted chat (`state.stub`). A
/// sealed client is already in the content room and ignores the field.
fn stub_room(header: &serde_json::Value) -> Option<&str> {
    header.get("stub").and_then(serde_json::Value::as_str)
}

/// Open a sealed row; on failure log it, count it, and return `None`: the
/// row is skipped and the cursor still advances (a poison row must never
/// replay forever).
fn open_row(sealing: &Sealing, header: &serde_json::Value, payload: &[u8]) -> Option<Vec<u8>> {
    let batch_id = header.get("batchId").and_then(serde_json::Value::as_str);
    let device = header.get("device").and_then(serde_json::Value::as_str);
    let result = match (batch_id, device) {
        (Some(batch_id), Some(device)) => sealing.cipher.open_row(batch_id, device, payload),
        _ => Err(cypher_e2e::Refusal::Malformed),
    };
    match result {
        Ok(update) => Some(update),
        Err(refusal) => {
            sealing
                .flags
                .unreadable_rows
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::warn!(
                chat = sealing.cipher.chat_id(),
                batch_id = batch_id.unwrap_or("?"),
                device = device.unwrap_or("?"),
                reason = refusal.reason(),
                "e2e: row failed authentication; skipping row"
            );
            None
        }
    }
}

/// The sealed frontier of the `state` frame, opened; `None` when it
/// doesn't open (the checkpoint is then fetched and its pair can't be
/// confirmed: torn).
fn open_state_frontier(
    cipher: &RoomCipher,
    state: &wire::StateHeader,
    payload: &[u8],
) -> Option<OpenFrontier> {
    if state.checkpoint_size == 0 {
        return None;
    }
    match cipher.open_frontier(state.checkpoint_seq, payload) {
        Ok(frontier) => Some(frontier),
        Err(refusal) => {
            tracing::warn!(
                chat = cipher.chat_id(),
                reason = refusal.reason(),
                "e2e: the room's frontier didn't open"
            );
            None
        }
    }
}

enum SessionEnd {
    Reconnect,
    /// System suspend/resume while in steady state: reconnect on fresh backoff
    /// with hedged catch-up (`stalled = false`), avoiding an unhedged HTTP pull
    /// alongside the post-wake WebSocket dial.
    WakeReconnect,
    Stop,
}

/// Action requested by [`Actor::handle_frame`].
enum FrameOutcome {
    /// Healthy frame processed; stay in session.
    Continue,
    /// A peer downgrade released deferred streaming batches: push now.
    FlushDurable,
    /// One or more new ephemeral viewers joined while streaming batches were
    /// deferred: broadcast the accumulated deltas over `FRAME.stream` so the
    /// newly joined viewers catch up with 0 DO SQLite writes.
    CatchUpStream(Vec<Vec<u8>>),
    /// Protocol breakdown; tear down and redial.
    Redial,
}

/// How a backoff wait ended.
enum Waited {
    Elapsed,
    /// System wake: redial NOW on fresh backoff.
    Woke,
    /// A sibling socket dialed after this one failed to: the network is
    /// back, so redial now, but on the backoff this client has earned — a
    /// sibling's success says nothing about why THIS room's session ends.
    Online,
    Shutdown,
}

impl Actor {
    pub(super) async fn run(mut self, ready: oneshot::Sender<Result<(), SyncError>>) {
        let mut ready = Some(ready);
        let mut backoff = BACKOFF_BASE;
        if self.transport.is_some() {
            // HTTPS is the bootstrap path: callers can render the local doc
            // immediately while both transports converge in the background.
            if let Some(ready) = ready.take() {
                let _ = ready.send(Ok(()));
            }
            let (cursor, has_pending) = {
                let shared = lock(&self.shared);
                (shared.cursor, !shared.pending.is_empty())
            };
            if self.tuning.hedge_initial_connect || (cursor == 0 && has_pending) {
                // CH2: newly created or locally seeded chats hedge their first
                // dial (1.5 s) instead of firing eager HTTP GET/POST before the
                // WebSocket can join. If the socket joins in time, hello + WS
                // push carries everything at 20:1; dial failure or stall runs
                // HTTP immediately.
                self.hedge.arm();
            } else if cursor == 0 {
                // A cold remote viewer: nothing local to show, so the pull
                // beside the dial is the fastest first row.
                self.hedged_sync();
            } else {
                self.pull_or_hedge();
            }
        }
        // Suspend/resume and sibling-dial successes are EVENTS that end a
        // backoff wait immediately (see room.rs) — without them a recovered
        // network still waited out the full accumulated delay.
        let mut wake = self.wake.take().unwrap_or_else(cypher_net::wake::subscribe);
        let mut online = cypher_net::wake::subscribe_online();
        let mut last_online_wake: Option<tokio::time::Instant> = None;
        loop {
            if let Some(preview) = self.sink.preview() {
                let cursor = lock(&self.shared).cursor;
                preview.tick(cursor);
            }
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
                    _ = self.nudge_rx.recv() => {
                        // While the connect hedge is active (within HEDGE_DELAY
                        // of starting the dial), let the in-flight WS dial carry
                        // the write at 20:1 instead of firing an eager HTTP
                        // POST+GET milliseconds before WS joins (CH2). Dial
                        // failure or the 1.5 s hedge still triggers HTTP.
                        if self.hedge.due_at().is_none() {
                            self.hedged_sync();
                        }
                    }
                    _ = self.http_sync_rx.recv() => self.hedged_sync(),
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
                    tracing::warn!(error = %err, "chat2 dial failed; backing off");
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
                    tracing::warn!("chat2 dial timed out; backing off");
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
                    self.reset_peer_state_on_disconnect();
                    if let Some(preview) = self.sink.preview() {
                        preview.disconnected();
                    }
                    return;
                }
                end @ (SessionEnd::Reconnect | SessionEnd::WakeReconnect) => {
                    let woke = matches!(end, SessionEnd::WakeReconnect);
                    self.reset_peer_state_on_disconnect();
                    if let Some(preview) = self.sink.preview() {
                        preview.disconnected();
                    }
                    use std::sync::atomic::Ordering::Relaxed;
                    // A session that had joined resets the backoff — without
                    // this, ~7 flaps pinned every future reconnect at the cap
                    // for the life of the client.
                    let joined = self.flags.connected.swap(false, Relaxed);
                    self.flags.disconnects.fetch_add(1, Relaxed);
                    let _ = self.events.send(ChatEvent::Disconnected);
                    if ready.is_some() {
                        if let Some(ready) = ready.take() {
                            let _ = ready
                                .send(Err(SyncError::Protocol("chat2 handshake failed".into())));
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
                    // wake) resets the backoff. One that ends right after every
                    // join (a fault that repeats per session) otherwise redialed
                    // every 250 ms forever — the 0.4.12 ACK wedge ran at ~2/s
                    // exactly so.
                    if woke || (joined && session_started.elapsed() >= HEALTHY_SESSION) {
                        backoff = BACKOFF_BASE;
                        if woke {
                            last_online_wake = None;
                        }
                    }
                    if joined && !stalled {
                        // C1: the next session's `state` and backfill carry
                        // the rows; pull only if it has not joined in time.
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

    /// A connect after start or after a joined session: pull at once when a
    /// local write is waiting to be sent, else hedge the next dial.
    fn pull_or_hedge(&mut self) {
        if lock(&self.shared).pending.is_empty() {
            self.hedge.arm();
        } else {
            self.hedged_sync();
        }
    }

    /// End a joined session whose socket stopped delivering.
    fn stalled_end(&mut self) -> SessionEnd {
        self.stalled = true;
        SessionEnd::Reconnect
    }

    /// Run the HTTPS cycle now; it stands in for this connect's hedge.
    fn hedged_sync(&mut self) {
        self.hedge.cancel();
        self.spawn_http_sync();
    }

    /// Run one bounded HTTPS synchronization cycle. The endpoint returns
    /// length-prefixed WS-compatible frames, so state/frontier/checkpoint
    /// decisions and row application stay on the same P0 code paths.
    fn spawn_http_sync(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(transport) = self.transport.clone() else {
            return;
        };
        if self.http_sync_busy.swap(true, Relaxed) {
            self.http_sync_again.store(true, Relaxed);
            return;
        }
        let shared = self.shared.clone();
        let sink = self.sink.clone();
        let fetcher = self.fetcher.clone();
        let events = self.events.clone();
        let busy = self.http_sync_busy.clone();
        let sync_again = self.http_sync_again.clone();
        let sync_tx = self.http_sync_tx.clone();
        let http_timeout = self.tuning.http_timeout;
        let cipher = self.cipher.clone();
        let device = self.device_id.clone();
        let flags = self.flags.clone();
        // The cycle is part of this client: it stops when the client is shut
        // down or dropped, and holds the outbox lease while it runs. In
        // 0.4.12 a cycle outlived its dropped client and retired the rows a
        // room switch's new client had just loaded.
        let shutdown = self.shutdown.clone();
        let lease = self.lease.clone();
        tokio::spawn(async move {
            let _lease = lease;
            let sealing = cipher.as_deref().map(|cipher| Sealing {
                cipher,
                device: &device,
                flags: &flags,
            });
            let cycle = tokio::time::timeout(
                http_timeout,
                http_sync_once_with(
                    transport.as_ref(),
                    &shared,
                    sink.as_ref(),
                    fetcher.as_ref(),
                    &events,
                    sealing.as_ref(),
                    &flags,
                ),
            );
            let result = tokio::select! {
                result = cycle => result,
                _ = stopped(shutdown) => return,
            };
            let result = result
                .map_err(|_| SyncError::Protocol("chat HTTPS sync timed out".into()))
                .and_then(|result| result);
            let more_pending = result.is_ok() && !lock(&shared).pending.is_empty();
            if let Err(err) = result {
                tracing::debug!(error = %err, "chat2 HTTPS sync failed; WS/retry will continue");
            }
            busy.store(false, Relaxed);
            if sync_again.swap(false, Relaxed) || more_pending {
                let _ = sync_tx.try_send(());
            }
        });
    }

    /// Sleep out one backoff, cut short by system wake, shutdown, or — only
    /// when this client's own dial failed (`dial_failed`) — a sibling dial
    /// success. A session that joined and then ended did not fail for lack
    /// of network, so another socket's dial is no reason to redial it: in
    /// 0.4.12 every wedged chat's 2/s redials woke every waiting client.
    ///
    /// Never cut short by a nudge: a local write (`nudge`) or an HTTPS
    /// cycle asking to run again (`http_sync_rx`, also raised while rows
    /// stay pending) is served here over HTTPS and the wait goes on. Both
    /// used to end the wait and redial at once on an unchanged backoff — a
    /// self-feeding dial loop whenever the dial fails faster than the HTTPS
    /// cycle (the registry twin stormed at hundreds of dials a second, agy
    /// round 8 step 2b).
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
                Some(()) = self.http_sync_rx.recv() => self.hedged_sync(),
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
        mut pipe: BinPipe,
        ready: &mut Option<oneshot::Sender<Result<(), SyncError>>>,
        wake: &mut broadcast::Receiver<()>,
    ) -> SessionEnd {
        let (state_frame, state, cursor) = match self.handshake(&mut pipe, ready.is_some()).await {
            Ok(joined) => joined,
            Err(end) => return end,
        };
        if let Err(end) = self
            .catch_up(&mut pipe, state, &state_frame.payload, cursor, ready)
            .await
        {
            return end;
        }
        self.steady_state(&mut pipe, wake).await
    }

    /// Send HELLO, wait for the room's STATE, and apply the once-per-client
    /// cursor amnesty. Returns the state frame, its header and the cursor
    /// catch-up starts from.
    async fn handshake(
        &mut self,
        pipe: &mut BinPipe,
        first_join: bool,
    ) -> Result<(wire::WireFrame, wire::StateHeader, u64), SessionEnd> {
        use std::sync::atomic::Ordering::Relaxed;

        lock(&self.shared).in_flight = None;
        let hello_cursor = lock(&self.shared).cursor;
        let hello = wire::encode(
            frame_type::HELLO,
            &wire::HelloHeader {
                cursor: hello_cursor,
                device: &self.device_id,
                caps: Some(wire::CHAT_CAPS),
            },
            &[],
        );
        if pipe.tx.send(hello).await.is_err() {
            return Err(SessionEnd::Reconnect);
        }
        let state = {
            let state_wait = tokio::time::timeout(HELLO_DEADLINE, async {
                loop {
                    let bytes = pipe.rx.recv().await?;
                    let Some(frame) = wire::decode(&bytes) else {
                        tracing::warn!("chat2: bad frame during handshake");
                        return None;
                    };
                    if frame.kind == frame_type::STATE {
                        return Some(frame);
                    }
                    // Stale broadcast before our state: skip.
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
        let Ok(Some(state_frame)) = state else {
            tracing::warn!("chat2: no state frame within deadline");
            return Err(SessionEnd::Reconnect);
        };
        // Joined: the socket carries the rows from here.
        self.hedge.cancel();
        let Ok(state) = serde_json::from_value::<wire::StateHeader>(state_frame.header.clone())
        else {
            tracing::warn!("chat2: malformed state header");
            return Err(SessionEnd::Reconnect);
        };
        lock(&self.shared).server = Some(state);
        if self.cipher.is_none() && stub_room(&state_frame.header).is_some() {
            return Err(self.stubbed(first_join));
        }
        let next_peers = if state.ephemeral {
            ChatPeerState {
                ephemeral: true,
                peers: state.peers,
                all_ephemeral: state.all_ephemeral,
            }
        } else {
            ChatPeerState::default()
        };
        let _ = self.apply_peer_state(next_peers);

        // Cursor amnesty, once per client: a persisted cursor above the
        // checkpoint may be lying about what the local Loro document
        // materialized. Clamp it before planning catch-up so rows are
        // re-read. With no checkpoint, zero is the only honest lower bound.
        // Re-imports are idempotent and the room's compaction policy bounds
        // the amount of history normally revisited.
        if !self.cursor_amnesty_done.swap(true, Relaxed) {
            let clamp_to = if state.checkpoint_size > 0 {
                state.checkpoint_seq
            } else {
                0
            };
            let mut shared = lock(&self.shared);
            if shared.cursor > clamp_to {
                tracing::info!(
                    from = shared.cursor,
                    to = clamp_to,
                    "chat2: cursor amnesty — refetching rows the doc may have parked"
                );
                shared.cursor = clamp_to;
            }
        }
        let cursor = lock(&self.shared).cursor;
        self.flags.connected.store(true, Relaxed);
        if !first_join {
            self.flags.rejoins.fetch_add(1, Relaxed);
        }
        let _ = self.events.send(ChatEvent::Connected);

        // Server behind our cursor = the room was reset/wiped. plan_catch_up
        // treats the cursor as fresh; SURFACE the signal too — the host's
        // re-seed recovery (chat-room.ts /reset) hangs off this event, and
        // masking it was exactly how the s2 wedge class stayed invisible.
        if hello_cursor > state.head_seq {
            self.flags.server_resets.fetch_add(1, Relaxed);
            tracing::warn!(
                cursor = hello_cursor,
                head_seq = state.head_seq,
                "chat2: server lost state (headSeq < cursor) — treating as \
                 fresh; host should re-seed via checkpoint"
            );
            let _ = self.events.send(ChatEvent::ServerReset);
        }
        Ok((state_frame, state, cursor))
    }

    /// The room is a stub: import nothing, tell the host, stop. The client's
    /// queue stays in the outbox (plaintext, room-agnostic) for the sealed
    /// client the host dials next.
    fn stubbed(&self, first_join: bool) -> SessionEnd {
        use std::sync::atomic::Ordering::Relaxed;
        if !self.flags.stubbed.swap(true, Relaxed) {
            tracing::info!("chat2: the room is an encrypted chat's stub; leaving it");
        }
        let _ = first_join;
        let _ = self.events.send(ChatEvent::Stubbed);
        SessionEnd::Stop
    }

    /// Bring the document up to the room's head (checkpoint when needed, then
    /// row backfill), signal readiness and flush pending pushes.
    async fn catch_up(
        &mut self,
        pipe: &mut BinPipe,
        state: wire::StateHeader,
        state_payload: &[u8],
        cursor: u64,
        ready: &mut Option<oneshot::Sender<Result<(), SyncError>>>,
    ) -> Result<(), SessionEnd> {
        // Same presence rule as `plan_catch_up`: SIZE, not seq — a seeded
        // room's checkpoint covers seq 0 (see the decision-table test).
        let advertised = self
            .cipher
            .as_deref()
            .and_then(|cipher| open_state_frontier(cipher, &state, state_payload));
        let contained = state.checkpoint_size == 0
            || match (&self.cipher, &advertised) {
                (None, _) => self.sink.contains_frontier(state_payload),
                (Some(_), Some(open)) => self.sink.contains_frontier(&open.frontier),
                (Some(_), None) => false,
            };
        let plan = plan_catch_up(cursor, &state, contained);
        let after = match plan {
            CatchUpPlan::RowsOnly { after } => after,
            CatchUpPlan::CheckpointThenRows { after } => {
                tracing::info!(
                    checkpoint_seq = state.checkpoint_seq,
                    checkpoint_size = state.checkpoint_size,
                    "chat2: fetching checkpoint"
                );
                // Deadline + shutdown-interruptible: a hung fetch (half-open
                // TCP, stalled link) must neither pin the actor forever nor
                // block `shutdown()`. The fetch is Range-resumable, so the
                // redial retries from wherever the bytes stopped.
                let fetch = self.fetcher.fetch();
                let fetched = tokio::select! {
                    fetched = tokio::time::timeout(CHECKPOINT_FETCH_DEADLINE, fetch) => fetched,
                    _ = self.shutdown.changed() => return Err(SessionEnd::Stop),
                };
                let bytes = match fetched {
                    Ok(Ok(bytes)) => bytes,
                    Ok(Err(err)) => {
                        tracing::warn!(error = %err, "chat2: checkpoint fetch failed");
                        return Err(SessionEnd::Reconnect);
                    }
                    Err(_) => {
                        tracing::warn!("chat2: checkpoint fetch timed out; redialing");
                        return Err(SessionEnd::Reconnect);
                    }
                };
                let bytes = match &self.cipher {
                    None => bytes,
                    Some(cipher) => match cipher.open_checkpoint(
                        state.checkpoint_seq,
                        &bytes,
                        advertised.as_ref(),
                    ) {
                        Ok(snapshot) => snapshot,
                        Err(refusal) => {
                            tracing::warn!(
                                chat = cipher.chat_id(),
                                reason = refusal.reason(),
                                "e2e: checkpoint doesn't open or doesn't match its frontier; redialing"
                            );
                            return Err(SessionEnd::Reconnect);
                        }
                    },
                };
                if let Err(err) = self.sink.apply_checkpoint(&bytes, state.checkpoint_seq) {
                    tracing::warn!(error = %err, "chat2: checkpoint import failed");
                    return Err(SessionEnd::Reconnect);
                }
                let mut shared = lock(&self.shared);
                shared.cursor = shared.cursor.max(state.checkpoint_seq);
                drop(shared);
                let _ = self.events.send(ChatEvent::Applied);
                after
            }
        };
        // The plan's `after` is the cursor for this backfill. It may move
        // upward when a contained checkpoint covers an older cursor, or
        // downward after a reset/amnesty. Keeping the old lower cursor would
        // make the first row after the checkpoint look like a false gap.
        lock(&self.shared).cursor = after;
        let rows_req = wire::encode(
            frame_type::ROWS_REQ,
            &wire::RowsReqHeader {
                after,
                // First backfill of this process redownloads own rows (see
                // `Actor::resumed`); reconnects skip them.
                exclude_own: self.resumed,
            },
            &[],
        );
        if pipe.tx.send(rows_req).await.is_err() {
            return Err(SessionEnd::Reconnect);
        }
        let backfill = tokio::time::timeout(BACKFILL_DEADLINE, async {
            loop {
                let bytes = pipe.rx.recv().await?;
                let frame = wire::decode(&bytes)?;
                match frame.kind {
                    frame_type::ROWS_DONE => {
                        let done: wire::RowsDoneHeader =
                            serde_json::from_value(frame.header).ok()?;
                        return Some(done.head_seq);
                    }
                    _ => match self.handle_frame(frame) {
                        FrameOutcome::Redial => return None,
                        FrameOutcome::Continue
                        | FrameOutcome::FlushDurable
                        | FrameOutcome::CatchUpStream(_) => {}
                    },
                }
            }
        })
        .await;
        let head_seq = match backfill {
            Ok(Some(head_seq)) => head_seq,
            Ok(None) => {
                tracing::warn!("chat2: backfill did not complete");
                return Err(SessionEnd::Reconnect);
            }
            Err(_) => {
                tracing::warn!("chat2: backfill did not complete");
                return Err(self.stalled_end());
            }
        };
        {
            let mut shared = lock(&self.shared);
            shared.gap_repair |= head_seq > shared.cursor;
        }
        self.resumed = true;
        if let Some(ready) = ready.take() {
            let _ = ready.send(Ok(()));
        }
        let _ = self.events.send(ChatEvent::CaughtUp { head_seq });

        // Anything pending (offline writes, reconnect re-pushes) goes now —
        // the server's batchId dedupe makes replays exact no-ops.
        if !self.push_pending(pipe).await {
            return Err(SessionEnd::Reconnect);
        }
        Ok(())
    }

    /// Live traffic until the link must be redialed or the client stops.
    async fn steady_state(
        &mut self,
        pipe: &mut BinPipe,
        wake: &mut broadcast::Receiver<()>,
    ) -> SessionEnd {
        // Drain stale wake notifications right before entering steady state so
        // a wake that already triggered this dial cannot kill the fresh session.
        drain_broadcast(wake);
        let mut wake_enabled = true;
        let preview = self.sink.preview();
        let preview_notify = preview
            .as_ref()
            .map(|p| p.notify.clone())
            .unwrap_or_default();
        let mut preview_tick = tokio::time::interval(Duration::from_secs(1));
        preview_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_progress = tokio::time::Instant::now();
        let mut probe_deadline: Option<tokio::time::Instant> = None;
        let mut repair_deadline: Option<tokio::time::Instant> = None;
        // A live row can outrun the backfill and expose a hole immediately
        // after joining. Repair it before waiting for ordinary traffic.
        let mut gap_repairs = 0u32;
        if !self
            .maybe_repair_gap(pipe, &mut gap_repairs, &mut repair_deadline)
            .await
        {
            return SessionEnd::Reconnect;
        }
        loop {
            let quiet_probe_at = last_progress + self.tuning.probe_quiet;
            let distant = tokio::time::Instant::now() + Duration::from_secs(86_400);
            let ack_at = lock(&self.shared)
                .in_flight
                .as_ref()
                .map(|(_, at)| *at)
                .unwrap_or(distant);
            let repair_at = repair_deadline.unwrap_or(distant);
            let deadline_at = probe_deadline
                .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(86_400));
            let retry_at = lock(&self.shared)
                .retry_at
                .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(86_400));
            let flush_at = lock(&self.shared)
                .flush_at
                .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(86_400));
            let streaming_flush_at = lock(&self.shared)
                .streaming_flush_at
                .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(86_400));
            tokio::select! {
                _ = preview_tick.tick(), if preview.is_some() => {
                    let cursor = lock(&self.shared).cursor;
                    preview.as_ref().unwrap().tick(cursor);
                }
                _ = preview_notify.notified(), if preview.is_some() => {
                    let p = preview.as_ref().unwrap();
                    let cursor = lock(&self.shared).cursor;
                    if let Some(bytes) = p.next_frame(cursor)
                        && pipe.tx.try_send(bytes).is_err() { p.send_failed(); }
                }
                Some(payload) = self.stream_rx.recv() => {
                    if !self.send_stream(pipe, payload) {
                        return SessionEnd::Reconnect;
                    }
                }
                frame = pipe.rx.recv() => {
                    let Some(bytes) = frame else {
                        return SessionEnd::Reconnect;
                    };
                    let Some(frame) = wire::decode(&bytes) else {
                        tracing::warn!("chat2: unparseable frame");
                        return SessionEnd::Reconnect;
                    };
                    let kind = frame.kind;
                    match self.handle_frame(frame) {
                        FrameOutcome::Redial => return SessionEnd::Reconnect,
                        FrameOutcome::Continue => {}
                        FrameOutcome::FlushDurable => {
                            if !self.push_head(pipe).await {
                                return SessionEnd::Reconnect;
                            }
                        }
                        FrameOutcome::CatchUpStream(payloads) => {
                            for payload in payloads {
                                if !self.send_stream(pipe, payload) {
                                    return SessionEnd::Reconnect;
                                }
                            }
                        }
                    }
                    if matches!(
                        kind,
                        frame_type::ROW
                            | frame_type::ACK
                            | frame_type::STATE
                            | frame_type::ROWS_DONE
                            | frame_type::PROBE_OK
                            | frame_type::STREAM
                            | frame_type::PEERS
                    ) {
                        last_progress = tokio::time::Instant::now();
                    }
                    if kind == frame_type::PROBE_OK {
                        probe_deadline = None;
                    }
                    if kind == frame_type::ROWS_DONE {
                        repair_deadline = None;
                        if !lock(&self.shared).gap_repair {
                            gap_repairs = 0;
                        }
                    }
                    if !self
                        .maybe_repair_gap(pipe, &mut gap_repairs, &mut repair_deadline)
                        .await
                    {
                        return SessionEnd::Reconnect;
                    }
                }
                _ = self.nudge_rx.recv() => {
                    let force_flush = lock(&self.shared).force_flush;
                    if force_flush && !self.push_head(pipe).await {
                        return SessionEnd::Reconnect;
                    }
                }
                _ = self.http_sync_rx.recv() => {
                    // An overlapping bootstrap/recovery cycle finished.
                    // Once joined, queued writes belong on WS, not both paths.
                    if !self.push_pending(pipe).await {
                        return SessionEnd::Reconnect;
                    }
                }
                _ = self.probe_rx.recv() => {
                    if probe_deadline.is_none()
                        && last_progress.elapsed() >= self.tuning.focus_probe_quiet
                        && !self.send_probe(pipe, &mut probe_deadline).await
                    {
                        return SessionEnd::Reconnect;
                    }
                }
                res = wake.recv(), if wake_enabled => match res {
                    Ok(()) | Err(broadcast::error::RecvError::Lagged(_)) => {
                        tracing::info!("chat2: system wake; reconnecting with hedged catch-up");
                        return SessionEnd::WakeReconnect;
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        wake_enabled = false;
                    }
                },
                _ = self.redial_rx.recv() => {
                    tracing::info!("chat2: redial requested");
                    return SessionEnd::Reconnect;
                }
                // Transient (quota) rejection: probe with the HEAD batch on
                // a short clock (see `Shared::quota_blocked`); acks re-arm
                // the clock so the queue drains one-per-grant.
                _ = tokio::time::sleep_until(retry_at) => {
                    lock(&self.shared).retry_at = None;
                    if !self.push_head(pipe).await {
                        return SessionEnd::Reconnect;
                    }
                }
                _ = tokio::time::sleep_until(flush_at), if flush_at < distant => {
                    {
                        let mut shared = lock(&self.shared);
                        shared.flush_at = None;
                        shared.force_flush = true;
                    }
                    if !self.push_head(pipe).await { return SessionEnd::Reconnect; }
                }
                _ = tokio::time::sleep_until(streaming_flush_at), if streaming_flush_at < distant => {
                    let should_push = {
                        let mut shared = lock(&self.shared);
                        if release_streaming_deferred(&mut shared) {
                            shared.force_flush = true;
                            true
                        } else {
                            false
                        }
                    };
                    if should_push && !self.push_head(pipe).await {
                        return SessionEnd::Reconnect;
                    }
                }
                _ = tokio::time::sleep_until(quiet_probe_at) => {
                    if !self.send_probe(pipe, &mut probe_deadline).await {
                        return SessionEnd::Reconnect;
                    }
                    last_progress = tokio::time::Instant::now();
                }
                _ = tokio::time::sleep_until(ack_at) => {
                    // An HTTP ACK may have retired it while we were waiting.
                    if lock(&self.shared).in_flight.as_ref().is_some_and(|(_, at)| *at <= tokio::time::Instant::now()) {
                        tracing::warn!("chat2: push ACK overdue; recovering via HTTP and redial");
                        return self.stalled_end();
                    }
                }
                _ = tokio::time::sleep_until(repair_at) => {
                    tracing::warn!("chat2: row repair stalled; recovering via HTTP and redial");
                    return self.stalled_end();
                }
                _ = tokio::time::sleep_until(deadline_at) => {
                    tracing::warn!("chat2: probe unanswered past deadline; redialing");
                    return self.stalled_end();
                }
                _ = self.shutdown.changed() => {
                    if *self.shutdown.borrow() {
                        return SessionEnd::Stop;
                    }
                }
            }
        }
    }

    /// Request rows from the last honest cursor after a row/ack gap. The
    /// bound prevents a malformed or permanently truncated server log from
    /// causing an infinite request loop; the next reconnect performs the
    /// stronger full catch-up path.
    async fn maybe_repair_gap(
        &mut self,
        pipe: &mut BinPipe,
        repairs: &mut u32,
        deadline: &mut Option<tokio::time::Instant>,
    ) -> bool {
        const MAX_GAP_REPAIRS_PER_SESSION: u32 = 3;
        if deadline.is_some() {
            return true;
        }
        let (repair, after) = {
            let mut shared = lock(&self.shared);
            (std::mem::take(&mut shared.gap_repair), shared.cursor)
        };
        if !repair {
            return true;
        }
        *repairs += 1;
        if *repairs > MAX_GAP_REPAIRS_PER_SESSION {
            tracing::warn!("chat2: gap repairs exhausted; redialing for a full catch-up");
            self.stalled = true;
            return false;
        }
        tracing::info!(
            after,
            attempt = *repairs,
            "chat2: backfilling over a row gap"
        );
        *deadline = Some(tokio::time::Instant::now() + BACKFILL_DEADLINE);
        let req = wire::encode(
            frame_type::ROWS_REQ,
            &wire::RowsReqHeader {
                after,
                // A repair must include own rows too: an ACK can identify an
                // own row beyond the cursor while interleaved remote rows are
                // still missing.
                exclude_own: false,
            },
            &[],
        );
        pipe.tx.send(req).await.is_ok()
    }

    async fn send_probe(
        &self,
        pipe: &mut BinPipe,
        probe_deadline: &mut Option<tokio::time::Instant>,
    ) -> bool {
        let frame = wire::encode(frame_type::PROBE, &serde_json::json!({}), &[]);
        if pipe.tx.send(frame).await.is_err() {
            return false;
        }
        if probe_deadline.is_none() {
            *probe_deadline = Some(tokio::time::Instant::now() + PROBE_DEADLINE);
        }
        true
    }

    /// Reset peer state on disconnect, draining stale buffered ephemeral frames
    /// and releasing any deferred streaming batches so reconnect or HTTPS
    /// recovery persists them durably.
    fn reset_peer_state_on_disconnect(&mut self) {
        while self.stream_rx.try_recv().is_ok() {}
        let _ = self.apply_peer_state(ChatPeerState::default());
    }

    /// Update the active session's [`ChatPeerState`] atomically with `pending`,
    /// releasing deferred streaming batches on capability downgrade or
    /// returning catch-up payloads when new ephemeral viewers join mid-stream.
    fn apply_peer_state(&self, next: ChatPeerState) -> FrameOutcome {
        let (changed, outcome) = {
            let mut shared = lock(&self.shared);
            let prev = shared.peer_state;
            shared.peer_state = next;
            let changed = prev != next;
            let outcome = if !next.can_defer_durable() {
                if release_streaming_deferred(&mut shared) {
                    shared.force_flush = true;
                    FrameOutcome::FlushDurable
                } else {
                    FrameOutcome::Continue
                }
            } else if next.peers > prev.peers && next.should_stream_ephemeral() {
                // One or more ephemeral viewers joined mid-run: relay any
                // accumulated unsent streaming deltas once via FRAME.stream so
                // they catch up immediately with 0 DO SQLite writes and without
                // missing Loro causal dependencies.
                let catch_up: Vec<Vec<u8>> = if shared
                    .pending
                    .iter()
                    .any(|p| p.defer == DeferKind::Streaming)
                {
                    shared
                        .pending
                        .iter()
                        .filter(|p| !p.sent)
                        .map(|p| p.bytes.clone())
                        .collect()
                } else {
                    Vec::new()
                };
                if catch_up.is_empty() {
                    FrameOutcome::Continue
                } else {
                    FrameOutcome::CatchUpStream(catch_up)
                }
            } else {
                FrameOutcome::Continue
            };
            (changed, outcome)
        };
        if changed {
            self.peer_state_tx.send_replace(next);
            let _ = self.events.send(ChatEvent::Peers(next));
        }
        outcome
    }

    /// Send one ephemeral `FRAME.stream` (0x0c) frame over the live WebSocket
    /// without queuing to the outbox or awaiting an `ack` (W3-4).
    /// Best-effort: drops the frame under outbound backpressure so ephemeral
    /// streaming never blocks durable sync timers or tears down the session.
    fn send_stream(&self, pipe: &mut BinPipe, payload: Vec<u8>) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if payload.is_empty() || payload.len() > MAX_PUSH_BYTES {
            return true;
        }
        if !self.peer_state_tx.borrow().ephemeral || self.flags.stubbed.load(Relaxed) {
            return true;
        }
        let sealed;
        let wire_payload: &[u8] = match &self.cipher {
            None => &payload,
            Some(cipher) => match cipher.seal_stream(&self.device_id, &payload) {
                Some(bytes) => {
                    if bytes.len() > 1024 * 1024 {
                        return true;
                    }
                    sealed = bytes;
                    &sealed
                }
                None => {
                    tracing::debug!("e2e: no chat key yet; skipping ephemeral stream frame");
                    return true;
                }
            },
        };
        let frame = wire::encode(
            frame_type::STREAM,
            &wire::StreamHeader::default(),
            wire_payload,
        );
        match pipe.tx.try_send(frame) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::debug!("chat2: outbound queue full; dropping ephemeral stream frame");
                true
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// Send only the queue's head batch — the quota-probe path.
    async fn push_head(&self, pipe: &mut BinPipe) -> bool {
        let frame = {
            let mut shared = lock(&self.shared);
            if shared.in_flight.is_some() {
                return true;
            }
            // A held update (thinking or deferred streaming) never opens a push
            // of its own.
            if shared
                .pending
                .front()
                .is_some_and(|push| push.defer != DeferKind::None)
            {
                return true;
            }
            if !shared.force_flush
                && shared
                    .flush_at
                    .is_some_and(|at| at > tokio::time::Instant::now())
            {
                return true;
            }
            shared.force_flush = !shared.pending.is_empty();
            shared.flush_at = None;
            if let Some(push) = shared.pending.front_mut() {
                if !push.persisted {
                    if self
                        .sink
                        .enqueue_outbox(&push.batch_id, &push.bytes)
                        .is_err()
                    {
                        shared.retry_at =
                            Some(tokio::time::Instant::now() + Duration::from_secs(1));
                        return true;
                    }
                    push.persisted = true;
                }
                push.sent = true;
            }
            let mut no_key = false;
            let frame = shared.pending.front().and_then(|push| {
                let sealed;
                let payload = match &self.cipher {
                    None => &push.bytes,
                    Some(cipher) => {
                        match cipher.seal_row(&push.batch_id, &self.device_id, &push.bytes) {
                            Some(bytes) => {
                                sealed = bytes;
                                &sealed
                            }
                            None => {
                                no_key = true;
                                return None;
                            }
                        }
                    }
                };
                Some((
                    push.batch_id.clone(),
                    wire::encode(
                        frame_type::PUSH,
                        &wire::PushHeader {
                            batch_id: &push.batch_id,
                        },
                        payload,
                    ),
                ))
            });
            if no_key {
                // No key to seal with yet: hold the queue (it is durable)
                // and look again shortly.
                tracing::debug!("e2e: no chat key yet; holding pushes");
                shared.retry_at = Some(tokio::time::Instant::now() + QUOTA_RETRY);
                return true;
            }
            if let Some((id, _)) = &frame {
                shared.in_flight = Some((
                    id.clone(),
                    tokio::time::Instant::now() + self.tuning.push_ack_deadline,
                ));
            }
            frame.map(|(_, frame)| frame)
        };
        match frame {
            Some(frame) => pipe.tx.send(frame).await.is_ok(),
            None => true,
        }
    }

    async fn push_pending(&self, pipe: &mut BinPipe) -> bool {
        // Never burst the whole replay queue on reconnect. Send one head and
        // let its ACK advance the queue; this keeps a network recovery below
        // the server quota and prevents a quota error from becoming a replay
        // storm across reconnects.
        let has_due = lock(&self.shared)
            .pending
            .front()
            .is_some_and(|p| p.defer == DeferKind::None);
        if has_due {
            let mut shared = lock(&self.shared);
            shared.force_flush = true;
            shared.quota_blocked = true;
        }
        self.push_head(pipe).await
    }

    /// Apply one inbound protocol frame.
    fn handle_frame(&self, frame: wire::WireFrame) -> FrameOutcome {
        use std::sync::atomic::Ordering::Relaxed;
        if frame.kind == frame_type::ERROR {
            let code = frame.header["code"].as_str().unwrap_or("");
            let batch_id = frame.header["batchId"].as_str().unwrap_or("");
            if code == "bad_stream" || (code == "too_large" && batch_id.is_empty()) {
                tracing::warn!(
                    code,
                    message = frame.header["message"].as_str().unwrap_or(""),
                    "chat2: ephemeral stream frame rejected"
                );
                return FrameOutcome::Continue;
            }
            if let Some(preview) = self.sink.preview()
                && (code.starts_with("preview_") || code.starts_with("bad_preview_"))
            {
                preview.rejected(code);
                return FrameOutcome::Continue; // Never reject a durable batch or start HTTP recovery for preview errors.
            }
        }
        if (0x20..=0x26).contains(&frame.kind) {
            if let Some(preview) = self.sink.preview() {
                preview.receive(&wire::encode(frame.kind, &frame.header, &frame.payload));
            }
            return FrameOutcome::Continue; // Preview does not count as durable business progress.
        }
        match frame.kind {
            frame_type::ROW => {
                let row_header = frame.header.clone();
                let Ok(row) = serde_json::from_value::<wire::RowHeader>(frame.header) else {
                    return FrameOutcome::Redial;
                };
                // Own-device rows can still arrive (live relay of a racing
                // second socket, or a server that ignored excludeOwn) — Loro
                // re-import is a no-op; the cursor advance is what matters.
                // A row beyond cursor+1 proves only that the server has it,
                // not that this client received the missing rows. Keep the
                // cursor honest and ask the session loop to repair the gap.
                let effective = {
                    let mut shared = lock(&self.shared);
                    if row.seq > shared.cursor + 1 {
                        shared.gap_repair = true;
                        tracing::warn!(
                            seq = row.seq,
                            cursor = shared.cursor,
                            "chat2: row gap detected; holding cursor"
                        );
                    } else {
                        shared.cursor = shared.cursor.max(row.seq);
                    }
                    shared.cursor
                };
                match &self.cipher {
                    None => self.sink.apply_row(&frame.payload, effective),
                    Some(cipher) => {
                        let sealing = Sealing {
                            cipher,
                            device: &self.device_id,
                            flags: &self.flags,
                        };
                        match open_row(&sealing, &row_header, &frame.payload) {
                            Some(update) => self.sink.apply_row(&update, effective),
                            None => self.sink.advance_cursor(effective),
                        }
                    }
                }
                let _ = self.events.send(ChatEvent::Applied);
            }
            frame_type::STREAM => {
                if frame.payload.is_empty() {
                    return FrameOutcome::Continue;
                }
                let Ok(stream_hdr) = serde_json::from_value::<wire::StreamHeader>(frame.header)
                else {
                    tracing::warn!("chat2: malformed stream header; dropping ephemeral frame");
                    return FrameOutcome::Continue;
                };
                // Ephemeral delta (W3-4): import idempotently into the live
                // in-memory doc WITHOUT advancing durable cursor or triggering
                // gap repair. Invalid e2e1 envelopes drop cleanly without
                // closing the socket or incrementing durable unreadable_rows.
                match &self.cipher {
                    None => {
                        self.sink.apply_ephemeral(&frame.payload);
                        let _ = self.events.send(ChatEvent::Applied);
                    }
                    Some(cipher) => {
                        let Some(device) = stream_hdr.device.as_deref().filter(|d| !d.is_empty())
                        else {
                            tracing::warn!(
                                chat = cipher.chat_id(),
                                "e2e: ephemeral stream frame missing device header; dropping"
                            );
                            return FrameOutcome::Continue;
                        };
                        match cipher.open_stream(device, &frame.payload) {
                            Ok(update) => {
                                self.sink.apply_ephemeral(&update);
                                let _ = self.events.send(ChatEvent::Applied);
                            }
                            Err(refusal) => {
                                tracing::warn!(
                                    chat = cipher.chat_id(),
                                    device,
                                    reason = refusal.reason(),
                                    "e2e: ephemeral stream frame failed authentication; dropping"
                                );
                            }
                        }
                    }
                }
            }
            frame_type::PEERS => {
                let Ok(peers_hdr) = serde_json::from_value::<wire::PeersHeader>(frame.header)
                else {
                    tracing::warn!("chat2: malformed peers header; ignoring");
                    return FrameOutcome::Continue;
                };
                let next = ChatPeerState {
                    ephemeral: true,
                    peers: peers_hdr.peers,
                    all_ephemeral: peers_hdr.all_ephemeral,
                };
                return self.apply_peer_state(next);
            }
            frame_type::ACK => {
                let Ok(ack) = serde_json::from_value::<wire::AckHeader>(frame.header) else {
                    return FrameOutcome::Redial;
                };
                match acknowledge_durable(&self.shared, self.sink.as_ref(), &ack.batch_id, ack.seq)
                {
                    Ok(()) => {}
                    Err(AckFailure::Protocol(reason)) => {
                        tracing::error!(reason, "chat2: ACK does not fit the queue; redialing");
                        return FrameOutcome::Redial;
                    }
                    // The room has the batch and the cursor moved: the
                    // session goes on (no redial — a redial only replayed
                    // the same failure, forever, in 0.4.12).
                    Err(AckFailure::Sink(err @ AckError::Retry(_))) => {
                        tracing::warn!(error = %err, batch_id = %ack.batch_id,
                            "chat2: ACK not stored locally; batch kept for a retry");
                    }
                    Err(AckFailure::Sink(err @ AckError::Foreign(_))) => {
                        tracing::error!(error = %err, batch_id = %ack.batch_id,
                            "chat2: ACK names a batch of another document; dropped from this queue, its row kept");
                    }
                }
                let _ = self.events.send(ChatEvent::Applied);
            }
            frame_type::PRESENCE => {
                let _ = self.events.send(ChatEvent::Presence);
            }
            frame_type::PROBE_OK => {
                let Ok(probe) = serde_json::from_value::<wire::ProbeOkHeader>(frame.header) else {
                    return FrameOutcome::Redial;
                };
                let mut shared = lock(&self.shared);
                if let Some(server) = &mut shared.server {
                    server.head_seq = server.head_seq.max(probe.head_seq);
                }
                shared.gap_repair |= probe.head_seq > shared.cursor;
            }
            frame_type::ROWS_DONE => {
                let Ok(done) = serde_json::from_value::<wire::RowsDoneHeader>(frame.header) else {
                    return FrameOutcome::Redial;
                };
                let mut shared = lock(&self.shared);
                shared.gap_repair = done.head_seq > shared.cursor;
            }
            frame_type::STATE => {
                // Late duplicate of a hello answer — refresh the server view.
                if self.cipher.is_none() && stub_room(&frame.header).is_some() {
                    // Turned into a stub while joined: the session ends and
                    // the host follows the chat to its room.
                    self.stubbed(false);
                    return FrameOutcome::Redial;
                }
                if let Ok(state) = serde_json::from_value::<wire::StateHeader>(frame.header) {
                    lock(&self.shared).server = Some(state);
                    let next = if state.ephemeral {
                        ChatPeerState {
                            ephemeral: true,
                            peers: state.peers,
                            all_ephemeral: state.all_ephemeral,
                        }
                    } else {
                        ChatPeerState::default()
                    };
                    return self.apply_peer_state(next);
                }
            }
            frame_type::ERROR => {
                self.flags.rejected.fetch_add(1, Relaxed);
                let code = frame.header["code"].as_str().unwrap_or("?").to_string();
                let message = frame.header["message"].as_str().unwrap_or("").to_string();
                let batch_id = frame.header["batchId"].as_str().unwrap_or("");
                lock(&self.shared).in_flight = None;
                match code.as_str() {
                    // Permanent verdicts on a specific batch: retire it, or
                    // it replays on every nudge/reconnect forever — the
                    // wedge class this design exists to kill. The ops stay
                    // in the local doc and travel with the next checkpoint.
                    "too_large" | "empty" | "bad_push" if !batch_id.is_empty() => {
                        let mut shared = lock(&self.shared);
                        let before = shared.pending.len();
                        shared.pending.retain(|p| p.batch_id != batch_id);
                        let dropped = before != shared.pending.len();
                        if !shared.pending.is_empty() {
                            shared.retry_at = Some(tokio::time::Instant::now());
                        }
                        drop(shared);
                        if dropped {
                            tracing::error!(
                                code,
                                batch_id,
                                "chat2: batch permanently rejected — retired \
                                 from the replay queue"
                            );
                            let _ = self.events.send(ChatEvent::PushRejected);
                        }
                    }
                    // Transient: the quota window passes on its own — keep
                    // the batch queued and head-probe on a short clock.
                    "quota" => {
                        let mut shared = lock(&self.shared);
                        shared.in_flight = None;
                        shared.quota_blocked = true;
                        shared.retry_at = Some(tokio::time::Instant::now() + QUOTA_RETRY);
                    }
                    // An unclassified rejection must not leave an unarmed
                    // queue stuck until the user happens to type again.
                    _ => return FrameOutcome::Redial,
                }
                tracing::warn!(code, message, "chat2: server rejected a frame");
            }
            other => {
                // Unknown server frame: tolerate (future protocol additions).
                tracing::debug!(kind = other, "chat2: ignoring unknown frame type");
            }
        }
        FrameOutcome::Continue
    }
}

/// Apply one HTTPS pull response without weakening the Chat2 cursor invariant.
/// The response is a sequence of length-prefixed WS frames. A truncated or
/// malformed response is retryable; rows after a hole are not applied and do
/// not advance the cursor.
#[cfg(test)]
pub(super) async fn http_sync_once(
    transport: &dyn ChatTransport,
    shared: &Arc<Mutex<Shared>>,
    sink: &dyn ChatDocSink,
    fetcher: &dyn CheckpointFetcher,
    events: &broadcast::Sender<ChatEvent>,
) -> Result<(), SyncError> {
    http_sync_once_with(
        transport,
        shared,
        sink,
        fetcher,
        events,
        None,
        &Flags::default(),
    )
    .await
}

/// [`http_sync_once`] with an encrypted chat's sealing hook.
pub(super) async fn http_sync_once_with(
    transport: &dyn ChatTransport,
    shared: &Arc<Mutex<Shared>>,
    sink: &dyn ChatDocSink,
    fetcher: &dyn CheckpointFetcher,
    events: &broadcast::Sender<ChatEvent>,
    sealing: Option<&Sealing<'_>>,
    flags: &Flags,
) -> Result<(), SyncError> {
    // POST pending rows first. A successful ACK retires only that batch; its
    // sequence number is not allowed to jump the receive cursor over
    // interleaved remote rows (the Chat2 P0 invariant). A batch whose ACK
    // could not be stored stops the pushes (order), never the pull: the
    // rows still come in, and the cycle then reports the failure.
    let pending: Vec<(String, Vec<u8>)> = {
        let mut shared = lock(shared);
        for push in shared.pending.iter_mut() {
            if !push.persisted {
                sink.enqueue_outbox(&push.batch_id, &push.bytes)
                    .map_err(SyncError::Protocol)?;
                push.persisted = true;
            }
            push.sent = true;
        }
        shared
            .pending
            .iter()
            .map(|push| (push.batch_id.clone(), push.bytes.clone()))
            .collect()
    };
    let mut retire_failed: Option<SyncError> = None;
    for (batch_id, bytes) in pending {
        let bytes = match sealing {
            None => bytes,
            Some(sealing) => sealing
                .cipher
                .seal_row(&batch_id, sealing.device, &bytes)
                .ok_or_else(|| SyncError::Protocol("e2e: no chat key to seal with".into()))?,
        };
        let ack = transport.push(batch_id.clone(), bytes).await?;
        let value = serde_json::from_str::<serde_json::Value>(&ack)
            .map_err(|e| SyncError::Protocol(format!("chat push bad ack: {e}")))?;
        let ack_batch = value["batchId"]
            .as_str()
            .ok_or_else(|| SyncError::Protocol("chat push ack missing batchId".into()))?;
        if let Some(seq) = value["seq"].as_u64() {
            if ack_batch != batch_id {
                return Err(SyncError::Protocol("chat push ack batchId mismatch".into()));
            }
            match acknowledge_durable(shared, sink, ack_batch, seq) {
                Ok(()) => {}
                Err(AckFailure::Protocol(reason)) => {
                    return Err(SyncError::Protocol(reason.into()));
                }
                Err(AckFailure::Sink(err @ AckError::Foreign(_))) => {
                    tracing::error!(error = %err, batch_id = %ack_batch,
                        "chat2: ACK names a batch of another document; dropped from this queue, its row kept");
                }
                Err(AckFailure::Sink(err @ AckError::Retry(_))) => {
                    tracing::warn!(error = %err, batch_id = %ack_batch,
                        "chat2: ACK not stored locally; batch kept for a retry");
                    retire_failed = Some(SyncError::Protocol(err.to_string()));
                    break;
                }
            }
        } else {
            return Err(SyncError::Protocol("chat push ack missing seq".into()));
        }
        let _ = events.send(ChatEvent::Applied);
    }

    let mut cursor = lock(shared).cursor;
    let body = transport.fetch_rows(cursor).await?;
    if body.len() > MAX_HTTP_PULL_BYTES {
        return Err(SyncError::Protocol("chat pull response too large".into()));
    }
    let mut frames = Vec::new();
    let mut offset = 0usize;
    while offset < body.len() {
        if body.len() - offset < 4 {
            return Err(SyncError::Protocol(
                "chat pull truncated frame length".into(),
            ));
        }
        let len = u32::from_le_bytes([
            body[offset],
            body[offset + 1],
            body[offset + 2],
            body[offset + 3],
        ]) as usize;
        offset += 4;
        if len == 0 || len > body.len() - offset {
            return Err(SyncError::Protocol("chat pull truncated frame".into()));
        }
        let frame = wire::decode(&body[offset..offset + len])
            .ok_or_else(|| SyncError::Protocol("chat pull malformed frame".into()))?;
        frames.push(frame);
        offset += len;
    }
    let Some(state_frame) = frames.first() else {
        return Err(SyncError::Protocol("chat pull missing state".into()));
    };
    if state_frame.kind != frame_type::STATE {
        return Err(SyncError::Protocol("chat pull state is not first".into()));
    }
    let state = serde_json::from_value::<wire::StateHeader>(state_frame.header.clone())
        .map_err(|e| SyncError::Protocol(format!("chat pull bad state: {e}")))?;
    if sealing.is_none() && stub_room(&state_frame.header).is_some() {
        use std::sync::atomic::Ordering::Relaxed;
        if !flags.stubbed.swap(true, Relaxed) {
            tracing::info!("chat2: the room is an encrypted chat's stub; leaving it");
        }
        let _ = events.send(ChatEvent::Stubbed);
        return Err(SyncError::Protocol("chat2: stub room".into()));
    }
    lock(shared).server = Some(state);
    if cursor > state.head_seq {
        lock(shared).cursor = 0;
        cursor = 0;
        let _ = events.send(ChatEvent::ServerReset);
    }
    let advertised = sealing
        .and_then(|sealing| open_state_frontier(sealing.cipher, &state, &state_frame.payload));
    let contained = state.checkpoint_size == 0
        || match (sealing, &advertised) {
            (None, _) => sink.contains_frontier(&state_frame.payload),
            (Some(_), Some(open)) => sink.contains_frontier(&open.frontier),
            (Some(_), None) => false,
        };
    let plan = plan_catch_up(cursor, &state, contained);
    let after = match plan {
        CatchUpPlan::RowsOnly { after } => after,
        CatchUpPlan::CheckpointThenRows { after } => {
            let bytes = tokio::time::timeout(CHECKPOINT_FETCH_DEADLINE, fetcher.fetch())
                .await
                .map_err(|_| SyncError::Protocol("chat checkpoint pull timed out".into()))??;
            let bytes = match sealing {
                None => bytes,
                Some(sealing) => sealing
                    .cipher
                    .open_checkpoint(state.checkpoint_seq, &bytes, advertised.as_ref())
                    .map_err(|refusal| {
                        SyncError::Protocol(format!(
                            "e2e: checkpoint refused: {}",
                            refusal.reason()
                        ))
                    })?,
            };
            sink.apply_checkpoint(&bytes, state.checkpoint_seq)
                .map_err(SyncError::Loro)?;
            let mut shared_state = lock(shared);
            shared_state.cursor = shared_state.cursor.max(state.checkpoint_seq);
            drop(shared_state);
            let _ = events.send(ChatEvent::Applied);
            after
        }
    };
    if lock(shared).cursor < after {
        lock(shared).cursor = after;
        // A contained checkpoint may let us skip older rows. Persist that
        // cursor movement with the unchanged local document so restart does
        // not repeat the same HTTP pull forever.
        sink.advance_cursor(after);
    }
    let mut applied = false;
    for frame in frames.into_iter().skip(1) {
        if frame.kind == frame_type::ROWS_DONE {
            continue;
        }
        if frame.kind != frame_type::ROW {
            continue;
        }
        let row = serde_json::from_value::<wire::RowHeader>(frame.header.clone())
            .map_err(|e| SyncError::Protocol(format!("chat pull bad row: {e}")))?;
        let current = lock(shared).cursor;
        if row.seq <= current {
            continue;
        }
        if row.seq != current + 1 {
            tracing::warn!(
                cursor = current,
                seq = row.seq,
                "chat HTTPS pull found a row gap"
            );
            break;
        }
        match sealing {
            None => sink.apply_row(&frame.payload, row.seq),
            Some(sealing) => match open_row(sealing, &frame.header, &frame.payload) {
                Some(update) => sink.apply_row(&update, row.seq),
                None => sink.advance_cursor(row.seq),
            },
        }
        lock(shared).cursor = row.seq;
        applied = true;
    }
    if applied {
        let _ = events.send(ChatEvent::Applied);
    }
    match retire_failed {
        Some(err) => Err(err),
        None => Ok(()),
    }
}
