//! A run that ends never overwrites the status of the run dispatched after it
//! (F2-6, docs/development/flaky-tests.md). A run's end-of-run bookkeeping
//! removes its handle and then writes its final status; a send landing between
//! the two starts a new run whose Working the old run's Idle used to replace,
//! so the chat showed Idle while its run was working.

use crate::support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use tokio::sync::mpsc;

use cypher_engine::FinishPoint;
use cypher_proto::{AgentEvent, HarnessId, SessionStatus};

use support::{run_request, status};

const CHAT: &str = "chat-handover";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_dispatched_while_the_last_one_finishes_keeps_its_status() {
    // "first" completes at once; "second" streams what the test feeds it.
    let (feed, feed_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let feed_rx = Mutex::new(Some(feed_rx));
    let harness = support::TestHarness::new(HarnessId::Mock, "Handover", move |request, _| {
        if request.prompt == "second" {
            let feed = feed_rx.lock().unwrap().take().expect("one second run");
            return Ok(futures::stream::unfold(feed, |mut feed| async move {
                feed.recv().await.map(|event| (Ok(event), feed))
            })
            .boxed());
        }
        // "first", and the auto-titler's throwaway run.
        support::script(vec![support::done("hs-handover")])
    });
    let rig = support::rig(harness);

    // Hold the first run's bookkeeping after its handle is removed and
    // before its final status is written; report every step.
    let (points_tx, mut points) = mpsc::unbounded_channel::<FinishPoint>();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let held = AtomicBool::new(false);
    rig.core
        .sessions
        .set_finish_hook(Arc::new(move |chat, point| {
            if chat != CHAT {
                return;
            }
            let _ = points_tx.send(point);
            if point == FinishPoint::Removed && !held.swap(true, Ordering::SeqCst) {
                let _ = release_rx.lock().unwrap().recv();
            }
        }));

    rig.core
        .sessions
        .dispatch(CHAT, HarnessId::Mock, run_request("first"), None)
        .await
        .expect("first dispatch");
    assert_eq!(points.recv().await, Some(FinishPoint::Removed));

    // The owner sends again inside the window.
    rig.core
        .sessions
        .dispatch(CHAT, HarnessId::Mock, run_request("second"), None)
        .await
        .expect("second dispatch");
    assert_eq!(status(&rig.core, CHAT), Some(SessionStatus::Working));

    release.send(()).unwrap();
    assert_eq!(points.recv().await, Some(FinishPoint::Done));
    assert_eq!(
        status(&rig.core, CHAT),
        Some(SessionStatus::Working),
        "the first run's end overwrote the second run's status"
    );
    assert!(rig.core.sessions.has_run(CHAT));

    // The second run's own end still settles the row.
    feed.send(support::done("hs-handover")).unwrap();
    support::wait_eq(
        "the second run's end",
        || status(&rig.core, CHAT),
        Some(SessionStatus::Idle),
    )
    .await;
    rig.core.shutdown().await;
}
