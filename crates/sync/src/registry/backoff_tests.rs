//! The reconnect backoff holds whoever wakes the actor (agy round 8, step 2b).
//!
//! With the Edge refusing connections, a dev engine's registry client dialed
//! hundreds of times a second: a nudge or a re-run HTTPS cycle ended the
//! backoff wait and the loop redialed at once, on an unchanged backoff. A
//! dial that fails faster than the HTTPS cycle finds that cycle still in
//! flight, which queues a re-run, whose end ended the next wait — and so on.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// A dial that is refused at once, counted.
#[derive(Default)]
struct Refusing {
    dials: AtomicUsize,
}

impl TextConnector for Refusing {
    fn connect(&self) -> BoxFuture<'static, Result<TextPipe, SyncError>> {
        self.dials.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(SyncError::WebSocket("Connection refused".into())) })
    }
}

/// An HTTPS endpoint that also fails, a little slower than the dial — the
/// shape of a dead loopback Edge (the dial is refused in the kernel, the
/// HTTPS request goes through the client stack first).
#[derive(Default)]
struct SlowFailing {
    cycles: AtomicUsize,
}

const HTTPS_FAILS_AFTER: Duration = Duration::from_millis(5);

impl RegistryTransport for SlowFailing {
    fn fetch(&self, _since: u64) -> BoxFuture<'static, Result<String, SyncError>> {
        self.cycles.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            tokio::time::sleep(HTTPS_FAILS_AFTER).await;
            Err(SyncError::WebSocket("Connection refused".into()))
        })
    }

    fn push(&self, _body: String) -> BoxFuture<'static, Result<String, SyncError>> {
        Box::pin(async {
            tokio::time::sleep(HTTPS_FAILS_AFTER).await;
            Err(SyncError::WebSocket("Connection refused".into()))
        })
    }
}

async fn offline_client() -> (RegistryClient, Arc<Refusing>, Arc<SlowFailing>) {
    let connector = Arc::new(Refusing::default());
    let transport = Arc::new(SlowFailing::default());
    let doc = Arc::new(Mutex::new(RegistryDoc::new("dev-a")));
    let client = RegistryClient::connect_with_transport(
        connector.clone(),
        doc,
        "dev-a",
        RegistryTuning::default(),
        Some(transport.clone()),
    )
    .await
    .expect("an HTTPS-backed client is ready before its first dial");
    (client, connector, transport)
}

/// Dials the backoff allows from t=0 through `window`: one at once, then
/// one after each wait of 250 ms, 500 ms, 1 s, … (capped).
fn dials_allowed(window: Duration) -> usize {
    let mut at = Duration::ZERO;
    let mut wait = BACKOFF_BASE;
    let mut dials = 1;
    while at + wait <= window {
        at += wait;
        wait = (wait * 2).min(BACKOFF_CAP);
        dials += 1;
    }
    dials
}

