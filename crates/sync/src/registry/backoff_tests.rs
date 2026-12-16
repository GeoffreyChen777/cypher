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
            Ok(TextPipe {
                tx: c_out_tx,
                rx: c_in_rx,
            })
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
