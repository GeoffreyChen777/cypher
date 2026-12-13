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