#[tokio::test(start_paused = true)]
async fn a_refused_dial_backs_off_while_its_https_cycle_reruns() {
    let (client, connector, transport) = offline_client().await;
    let window = Duration::from_secs(4);
    tokio::time::sleep(window).await;
    let dials = connector.dials.load(Ordering::SeqCst);
    assert!(
        dials <= dials_allowed(window),
        "{dials} dials in {window:?} with the Edge refusing; the backoff allows {}",
        dials_allowed(window)
    );
    assert!(
        transport.cycles.load(Ordering::SeqCst) >= 1,
        "the HTTPS fallback still runs"
    );
    client.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn local_writes_during_a_backoff_go_over_https_without_redialing() {
    let (client, connector, transport) = offline_client().await;
    let window = Duration::from_secs(4);
    let step = Duration::from_millis(100);
    let mut elapsed = Duration::ZERO;
    while elapsed < window {
        client.nudge();
        tokio::time::sleep(step).await;
        elapsed += step;
    }
    let dials = connector.dials.load(Ordering::SeqCst);
    assert!(
        dials <= dials_allowed(window),
        "{dials} dials in {window:?} under a write every {step:?}; the backoff allows {}",
        dials_allowed(window)
    );
    // Each write is still served at once, over HTTPS.
    assert!(
        transport.cycles.load(Ordering::SeqCst) >= 30,
        "writes during the backoff must each reach the HTTPS path, got {}",
        transport.cycles.load(Ordering::SeqCst)
    );
    client.shutdown().await;
}

async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

/// A connector that accepts, answers `hello` with `state`, and closes the
/// socket after `hold` (testing G1a healthy-session threshold).
struct ScriptedSessions {
    dials: AtomicUsize,
    holds: Mutex<std::collections::VecDeque<Duration>>,
}

impl ScriptedSessions {
    fn new(holds: Vec<Duration>) -> Arc<Self> {
        Arc::new(Self {
            dials: AtomicUsize::new(0),
            holds: Mutex::new(holds.into()),
        })
    }
}

impl TextConnector for ScriptedSessions {
    fn connect(&self) -> BoxFuture<'static, Result<TextPipe, SyncError>> {
        self.dials.fetch_add(1, Ordering::SeqCst);
        let hold = lock(&self.holds).pop_front().unwrap_or(Duration::ZERO);
        Box::pin(async move {
            let (c_out_tx, mut s_in_rx) = mpsc::channel::<String>(16);
            let (s_out_tx, c_in_rx) = mpsc::channel::<String>(16);
            tokio::spawn(async move {
                let _hello = s_in_rx.recv().await;
                let _ = s_out_tx
                    .send(
                        r#"{"t":"state","seq":1,"full":true,"gcFloor":0,"rows":[],"presence":{}}"#
                            .into(),
                    )
                    .await;
                if !hold.is_zero() {
                    let deadline = tokio::time::Instant::now() + hold;
                    // Drain inbound frames (like 15s keepalive pings) until
                    // `deadline` without calling `sleep(` (test sleep lint).
                    while let Ok(Some(frame)) =
                        tokio::time::timeout_at(deadline, s_in_rx.recv()).await
                    {
                        if frame == "ping" {
                            let _ = s_out_tx.send("pong".into()).await;
                        }
                    }
                }
            });
            Ok(TextPipe::new(c_out_tx, c_in_rx))
        })
    }
}

async fn advance_stepped(total: Duration, step: Duration) {
    let mut elapsed = Duration::ZERO;
    while elapsed < total {
        let delta = step.min(total - elapsed);
        tokio::time::advance(delta).await;
        settle().await;
        elapsed += delta;
    }
}

/// G1a: a registry session that joins and immediately drops (< HEALTHY_SESSION)
/// must NOT reset backoff to 250ms; only a session lasting >= HEALTHY_SESSION
/// resets backoff.
#[tokio::test(start_paused = true)]
async fn short_registry_sessions_escalate_backoff_until_a_healthy_session() {
    let connector = ScriptedSessions::new(vec![Duration::ZERO; 30]);
    let doc = Arc::new(Mutex::new(RegistryDoc::new("dev-a")));
    let client = RegistryClient::connect_with_tuned(
        connector.clone(),
        doc,
        "dev-a",
        RegistryTuning::default(),
    )
    .await
    .expect("first join succeeds");
    // Step 5 seconds: with escalation (250ms, 500ms, 1s, 2s, 4s ±20%),
    // at most 5 dials can fit instead of ~16-20 dials at a fixed 250ms.
    advance_stepped(Duration::from_secs(5), Duration::from_millis(50)).await;
    let short_dials = connector.dials.load(Ordering::SeqCst);
    assert!(
        (3..=6).contains(&short_dials),
        "short flapping sessions must back off instead of looping every 250ms, got {short_dials}"
    );
    client.shutdown().await;

    // Now verify a session lasting >= HEALTHY_SESSION resets backoff back to
    // BACKOFF_BASE (redials within ~300ms after dropping, even after prior escalations).
    let connector = ScriptedSessions::new(vec![
        Duration::ZERO,
        Duration::ZERO,
        Duration::ZERO,
        HEALTHY_SESSION + Duration::from_secs(1),
        Duration::from_secs(60),
    ]);
    let doc = Arc::new(Mutex::new(RegistryDoc::new("dev-b")));
    let client = RegistryClient::connect_with_tuned(
        connector.clone(),
        doc,
        "dev-b",
        RegistryTuning::default(),
    )
    .await
    .expect("first join succeeds");
    // Step through the first three short sessions until the 4th (healthy) session connects.
    for _ in 0..80 {
        if connector.dials.load(Ordering::SeqCst) == 4 {
            break;
        }
        tokio::time::advance(Duration::from_millis(50)).await;
        settle().await;
    }
    assert_eq!(connector.dials.load(Ordering::SeqCst), 4);
    // Stay connected past HEALTHY_SESSION until session 4 closes, then advance
    // just past BACKOFF_BASE * 1.2 (300ms) — backoff was reset, so dial 5 lands.
    advance_stepped(
        HEALTHY_SESSION + Duration::from_secs(1),
        Duration::from_secs(1),
    )
    .await;
    advance_stepped(Duration::from_millis(350), Duration::from_millis(50)).await;
    assert_eq!(
        connector.dials.load(Ordering::SeqCst),
        5,
        "a healthy session (>= 30s) resets backoff to BACKOFF_BASE"
    );
    client.shutdown().await;
}

