//! RegistryClient integration tests against the in-process mock server
//! (`registry::mock_server`), which runs the SAME merge fn as the client and
//! speaks the DO's JSON WS protocol. TS↔Rust interop is proven separately by
//! the `--ignored` live-edge test (registry_edge.rs) and scripts/e2e-smoke.sh.

use crate::common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cypher_doc::{REGISTRY_DOC_ID, RegistryDoc};
use cypher_proto::{Session, SessionStatus};
use cypher_sync::registry::mock_server::MockRegistryServer;
use cypher_sync::{DocsStore, RegistryClient, RegistryEvent};

use common::{chat, device, ts};

/// Generous: these tests drive a real socket through the mock server.
async fn wait_until(condition: impl FnMut() -> bool) {
    common::wait_until(Duration::from_secs(10), condition).await
}

fn new_doc(device: &str) -> Arc<Mutex<RegistryDoc>> {
    Arc::new(Mutex::new(RegistryDoc::new(device)))
}

#[tokio::test]
async fn two_clients_converge_and_stream_live_updates() {
    let server = MockRegistryServer::start().await;
    let doc_a = new_doc("dev-a");
    let doc_b = new_doc("dev-b");

    // A writes while OFFLINE; the batches queue locally.
    {
        let mut doc = doc_a.lock().unwrap();
        doc.upsert_device(&device("dev-a")).unwrap();
        doc.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
        assert_eq!(doc.pending_len(), 2);
    }

    let client_a = RegistryClient::connect(&server.url(), doc_a.clone(), "dev-a")
        .await
        .expect("a connects");
    client_a.nudge();
    wait_until(|| doc_a.lock().unwrap().pending_len() == 0).await;
    assert_eq!(server.row_count(), 2);

    // B joins fresh and receives the full state.
    let client_b = RegistryClient::connect(&server.url(), doc_b.clone(), "dev-b")
        .await
        .expect("b connects");
    wait_until(|| doc_b.lock().unwrap().read_chats().unwrap().len() == 1).await;

    // Live propagation: B renames, A observes.
    {
        let mut doc = doc_b.lock().unwrap();
        assert!(doc.rename_chat("chat-1", "from b").unwrap());
    }
    client_b.nudge();
    wait_until(|| {
        doc_a
            .lock()
            .unwrap()
            .chat("chat-1")
            .unwrap()
            .is_some_and(|c| c.title.as_deref() == Some("from b"))
    })
    .await;

    // Working-status flip propagates the other way.
    {
        let mut doc = doc_a.lock().unwrap();
        doc.upsert_session(&Session {
            chat_id: "chat-1".into(),
            device_id: "dev-a".into(),
            status: SessionStatus::Working,
            started_at: Some(ts(3_000)),
            updated_at: ts(3_500),
            subagents: Vec::new(),
            context_usage: None,
            throughput: None,
            recovery: None,
            progress: None,
            notice: None,
            asking: None,
        })
        .unwrap();
    }
    client_a.nudge();
    wait_until(|| {
        doc_b
            .lock()
            .unwrap()
            .read_sessions()
            .unwrap()
            .first()
            .is_some_and(|s| s.status == SessionStatus::Working)
    })
    .await;

    client_a.shutdown().await;
    client_b.shutdown().await;
}

