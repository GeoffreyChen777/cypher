//! The encrypted-chat sync wedge of 0.4.12 (docs/development/e2e-sync-wedge.md):
//! an ACK for a queued batch whose `chat_outbox` row another client of the
//! same chat had already retired failed to persist, the client redialed,
//! resent the batch, got the same ACK and failed again — twice a second,
//! for as long as the process ran, and the chat stopped applying rows.
//!
//! These tests drive a real [`DocsStore`] through [`StoreSink`], the same
//! retire path the engine's sink takes.

use super::*;
use crate::DocsStore;

const DOC: &str = "chat-1";

/// A [`ChatDocSink`] over a real [`DocsStore`] and a live Loro document:
/// outbox rows, cursor and content go through the store's own transactions.
struct StoreSink {
    store: Arc<DocsStore>,
    doc_id: String,
    doc: loro::LoroDoc,
}

impl StoreSink {
    fn new(store: &Arc<DocsStore>) -> Arc<Self> {
        Arc::new(Self {
            store: store.clone(),
            doc_id: DOC.into(),
            doc: loro::LoroDoc::new(),
        })
    }

    fn snapshot(&self) -> Vec<u8> {
        self.doc.export(loro::ExportMode::Snapshot).unwrap()
    }

    fn persist(&self, cursor: u64) {
        self.store
            .save_snapshot_with_cursor(&self.doc_id, &self.snapshot(), cursor, 2)
            .unwrap();
    }

    fn text(&self) -> String {
        self.doc.get_text("t").to_string()
    }
}

impl ChatDocSink for StoreSink {
    fn outbox_owner(&self) -> Option<(Arc<crate::OutboxLeases>, String)> {
        Some((self.store.outbox_leases().clone(), self.doc_id.clone()))
    }
    fn load_outbox(&self) -> Result<Vec<(String, Vec<u8>)>, String> {
        self.store
            .load_outbox(&self.doc_id)
            .map_err(|e| e.to_string())
    }
    fn enqueue_outbox(&self, batch_id: &str, bytes: &[u8]) -> Result<(), String> {
        self.store
            .enqueue_outbox(&self.doc_id, batch_id, bytes)
            .map_err(|e| e.to_string())
    }
    fn update_outbox(&self, batch_id: &str, bytes: &[u8]) -> Result<(), String> {
        self.store
            .update_outbox(batch_id, bytes)
            .map_err(|e| e.to_string())
    }
    fn acknowledge_outbox(&self, batch_id: &str, cursor: u64) -> Result<(), AckError> {
        self.store
            .acknowledge_outbox(&self.doc_id, batch_id, &self.snapshot(), cursor, 2)
            .map_err(AckError::from)
    }
    fn apply_row(&self, bytes: &[u8], cursor: u64) {
        let _ = self.doc.import(bytes);
        self.persist(cursor);
    }
    fn apply_checkpoint(&self, bytes: &[u8], cursor: u64) -> Result<(), String> {
        self.doc.import(bytes).map_err(|e| e.to_string())?;
        self.persist(cursor);
        Ok(())
    }
    fn contains_frontier(&self, _frontier: &[u8]) -> bool {
        false
    }
    fn advance_cursor(&self, cursor: u64) {
        self.persist(cursor);
    }
}

fn store() -> (tempfile::TempDir, Arc<DocsStore>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(DocsStore::open(dir.path()).unwrap());
    (dir, store)
}

/// Another device's update: the owner's answer the wedged host never saw.
fn remote_answer(text: &str) -> Vec<u8> {
    let peer = loro::LoroDoc::new();
    peer.set_peer_id(77).unwrap();
    peer.get_text("t").insert(0, text).unwrap();
    peer.commit();
    peer.export(loro::ExportMode::all_updates()).unwrap()
}

fn stored_cursor(store: &DocsStore) -> u64 {
    store
        .load_snapshot_with_cursor(DOC)
        .unwrap()
        .map(|(_, cursor, _)| cursor)
        .unwrap_or(0)
}