/// G1b: sibling-dial `Waited::Online` wakes are rate-limited to at most once
/// per 10 seconds per actor so a flapping sibling cannot tight-loop dials.
#[tokio::test(start_paused = true)]
async fn online_wakes_are_rate_limited_to_once_per_ten_seconds() {
    let (client, connector, _transport) = offline_client().await;
    settle().await;
    // Step through 7 failed-dial backoffs (250ms -> 500ms -> 1s -> 2s -> 4s ->
    // 8s -> 16s -> 30s) so the actor is parked in a 24..36s wait (> 10s).
    for _ in 0..7 {
        tokio::time::advance(Duration::from_secs(20)).await;
        settle().await;
    }
    let before = connector.dials.load(Ordering::SeqCst);
    assert!(before >= 7, "expected escalated backoff, got {before}");

    // First sibling dial wakes us immediately.
    cypher_net::wake::notify_online();
    settle().await;
    assert_eq!(
        connector.dials.load(Ordering::SeqCst),
        before + 1,
        "first sibling wake is honored"
    );

    // Repeated sibling dials over the next 9 seconds are ignored (still well
    // below the 24..36s jittered BACKOFF_CAP).
    for _ in 0..9 {
        tokio::time::advance(Duration::from_secs(1)).await;
        cypher_net::wake::notify_online();
        settle().await;
    }
    assert_eq!(
        connector.dials.load(Ordering::SeqCst),
        before + 1,
        "flapping sibling within 10s must not trigger extra dials"
    );

    // Once 10s has elapsed since the honored wake, the next wake IS honored.
    tokio::time::advance(Duration::from_secs(2)).await;
    cypher_net::wake::notify_online();
    settle().await;
    assert_eq!(
        connector.dials.load(Ordering::SeqCst),
        before + 2,
        "sibling wake after 10s cooldown is honored"
    );
    client.shutdown().await;
}

/// A counting HTTPS transport for RegistryClient tests.
#[derive(Default)]
struct CountingRegistryTransport {
    fetches: AtomicUsize,
}

impl RegistryTransport for CountingRegistryTransport {
    fn fetch(&self, _since: u64) -> BoxFuture<'static, Result<String, SyncError>> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Ok(r#"{"seq":1,"full":false,"gcFloor":0,"rows":[],"presence":{}}"#.to_string())
        })
    }

    fn push(&self, _body: String) -> BoxFuture<'static, Result<String, SyncError>> {
        Box::pin(async { Ok(r#"{"batch":"b","seq":1}"#.to_string()) })
    }
}

struct QueueTextConnector {
    pipes: Mutex<std::collections::VecDeque<TextPipe>>,
}

impl QueueTextConnector {
    fn new(pipes: Vec<TextPipe>) -> Arc<Self> {
        Arc::new(Self {
            pipes: Mutex::new(pipes.into()),
        })
    }
}

impl TextConnector for QueueTextConnector {
    fn connect(&self) -> BoxFuture<'static, Result<TextPipe, SyncError>> {
        let pipe = lock(&self.pipes).pop_front();
        Box::pin(async move { pipe.ok_or_else(|| SyncError::WebSocket("no pipe".into())) })
    }
}

fn text_pipe_pair() -> (TextPipe, mpsc::Sender<String>, mpsc::Receiver<String>) {
    let (c_tx, s_rx) = mpsc::channel::<String>(16);
    let (s_tx, c_rx) = mpsc::channel::<String>(16);
    (TextPipe::new(c_tx, c_rx), s_tx, s_rx)
}