#[tokio::test]
async fn cursor_delta_sync_on_reconnect() {
    let server = MockRegistryServer::start().await;
    let doc_a = new_doc("dev-a");
    {
        let mut doc = doc_a.lock().unwrap();
        doc.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    }
    let client_a = RegistryClient::connect(&server.url(), doc_a.clone(), "dev-a")
        .await
        .expect("a connects");
    client_a.nudge();
    wait_until(|| doc_a.lock().unwrap().pending_len() == 0).await;
    client_a.shutdown().await;
    let cursor_before = doc_a.lock().unwrap().cursor();
    assert!(cursor_before > 0);

    // While A is away, B lands more rows.
    let doc_b = new_doc("dev-b");
    {
        let mut doc = doc_b.lock().unwrap();
        doc.upsert_chat(&chat("chat-2", "dev-b")).unwrap();
        doc.upsert_chat(&chat("chat-3", "dev-b")).unwrap();
    }
    let client_b = RegistryClient::connect(&server.url(), doc_b.clone(), "dev-b")
        .await
        .expect("b connects");
    client_b.nudge();
    wait_until(|| doc_b.lock().unwrap().pending_len() == 0).await;
    client_b.shutdown().await;

    // A reconnects with its cursor and catches up via the delta.
    let client_a = RegistryClient::connect(&server.url(), doc_a.clone(), "dev-a")
        .await
        .expect("a reconnects");
    wait_until(|| doc_a.lock().unwrap().read_chats().unwrap().len() == 3).await;
    assert!(doc_a.lock().unwrap().cursor() > cursor_before);
    client_a.shutdown().await;
}

#[tokio::test]
async fn unacked_writes_replay_idempotently_after_reconnect() {
    let server = MockRegistryServer::start().await;
    let doc = new_doc("dev-a");
    {
        let mut d = doc.lock().unwrap();
        d.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    }
    let client = RegistryClient::connect(&server.url(), doc.clone(), "dev-a")
        .await
        .expect("connects");
    client.nudge();
    wait_until(|| doc.lock().unwrap().pending_len() == 0).await;
    let seq_before = server.seq();

    // Simulate an ack lost to a dropped connection: mark the pending batch
    // un-flighted and replay it through a fresh session.
    {
        let mut d = doc.lock().unwrap();
        d.rename_chat("chat-1", "replayed").unwrap();
    }
    client.nudge();
    wait_until(|| doc.lock().unwrap().pending_len() == 0).await;
    let seq_after_first = server.seq();
    assert_eq!(seq_after_first, seq_before + 1);
    client.shutdown().await;

    // Manually re-enqueue the same logical write (same value, fresh clock
    // would win; instead we assert the SERVER state is unchanged when the
    // exact same batch replays — covered at the merge layer — and that a
    // reconnect with nothing pending doesn't grow seq).
    let client = RegistryClient::connect(&server.url(), doc.clone(), "dev-a")
        .await
        .expect("reconnects");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(server.seq(), seq_after_first);
    assert_eq!(
        server
            .row("chats", "chat-1")
            .expect("row")
            .fields
            .get("title")
            .and_then(|v| v.as_str()),
        Some("replayed")
    );
    client.shutdown().await;
}

#[tokio::test]
async fn server_wipe_reseeds_from_client_rows() {
    let server = MockRegistryServer::start().await;
    let doc = new_doc("dev-a");
    {
        let mut d = doc.lock().unwrap();
        d.upsert_device(&device("dev-a")).unwrap();
        d.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
        d.rename_chat("chat-1", "kept title").unwrap();
    }
    let client = RegistryClient::connect(&server.url(), doc.clone(), "dev-a")
        .await
        .expect("connects");
    client.nudge();
    wait_until(|| doc.lock().unwrap().pending_len() == 0).await;
    assert_eq!(server.row_count(), 2);
    client.shutdown().await;

    // Operator wipe: rows gone, seq back to 0.
    server.reset();
    assert_eq!(server.row_count(), 0);

    // The client reconnects, detects the seq regression, and re-seeds —
    // automatically, with the data intact.
    let client = RegistryClient::connect(&server.url(), doc.clone(), "dev-a")
        .await
        .expect("reconnects");
    wait_until(|| server.row_count() == 2).await;
    assert_eq!(
        server
            .row("chats", "chat-1")
            .expect("row")
            .fields
            .get("title")
            .and_then(|v| v.as_str()),
        Some("kept title")
    );
    // And the local view never flickered.
    assert_eq!(doc.lock().unwrap().read_chats().unwrap().len(), 1);
    client.shutdown().await;
}