fn queued_ids(store: &DocsStore) -> Vec<String> {
    store
        .load_outbox(DOC)
        .unwrap()
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// A send that tolerates a client that hung up: the assertions below say
/// what went wrong, not a panic in the server script.
async fn offer(end: &ServerEnd, kind: u8, header: serde_json::Value, payload: &[u8]) {
    let _ = end.tx.send(encode(kind, &header, payload)).await;
}

async fn next_push(end: &mut ServerEnd) -> Option<String> {
    let bytes = end.rx.recv().await?;
    let frame = decode(&bytes)?;
    (frame.kind == frame_type::PUSH).then(|| frame.header["batchId"].as_str().unwrap().into())
}

/// Wait on the virtual clock until `done`, or give up after `secs`.
async fn eventually(secs: u64, mut done: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while tokio::time::Instant::now() < deadline {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    done()
}

/// (a) The row of a queued batch is gone when its ACK lands (another client
/// of the chat retired it). That batch is durable: the client retires it,
/// advances its cursor, keeps the session and goes on applying rows and
/// pushing the rest of its queue.
#[tokio::test(start_paused = true)]
async fn an_ack_whose_outbox_row_is_gone_neither_redials_nor_stops_the_chat() {
    let (_dir, store) = store();
    store.enqueue_outbox(DOC, "b0", b"b0").unwrap();
    store.enqueue_outbox(DOC, "b1", b"b1").unwrap();
    let sink = StoreSink::new(&store);
    let (pipe, mut end) = pipe_pair();
    let (fetch, _) = fetcher(b"");
    let answer = remote_answer("the owner's answer");
    let gone = store.clone();
    let server = tokio::spawn(async move {
        serve_join(
            &mut end,
            serde_json::from_str(EMPTY_ROOM).unwrap(),
            &[],
            vec![],
            false,
        )
        .await;
        assert_eq!(next_push(&mut end).await.as_deref(), Some("b0"));
        // Another client of this chat retires b0 before our ACK lands.
        gone.acknowledge_outbox(DOC, "b0", b"", 0, 2).unwrap();
        offer(
            &end,
            frame_type::ACK,
            serde_json::json!({"batchId":"b0","seq":1,"dup":false}),
            &[],
        )
        .await;
        offer(
            &end,
            frame_type::ROW,
            serde_json::json!({"seq":2,"device":"phone","batchId":"p1"}),
            &answer,
        )
        .await;
        let second = next_push(&mut end).await;
        offer(
            &end,
            frame_type::ACK,
            serde_json::json!({"batchId":"b1","seq":3,"dup":false}),
            &[],
        )
        .await;
        (second, end)
    });
    let client = ChatClient::connect_with_tuned(
        connector(vec![pipe]),
        sink.clone(),
        fetch,
        "host",
        0,
        ChatTuning::default(),
    )
    .await
    .unwrap();

    let converged = eventually(30, || {
        queued_ids(&store).is_empty() && stored_cursor(&store) == 3
    })
    .await;
    let stats = client.stats();
    assert_eq!(
        stats.disconnects, 0,
        "no redial over an already-retired batch"
    );
    assert!(
        converged,
        "queue {:?}, cursor {}",
        queued_ids(&store),
        stored_cursor(&store)
    );
    assert_eq!(sink.text(), "the owner's answer", "the remote row applied");
    assert_eq!(stats.pending_pushes, 0);
    let (second, _end) = server.await.unwrap();
    assert_eq!(
        second.as_deref(),
        Some("b1"),
        "the rest of the queue went up"
    );
    client.shutdown().await;
}

/// A batch id queued under ANOTHER document is not this doc's to retire:
/// the store refuses and keeps that row, and the client neither loops nor
/// stops the chat — the room acknowledged the batch, so it leaves the queue.
#[tokio::test(start_paused = true)]
async fn an_ack_for_a_batch_another_doc_owns_keeps_its_row_and_does_not_loop() {
    let (_dir, store) = store();
    store.enqueue_outbox(DOC, "b0", b"b0").unwrap();
    let sink = StoreSink::new(&store);
    let (pipe, mut end) = pipe_pair();
    let (fetch, _) = fetcher(b"");
    let answer = remote_answer("answer");
    let moved = store.clone();
    let server = tokio::spawn(async move {
        serve_join(
            &mut end,
            serde_json::from_str(EMPTY_ROOM).unwrap(),
            &[],
            vec![],
            false,
        )
        .await;
        assert_eq!(next_push(&mut end).await.as_deref(), Some("b0"));
        // Corruption stand-in: the id is now queued under another doc.
        moved.acknowledge_outbox(DOC, "b0", b"", 0, 2).unwrap();
        moved.enqueue_outbox("other-doc", "b0", b"b0").unwrap();
        offer(
            &end,
            frame_type::ACK,
            serde_json::json!({"batchId":"b0","seq":1,"dup":false}),
            &[],
        )
        .await;
        offer(
            &end,
            frame_type::ROW,
            serde_json::json!({"seq":2,"device":"phone","batchId":"p1"}),
            &answer,
        )
        .await;
        end
    });
    let client = ChatClient::connect_with_tuned(
        connector(vec![pipe]),
        sink.clone(),
        fetch,
        "host",
        0,
        ChatTuning::default(),
    )
    .await
    .unwrap();
    let applied = eventually(30, || stored_cursor(&store) == 2).await;
    assert_eq!(client.stats().disconnects, 0, "no redial loop");
    assert!(applied, "the chat kept applying rows");
    assert_eq!(client.stats().pending_pushes, 0);
    assert_eq!(sink.text(), "answer");
    assert_eq!(
        store.load_outbox("other-doc").unwrap(),
        vec![("b0".to_string(), b"b0".to_vec())],
        "the other doc's row is kept"
    );
    let _end = server.await.unwrap();
    client.shutdown().await;
}

/// A store that fails to persist an ACK (disk full) keeps the batch for a
/// retry on a bounded backoff — without ending the session, so rows keep
/// applying meanwhile — and retires it once the store recovers.
#[tokio::test(start_paused = true)]
async fn a_failing_ack_write_retries_on_a_backoff_without_a_redial() {
    let sink = Arc::new(RecordingSink::default());
    sink.enqueue_outbox("b0", b"b0").unwrap();
    sink.ack_fails.store(true, Ordering::SeqCst);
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
        assert_eq!(next_push(&mut end).await.as_deref(), Some("b0"));
        offer(
            &end,
            frame_type::ACK,
            serde_json::json!({"batchId":"b0","seq":1,"dup":false}),
            &[],
        )
        .await;
        offer(
            &end,
            frame_type::ROW,
            serde_json::json!({"seq":2,"device":"phone","batchId":"p1"}),
            b"row-2",
        )
        .await;
        // The retry: the same batch again, answered as a duplicate.
        let again = next_push(&mut end).await;
        offer(
            &end,
            frame_type::ACK,
            serde_json::json!({"batchId":"b0","seq":1,"dup":true}),
            &[],
        )
        .await;
        (again, end)
    });
    let client = ChatClient::connect_with_tuned(
        connector(vec![pipe]),
        sink.clone(),
        fetch,
        "host",
        0,
        ChatTuning::default(),
    )
    .await
    .unwrap();
    let applied = eventually(5, || lock(&sink.rows).len() == 1).await;
    assert!(applied, "a row after the failed ACK still applied");
    assert_eq!(
        client.stats().disconnects,
        0,
        "no redial on a write failure"
    );
    assert_eq!(
        client.stats().cursor,
        2,
        "the cursor did not wait for the retire"
    );
    assert_eq!(client.stats().pending_pushes, 1, "kept for a retry");
    sink.ack_fails.store(false, Ordering::SeqCst);
    let retired = eventually(120, || sink.load_outbox().unwrap().is_empty()).await;
    assert!(retired, "retired once the store recovered");
    let (again, _end) = server.await.unwrap();
    assert_eq!(again.as_deref(), Some("b0"));
    assert_eq!(client.stats().disconnects, 0);
    client.shutdown().await;
}