#[tokio::test(start_paused = true)]
async fn registry_manual_probe_honors_focus_probe_quiet_and_skips_in_flight() {
    let (pipe, s_tx, mut s_rx) = text_pipe_pair();
    let server = tokio::spawn(async move {
        let hello = s_rx.recv().await.unwrap();
        assert!(hello.contains(r#""t":"hello""#), "{hello}");
        s_tx.send(
            r#"{"t":"state","seq":1,"full":true,"gcFloor":0,"rows":[],"presence":{}}"#.into(),
        )
        .await
        .unwrap();
        (s_tx, s_rx)
    });

    let doc = Arc::new(Mutex::new(RegistryDoc::new("dev-a")));
    let client = RegistryClient::connect_with_tuned(
        QueueTextConnector::new(vec![pipe]),
        doc,
        "dev-a",
        RegistryTuning::default(),
    )
    .await
    .unwrap();
    let (s_tx, mut s_rx) = server.await.unwrap();
    settle().await;

    // Immediately after join (0s) and at 29s: manual probe is ignored.
    client.probe();
    settle().await;
    assert_eq!(client.stats().probes, 0);
    assert!(s_rx.try_recv().is_err());

    tokio::time::advance(FOCUS_PROBE_QUIET_DEFAULT - Duration::from_secs(1)).await;
    settle().await;
    client.probe();
    settle().await;
    assert_eq!(client.stats().probes, 0);
    assert!(s_rx.try_recv().is_err());

    // At 30s: manual probe sends one frame.
    tokio::time::advance(Duration::from_secs(1)).await;
    settle().await;
    client.probe();
    settle().await;
    let frame = s_rx.try_recv().expect("probe frame sent at 30s");
    assert!(frame.contains(r#""t":"probe""#), "{frame}");
    assert_eq!(client.stats().probes, 1);

    // While probe is still in flight (`probe_deadline.is_some()`), a second
    // manual probe is skipped.
    tokio::time::advance(Duration::from_secs(1)).await;
    settle().await;
    client.probe();
    settle().await;
    assert_eq!(client.stats().probes, 1);
    assert!(s_rx.try_recv().is_err());

    // probe-ok refreshes `last_frame` and clears `probe_deadline`; immediate
    // follow-up probe is suppressed until another 30s passes.
    s_tx.send(r#"{"t":"probe-ok","seq":1}"#.into())
        .await
        .unwrap();
    settle().await;
    client.probe();
    settle().await;
    assert_eq!(client.stats().probes, 1);
    assert!(s_rx.try_recv().is_err());

    tokio::time::advance(FOCUS_PROBE_QUIET_DEFAULT).await;
    settle().await;
    client.probe();
    settle().await;
    let second = s_rx.try_recv().expect("second probe sent after 30s");
    assert!(second.contains(r#""t":"probe""#), "{second}");
    assert_eq!(client.stats().probes, 2);

    drop(s_tx);
    client.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn registry_system_wake_reconnects_hedged_on_fresh_backoff_and_drains_stale_wakes() {
    let (wake_tx, wake_rx) = broadcast::channel(4);
    let (p1, s1_tx, mut s1_rx) = text_pipe_pair();
    let (p2, s2_tx, mut s2_rx) = text_pipe_pair();
    let (p3, s3_tx, mut s3_rx) = text_pipe_pair();
    let (p4, s4_tx, mut s4_rx) = text_pipe_pair();
    let (p5, s5_tx, mut s5_rx) = text_pipe_pair();
    let (p1_hello_tx, p1_hello_rx) = oneshot::channel();
    let (p1_proceed_tx, p1_proceed_rx) = oneshot::channel();
    let (s4_ready_tx, s4_ready_rx) = oneshot::channel();

    let server = tokio::spawn(async move {
        // Session 1: pause during handshake so the test can flood stale/lagged
        // wakes before steady_state begins, then stay alive until drop.
        let _ = s1_rx.recv().await;
        let _ = p1_hello_tx.send(());
        let _ = p1_proceed_rx.await;
        let state = r#"{"t":"state","seq":1,"full":false,"gcFloor":0,"rows":[],"presence":{}}"#;
        s1_tx.send(state.into()).await.unwrap();
        // Wait for the test to verify stale wakes did NOT kill session 1, then
        // drop sessions 1..3 rapidly to escalate backoff.
        let _ = tokio::time::timeout(Duration::from_secs(5), s1_rx.recv()).await;
        drop((s1_tx, s1_rx));

        let _ = s2_rx.recv().await;
        s2_tx.send(state.into()).await.unwrap();
        drop((s2_tx, s2_rx));

        let _ = s3_rx.recv().await;
        s3_tx.send(state.into()).await.unwrap();
        drop((s3_tx, s3_rx));

        // Session 4 stays open until system wake tears it down (< 30s).
        let _ = s4_rx.recv().await;
        s4_tx.send(state.into()).await.unwrap();
        let _ = s4_ready_tx.send(());
        let _ = s4_rx.recv().await;
        drop((s4_tx, s4_rx));

        // Session 5 is the post-wake hedged reconnect.
        let _ = s5_rx.recv().await;
        s5_tx.send(state.into()).await.unwrap();
        (s5_tx, s5_rx)
    });

    // Warm doc (cursor = 1) so C1 hedging applies on start and reconnect.
    let doc = Arc::new(Mutex::new(RegistryDoc::new("dev-a")));
    lock(&doc).apply_state(1, true, 0, vec![]);
    let transport = Arc::new(CountingRegistryTransport::default());
    let client = RegistryClient::connect_with_transport_and_wake(
        QueueTextConnector::new(vec![p1, p2, p3, p4, p5]),
        doc,
        "dev-a",
        RegistryTuning::default(),
        Some(transport.clone()),
        Some(wake_rx),
    )
    .await
    .unwrap();

    p1_hello_rx.await.unwrap();
    // Flood > channel capacity (4) before steady_state starts.
    for _ in 0..6 {
        let _ = wake_tx.send(());
    }
    let _ = p1_proceed_tx.send(());
    settle().await;
    assert!(client.stats().connected);

    // Stay in session 1 for 4s: none of the stale/lagged wakes may kill it.
    tokio::time::advance(Duration::from_secs(4)).await;
    settle().await;
    assert!(client.stats().connected);
    assert_eq!(
        client.stats().disconnects,
        0,
        "stale/lagged wakes before steady_state must be drained"
    );

    // Let session 1 close at 5s and sessions 2 & 3 flap rapidly so backoff
    // escalates before session 4 connects.
    let mut s4_ready = std::pin::pin!(s4_ready_rx);
    for _ in 0..80 {
        if s4_ready.as_mut().try_recv().is_ok() {
            break;
        }
        tokio::time::advance(Duration::from_millis(100)).await;
        settle().await;
    }
    settle().await;
    assert!(client.stats().connected);
    let rejoins_before_wake = client.stats().rejoins;
    assert_eq!(rejoins_before_wake, 4);
    assert_eq!(transport.fetches.load(Ordering::SeqCst), 0);

    // Fire a system wake after only 2s in session 4 (< HEALTHY_SESSION = 30s).
    tokio::time::advance(Duration::from_secs(2)).await;
    settle().await;
    wake_tx.send(()).unwrap();
    settle().await;

    // Fresh backoff (<= 300ms) reconnects session 5 inside C1's 1.5s hedge,
    // issuing zero unhedged HTTPS fetches.
    tokio::time::advance(Duration::from_millis(350)).await;
    settle().await;
    let _s5 = tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("post-wake registry reconnect should use fresh backoff")
        .unwrap();
    settle().await;
    assert!(client.stats().connected);
    assert_eq!(client.stats().rejoins, rejoins_before_wake + 1);
    assert_eq!(
        transport.fetches.load(Ordering::SeqCst),
        0,
        "post-wake hedged registry reconnect must not fire unhedged HTTPS fetch"
    );
    client.shutdown().await;
}

/// W3-5: `RegistryClient::presence()` uses the 180s safety TTL when
/// `conn_presence` is active and `!legacy_peers`, expires immediately on
/// `presence_gone`, and drops back to the 30s TTL when `presence_mode` flips
/// `legacyPeers -> true`.
#[tokio::test(start_paused = true)]
async fn conn_presence_uses_180s_ttl_when_relaxed_immediate_gone_and_30s_with_legacy_peers() {
    struct HandDriven(Mutex<Option<TextPipe>>);
    impl TextConnector for HandDriven {
        fn connect(&self) -> BoxFuture<'static, Result<TextPipe, SyncError>> {
            let pipe = lock(&self.0).take();
            Box::pin(async move { pipe.ok_or(SyncError::Closed) })
        }
    }

    let (c_out_tx, mut s_in_rx) = mpsc::channel::<String>(16);
    let (s_out_tx, c_in_rx) = mpsc::channel::<String>(16);
    let connector = Arc::new(HandDriven(Mutex::new(Some(TextPipe::new(
        c_out_tx, c_in_rx,
    )))));

    let server = tokio::spawn(async move {
        let hello = s_in_rx.recv().await.expect("hello");
        let parsed: serde_json::Value = serde_json::from_str(&hello).unwrap();
        assert!(
            parsed["caps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "conn_presence")
        );
        s_out_tx
            .send(
                r#"{"t":"state","seq":1,"full":true,"gcFloor":0,"rows":[],"presence":{"peer-b":1000},"connPresence":true,"legacyPeers":false}"#
                    .into(),
            )
            .await
            .unwrap();
        (s_out_tx, s_in_rx)
    });

    let doc = Arc::new(Mutex::new(RegistryDoc::new("dev-a")));
    let client =
        RegistryClient::connect_with_tuned(connector, doc, "dev-a", RegistryTuning::default())
            .await
            .expect("connects");
    let (s_out_tx, _s_in_rx) = server.await.unwrap();

    assert_eq!(
        client.presence_mode(),
        PresenceMode {
            conn_presence: true,
            legacy_peers: false,
        }
    );
    assert_eq!(client.presence().get("peer-b").copied(), Some(1000));

    // At +100s (> 30s legacy TTL, < 180s conn_presence safety TTL), peer-b is still live.
    advance_stepped(Duration::from_secs(100), Duration::from_secs(20)).await;
    assert_eq!(
        client.presence().get("peer-b").copied(),
        Some(1000),
        "relaxed conn_presence must keep peer live past 30s up to 180s"
    );

    // Past 180s safety TTL, peer-b expires.
    advance_stepped(Duration::from_secs(81), Duration::from_secs(20)).await;
    assert!(
        !client.presence().contains_key("peer-b"),
        "peer must expire after 180s safety TTL"
    );

    // Fresh presence beat then immediate `presence_gone`: removed at once with 0 disconnects.
    s_out_tx
        .send(r#"{"t":"presence","device":"peer-b","at":2000}"#.into())
        .await
        .unwrap();
    settle().await;
    assert_eq!(client.presence().get("peer-b").copied(), Some(2000));
    assert!(!client.is_peer_gone("peer-b"));

    s_out_tx
        .send(r#"{"t":"presence_gone","device":"peer-b","at":2500}"#.into())
        .await
        .unwrap();
    settle().await;
    assert!(!client.presence().contains_key("peer-b"));
    assert!(client.is_peer_gone("peer-b"));
    assert_eq!(client.stats().disconnects, 0);

    // Flip legacyPeers -> true: TTL tightens back to 30s.
    s_out_tx
        .send(r#"{"t":"presence","device":"peer-c","at":3000}"#.into())
        .await
        .unwrap();
    s_out_tx
        .send(r#"{"t":"presence_mode","legacyPeers":true}"#.into())
        .await
        .unwrap();
    settle().await;
    assert_eq!(
        client.presence_mode(),
        PresenceMode {
            conn_presence: true,
            legacy_peers: true,
        }
    );
    assert_eq!(client.presence().get("peer-c").copied(), Some(3000));

    advance_stepped(Duration::from_secs(31), Duration::from_secs(10)).await;
    assert!(
        !client.presence().contains_key("peer-c"),
        "legacyPeers=true must enforce 30s legacy presence TTL"
    );
    assert_eq!(client.stats().disconnects, 0);

    client.shutdown().await;
}

/// Best-effort presence beats must drop via `try_send` when `pipe.tx` is full
/// instead of blocking `RegistryActor` or disconnecting the live session.
#[tokio::test(start_paused = true)]
async fn presence_drops_when_pipe_tx_full_without_blocking_actor_or_disconnecting() {
    let (pipe, s_tx, mut s_rx) = text_pipe_pair();
    let server = tokio::spawn(async move {
        let _hello = s_rx.recv().await.unwrap();
        s_tx.send(
            r#"{"t":"state","seq":1,"full":true,"gcFloor":0,"rows":[],"presence":{}}"#.into(),
        )
        .await
        .unwrap();
        (s_tx, s_rx)
    });

    let doc = Arc::new(Mutex::new(RegistryDoc::new("dev-a")));
    let client = RegistryClient::connect_with_tuned(
        QueueTextConnector::new(vec![pipe]),
        doc,
        "dev-a",
        RegistryTuning::default(),
    )
    .await
    .unwrap();
    let (s_tx, _s_rx_unread) = server.await.unwrap();
    settle().await;

    // Stop draining `s_rx` and send more presence beats than `pipe.tx` capacity (16).
    for i in 1..=25i64 {
        client.set_presence(i * 1000);
        settle().await;
    }

    // Actor must stay responsive to inbound frames and remain connected.
    s_tx.send(r#"{"t":"presence","device":"peer-z","at":9000}"#.into())
        .await
        .unwrap();
    settle().await;
    assert_eq!(client.presence().get("peer-z").copied(), Some(9000));
    assert!(client.stats().connected);
    assert_eq!(client.stats().disconnects, 0);

    tokio::time::timeout(Duration::from_secs(2), client.shutdown())
        .await
        .expect("shutdown must not block when pipe.tx is full");
}

/// When the server stops reading and TCP writes stall, `registry::pump` exits
/// within `write_timeout` (far before `silence_lease`) and closes `in_rx`.
#[tokio::test]
async fn registry_pump_exits_within_write_timeout_when_uplink_stalls() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(s).await.unwrap();
        let (_sink, _stream_unread) = ws.split();
        let _ = tokio::time::timeout(Duration::from_secs(30), std::future::pending::<()>()).await;
    });

    let url = format!("ws://{addr}/registry/ws?token=tok");
    let ws = cypher_net::dial::connect_ws(&url).await.unwrap();
    let (out_tx, out_rx) = mpsc::channel::<String>(64);
    let (in_tx, mut in_rx) = mpsc::channel::<String>(64);
    let pump_task = tokio::spawn(pump_with_timeouts(
        ws,
        out_rx,
        in_tx,
        PumpTimeouts {
            ping_interval: Duration::from_secs(30),
            silence_lease: Duration::from_secs(30),
            write_timeout: Duration::from_millis(150),
            close_timeout: Duration::from_millis(100),
        },
    ));

    let flooder = tokio::spawn(async move {
        let chunk = "y".repeat(64 * 1024);
        for _ in 0..512 {
            if out_tx.send(chunk.clone()).await.is_err() {
                break;
            }
        }
    });

    tokio::time::timeout(Duration::from_secs(3), pump_task)
        .await
        .expect("registry pump must exit on write_timeout well before 30s silence_lease")
        .unwrap();
    assert!(
        in_rx.recv().await.is_none(),
        "in_rx must close once pump exits"
    );

    flooder.abort();
    server.abort();
}

/// Dropping a `TextPipe` immediately aborts its owned WebSocket pump task so a
/// stalled socket cannot leak across reconnects or shutdown.
#[tokio::test]
async fn dropping_text_pipe_immediately_aborts_pump() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(s).await.unwrap();
        let (_sink, _stream_unread) = ws.split();
        let _ = tokio::time::timeout(Duration::from_secs(30), std::future::pending::<()>()).await;
    });

    let url = format!("ws://{addr}/registry/ws?token=tok");
    let ws = cypher_net::dial::connect_ws(&url).await.unwrap();
    let (out_tx, out_rx) = mpsc::channel::<String>(64);
    let (in_tx, in_rx) = mpsc::channel::<String>(64);
    let pump_task = tokio::spawn(pump_with_timeouts(
        ws,
        out_rx,
        in_tx,
        PumpTimeouts {
            ping_interval: Duration::from_secs(60),
            silence_lease: Duration::from_secs(60),
            write_timeout: Duration::from_secs(60),
            close_timeout: Duration::from_secs(2),
        },
    ));
    let pipe = TextPipe::with_pump(out_tx, in_rx, pump_task.abort_handle());

    drop(pipe);
    let join = tokio::time::timeout(Duration::from_secs(1), pump_task)
        .await
        .expect("dropping TextPipe must abort pump immediately");
    assert!(
        join.expect_err("pump task should be cancelled")
            .is_cancelled()
    );

    server.abort();
}