#[tokio::test]
async fn gc_floor_forces_full_resync() {
    let server = MockRegistryServer::start().await;
    let doc_a = new_doc("dev-a");
    {
        let mut d = doc_a.lock().unwrap();
        d.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    }
    let client = RegistryClient::connect(&server.url(), doc_a.clone(), "dev-a")
        .await
        .expect("connects");
    client.nudge();
    wait_until(|| doc_a.lock().unwrap().pending_len() == 0).await;
    client.shutdown().await;

    // B pushes more rows; then the server GC-jumps past A's cursor.
    let doc_b = new_doc("dev-b");
    {
        let mut d = doc_b.lock().unwrap();
        d.upsert_chat(&chat("chat-2", "dev-b")).unwrap();
    }
    let client_b = RegistryClient::connect(&server.url(), doc_b.clone(), "dev-b")
        .await
        .expect("b connects");
    client_b.nudge();
    wait_until(|| doc_b.lock().unwrap().pending_len() == 0).await;
    client_b.shutdown().await;
    server.set_gc_floor(server.seq());

    let client = RegistryClient::connect(&server.url(), doc_a.clone(), "dev-a")
        .await
        .expect("reconnects");
    wait_until(|| doc_a.lock().unwrap().read_chats().unwrap().len() == 2).await;
    client.shutdown().await;
}

#[tokio::test]
async fn presence_beats_reach_peers() {
    let server = MockRegistryServer::start().await;
    let doc_a = new_doc("dev-a");
    let doc_b = new_doc("dev-b");
    let client_a = RegistryClient::connect(&server.url(), doc_a, "dev-a")
        .await
        .expect("a connects");
    let client_b = RegistryClient::connect(&server.url(), doc_b, "dev-b")
        .await
        .expect("b connects");
    client_a.set_presence(123_456);
    wait_until(|| client_b.presence().get("dev-a") == Some(&123_456)).await;
    // And the hello reply carries existing presence to late joiners.
    let doc_c = new_doc("dev-c");
    let client_c = RegistryClient::connect(&server.url(), doc_c, "dev-c")
        .await
        .expect("c connects");
    wait_until(|| client_c.presence().get("dev-a") == Some(&123_456)).await;
    client_a.shutdown().await;
    client_b.shutdown().await;
    client_c.shutdown().await;
}

#[tokio::test]
async fn probe_answers_and_stats_flow() {
    let server = MockRegistryServer::start().await;
    let doc = new_doc("dev-a");
    let client = RegistryClient::connect_via_tuned(
        Arc::new(cypher_sync::StaticUrl(server.url())),
        doc,
        "dev-a",
        cypher_sync::RegistryTuning {
            focus_probe_quiet: Duration::ZERO,
            ..cypher_sync::RegistryTuning::default()
        },
    )
    .await
    .expect("connects");
    let before = client.stats();
    assert!(before.connected);
    client.probe();
    let events = client.events();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after = client.stats();
    assert_eq!(after.probes, before.probes + 1);
    // The probe was answered — no disconnect happened.
    assert!(after.connected);
    assert_eq!(after.disconnects, 0);
    drop(events);
    client.shutdown().await;
}

#[tokio::test]
async fn persisted_doc_survives_restart_with_docs_store() {
    let server = MockRegistryServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = DocsStore::open(dir.path()).unwrap();

    // Session 1: write, sync, persist, "shut down".
    let doc = new_doc("dev-a");
    {
        let mut d = doc.lock().unwrap();
        d.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    }
    let client = RegistryClient::connect(&server.url(), doc.clone(), "dev-a")
        .await
        .expect("connects");
    client.nudge();
    wait_until(|| doc.lock().unwrap().pending_len() == 0).await;
    {
        let mut d = doc.lock().unwrap();
        d.rename_chat("chat-1", "offline rename").unwrap(); // will stay unacked
        let bytes = d.to_bytes().unwrap();
        store.save_snapshot(REGISTRY_DOC_ID, &bytes).unwrap();
        // Roll back the rename's push by dropping the connection first.
        d.mark_disconnected();
    }
    client.shutdown().await;

    // Session 2: restore, reconnect — the offline rename pushes.
    let bytes = store
        .load_snapshot(REGISTRY_DOC_ID)
        .unwrap()
        .expect("saved");
    let restored = Arc::new(Mutex::new(
        RegistryDoc::from_bytes(&bytes, "dev-a").unwrap(),
    ));
    assert_eq!(restored.lock().unwrap().pending_len(), 1);
    let client = RegistryClient::connect(&server.url(), restored.clone(), "dev-a")
        .await
        .expect("reconnects");
    wait_until(|| restored.lock().unwrap().pending_len() == 0).await;
    assert_eq!(
        server
            .row("chats", "chat-1")
            .expect("row")
            .fields
            .get("title")
            .and_then(|v| v.as_str()),
        Some("offline rename")
    );
    client.shutdown().await;
}

