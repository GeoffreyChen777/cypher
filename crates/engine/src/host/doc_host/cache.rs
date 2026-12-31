//! The warm-doc cache: resident-memory budget, idle TTL, and LRU eviction of idle docs.

use std::time::Duration;

use super::*;

/// Warm-doc LRU: how many unwatched, run-less docs stay fully open. Everything
/// beyond this (and beyond [`cypher_doc::DOC_LRU_BYTE_BUDGET`]) is evicted
/// oldest-access-first — reopening from the SQLite snapshot measured within
/// ~11ms of a warm doc, so the cap trades no perceptible open latency.
const WARM_DOC_CAP: usize = 24;

/// Resident-memory estimate per compressed snapshot byte. Loro snapshots are
/// columnar+compressed; the in-memory doc plus mirror runs well above the blob
/// size. A rough multiplier is enough here — the budget is a safety ceiling,
/// the count cap does the day-to-day work.
pub(super) const RESIDENT_BYTES_PER_SNAPSHOT_BYTE: usize = 6;

/// Floor per open doc (room socket buffers, tasks) regardless of content size.
pub(super) const DOC_RESIDENT_FLOOR_BYTES: usize = 512 * 1024;

/// Docs touched this recently are never evicted. Closes the open→attach race:
/// `open()` returns a handle, and until the caller's `watch_messages` lands
/// the doc is unwatched and unpinned — a concurrent eviction would orphan the
/// watcher on a roomless doc that renders once and never updates again.
const EVICT_MIN_IDLE_MS: i64 = 30_000;

/// Default idle eviction TTL for unwatched, unpinned docs: 10 minutes.
/// Cold reopen from SQLite takes ~11ms and remote commands wake cold hosts
/// via `DeviceRoom` durable nudges, so idle chats need not keep live
/// `ChatRoom` WebSockets open indefinitely.
pub(super) const DEFAULT_IDLE_EVICT_TTL: Duration = Duration::from_secs(10 * 60);

/// Default cadence of the periodic idle-eviction sweep task.
pub(super) const DEFAULT_IDLE_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq)]
enum EvictMode {
    /// Evict oldest idle docs while over [`WARM_DOC_CAP`] or byte budget.
    Budget,
    /// Evict while over budget or while the room budget is full (preferring
    /// handles that hold a room slot).
    Rooms,
    /// Evict every unpinned handle whose idle age reached `idle_evict_ttl`.
    IdleTtl,
}