/// A transport that answers its first push only when released, and says
/// when that push is over: answered, or dropped with its task.
struct HeldPushTransport {
    pushes: AtomicUsize,
    started: Arc<Notify>,
    release: Arc<Notify>,
    over: Mutex<Option<oneshot::Sender<()>>>,
}

impl ChatTransport for HeldPushTransport {
    fn fetch_rows(&self, _after: u64) -> BoxFuture<'static, Result<Vec<u8>, SyncError>> {
        Box::pin(async move { Ok(empty_chat_pull(1)) })
    }

    fn push(
        &self,
        batch_id: String,
        _bytes: Vec<u8>,
    ) -> BoxFuture<'static, Result<String, SyncError>> {
        if self.pushes.fetch_add(1, Ordering::SeqCst) > 0 {
            return Box::pin(std::future::pending());
        }
        self.started.notify_one();
        let release = self.release.clone();
        // Dropped when the push answers or its task is cancelled.
        let over = lock(&self.over).take();
        Box::pin(async move {
            let _over = over;
            release.notified().await;
            Ok(serde_json::json!({"batchId": batch_id, "seq": 1, "dup": false}).to_string())
        })
    }
}

/// (b, at the sync layer) The room switch of an encrypted chat: the host
/// drops the `chat2` client (`lock(&handle.chat2).take()`) while that
/// client's HTTPS push of the queue is still in flight, and starts the
/// `e2e1` client over the same outbox. In 0.4.12 the dropped client's HTTPS
/// task lived on, took the ACK and retired the row the new client had
/// just loaded — the wedge. Now the new client gets the doc's outbox only
/// once every task of the old one is gone, so exactly one client owns it.
#[tokio::test(start_paused = true)]
async fn a_room_switch_hands_the_outbox_to_the_new_client_only_after_the_old_one_stopped() {
    let (_dir, store) = store();
    store.enqueue_outbox(DOC, "b0", b"b0").unwrap();
    store.enqueue_outbox(DOC, "b1", b"b1").unwrap();
    let sink = StoreSink::new(&store);
    let (over_tx, over_rx) = oneshot::channel();
    let held = Arc::new(HeldPushTransport {
        pushes: AtomicUsize::new(0),
        started: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
        over: Mutex::new(Some(over_tx)),
    });
    let (fetch, _) = fetcher(b"");
    // The `chat2` client: no socket yet, its bootstrap HTTPS push in flight.
    let old = ChatClient::connect_with_transport(
        connector(vec![]),
        sink.clone(),
        fetch.clone(),
        "host",
        0,
        ChatTuning::default(),
        Some(held.clone()),
    )
    .await
    .unwrap();
    held.started.notified().await;

    // The switch: the old client is dropped, the `e2e1` one dials.
    drop(old);
    let (pipe, mut end) = pipe_pair();
    let answer = remote_answer("the owner's answer");
    let release = held.release.clone();
    let server = tokio::spawn(async move {
        serve_join(
            &mut end,
            serde_json::from_str(EMPTY_ROOM).unwrap(),
            &[],
            vec![],
            false,
        )
        .await;
        let first = next_push(&mut end).await;
        // The old room answers the old client's push now.
        release.notify_one();
        let _ = over_rx.await;
        offer(
            &end,
            frame_type::ACK,
            serde_json::json!({"batchId":"b0","seq":1,"dup":false}),
            &[],
        )
        .await;
        offer(
            &end,
            frame_type::ROW,
            serde_json::json!({"seq":2,"device":"phone","batchId":"p1"}),
            &answer,
        )
        .await;
        let second = next_push(&mut end).await;
        offer(
            &end,
            frame_type::ACK,
            serde_json::json!({"batchId":"b1","seq":3,"dup":false}),
            &[],
        )
        .await;
        (first, second, end)
    });
    let new = ChatClient::connect_with_tuned(
        connector(vec![pipe]),
        sink.clone(),
        fetch,
        "host",
        0,
        ChatTuning::default(),
    )
    .await
    .unwrap();
    assert!(
        store.outbox_leases().try_acquire(DOC).is_none(),
        "the new client owns the outbox; nobody else can take it"
    );
    let converged = eventually(30, || {
        queued_ids(&store).is_empty() && stored_cursor(&store) == 3
    })
    .await;
    assert_eq!(new.stats().disconnects, 0, "no redial loop");
    assert!(
        converged,
        "queue {:?}, cursor {}",
        queued_ids(&store),
        stored_cursor(&store)
    );
    assert_eq!(sink.text(), "the owner's answer");
    let (first, second, _end) = server.await.unwrap();
    assert_eq!(first.as_deref(), Some("b0"));
    assert_eq!(second.as_deref(), Some("b1"));
    assert_eq!(
        held.pushes.load(Ordering::SeqCst),
        1,
        "the dropped client pushed nothing more"
    );
    new.shutdown().await;
    assert!(
        store.outbox_leases().try_acquire(DOC).is_some(),
        "a stopped client gives the outbox back"
    );
}