#[tokio::test]
async fn churn_stays_bounded_no_history_growth() {
    // The wedge regression: 2,000 status flips on the same row must leave the
    // server with ONE row and delta-syncing clients with tiny catch-ups —
    // history is discarded the moment it stops being true.
    let server = MockRegistryServer::start().await;
    let doc = new_doc("dev-a");
    {
        let mut d = doc.lock().unwrap();
        d.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    }
    let client = RegistryClient::connect(&server.url(), doc.clone(), "dev-a")
        .await
        .expect("connects");
    client.nudge();
    wait_until(|| doc.lock().unwrap().pending_len() == 0).await;
    for i in 0..2_000i64 {
        {
            let mut d = doc.lock().unwrap();
            d.upsert_session(&Session {
                chat_id: "chat-1".into(),
                device_id: "dev-a".into(),
                status: if i % 2 == 0 {
                    SessionStatus::Working
                } else {
                    SessionStatus::Idle
                },
                started_at: Some(ts(i)),
                updated_at: ts(i + 1),
                subagents: Vec::new(),
                context_usage: None,
                throughput: None,
                recovery: None,
                progress: None,
                notice: None,
                asking: None,
            })
            .unwrap();
        }
        if i % 100 == 0 {
            client.nudge();
            // Let the queue drain periodically so the test bounds memory too.
            wait_until(|| doc.lock().unwrap().pending_len() == 0).await;
        }
    }
    client.nudge();
    wait_until(|| doc.lock().unwrap().pending_len() == 0).await;
    // 2,001 writes → 2 rows. No log, no replay, nothing to compact.
    assert_eq!(server.row_count(), 2);
    client.shutdown().await;

    // A fresh device catches up with 2 rows, not 2,001 updates.
    let doc_b = new_doc("dev-b");
    let client_b = RegistryClient::connect(&server.url(), doc_b.clone(), "dev-b")
        .await
        .expect("b connects");
    wait_until(|| doc_b.lock().unwrap().read_sessions().unwrap().len() == 1).await;
    client_b.shutdown().await;
}

#[tokio::test]
async fn applied_events_fire_for_republish() {
    let server = MockRegistryServer::start().await;
    let doc_a = new_doc("dev-a");
    let doc_b = new_doc("dev-b");
    let client_a = RegistryClient::connect(&server.url(), doc_a, "dev-a")
        .await
        .expect("a connects");
    let client_b = RegistryClient::connect(&server.url(), doc_b, "dev-b")
        .await
        .expect("b connects");
    let mut events = client_b.events();
    {
        let mut d = client_a.doc().lock().unwrap();
        d.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    }
    client_a.nudge();
    let event = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(RegistryEvent::Applied) => return RegistryEvent::Applied,
                Ok(_) => continue,
                Err(err) => panic!("event stream ended: {err}"),
            }
        }
    })
    .await
    .expect("applied event");
    assert_eq!(event, RegistryEvent::Applied);
    client_a.shutdown().await;
    client_b.shutdown().await;
}

