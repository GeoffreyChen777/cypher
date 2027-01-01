//! W3-4 viewer-aware ephemeral streaming (`FRAME.stream = 0x0c`,
//! `FRAME.peers = 0x0d`, capability negotiation, plaintext + `e2e1` sealing,
//! 30s safety flush cap, mid-run peer join catch-up & legacy downgrade).
//!
//! Uses virtual time (`tokio::time::advance`) and channel notifications —
//! zero wall-clock sleeps.

use super::*;
use cypher_e2e::ContentKey;

async fn settle() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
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

fn w3_state(head_seq: u64, peers: u64, all_ephemeral: bool) -> serde_json::Value {
    serde_json::json!({
        "headSeq": head_seq,
        "seqFloor": 0,
        "checkpointSeq": 0,
        "checkpointSize": 0,
        "rowCount": head_seq,
        "rowBytes": 0,
        "ephemeral": true,
        "peers": peers,
        "allEphemeral": all_ephemeral
    })
}

/// A real Loro-backed receiver sink that imports both durable `apply_row` and
/// ephemeral `apply_ephemeral` deltas into the same live document while
/// tracking durable cursor advances separately.
struct LiveDocSink {
    doc: loro::LoroDoc,
    row_cursors: Mutex<Vec<u64>>,
    ephemeral_count: AtomicUsize,
}

impl LiveDocSink {
    fn from_snapshot(base: &[u8]) -> Arc<Self> {
        Arc::new(Self {
            doc: loro::LoroDoc::from_snapshot(base).unwrap(),
            row_cursors: Mutex::new(Vec::new()),
            ephemeral_count: AtomicUsize::new(0),
        })
    }

    fn text(&self) -> String {
        self.doc.get_text("text").to_string()
    }
}

impl ChatDocSink for LiveDocSink {
    fn apply_row(&self, bytes: &[u8], cursor: u64) {
        self.doc.import(bytes).unwrap();
        lock(&self.row_cursors).push(cursor);
    }

    fn apply_ephemeral(&self, bytes: &[u8]) {
        self.doc.import(bytes).unwrap();
        self.ephemeral_count.fetch_add(1, Ordering::SeqCst);
    }

