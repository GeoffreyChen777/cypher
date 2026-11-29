//! An encrypted chat's room (`e2e1/{chatId}`, docs/design/e2e-chats.md §4.4,
//! §5): the client seals what it pushes and opens what it reads through a
//! [`RoomCipher`]; the sink sees plaintext only. And the stub a plaintext
//! dial finds in `chat2/{chatId}` (§5.2).

use super::*;
use cypher_e2e::ContentKey;

fn cipher(keys: Vec<ContentKey>) -> Arc<RoomCipher> {
    Arc::new(RoomCipher::new("chat-e", Arc::new(StaticKeys(keys))))
}

/// Answers checkpoint fetches with one body after the other.
struct SeqFetcher {
    bodies: Mutex<VecDeque<Vec<u8>>>,
    calls: AtomicUsize,
}

impl CheckpointFetcher for SeqFetcher {
    fn fetch(&self) -> BoxFuture<'static, Result<Vec<u8>, SyncError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let body = lock(&self.bodies).pop_front().unwrap_or_default();
        Box::pin(async move { Ok(body) })
    }
}

fn state(head: u64, checkpoint_seq: u64, checkpoint_size: u64) -> serde_json::Value {
    serde_json::json!({"headSeq": head, "seqFloor": checkpoint_seq,
        "checkpointSeq": checkpoint_seq, "checkpointSize": checkpoint_size,
        "rowCount": head - checkpoint_seq, "rowBytes": 100})
}

async fn sealed_client(
    pipes: Vec<BinPipe>,
    sink: Arc<RecordingSink>,
    fetcher: Arc<dyn CheckpointFetcher>,
    cipher: Arc<RoomCipher>,
) -> Result<ChatClient, SyncError> {
    ChatClient::connect_with_options(
        connector(pipes),
        sink,
        fetcher,
        "dev-a",
        0,
        ChatTuning::default(),
        None,
        Some(cipher),
    )
    .await
}