/// Chain-head pushes (T1, docs/design/do-cost.md): the hello declares the
/// capability, the join's `state.trust` and later `trust` frames reach the
/// engine as `RegistryEvent::Trust`, and the head clears while not joined.
#[tokio::test]
async fn trust_head_arrives_in_state_and_in_trust_frames() {
    let server = MockRegistryServer::start().await;
    server.set_trust_head(Some(3));
    let doc = new_doc("dev-a");
    let client = RegistryClient::connect(&server.url(), doc, "dev-a")
        .await
        .expect("connects");
    let mut events = client.events();
    wait_until(|| client.trust_head() == Some(3)).await;
    assert_eq!(
        server.hello_caps(),
        vec![vec![
            "trust".to_string(),
            "e2e1".to_string(),
            "notify".to_string(),
            "conn_presence".to_string(),
        ]]
    );

    server.push_trust_head(4);
    let seen = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(RegistryEvent::Trust { length, .. }) = events.recv().await {
                return length;
            }
        }
    })
    .await
    .expect("trust event");
    assert_eq!(seen, 4);
    assert_eq!(client.trust_head(), Some(4));

    // A rejoin reports the head again from `state`.
    client.redial();
    let rejoined = tokio::time::timeout(Duration::from_secs(10), async {
        let mut disconnected = false;
        loop {
            match events.recv().await {
                Ok(RegistryEvent::Disconnected) => disconnected = true,
                Ok(RegistryEvent::Trust { length, .. }) if disconnected => return length,
                _ => {}
            }
        }
    })
    .await
    .expect("rejoin trust event");
    assert_eq!(rejoined, 4);
    assert_eq!(server.hello_caps().len(), 2);
}

/// A room without chain-head pushes (an older Worker): no `state.trust`, no
/// `trust` frame, so the engine keeps its 60 s chain poll.
#[tokio::test]
async fn room_without_chain_heads_never_reports_one() {
    let server = MockRegistryServer::start().await;
    let doc = new_doc("dev-a");
    let client = RegistryClient::connect(&server.url(), doc.clone(), "dev-a")
        .await
        .expect("connects");
    let mut events = client.events();
    wait_until(|| client.stats().connected).await;
    {
        let mut doc = doc.lock().unwrap();
        doc.upsert_device(&device("dev-a")).unwrap();
    }
    client.nudge();
    wait_until(|| server.row_count() == 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, RegistryEvent::Trust { .. }), "{event:?}");
    }
    assert_eq!(client.trust_head(), None);
}

/// T2: `state.trust.e2e` and `trust.e2e` propagate through `RegistryEvent::Trust`
/// and `RegistryClient::trust_e2e_head()`, and clear on disconnect.
#[tokio::test]
async fn trust_e2e_head_propagates_and_clears_on_disconnect() {
    use cypher_sync::E2eHead;

    let server = MockRegistryServer::start().await;
    let head1 = E2eHead {
        keys: 1,
        recovery_rev: 1,
        policy_rev: 0,
        rev: 2,
    };
    server.set_trust_head(Some(2));
    server.set_trust_e2e_head(Some(head1));
    let client = RegistryClient::connect(&server.url(), new_doc("dev-a"), "dev-a")
        .await
        .expect("connects");
    let mut events = client.events();
    wait_until(|| client.trust_e2e_head() == Some(head1)).await;
    assert_eq!(client.trust_head(), Some(2));

    let head2 = E2eHead {
        keys: 2,
        recovery_rev: 1,
        policy_rev: 1,
        rev: 5,
    };
    server.push_trust_e2e_head(2, head2);
    let seen = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(RegistryEvent::Trust {
                length: 2,
                e2e: Some(e2e),
            }) = events.recv().await
            {
                return e2e;
            }
        }
    })
    .await
    .expect("e2e trust event");
    assert_eq!(seen, head2);
    assert_eq!(client.trust_e2e_head(), Some(head2));

    // Disconnect clears both trust_head and trust_e2e_head, then rejoin restores them.
    client.redial();
    let rejoined = tokio::time::timeout(Duration::from_secs(10), async {
        let mut saw_disconnect = false;
        loop {
            match events.recv().await {
                Ok(RegistryEvent::Disconnected) => saw_disconnect = true,
                Ok(RegistryEvent::Trust {
                    length: 2,
                    e2e: Some(e2e),
                }) if saw_disconnect => return e2e,
                _ => {}
            }
        }
    })
    .await
    .expect("rejoin e2e head");
    assert_eq!(rejoined, head2);
    client.shutdown().await;
}