impl DocHost {
    /// Configure the idle eviction TTL and periodic sweep interval (tests).
    pub fn set_idle_eviction(&self, ttl: Duration, sweep_interval: Duration) {
        let ttl_ms = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX).max(0);
        let interval_ms = u64::try_from(sweep_interval.as_millis())
            .unwrap_or(u64::MAX)
            .max(1);
        self.inner
            .idle_evict_ttl_ms
            .store(ttl_ms, Ordering::Relaxed);
        self.inner
            .idle_sweep_interval_ms
            .store(interval_ms, Ordering::Relaxed);
        let started_now =
            tokio::runtime::Handle::try_current().is_ok() && self.ensure_idle_sweeper();
        if !started_now {
            self.inner.idle_sweep_notify.notify_one();
        }
    }

    fn idle_evict_ttl_ms(&self) -> i64 {
        self.inner.idle_evict_ttl_ms.load(Ordering::Relaxed)
    }

    fn idle_sweep_interval(&self) -> Duration {
        Duration::from_millis(
            self.inner
                .idle_sweep_interval_ms
                .load(Ordering::Relaxed)
                .max(1),
        )
    }

    /// Start the lightweight periodic idle-eviction sweep task once per host.
    /// Returns `true` if this call spawned the task, `false` if already running.
    /// The task holds only a [`WeakDocHost`] and rides [`DocHost::spawn_worker`]
    /// so it stops cleanly on both `shutdown_workers()` and `DocHost` drop.
    pub(super) fn ensure_idle_sweeper(&self) -> bool {
        if self
            .inner
            .idle_sweeper_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        let weak = self.downgrade();
        let notify = self.inner.idle_sweep_notify.clone();
        self.spawn_worker(async move {
            loop {
                let interval = match weak.upgrade() {
                    Some(host) => host.idle_sweep_interval(),
                    None => return,
                };
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {
                        let Some(host) = weak.upgrade() else { return };
                        host.evict_idle();
                    }
                    _ = notify.notified() => {
                        // Sweep interval was updated; loop to arm the new cadence.
                    }
                }
            }
        });
        true
    }

    /// Evict every unpinned handle whose idle age reached the configured idle
    /// TTL (at least [`EVICT_MIN_IDLE_MS`]).
    pub fn evict_idle(&self) {
        self.evict_with_mode(EvictMode::IdleTtl);
    }

    /// LRU eviction: while the warm set exceeds [`WARM_DOC_CAP`] or the
    /// resident estimate exceeds `DOC_LRU_BYTE_BUDGET`, close the
    /// least-recently-touched unpinned docs. Pinned (never evicted):
    /// - watched docs (`messages_tx` / `commands_tx` has receivers — a UI view);
    /// - docs with a live writer (`Arc<SessionDoc>` held outside the handle —
    ///   a run streaming into it);
    /// - host-side docs with pending or executing commands;
    /// - docs with unsynced local writes (`chat2_feed_queued`,
    ///   `chat2_pending_local`, `chat2` pending/in-flight pushes, or SQLite
    ///   `chat_outbox`).
    ///
    /// Eviction flushes a final snapshot, so reopen loses nothing; missed
    /// remote updates re-arrive through the room join's VV backfill.
    ///
    /// Lock discipline: the `handles` map lock is held only for atomic reads
    /// and the removal itself. Whether a doc is pinned is decided with the
    /// lock released — it reads the doc's ledger and launch records, the
    /// registry and SQLite, and under "Only paired devices" it once went
    /// through `open()`, which re-took this same lock and froze the engine
    /// (every later doc access queued behind the deadlocked thread). The
    /// atomic pins and in-memory outbox state are re-checked under the lock
    /// just before removal, so a doc opened (every `open()` touches it,
    /// including the one that queues a command), watched, given a live writer,
    /// or given a local write meanwhile stays.
    pub(super) fn evict_over_budget(&self) {
        self.evict_with_mode(EvictMode::Budget);
    }

    /// The eviction pass. With `for_rooms` (a join waits for a room slot,
    /// `rooms.rs`) it also runs while the room budget is full, and then
    /// evicts only docs that hold a room: an idle doc without one frees
    /// nothing. The same guards hold either way: never a doc touched in the
    /// last [`EVICT_MIN_IDLE_MS`], never a pinned one.
    pub(super) fn evict(&self, for_rooms: bool) {
        self.evict_with_mode(if for_rooms {
            EvictMode::Rooms
        } else {
            EvictMode::Budget
        });
    }

    fn evict_with_mode(&self, mode: EvictMode) {
        let min_idle_ms = match mode {
            EvictMode::Budget | EvictMode::Rooms => EVICT_MIN_IDLE_MS,
            EvictMode::IdleTtl => self.idle_evict_ttl_ms().max(EVICT_MIN_IDLE_MS),
        };
        let mut by_age: Vec<(i64, Arc<ChatDocHandle>)> = lock(&self.inner.handles)
            .values()
            .map(|h| (h.last_access.load(Ordering::Relaxed), h.clone()))
            .collect();
        by_age.sort_unstable_by_key(|(last_access, _)| *last_access);
        for (last_access, candidate) in by_age {
            if now_ms() - last_access < min_idle_ms {
                // Sorted oldest-first: everything after this is younger.
                return;
            }
            match mode {
                EvictMode::Budget => {
                    if !self.over_budget() {
                        return;
                    }
                }
                EvictMode::Rooms => {
                    let over = self.over_budget();
                    let rooms_short = self.inner.room_slots.full();
                    if !over && !rooms_short {
                        return;
                    }
                    if !over && lock(&candidate.room_slot).is_none() {
                        continue;
                    }
                }
                EvictMode::IdleTtl => {}
            }
            if candidate.ephemeral.load(Ordering::Acquire) || self.pinned(&candidate) {
                continue;
            }
            let evicted = {
                let mut handles = lock(&self.inner.handles);
                let still_evictable = handles
                    .get(&candidate.chat_id)
                    .is_some_and(|current| Arc::ptr_eq(current, &candidate))
                    && !candidate.ephemeral.load(Ordering::Acquire)
                    && is_idle_for(&candidate, min_idle_ms)
                    && !in_use(&candidate)
                    && !has_unsynced_in_memory(&candidate);
                if still_evictable {
                    handles.remove(&candidate.chat_id)
                } else {
                    None
                }
            };
            if let Some(handle) = evicted {
                // Its room slot goes back now: the next look at the budget
                // (this pass's, a waiting join's) sees it free.
                let slot = lock(&handle.room_slot).take();
                drop(slot);
                // And its client stops with it: a holder may keep the
                // evicted handle alive, and a reopen's client waits for the
                // chat's outbox until this one is gone (one client per
                // outbox, `OutboxLeases`). Flush any deferred batch first.
                lock(&handle.chat2_feed_tx).take();
                let client = lock(&handle.chat2).take();
                if let Some(client) = client {
                    client.flush_pending();
                    drop(client);
                }
                // Final flush outside the map lock; ≤1s of changes could be
                // pending in the snapshot debounce.
                self.save_snapshot(&handle);
                let reason = match mode {
                    EvictMode::IdleTtl => "idle TTL",
                    EvictMode::Budget | EvictMode::Rooms => "LRU",
                };
                tracing::debug!(chat = %handle.chat_id, reason, "doc evicted");
            }
        }
    }
}