    fn apply_checkpoint(&self, bytes: &[u8], _cursor: u64) -> Result<(), String> {
        self.doc.import(bytes).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn contains_frontier(&self, _frontier: &[u8]) -> bool {
        true
    }

    fn advance_cursor(&self, cursor: u64) {
        lock(&self.row_cursors).push(cursor);
    }
}

#[tokio::test(start_paused = true)]
async fn hello_declares_ephemeral_and_tracks_state_and_peers_updates() {
    let sink = Arc::new(RecordingSink::default());
    let (pipe, mut end) = pipe_pair();
    let (fetch, _) = fetcher(b"");

    let server = tokio::spawn(async move {
        let hello = expect_kind(&mut end, frame_type::HELLO).await;
        assert_eq!(hello.header["caps"], serde_json::json!(["ephemeral"]));
        send(&end, frame_type::STATE, w3_state(0, 0, true), &[]).await;
        let _req = expect_kind(&mut end, frame_type::ROWS_REQ).await;
        send(
            &end,
            frame_type::ROWS_DONE,
            serde_json::json!({"headSeq": 0}),
            &[],
        )
        .await;
        end
    });

    let client = ChatClient::connect_with_tuned(
        connector(vec![pipe]),
        sink,
        fetch,
        "dev-a",
        0,
        ChatTuning::default(),
    )
    .await
    .unwrap();
    let end = server.await.unwrap();

    let mut peer_watch = client.watch_peer_state();
    let mut events = client.events();
    assert_eq!(
        client.peer_state(),
        ChatPeerState {
            ephemeral: true,
            peers: 0,
            all_ephemeral: true,
        }
    );
    assert!(client.peer_state().can_defer_durable());
    assert!(!client.peer_state().should_stream_ephemeral());
    assert!(client.stats().ephemeral);
    assert_eq!(client.stats().peers, 0);
    assert!(client.stats().all_ephemeral);

    // Ephemeral peer joins -> should_stream_ephemeral becomes true.
    send(
        &end,
        frame_type::PEERS,
        serde_json::json!({"allEphemeral": true, "peers": 1}),
        &[],
    )
    .await;
    peer_watch.changed().await.unwrap();
    let state1 = *peer_watch.borrow();
    assert_eq!(
        state1,
        ChatPeerState {
            ephemeral: true,
            peers: 1,
            all_ephemeral: true,
        }
    );
    assert!(state1.should_stream_ephemeral());
    assert_eq!(events.recv().await.unwrap(), ChatEvent::Peers(state1));

    // Legacy peer joins -> all_ephemeral flips false, can_defer_durable false.
    send(
        &end,
        frame_type::PEERS,
        serde_json::json!({"allEphemeral": false, "peers": 2}),
        &[],
    )
    .await;
    peer_watch.changed().await.unwrap();
    let state2 = *peer_watch.borrow();
    assert_eq!(
        state2,
        ChatPeerState {
            ephemeral: true,
            peers: 2,
            all_ephemeral: false,
        }
    );
    assert!(!state2.can_defer_durable());
    assert!(!state2.should_stream_ephemeral());

    // Socket disconnect resets peer state to default.
    drop(end);
    peer_watch.changed().await.unwrap();
    assert_eq!(*peer_watch.borrow(), ChatPeerState::default());

    client.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn plaintext_ephemeral_stream_imports_without_advancing_cursor_or_gap_repair() {
    let (doc, base, deltas) = streaming_doc(&[" one", " two", " three"]);
    let coalesced = coalesce_from_doc(
        &doc,
        &coalesce_from_doc(&doc, &deltas[0], &deltas[1]).unwrap(),
        &deltas[2],
    )
    .unwrap();
    let base_update = loro::LoroDoc::from_snapshot(&base)
        .unwrap()
        .export(loro::ExportMode::updates(&loro::VersionVector::default()))
        .unwrap();
    let sink = LiveDocSink::from_snapshot(&base);
    let (pipe, mut end) = pipe_pair();
    let (fetch, _) = fetcher(b"");

    let server = tokio::spawn(async move {
        serve_join(
            &mut end,
            w3_state(1, 1, true),
            &[],
            vec![(1, "dev-host", base_update)],
            false,
        )
        .await;
        end
    });
    let client = ChatClient::connect_with_tuned(
        connector(vec![pipe]),
        sink.clone(),
        fetch,
        "dev-viewer",
        1,
        ChatTuning::default(),
    )
    .await
    .unwrap();
    let mut end = server.await.unwrap();
    assert_eq!(client.stats().cursor, 1);
    lock(&sink.row_cursors).clear();

    // Receive deltas[0] and deltas[2] (simulating deltas[1] dropped mid-stream).
    send(
        &end,
        frame_type::STREAM,
        serde_json::json!({"device": "dev-host"}),
        &deltas[0],
    )
    .await;
    send(
        &end,
        frame_type::STREAM,
        serde_json::json!({"device": "dev-host"}),
        &deltas[2],
    )
    .await;
    settle().await;
    assert_eq!(sink.ephemeral_count.load(Ordering::SeqCst), 2);
    assert_eq!(sink.text(), "user prompt one");
    assert_eq!(
        client.stats().cursor,
        1,
        "ephemeral stream frames must NEVER advance durable cursor"
    );
    assert!(
        lock(&sink.row_cursors).is_empty(),
        "ephemeral stream frames must NOT invoke durable apply_row/advance_cursor"
    );
    assert!(
        end.rx.try_recv().is_err(),
        "ephemeral stream frames must NOT trigger gap repair (ROWS_REQ)"
    );

    // Coalesced durable row (seq = 2) arrives carrying all 3 deltas: unparks
    // deltas[2], applies deltas[1], stays idempotent on deltas[0], advances cursor.
    send(
        &end,
        frame_type::ROW,
        serde_json::json!({"seq": 2, "device": "dev-host", "batchId": "b-final"}),
        &coalesced,
    )
    .await;
    settle().await;
    assert_eq!(sink.text(), "user prompt one two three");
    assert_eq!(client.stats().cursor, 2);
    assert_eq!(*lock(&sink.row_cursors), vec![2]);
    assert!(
        end.rx.try_recv().is_err(),
        "contiguous coalesced row triggers no gap repair"
    );

    client.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn e2e1_ephemeral_stream_seals_opens_and_drops_invalid_envelopes_without_redialing() {
    let key = ContentKey::generate();
    let cipher = Arc::new(RoomCipher::new(
        "chat-e2e-stream",
        Arc::new(StaticKeys(vec![key])),
    ));
    let sink = Arc::new(RecordingSink::default());
    let (pipe, mut end) = pipe_pair();
    let (fetch, _) = fetcher(b"");

    let server = tokio::spawn(async move {
        serve_join(&mut end, w3_state(0, 1, true), &[], vec![], false).await;
        end
    });
    let client = ChatClient::connect_with_options(
        connector(vec![pipe]),
        sink.clone(),
        fetch,
        "dev-a",
        0,
        ChatTuning::default(),
        None,
        Some(cipher.clone()),
    )
    .await
    .unwrap();
    let mut end = server.await.unwrap();

    // Outbound broadcast_ephemeral seals via RoomCipher::seal_stream (kind="row"),
    // sends FRAME.stream without queuing to durable outbox or expecting an ack.
    assert!(client.broadcast_ephemeral(b"live-delta".to_vec()));
    let outbound = expect_kind(&mut end, frame_type::STREAM).await;
    assert_eq!(outbound.header, serde_json::json!({}));
    assert_eq!(&outbound.payload[..4], b"CYE1");
    assert_eq!(outbound.payload[5], cypher_e2e::envelope::Kind::Row.byte());
    assert_eq!(
        cipher.open_stream("dev-a", &outbound.payload).unwrap(),
        b"live-delta"
    );
    assert!(
        sink.load_outbox().unwrap().is_empty(),
        "broadcast_ephemeral must not queue into durable outbox"
    );

    // Inbound valid sealed FRAME.stream opens and applies ephemerally.
    let from_peer = cipher.seal_stream("dev-b", b"peer-live").unwrap();
    send(
        &end,
        frame_type::STREAM,
        serde_json::json!({"device": "dev-b"}),
        &from_peer,
    )
    .await;

    // Invalid envelopes + bad_stream error must drop cleanly without closing
    // the socket, advancing cursor, or incrementing durable unreadable_rows.
    let mut tampered = from_peer.clone();
    *tampered.last_mut().unwrap() ^= 0xff;
    send(
        &end,
        frame_type::STREAM,
        serde_json::json!({"device": "dev-b"}),
        &tampered,
    )
    .await;
    send(
        &end,
        frame_type::STREAM,
        serde_json::json!({"device": "wrong-device"}),
        &from_peer,
    )
    .await;
    send(&end, frame_type::STREAM, serde_json::json!({}), &from_peer).await;
    send(
        &end,
        frame_type::STREAM,
        serde_json::json!({"device": "dev-b"}),
        b"plaintext-not-envelope",
    )
    .await;
    send(
        &end,
        frame_type::ERROR,
        serde_json::json!({"code": "bad_stream", "message": "rejected"}),
        &[],
    )
    .await;
    settle().await;

    assert_eq!(*lock(&sink.ephemeral), vec![b"peer-live".to_vec()]);
    assert!(lock(&sink.rows).is_empty());
    assert!(lock(&sink.cursor_advances).is_empty());
    let stats = client.stats();
    assert_eq!(stats.cursor, 0);
    assert_eq!(stats.unreadable_rows, 0);
    assert_eq!(stats.disconnects, 0);
    assert!(stats.connected);

    // Probe proves the socket remained alive through all invalid stream frames.
    advance_stepped(Duration::from_secs(31), Duration::from_secs(10)).await;
    client.probe();
    let _probe = expect_kind(&mut end, frame_type::PROBE).await;
    send(
        &end,
        frame_type::PROBE_OK,
        serde_json::json!({"headSeq": 0}),
        &[],
    )
    .await;
    settle().await;
    assert_eq!(client.stats().disconnects, 0);

    client.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn viewer_aware_peers_zero_defers_streaming_until_30s_safety_timer_or_boundary() {
    let (doc, base, deltas) = streaming_doc(&[" a", " b", " c", " d", " e"]);
    let sink = Arc::new(RecordingSink {
        doc: Some(doc),
        ..RecordingSink::default()
    });
    let (pipe, mut end) = pipe_pair();
    let (fetch, _) = fetcher(b"");

    let server = tokio::spawn(async move {
        serve_join(&mut end, w3_state(0, 0, true), &[], vec![], false).await;
        end
    });
    let client = ChatClient::connect_with_tuned(
        connector(vec![pipe]),
        sink.clone(),
        fetch,
        "dev-a",
        0,
        ChatTuning::default(),
    )
    .await
    .unwrap();
    let mut end = server.await.unwrap();

    // 3 streaming deltas with peers == 0: 0 FRAME.stream, 0 FRAME.push before 30s!
    for delta in &deltas[..3] {
        client.enqueue_streaming_update(delta.clone());
    }
    advance_stepped(Duration::from_secs(29), Duration::from_secs(5)).await;
    assert!(
        end.rx.try_recv().is_err(),
        "peers == 0 must send 0 stream frames and 0 durable pushes before 30s"
    );
    assert_eq!(client.stats().pending_pushes, 1, "coalesced into 1 batch");

    // Crossing 30s fires the safety flush timer with ONE coalesced durable PUSH.
    advance_stepped(Duration::from_secs(2), Duration::from_secs(1)).await;
    let push1 = expect_kind(&mut end, frame_type::PUSH).await;
    send(
        &end,
        frame_type::ACK,
        serde_json::json!({"batchId": push1.header["batchId"], "seq": 1, "dup": false}),
        &[],
    )
    .await;
    settle().await;
    let peer = loro::LoroDoc::from_snapshot(&base).unwrap();
    peer.import(&push1.payload).unwrap();
    assert_eq!(peer.get_text("text").to_string(), "user prompt a b c");
    assert_eq!(client.stats().pending_pushes, 0);

    // 2 more deltas deferred, then explicit boundary flush sends immediately.
    for delta in &deltas[3..] {
        client.enqueue_streaming_update(delta.clone());
    }
    advance_stepped(Duration::from_secs(5), Duration::from_secs(1)).await;
    assert!(end.rx.try_recv().is_err());
    client.flush_pending();
    let push2 = expect_kind(&mut end, frame_type::PUSH).await;
    send(
        &end,
        frame_type::ACK,
        serde_json::json!({"batchId": push2.header["batchId"], "seq": 2, "dup": false}),
        &[],
    )
    .await;
    settle().await;
    peer.import(&push2.payload).unwrap();
    assert_eq!(peer.get_text("text").to_string(), "user prompt a b c d e");

    client.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn viewer_aware_all_ephemeral_streams_live_catches_up_new_peer_and_flushes_on_legacy_join() {
    let (doc, base, deltas) = streaming_doc(&[" one", " two", " three", " four"]);
    let sink = Arc::new(RecordingSink {
        doc: Some(doc),
        ..RecordingSink::default()
    });
    let (pipe, mut end) = pipe_pair();
    let (fetch, _) = fetcher(b"");

    let server = tokio::spawn(async move {
        serve_join(&mut end, w3_state(0, 0, true), &[], vec![], false).await;
        end
    });
    let client = ChatClient::connect_with_tuned(
        connector(vec![pipe]),
        sink.clone(),
        fetch,
        "dev-a",
        0,
        ChatTuning::default(),
    )
    .await
    .unwrap();
    let mut end = server.await.unwrap();

    // Start streaming with peers == 0: 0 wire frames.
    client.enqueue_streaming_update(deltas[0].clone());
    settle().await;
    assert!(end.rx.try_recv().is_err());

    // Ephemeral viewer joins mid-run (peers: 0 -> 1, allEphemeral: true):
    // accumulated deferred delta is relayed via FRAME.stream (0 durable PUSH!).
    send(
        &end,
        frame_type::PEERS,
        serde_json::json!({"allEphemeral": true, "peers": 1}),
        &[],
    )
    .await;
    let catchup = expect_kind(&mut end, frame_type::STREAM).await;
    assert_eq!(catchup.payload, deltas[0]);

    // Subsequent delta while peers == 1 & allEphemeral == true relays via FRAME.stream.
    client.enqueue_streaming_update(deltas[1].clone());
    let live = expect_kind(&mut end, frame_type::STREAM).await;
    assert_eq!(live.payload, deltas[1]);
    advance_stepped(Duration::from_secs(5), Duration::from_secs(1)).await;
    assert!(
        end.rx.try_recv().is_err(),
        "no durable push while all viewers are ephemeral and < 30s"
    );

    // Legacy viewer joins mid-run (allEphemeral -> false): immediately flushes
    // the accumulated deferred deltas durably as ONE coalesced PUSH!
    send(
        &end,
        frame_type::PEERS,
        serde_json::json!({"allEphemeral": false, "peers": 2}),
        &[],
    )
    .await;
    let downgrade_push = expect_kind(&mut end, frame_type::PUSH).await;
    send(
        &end,
        frame_type::ACK,
        serde_json::json!({"batchId": downgrade_push.header["batchId"], "seq": 1, "dup": false}),
        &[],
    )
    .await;
    settle().await;
    let peer = loro::LoroDoc::from_snapshot(&base).unwrap();
    peer.import(&downgrade_push.payload).unwrap();
    assert_eq!(peer.get_text("text").to_string(), "user prompt one two");

    // While legacy viewer remains connected, new streaming updates use durable
    // PUSH (2s coalesce window) and send 0 FRAME.stream frames.
    client.enqueue_streaming_update(deltas[2].clone());
    client.enqueue_streaming_update(deltas[3].clone());
    advance_stepped(Duration::from_secs(3), Duration::from_secs(1)).await;
    let durable_push = expect_kind(&mut end, frame_type::PUSH).await;
    send(
        &end,
        frame_type::ACK,
        serde_json::json!({"batchId": durable_push.header["batchId"], "seq": 2, "dup": false}),
        &[],
    )
    .await;
    settle().await;
    peer.import(&durable_push.payload).unwrap();
    assert_eq!(
        peer.get_text("text").to_string(),
        "user prompt one two three four"
    );

    client.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn legacy_edge_without_ephemeral_falls_back_to_durable_push() {
    let (doc, base, deltas) = streaming_doc(&[" legacy"]);
    let sink = Arc::new(RecordingSink {
        doc: Some(doc),
        ..RecordingSink::default()
    });
    let (pipe, mut end) = pipe_pair();
    let (fetch, _) = fetcher(b"");

    let server = tokio::spawn(async move {
        serve_join(
            &mut end,
            serde_json::from_str(EMPTY_ROOM).unwrap(),
            &[],
            vec![],
            false,
        )
        .await;
        end
    });
    let client = ChatClient::connect_with_tuned(
        connector(vec![pipe]),
        sink,
        fetch,
        "dev-a",
        0,
        ChatTuning::default(),
    )
    .await
    .unwrap();
    let mut end = server.await.unwrap();

    assert_eq!(client.peer_state(), ChatPeerState::default());
    assert!(!client.broadcast_ephemeral(deltas[0].clone()));

    client.enqueue_streaming_update(deltas[0].clone());
    advance_stepped(Duration::from_secs(3), Duration::from_secs(1)).await;
    let push = expect_kind(&mut end, frame_type::PUSH).await;
    send(
        &end,
        frame_type::ACK,
        serde_json::json!({"batchId": push.header["batchId"], "seq": 1, "dup": false}),
        &[],
    )
    .await;
    settle().await;
    let peer = loro::LoroDoc::from_snapshot(&base).unwrap();
    peer.import(&push.payload).unwrap();
    assert_eq!(peer.get_text("text").to_string(), "user prompt legacy");

    client.shutdown().await;
}

/// When `pipe.tx` is completely full (e.g., slow/stalled uplink), ephemeral
/// `send_stream` drops excess best-effort frames instead of awaiting `pipe.tx`
/// — keeping the actor responsive to durable inbound rows and shutdown without
/// tearing down the persistent sync session.
#[tokio::test(start_paused = true)]
async fn send_stream_drops_when_pipe_tx_full_without_blocking_actor_or_disconnecting() {
    let sink = Arc::new(RecordingSink::default());
    let (pipe, mut end) = pipe_pair();
    let (fetch, _) = fetcher(b"");

    let server = tokio::spawn(async move {
        serve_join(&mut end, w3_state(0, 1, true), &[], vec![], false).await;
        end
    });
    let client = ChatClient::connect_with_tuned(
        connector(vec![pipe]),
        sink.clone(),
        fetch,
        "dev-a",
        0,
        ChatTuning::default(),
    )
    .await
    .unwrap();
    let end = server.await.unwrap();

    // Stop draining `end.rx` and flood > 64 ephemeral frames (pipe.tx cap = 64).
    for i in 0..100u32 {
        assert!(client.broadcast_ephemeral(format!("delta-{i}").into_bytes()));
        settle().await;
    }

    // Actor must remain live and immediately process durable inbound frames.
    send(
        &end,
        frame_type::ROW,
        serde_json::json!({"seq": 1, "device": "dev-b", "batchId": "b-1"}),
        b"durable-row-1",
    )
    .await;
    settle().await;

    assert_eq!(client.stats().cursor, 1);
    assert!(client.stats().connected);
    assert_eq!(
        client.stats().disconnects,
        0,
        "ephemeral overflow must not disconnect the durable sync session"
    );
    assert_eq!(lock(&sink.rows).len(), 1);

    // Shutdown must also complete immediately even while `pipe.tx` is still full.
    tokio::time::timeout(Duration::from_secs(2), client.shutdown())
        .await
        .expect("shutdown must not block when pipe.tx is full");
}

/// When the server stops reading and TCP writes stall, `chat_client::pump`
/// exits within `write_timeout` (far before `silence_lease`) and closes `in_rx`.
#[tokio::test]
async fn chat_pump_exits_within_write_timeout_when_uplink_stalls() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(s).await.unwrap();
        let (_sink, _stream_unread) = ws.split();
        let _ = tokio::time::timeout(Duration::from_secs(30), std::future::pending::<()>()).await;
    });

    let url = format!("ws://{addr}/chat2/c1/ws?token=tok");
    let ws = cypher_net::dial::connect_ws(&url).await.unwrap();
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(64);
    let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(64);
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
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..512 {
            if out_tx.send(chunk.clone()).await.is_err() {
                break;
            }
        }
    });

    tokio::time::timeout(Duration::from_secs(3), pump_task)
        .await
        .expect("chat2 pump must exit on write_timeout well before 30s silence_lease")
        .unwrap();
    assert!(
        in_rx.recv().await.is_none(),
        "in_rx must close once pump exits"
    );

    flooder.abort();
    server.abort();
}

/// Dropping a `BinPipe` immediately aborts its owned WebSocket pump task so a
/// stalled socket cannot leak across reconnects or shutdown.
#[tokio::test]
async fn dropping_bin_pipe_immediately_aborts_pump() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(s).await.unwrap();
        let (_sink, _stream_unread) = ws.split();
        let _ = tokio::time::timeout(Duration::from_secs(30), std::future::pending::<()>()).await;
    });

    let url = format!("ws://{addr}/chat2/c1/ws?token=tok");
    let ws = cypher_net::dial::connect_ws(&url).await.unwrap();
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(64);
    let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>(64);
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
    let pipe = BinPipe::with_pump(out_tx, in_rx, pump_task.abort_handle());

    // Drop the pipe; its AbortOnDrop guard must cancel the pump immediately.
    drop(pipe);
    let join = tokio::time::timeout(Duration::from_secs(1), pump_task)
        .await
        .expect("dropping BinPipe must abort pump immediately");
    assert!(
        join.expect_err("pump task should be cancelled")
            .is_cancelled()
    );

    server.abort();
}