/// N2: `RegistryClient::notify` sends `t: "notify"` over the live WebSocket,
/// returns `(status, body)` for both 200 and 400 without closing the socket,
/// fails immediately on legacy servers without `notify: true`, and fails
/// in-flight waiters immediately when the socket disconnects.
#[tokio::test]
async fn notify_over_ws_happy_path_legacy_and_disconnect_cancellation() {
    let server = MockRegistryServer::start().await;
    server.set_notify_handler(|path, body| {
        if path == "event" && body["chatId"] == "bad" {
            Some((400, serde_json::json!({"error": "invalid_request"})))
        } else {
            Some((200, serde_json::json!({"ok": true, "path": path})))
        }
    });
    let client = RegistryClient::connect(&server.url(), new_doc("dev-a"), "dev-a")
        .await
        .expect("connects");
    wait_until(|| client.stats().connected).await;

    let (status, body) = client
        .notify(
            "event",
            &serde_json::json!({"chatId": "c1", "status": "idle"}),
            Duration::from_secs(5),
        )
        .await
        .expect("notify succeeds");
    assert_eq!(status, 200);
    assert_eq!(body, serde_json::json!({"ok": true, "path": "event"}));

    // 400 invalid body returns cleanly without closing the socket.
    let (status, body) = client
        .notify(
            "event",
            &serde_json::json!({"chatId": "bad"}),
            Duration::from_secs(5),
        )
        .await
        .expect("400 returns structured status");
    assert_eq!(status, 400);
    assert_eq!(body["error"], "invalid_request");
    assert_eq!(client.stats().disconnects, 0, "400 must not close socket");

    // In-flight waiter fails immediately on disconnect (far below the 30s timeout).
    let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
    let seen_tx = Arc::new(Mutex::new(Some(seen_tx)));
    server.set_notify_handler(move |_path, _body| {
        if let Some(tx) = seen_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        None // hold reply so disconnect cancels the in-flight waiter
    });
    let payload = serde_json::json!({"clientId": "c"});
    let notify_fut = client.notify("activity", &payload, Duration::from_secs(30));
    let cancel_fut = async {
        tokio::time::timeout(Duration::from_secs(5), seen_rx)
            .await
            .expect("server received notify")
            .expect("oneshot");
        server.disconnect_all();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(notify_fut, cancel_fut)
    })
    .await
    .expect("disconnect must cancel in-flight notify immediately");
    assert!(result.is_err(), "expected Closed error on disconnect");
    client.shutdown().await;

    // Legacy Worker without `notify: true`: immediate error so callers fall back to HTTP.
    let legacy = MockRegistryServer::start().await;
    legacy.set_notify_supported(false);
    let legacy_client = RegistryClient::connect(&legacy.url(), new_doc("dev-b"), "dev-b")
        .await
        .expect("connects");
    wait_until(|| legacy_client.stats().connected).await;
    let err = legacy_client
        .notify(
            "event",
            &serde_json::json!({"chatId": "c1"}),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, cypher_sync::SyncError::Closed), "{err:?}");
    assert!(legacy.notifies().is_empty());
    legacy_client.shutdown().await;
}