/// Not touched for at least `min_idle_ms`. Every `open()` touches, so this is
/// also what keeps a doc someone just opened (to queue a command, attach a
/// watch) from being evicted under them.
fn is_idle_for(handle: &ChatDocHandle, min_idle_ms: i64) -> bool {
    now_ms() - handle.last_access.load(Ordering::Relaxed) >= min_idle_ms
}

/// The pins that are plain atomic reads, safe under the map lock: a
/// transcript/command watcher, or a live writer (the handle itself holds one
/// doc ref; more means a run or stream holding it).
fn in_use(handle: &ChatDocHandle) -> bool {
    handle.messages_tx.receiver_count() > 0
        || handle.commands_tx.receiver_count() > 0
        || Arc::strong_count(&handle.doc) > 1
}

/// In-memory unsynced local writes: queued on the feed pump, parked before
/// room join, or pending/in-flight inside `chat2`. Lock order matches
/// `route_local_update` and `spawn_chat2_join` (`chat2` before
/// `chat2_pending_local`), so draining the pending buffer into a newly joined
/// client cannot open a gap where both read empty.
fn has_unsynced_in_memory(handle: &ChatDocHandle) -> bool {
    if handle.chat2_feed_queued.load(Ordering::Acquire) > 0 {
        return true;
    }
    let chat2 = lock(&handle.chat2);
    if chat2.as_ref().is_some_and(|c| c.has_pending_pushes()) {
        return true;
    }
    !lock(&handle.chat2_pending_local).is_empty()
}

impl DocHost {
    /// Whether the warm-doc cache resident set is over its count or byte cap.
    fn over_budget(&self) -> bool {
        let handles = lock(&self.inner.handles);
        let estimate = handles
            .values()
            .map(|h| h.resident_estimate())
            .sum::<usize>();
        handles.len() > WARM_DOC_CAP || estimate > cypher_doc::DOC_LRU_BYTE_BUDGET
    }

    /// Whether `handle` needs a room slot immediately even past `ROOM_CAP`
    /// (`rooms.rs`): watched transcript/commands, live writer, or pending host
    /// command. Kept distinct from outbox pinning so opening many offline
    /// chats at once still respects the FD-guarding room budget.
    pub(super) fn urgent_for_room(&self, handle: &ChatDocHandle) -> bool {
        if in_use(handle) {
            return true;
        }
        self.has_pending_host_commands(handle)
    }

    fn has_pending_host_commands(&self, handle: &ChatDocHandle) -> bool {
        if !self.is_host_of(handle) {
            return false;
        }
        let is_processed = |id: &str| self.inner.store.is_processed(id).unwrap_or(false);
        match handle.doc.read_commands() {
            Ok(commands) => commands.iter().any(|c| {
                c.status == SessionCommandStatus::Pending
                    && (!is_processed(&c.id) || lock(&self.inner.executing).contains(&c.id))
            }),
            // Unreadable ledger: keep the doc, never evict blind.
            Err(_) => true,
        }
    }

    /// Whether `handle` has unsynced local writes in memory or in the SQLite
    /// outbox. Evicting while unsynced would orphan local mutations on disk
    /// until the chat is manually reopened.
    fn has_unsynced_writes(&self, handle: &ChatDocHandle) -> bool {
        has_unsynced_in_memory(handle)
            || self.inner.store.has_outbox(&handle.chat_id).unwrap_or(true)
    }