#[tokio::test(start_paused = true)]
async fn a_sealed_room_round_trips_and_skips_rows_that_dont_open() {
    let key = ContentKey::generate();
    let room = cipher(vec![key.clone()]);
    let checkpoint = room.seal_checkpoint(1, b"vv-1", b"snapshot-1").unwrap();
    let good = room.seal_row("b2", "dev-b", b"update-2").unwrap();
    // Sealed for another batch: the Edge renamed it.
    let moved = room.seal_row("b-other", "dev-b", b"update-3").unwrap();
    let fetcher = Arc::new(SeqFetcher {
        bodies: Mutex::new(VecDeque::from([checkpoint.body.clone()])),
        calls: AtomicUsize::new(0),
    });
    let (pipe, mut end) = pipe_pair();
    let sink = Arc::new(RecordingSink::default());
    let server = tokio::spawn({
        let frontier = checkpoint.frontier.clone();
        async move {
            let after = serve_join(
                &mut end,
                state(4, 1, 500),
                &frontier,
                vec![
                    (2, "dev-b", good),
                    (3, "dev-b", moved),
                    (4, "dev-b", b"\x00plain loro bytes".to_vec()),
                ],
                false,
            )
            .await;
            assert_eq!(after, 1);
            end
        }
    });
    let client = sealed_client(vec![pipe], sink.clone(), fetcher.clone(), room.clone())
        .await
        .expect("joins");
    let mut end = server.await.unwrap();
    assert_eq!(fetcher.calls.load(Ordering::SeqCst), 1);
    assert_eq!(*lock(&sink.checkpoints), vec![(b"snapshot-1".to_vec(), 1)]);
    assert_eq!(*lock(&sink.rows), vec![(b"update-2".to_vec(), 2)]);
    assert_eq!(
        *lock(&sink.cursor_advances),
        vec![3, 4],
        "skipped rows advance the cursor"
    );
    let stats = client.stats();
    assert_eq!(stats.cursor, 4);
    assert_eq!(stats.unreadable_rows, 2);

    // A push leaves sealed; the outbox keeps the plaintext.
    client.enqueue_update(b"mine".to_vec());
    client.flush_pending();
    let push = expect_kind(&mut end, frame_type::PUSH).await;
    let batch_id = push.header["batchId"].as_str().unwrap().to_string();
    assert_ne!(push.payload, b"mine");
    assert_eq!(
        room.open_row(&batch_id, "dev-a", &push.payload).unwrap(),
        b"mine"
    );
    assert_eq!(lock(&sink.outbox)[0].1, b"mine");
    client.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_torn_checkpoint_frontier_pair_redials_and_the_next_pair_imports() {
    let room = cipher(vec![ContentKey::generate()]);
    let first = room.seal_checkpoint(0, b"vv", b"old").unwrap();
    let replaced = room.seal_checkpoint(0, b"vv", b"new").unwrap();
    // The state advertised `first`'s frontier, but the download got the
    // checkpoint that replaced it.
    let fetcher = Arc::new(SeqFetcher {
        bodies: Mutex::new(VecDeque::from([
            replaced.body.clone(),
            replaced.body.clone(),
        ])),
        calls: AtomicUsize::new(0),
    });
    let (pipe1, mut end1) = pipe_pair();
    let (pipe2, mut end2) = pipe_pair();
    let (pipe3, mut end3) = pipe_pair();
    let sink = Arc::new(RecordingSink::default());
    let server = tokio::spawn(async move {
        // Joined plainly first (no checkpoint yet), then the socket dies.
        serve_join(&mut end1, state(0, 0, 0), &[], vec![], false).await;
        drop(end1);
        // Torn pair: the client fetches, refuses, and hangs up.
        let _hello = expect_kind(&mut end2, frame_type::HELLO).await;
        send(&end2, frame_type::STATE, state(0, 0, 900), &first.frontier).await;
        assert!(end2.rx.recv().await.is_none(), "the torn session ends");
        // A consistent pair on the next dial.
        serve_join(
            &mut end3,
            state(0, 0, 900),
            &replaced.frontier,
            vec![],
            true,
        )
        .await;
        end3
    });
    let client = sealed_client(
        vec![pipe1, pipe2, pipe3],
        sink.clone(),
        fetcher.clone(),
        room,
    )
    .await
    .expect("joins");
    let _end3 = server.await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while lock(&sink.checkpoints).is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "never imported");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(*lock(&sink.checkpoints), vec![(b"new".to_vec(), 0)]);
    assert_eq!(fetcher.calls.load(Ordering::SeqCst), 2);
    client.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_plaintext_dial_that_finds_a_stub_imports_nothing_and_says_so() {
    let (pipe, mut end) = pipe_pair();
    let sink = Arc::new(RecordingSink::default());
    let (fetch, fetch_calls) = fetcher(b"stub snapshot");
    let stub_state = serde_json::json!({"headSeq": 3, "seqFloor": 3, "checkpointSeq": 3,
        "checkpointSize": 900, "rowCount": 0, "rowBytes": 0, "stub": "e2e1"});
    // The HTTPS pull beside the dial sees the same stub.
    let transport = Arc::new(FixedChatTransport {
        body: framed_pull(vec![encode(frame_type::STATE, &stub_state, b"vv")]),
        pushes: Mutex::new(vec![]),
    });
    let server = tokio::spawn({
        let stub_state = stub_state.clone();
        async move {
            let _hello = expect_kind(&mut end, frame_type::HELLO).await;
            send(&end, frame_type::STATE, stub_state, b"vv").await;
            // No rows request: the client leaves.
            assert!(end.rx.recv().await.is_none());
        }
    });
    let client = ChatClient::connect_with_transport(
        connector(vec![pipe]),
        sink.clone(),
        fetch,
        "dev-a",
        0,
        ChatTuning::default(),
        Some(transport.clone()),
    )
    .await
    .expect("local-first start");
    let mut events = client.events();
    client.enqueue_update(b"typed before the switch".to_vec());
    server.await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !client.stats().stubbed {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The event can fire before a subscriber exists (the pull runs at
    // once); `stats().stubbed` is the durable signal.
    let _ = events.try_recv();
    assert_eq!(fetch_calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert!(lock(&sink.checkpoints).is_empty() && lock(&sink.rows).is_empty());
    // The queued write stays in the outbox for the sealed client.
    assert_eq!(lock(&sink.outbox).len(), 1);
    client.shutdown().await;
}