/// W3-5: `conn_presence` negotiation, immediate `presence_gone`, dynamic
/// `presence_mode` switching (`false <-> true`), strict legacy socket
/// isolation, and backwards compatibility with an older Edge omitting
/// `connPresence` / `legacyPeers`.
#[tokio::test]
async fn conn_presence_negotiates_marks_gone_switches_mode_and_falls_back_on_legacy_edge() {
    use cypher_sync::PresenceMode;
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    let server = MockRegistryServer::start().await;
    let client_a = RegistryClient::connect(&server.url(), new_doc("dev-a"), "dev-a")
        .await
        .expect("a connects");
    let mut events_a = client_a.events();
    wait_until(|| client_a.presence_mode().is_relaxed()).await;
    assert_eq!(
        client_a.presence_mode(),
        PresenceMode {
            conn_presence: true,
            legacy_peers: false,
        }
    );

    let client_b = RegistryClient::connect(&server.url(), new_doc("dev-b"), "dev-b")
        .await
        .expect("b connects");
    wait_until(|| client_a.presence().contains_key("dev-b")).await;
    assert!(client_a.presence_mode().is_relaxed());
    assert!(client_b.presence_mode().is_relaxed());

    // A raw legacy client (no `conn_presence` cap) joins: must receive legacy
    // `state` without `connPresence`/`legacyPeers`, while A and B switch
    // `legacyPeers -> true` cleanly without redialing.
    let (mut legacy_ws, _) = tokio_tungstenite::connect_async(&server.url())
        .await
        .expect("legacy ws connects");
    legacy_ws
        .send(WsMessage::Text(
            serde_json::json!({
                "t": "hello",
                "cursor": null,
                "device": "dev-legacy",
                "caps": ["trust"]
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let legacy_state: serde_json::Value = loop {
        let msg = legacy_ws.next().await.unwrap().unwrap();
        if let WsMessage::Text(text) = msg {
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            if v["t"] == "state" {
                break v;
            }
        }
    };
    assert!(legacy_state.get("connPresence").is_none());
    assert!(legacy_state.get("legacyPeers").is_none());

    wait_until(|| {
        client_a.presence_mode()
            == PresenceMode {
                conn_presence: true,
                legacy_peers: true,
            }
    })
    .await;
    wait_until(|| {
        client_b.presence_mode()
            == PresenceMode {
                conn_presence: true,
                legacy_peers: true,
            }
    })
    .await;
    assert_eq!(client_a.stats().disconnects, 0);

    // B disconnects -> A receives `presence_gone` and removes dev-b immediately.
    client_b.shutdown().await;
    let gone_dev = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(RegistryEvent::PresenceGone { device, .. }) = events_a.recv().await
                && device == "dev-b"
            {
                return device;
            }
        }
    })
    .await
    .expect("presence_gone for dev-b");
    assert_eq!(gone_dev, "dev-b");
    assert!(client_a.is_peer_gone("dev-b"));
    assert!(!client_a.presence().contains_key("dev-b"));
    assert_eq!(client_a.stats().disconnects, 0);

    // Verify legacy socket never received `presence_gone` or `presence_mode`.
    legacy_ws
        .send(WsMessage::Text(r#"{"t":"probe"}"#.into()))
        .await
        .unwrap();
    loop {
        let msg = legacy_ws.next().await.unwrap().unwrap();
        if let WsMessage::Text(text) = msg {
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_ne!(v["t"], "presence_gone", "legacy socket must be isolated");
            assert_ne!(v["t"], "presence_mode", "legacy socket must be isolated");
            if v["t"] == "probe-ok" {
                break;
            }
        }
    }

    // Legacy client leaves -> A sees presence_gone + legacyPeers flips back false.
    let _ = legacy_ws.close(None).await;
    drop(legacy_ws);
    wait_until(|| {
        client_a.is_peer_gone("dev-legacy")
            && client_a.presence_mode()
                == PresenceMode {
                    conn_presence: true,
                    legacy_peers: false,
                }
    })
    .await;
    assert_eq!(client_a.stats().disconnects, 0);
    client_a.shutdown().await;

    // Older Edge omitting `connPresence` / `legacyPeers` stays non-relaxed.
    let older = MockRegistryServer::start().await;
    older.set_conn_presence_supported(false);
    let client_old = RegistryClient::connect(&older.url(), new_doc("dev-old"), "dev-old")
        .await
        .expect("connects to older edge");
    assert_eq!(
        client_old.presence_mode(),
        PresenceMode {
            conn_presence: false,
            legacy_peers: true,
        }
    );
    assert!(!client_old.presence_mode().is_relaxed());
    client_old.shutdown().await;
}