    /// Whether `handle` must stay open (never evicted). Called without the
    /// `handles` lock and never takes it: the doc is read through `handle`,
    /// never through `open()`.
    pub(super) fn pinned(&self, handle: &ChatDocHandle) -> bool {
        self.urgent_for_room(handle) || self.has_unsynced_writes(handle)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::TryLockError;
    use std::time::Duration;

    use cypher_doc::LaunchFact;

    use super::*;

    /// "Only paired devices" on, every launch record trusted. With a host
    /// set, each question also checks that the asker doesn't hold the doc
    /// map lock: an eviction that decides under it is one `open()` away
    /// from the freeze this module once had.
    #[derive(Default)]
    struct PairedOnly {
        host: OnceLock<DocHost>,
        asked_under_lock: AtomicBool,
    }

    impl PairedOnly {
        fn probe(&self) {
            let Some(host) = self.host.get() else { return };
            // Another thread's brief hold is fine; a lock held across the
            // question (by the asking thread, or for the whole pass) is not.
            for _ in 0..200 {
                if !matches!(host.inner.handles.try_lock(), Err(TryLockError::WouldBlock)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            self.asked_under_lock.store(true, Ordering::SeqCst);
        }
    }

    #[async_trait::async_trait]
    impl CommandTrust for PairedOnly {
        fn sign(&self, _: &[u8]) -> Option<[u8; 64]> {
            Some([7; 64])
        }
        fn is_own_signature(&self, _: &cypher_doc::CommandAuth) -> bool {
            true
        }
        fn is_receive_only(&self, _: &str) -> bool {
            false
        }
        async fn check(&self, _: &str, _: &cypher_doc::CommandAuth) -> Result<(), String> {
            Ok(())
        }
        fn strict(&self) -> bool {
            self.probe();
            true
        }
        fn trusts_record(&self, _: &str, _: &cypher_doc::CommandAuth) -> bool {
            self.probe();
            true
        }
    }

    /// A runtime that never waits on its workers when dropped: a test that
    /// catches a deadlock must fail, not hang on the stuck worker.
    struct Runtime(Option<tokio::runtime::Runtime>);

    impl Drop for Runtime {
        fn drop(&mut self) {
            if let Some(runtime) = self.0.take() {
                runtime.shutdown_background();
            }
        }
    }

    struct Rig {
        host: DocHost,
        trust: Arc<PairedOnly>,
        _dir: tempfile::TempDir,
        runtime: Runtime,
    }

    fn rig() -> Rig {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let host = DocHost::new(
            Arc::new(DocsStore::open(dir.path()).unwrap()),
            DocHostConfig {
                device_id: "this-device".into(),
                default_harness: HarnessId::Pi,
                edge: None,
            },
        );
        let trust = Arc::new(PairedOnly::default());
        host.set_command_trust(trust.clone());
        let _ = trust.host.set(host.clone());
        Rig {
            host,
            trust,
            _dir: dir,
            runtime: Runtime(Some(runtime)),
        }
    }

    impl Rig {
        /// Run `f` on its own thread (in the runtime) and fail if it doesn't
        /// return: a deadlock fails the test instead of hanging it.
        fn within_deadline<T: Send + 'static>(
            &self,
            what: &str,
            f: impl FnOnce(DocHost) -> T + Send + 'static,
        ) -> T {
            let runtime = self.runtime.0.as_ref().unwrap().handle().clone();
            let host = self.host.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _entered = runtime.enter();
                let _ = tx.send(f(host));
            });
            rx.recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|_| panic!("{what} never returned: the engine would freeze here"))
        }

        /// Open `chat` and date its last access `idle_s` seconds back.
        fn open_idle(&self, chat: &str, idle_s: i64) -> Arc<ChatDocHandle> {
            let chat = chat.to_string();
            let handle = self.within_deadline("open", move |host| host.open(&chat).unwrap());
            age(&handle, idle_s);
            handle
        }

        fn open_chats(&self) -> Vec<String> {
            let mut chats: Vec<String> = lock(&self.host.inner.handles).keys().cloned().collect();
            chats.sort();
            chats
        }