/// Upgrade heal: a store left wedged by 0.4.12 — queued rows behind a head
/// batch whose row an old client retired, the cursor stuck at 2 in `e2e1`,
/// the owner's answers on the server but not applied — drains on the next
/// start with no manual step.
#[tokio::test(start_paused = true)]
async fn a_store_wedged_by_0_4_12_drains_on_the_next_start() {
    let (_dir, store) = store();
    // The wedged state: b0 retired by the old client (gone), b1..b3 queued
    // behind it, cursor 2.
    store
        .save_snapshot_with_cursor(
            DOC,
            &loro::LoroDoc::new()
                .export(loro::ExportMode::Snapshot)
                .unwrap(),
            2,
            2,
        )
        .unwrap();
    for id in ["b1", "b2", "b3"] {
        store.enqueue_outbox(DOC, id, id.as_bytes()).unwrap();
    }
    let sink = StoreSink::new(&store);
    let (pipe, mut end) = pipe_pair();
    let (fetch, _) = fetcher(b"");
    let answer = remote_answer("the owner's answer");
    let server = tokio::spawn(async move {
        let state = serde_json::json!({"headSeq":3,"seqFloor":0,"checkpointSeq":0,
            "checkpointSize":0,"rowCount":3,"rowBytes":3});
        // The room: b0 and an earlier own row, then the owner's answer.
        let after = serve_join(
            &mut end,
            state,
            &[],
            vec![
                (1, "host", b"b0".to_vec()),
                (2, "host", b"own".to_vec()),
                (3, "phone", answer),
            ],
            false,
        )
        .await;
        let mut pushed = Vec::new();
        for seq in 4..=6 {
            let Some(id) = next_push(&mut end).await else {
                break;
            };
            offer(
                &end,
                frame_type::ACK,
                serde_json::json!({"batchId": id, "seq": seq, "dup": false}),
                &[],
            )
            .await;
            pushed.push(id);
        }
        (after, pushed, end)
    });
    let client = ChatClient::connect_with_tuned(
        connector(vec![pipe]),
        sink.clone(),
        fetch,
        "host",
        stored_cursor(&store),
        ChatTuning::default(),
    )
    .await
    .unwrap();
    let drained = eventually(30, || {
        queued_ids(&store).is_empty() && stored_cursor(&store) == 6
    })
    .await;
    assert!(
        drained,
        "queue {:?}, cursor {}",
        queued_ids(&store),
        stored_cursor(&store)
    );
    assert_eq!(sink.text(), "the owner's answer");
    let (_after, pushed, _end) = server.await.unwrap();
    assert_eq!(pushed, vec!["b1", "b2", "b3"]);
    assert_eq!(client.stats().disconnects, 0);
    client.shutdown().await;
}