        fn assert_never_asked_under_lock(&self) {
            assert!(
                !self.trust.asked_under_lock.load(Ordering::SeqCst),
                "trust was asked while the doc map lock was held"
            );
        }
    }

    fn age(handle: &ChatDocHandle, idle_s: i64) {
        handle
            .last_access
            .store(now_ms() - idle_s * 1000, Ordering::Relaxed);
    }

    fn pending_interrupt(id: &str) -> SessionCommandEntry {
        SessionCommandEntry {
            id: id.into(),
            payload: SessionCommandPayload::Interrupt {},
            issued_by: "this-device".into(),
            issued_at: now_ms(),
            based_on: None,
            expires_at: None,
            status: SessionCommandStatus::Pending,
            resolution: None,
            sent_at: None,
            dismissed: false,
            author: None,
            forwarded_from: None,
        }
    }

    /// The 2026-11-17 freeze: "Only paired devices" on, 12 warm docs idle,
    /// and a workspace's `start_session` opens a 13th. The open's eviction
    /// pass asked whether an idle doc was pinned while holding the doc map
    /// lock, and the question re-opened the doc through `open()`: the same
    /// lock again, so the engine stopped for good.
    #[test]
    fn opening_past_the_cap_under_only_paired_devices_evicts_and_returns() {
        let rig = rig();
        let _entered = rig.runtime.0.as_ref().unwrap().enter();
        for i in 0..WARM_DOC_CAP {
            rig.open_idle(&format!("chat-{i:02}"), 600 - i as i64);
        }
        rig.within_deadline("opening a doc past the cap", |host| {
            host.open("worker-session").unwrap();
        });
        let open = rig.open_chats();
        assert_eq!(open.len(), WARM_DOC_CAP, "{open:?}");
        assert!(
            !open.contains(&"chat-00".to_string()),
            "the oldest idle doc goes: {open:?}"
        );
        assert!(open.contains(&"worker-session".to_string()));
        rig.assert_never_asked_under_lock();
    }

    /// Under "Only paired devices" the trusted host record in the doc itself
    /// decides whether its pending commands pin it, read from the handle in
    /// hand: deciding must not reopen (and so re-touch) the doc either.
    #[test]
    fn the_trusted_host_record_decides_what_eviction_keeps() {
        let rig = rig();
        let _entered = rig.runtime.0.as_ref().unwrap().enter();
        for (chat, host) in [("ours", "this-device"), ("theirs", "other-device")] {
            let fact = LaunchFact::Host {
                device_id: host.into(),
                cwd: None,
            };
            assert!(rig.host.record_launch(chat, &fact).unwrap());
            rig.host
                .open(chat)
                .unwrap()
                .doc
                .queue_command(&pending_interrupt(&format!("cmd-{chat}")))
                .unwrap();
        }
        let ours = rig.open_idle("ours", 900);
        rig.open_idle("theirs", 800);
        for i in 0..WARM_DOC_CAP - 1 {
            rig.open_idle(&format!("filler-{i:02}"), 600 - i as i64);
        }
        let ours_access = ours.last_access.load(Ordering::Relaxed);
        drop(ours);

        rig.within_deadline("an eviction pass", |host| host.evict_over_budget());

        let open = rig.open_chats();
        assert_eq!(open.len(), WARM_DOC_CAP, "{open:?}");
        assert!(
            open.contains(&"ours".to_string()),
            "a doc hosted here with a pending command stays: {open:?}"
        );
        assert!(
            !open.contains(&"theirs".to_string()),
            "another device's doc is not this host's to keep: {open:?}"
        );
        let ours = lock(&rig.host.inner.handles).get("ours").cloned().unwrap();
        assert_eq!(
            ours.last_access.load(Ordering::Relaxed),
            ours_access,
            "deciding re-opened (and touched) the doc"
        );
        rig.assert_never_asked_under_lock();
    }

    /// The pins re-checked under the lock still hold: a watched doc stays
    /// however old, and the next-oldest idle one goes instead.
    #[test]
    fn a_watched_doc_stays_and_the_next_oldest_goes() {
        let rig = rig();
        let _entered = rig.runtime.0.as_ref().unwrap().enter();
        let watched = rig.open_idle("chat-00", 900);
        let _watch = watched.watch_messages();
        age(&watched, 900);
        drop(watched);
        for i in 1..=WARM_DOC_CAP {
            rig.open_idle(&format!("chat-{i:02}"), 600 - i as i64);
        }

        rig.within_deadline("an eviction pass", |host| host.evict_over_budget());

        let open = rig.open_chats();
        assert_eq!(open.len(), WARM_DOC_CAP, "{open:?}");
        assert!(open.contains(&"chat-00".to_string()), "{open:?}");
        assert!(!open.contains(&"chat-01".to_string()), "{open:?}");
        rig.assert_never_asked_under_lock();
    }

    /// CH1: `WARM_DOC_CAP` is 24, and `read_local_readonly` (plus local
    /// read-only callers like `owner_words_env`) reads stored + outbox data
    /// without inserting into `handles`, without evicting warm handles, and
    /// without dialing any ChatRoom sockets.
    #[test]
    fn local_readonly_reads_without_eviction_or_chatroom_sockets() {
        assert_eq!(WARM_DOC_CAP, 24);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());

        // Seed a stored local doc + an uncompacted outbox update for `cold-local`.
        let seeded = SessionDoc::init("cold-local").unwrap();
        seeded
            .queue_command(&SessionCommandEntry {
                id: "cmd-1".into(),
                payload: SessionCommandPayload::Run {
                    request: cypher_proto::RunRequest {
                        prompt: "ship the release".into(),
                        harness: Some(HarnessId::Pi),
                        model: None,
                        reasoning: None,
                        model_options: serde_json::Map::new(),
                        cwd: "/tmp".into(),
                        sandbox: cypher_proto::SandboxLevel::WorkspaceWrite,
                        auto_approve: false,
                        resume: None,
                        attachments: Vec::new(),
                        pending_attachments: Vec::new(),
                        worktree: None,
                    },
                    message_id: "msg-1".into(),
                    agent_prompt: None,
                },
                issued_by: "this-device".into(),
                issued_at: now_ms(),
                based_on: None,
                expires_at: None,
                status: SessionCommandStatus::Applied,
                resolution: None,
                sent_at: None,
                dismissed: false,
                author: None,
                forwarded_from: None,
            })
            .unwrap();
        let snap = seeded.doc().export(loro::ExportMode::Snapshot).unwrap();
        store
            .save_snapshot_with_cursor("cold-local", &snap, 1, 2)
            .unwrap();
        let vv = seeded.doc().oplog_vv();
        seeded
            .push_message(&SessionMessageEntry {
                id: "msg-outbox".into(),
                role: cypher_doc::MessageRole::User,
                parts: vec![MessagePart::Text {
                    id: "p1".into(),
                    text: "outbox-only line".into(),
                    agent_text: None,
                }],
                status: Some(MessageStatus::Complete),
                device_id: "this-device".into(),
                created_at: now_ms(),
                continuation_of: None,
                completed_at: None,
                comments: Vec::new(),
                models: Vec::new(),
                turn_changes: None,
                recovery: None,
            })
            .unwrap();
        let outbox_bytes = seeded.doc().export(loro::ExportMode::updates(&vv)).unwrap();
        store
            .enqueue_outbox("cold-local", "b-outbox", &outbox_bytes)
            .unwrap();

        // Bind a counting TCP listener as the fake Edge so any accidental WS/HTTP dial shows up.
        let dials = Arc::new(AtomicUsize::new(0));
        let (addr, server_task) = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let count = dials.clone();
            let task = tokio::spawn(async move {
                while let Ok((_stream, _)) = listener.accept().await {
                    count.fetch_add(1, Ordering::SeqCst);
                }
            });
            (addr, task)
        });

        let _entered = runtime.enter();
        // Fill the warm cache to WARM_DOC_CAP on an edge-less host first, then
        // verify read_local_readonly on a second host WITH EdgeConfig dials 0.
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "this-device".into(),
                default_harness: HarnessId::Pi,
                edge: Some(EdgeConfig::with_static_token(
                    format!("http://{addr}"),
                    "tok",
                )),
            },
        );
        // Pre-populate WARM_DOC_CAP ephemeral warm handles so eviction would trip on open().
        for i in 0..WARM_DOC_CAP {
            let h = host.open_ephemeral(&format!("warm-{i:02}")).unwrap();
            age(&h, 600);
        }
        assert_eq!(lock(&host.inner.handles).len(), WARM_DOC_CAP);

        // Read `cold-local` via `read_local_readonly`: sees both snapshot command and outbox message.
        let (cmds, entries) = host
            .read_local_readonly("cold-local", |doc| {
                (
                    doc.read_commands().unwrap().len(),
                    doc.read_entries().unwrap().len(),
                )
            })
            .unwrap()
            .expect("stored doc found");
        assert_eq!(cmds, 1);
        assert_eq!(entries, 1);

        // Calling `owner_words_env` also uses the local read-only path.
        let words = host
            .owner_words_env("cold-local", &crate::host::doc_host::ChatOrigin::default())
            .expect("owner words read");
        assert!(words.contains("ship the release"), "{words}");

        // Zero handles added, zero warm handles evicted, zero sockets dialed!
        assert_eq!(lock(&host.inner.handles).len(), WARM_DOC_CAP);
        assert!(!lock(&host.inner.handles).contains_key("cold-local"));
        runtime.block_on(async {
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        });
        assert_eq!(
            dials.load(Ordering::SeqCst),
            0,
            "local read-only reads must dial 0 ChatRoom sockets"
        );
        server_task.abort();
        runtime.shutdown_background();
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    /// Periodic idle-TTL sweeper evicts unpinned handles older than `idle_evict_ttl`
    /// while leaving fresher handles open, flushes the final snapshot so reopen
    /// from SQLite loses nothing, and shuts down cleanly without leaking tasks.
    #[tokio::test(start_paused = true)]
    async fn idle_ttl_sweeper_evicts_old_unpinned_handles_and_reopens_cleanly_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store,
            DocHostConfig {
                device_id: "this-device".into(),
                default_harness: HarnessId::Pi,
                edge: None,
            },
        );
        let retired = host.retirement_probe();
        host.set_idle_eviction(Duration::from_secs(60), Duration::from_secs(10));
        // Let the newly spawned sweeper arm its first 10s sleep at t = 0.
        settle().await;

        let stale = host.open("stale").unwrap();
        stale
            .write_user_message("m-stale", "survives eviction", now_ms())
            .unwrap();
        age(&stale, 65);
        drop(stale);

        let fresh = host.open("fresh").unwrap();
        age(&fresh, 45);
        drop(fresh);

        // Before the 10s sweep tick, both remain warm.
        tokio::time::advance(Duration::from_secs(9)).await;
        settle().await;
        assert!(host.is_open("stale"));
        assert!(host.is_open("fresh"));

        // At 10s the periodic sweep evicts `stale` (>= 60s) and keeps `fresh` (45s).
        tokio::time::advance(Duration::from_secs(1)).await;
        settle().await;
        assert!(!host.is_open("stale"), "idle doc past TTL must be evicted");
        assert!(host.is_open("fresh"), "doc below TTL must stay open");

        // Reopen from SQLite recovers the message flushed at eviction.
        let reopened = host.open("stale").unwrap();
        let entries = reopened.doc().read_entries().unwrap();
        assert!(
            entries.iter().any(|e| e.id == "m-stale"),
            "final snapshot flush on idle eviction must preserve writes: {entries:?}"
        );
        drop(reopened);

        // Clean shutdown cancels and joins the periodic sweeper with zero leaks.
        host.shutdown_workers().await;
        drop(host);
        assert!(
            retired(),
            "DocHostInner must be freed after shutdown_workers"
        );

        // Dropping DocHost without calling shutdown_workers also cancels the
        // weak-held sweeper once no handles remain.
        let dir2 = tempfile::tempdir().unwrap();
        let host2 = DocHost::new(
            Arc::new(DocsStore::open(dir2.path()).unwrap()),
            DocHostConfig {
                device_id: "this-device".into(),
                default_harness: HarnessId::Pi,
                edge: None,
            },
        );
        let retired2 = host2.retirement_probe();
        host2.set_idle_eviction(Duration::from_secs(60), Duration::from_secs(10));
        drop(host2);
        settle().await;
        assert!(
            retired2(),
            "dropping DocHost must cancel the idle sweeper without leaking"
        );
    }

    /// Outbox safety pin: neither LRU eviction nor idle-TTL eviction may drop a
    /// handle that has unsynced local writes in `chat2_pending_local`,
    /// `chat2_feed_queued`, `chat2` pending/in-flight pushes, or SQLite
    /// `chat_outbox`; and `EVICT_MIN_IDLE_MS` (30s) still guards fresh opens.
    #[tokio::test(start_paused = true)]
    async fn eviction_pins_docs_with_unsynced_writes_across_all_layers() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "this-device".into(),
                default_harness: HarnessId::Pi,
                edge: None,
            },
        );
        // Even with a 1s TTL configured, EVICT_MIN_IDLE_MS (30s) protects fresh opens.
        host.set_idle_eviction(Duration::from_secs(1), Duration::from_secs(60));
        let fresh = host.open("fresh-guard").unwrap();
        age(&fresh, 15);
        drop(fresh);
        host.evict_idle();
        assert!(
            host.is_open("fresh-guard"),
            "EVICT_MIN_IDLE_MS (30s) must still protect recent opens"
        );
        host.purge_chat("fresh-guard");

        host.set_idle_eviction(Duration::from_secs(60), Duration::from_secs(60));

        // 1. `chat2_pending_local` non-empty pins against both idle TTL and LRU.
        let pending_local = host.open("pin-local").unwrap();
        lock(&pending_local.chat2_pending_local).push(vec![1, 2, 3]);
        age(&pending_local, 900);

        // 2. `chat2_feed_queued > 0` pins against both idle TTL and LRU.
        let feed_queued = host.open("pin-feed").unwrap();
        feed_queued.chat2_feed_queued.store(1, Ordering::Release);
        age(&feed_queued, 900);

        // 3. SQLite `chat_outbox` non-empty pins against both idle TTL and LRU.
        let sqlite_outbox = host.open("pin-sqlite").unwrap();
        store
            .enqueue_outbox("pin-sqlite", "b-sql", b"delta")
            .unwrap();
        age(&sqlite_outbox, 900);

        // 4. Live `ChatClient` with a pending/in-flight push pins against eviction.
        let client_pending = host.open("pin-client").unwrap();
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel::<()>();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_server = tokio::spawn(async move {
            use futures::{SinkExt, StreamExt};
            use tokio_tungstenite::tungstenite::Message as WsMessage;
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let mut push_batch = None::<String>;
            while let Some(Ok(WsMessage::Binary(bytes))) = ws.next().await {
                let frame = cypher_sync::chat_frames::decode(&bytes).unwrap();
                match frame.kind {
                    cypher_sync::chat_frames::frame_type::HELLO => {
                        let state = cypher_sync::chat_frames::encode(
                            cypher_sync::chat_frames::frame_type::STATE,
                            &serde_json::json!({
                                "headSeq": 0, "seqFloor": 0, "checkpointSeq": 0,
                                "checkpointSize": 0, "rowCount": 0, "rowBytes": 0
                            }),
                            &[],
                        );
                        ws.send(WsMessage::Binary(state)).await.unwrap();
                    }
                    cypher_sync::chat_frames::frame_type::ROWS_REQ => {
                        let done = cypher_sync::chat_frames::encode(
                            cypher_sync::chat_frames::frame_type::ROWS_DONE,
                            &serde_json::json!({"headSeq": 0}),
                            &[],
                        );
                        ws.send(WsMessage::Binary(done)).await.unwrap();
                    }
                    cypher_sync::chat_frames::frame_type::PUSH => {
                        push_batch = frame.header["batchId"].as_str().map(str::to_string);
                        break;
                    }
                    _ => {}
                }
            }
            // Hold the push in flight until the test releases ACK.
            let _ = ack_rx.await;
            if let Some(batch_id) = push_batch {
                let ack = cypher_sync::chat_frames::encode(
                    cypher_sync::chat_frames::frame_type::ACK,
                    &serde_json::json!({"batchId": batch_id, "seq": 1}),
                    &[],
                );
                let _ = ws.send(WsMessage::Binary(ack)).await;
            }
            // Keep socket open until client shuts down.
            while let Some(Ok(_)) = ws.next().await {}
        });

        struct NoopSink;
        impl cypher_sync::ChatDocSink for NoopSink {
            fn apply_row(&self, _: &[u8], _: u64) {}
            fn apply_checkpoint(&self, _: &[u8], _: u64) -> Result<(), String> {
                Ok(())
            }
            fn contains_frontier(&self, _: &[u8]) -> bool {
                false
            }
            fn advance_cursor(&self, _: u64) {}
        }
        struct NoopFetcher;
        impl cypher_sync::CheckpointFetcher for NoopFetcher {
            fn fetch(
                &self,
            ) -> futures::future::BoxFuture<'static, Result<Vec<u8>, cypher_sync::SyncError>>
            {
                Box::pin(async { Ok(Vec::new()) })
            }
        }
        let ws_url = format!("ws://{addr}/chat2/pin-client/ws");
        let client = cypher_sync::ChatClient::connect(
            &ws_url,
            Arc::new(NoopSink),
            Arc::new(NoopFetcher),
            "this-device",
            0,
        )
        .await
        .unwrap();
        client.enqueue_update(vec![9, 9, 9]);
        client.flush_pending();
        assert!(client.has_pending_pushes());
        *lock(&client_pending.chat2) = Some(client);
        age(&client_pending, 900);

        // Fill past WARM_DOC_CAP with idle fillers to exercise LRU eviction too.
        for i in 0..WARM_DOC_CAP {
            let h = host.open(&format!("filler-{i:02}")).unwrap();
            age(&h, 300 - i as i64);
        }

        // Neither LRU nor idle-TTL eviction may drop any of the four pinned docs.
        host.evict_over_budget();
        host.evict_idle();
        for pinned in ["pin-local", "pin-feed", "pin-sqlite", "pin-client"] {
            assert!(
                host.is_open(pinned),
                "{pinned} has unsynced writes and must NOT be evicted"
            );
        }

        // Release each pin and verify idle-TTL eviction now succeeds cleanly.
        lock(&pending_local.chat2_pending_local).clear();
        feed_queued.chat2_feed_queued.store(0, Ordering::Release);
        let snap = sqlite_outbox.doc().export_snapshot().unwrap();
        store
            .acknowledge_outbox("pin-sqlite", "b-sql", &snap, 1, 2)
            .unwrap();
        let _ = ack_tx.send(());
        // Wait for the ACK frame over loopback to retire `has_pending_pushes()`.
        tokio::time::timeout(Duration::from_secs(5), async {
            while lock(&client_pending.chat2)
                .as_ref()
                .is_some_and(|c| c.has_pending_pushes())
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("in-flight push ACK should retire has_pending_pushes");

        drop((pending_local, feed_queued, sqlite_outbox, client_pending));
        host.evict_idle();
        for unpinned in ["pin-local", "pin-feed", "pin-sqlite", "pin-client"] {
            assert!(
                !host.is_open(unpinned),
                "{unpinned} should be evicted once its unsynced writes drain"
            );
        }

        ws_server.abort();
        host.shutdown_workers().await;
    }
}
