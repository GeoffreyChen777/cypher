//! The room budget: how many chat rooms this host keeps joined at once.
//!
//! Every joined chat room is a socket (plus its HTTPS pulls). Opening many
//! chats in one go (0.4.11's boot opened every hosted chat to read its goal)
//! dialed a socket per chat and ran a Finder-launched app out of its 256 open
//! files. A join takes a slot before it dials and keeps it on the handle for
//! the joined client's life; eviction and purge give it back.
//!
//! Chats somebody needs now never wait: a watched transcript, a run writing
//! into the doc or a host's pending command ([`DocHost::pinned`]) take a slot
//! even past the cap. The others wait for one, still working locally (their
//! commits queue for the room exactly as offline ones do). A waiting join
//! asks for an eviction pass that frees idle, unpinned docs' rooms; the pass
//! keeps the 30 s open→attach guard, so a doc somebody just opened is never
//! torn down under its watcher.

use super::*;

/// Chat rooms a host keeps joined for chats nobody is watching or running.
pub(super) const ROOM_CAP: usize = 64;

/// A waiting join looks again this often, besides a freed slot or a watch:
/// a run starting or a command arriving makes it urgent without a signal.
const ROOM_WAIT_RECHECK: std::time::Duration = std::time::Duration::from_secs(1);

/// Waiting joins ask for an eviction pass at most this often (ms).
const ROOM_EVICT_EVERY_MS: i64 = 1_000;

pub(super) struct RoomSlots {
    cap: AtomicUsize,
    used: AtomicUsize,
    freed: tokio::sync::Notify,
    reported: AtomicBool,
    last_evict: AtomicI64,
}

/// One joined (or dialing) room's share of the budget; dropped, it frees.
pub(super) struct RoomSlot {
    slots: Arc<RoomSlots>,
}

impl Drop for RoomSlot {
    fn drop(&mut self) {
        self.slots.used.fetch_sub(1, Ordering::SeqCst);
        self.slots.freed.notify_waiters();
    }
}

impl RoomSlots {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            cap: AtomicUsize::new(ROOM_CAP),
            used: AtomicUsize::new(0),
            freed: tokio::sync::Notify::new(),
            reported: AtomicBool::new(false),
            last_evict: AtomicI64::new(0),
        })
    }

    /// A slot, if there is one: always for an `urgent` chat, else only
    /// under the cap.
    fn try_take(self: &Arc<Self>, urgent: bool) -> Option<RoomSlot> {
        let cap = self.cap.load(Ordering::SeqCst);
        self.used
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |used| {
                (urgent || used < cap).then_some(used + 1)
            })
            .ok()
            .map(|_| RoomSlot {
                slots: self.clone(),
            })
    }

    pub(super) fn full(&self) -> bool {
        self.used.load(Ordering::SeqCst) >= self.cap.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(super) fn used(&self) -> usize {
        self.used.load(Ordering::SeqCst)
    }
}

impl DocHost {
    /// Give `handle` a room slot before its join dials, waiting while the
    /// budget is full and the chat is not urgent. `false`: the handle went
    /// away (evicted, purged) while waiting.
    pub(super) async fn wait_room_slot(
        &self,
        weak: &Weak<ChatDocHandle>,
        check: &tokio::sync::Notify,
    ) -> bool {
        let slots = self.inner.room_slots.clone();
        loop {
            // Registered before looking, so a slot freed meanwhile wakes us.
            let freed = slots.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            {
                let Some(handle) = weak.upgrade() else {
                    return false;
                };
                if lock(&handle.room_slot).is_some() {
                    return true;
                }
                let urgent = self.urgent_for_room(&handle);
                if let Some(slot) = slots.try_take(urgent) {
                    *lock(&handle.room_slot) = Some(slot);
                    return true;
                }
                if !slots.reported.swap(true, Ordering::SeqCst) {
                    tracing::warn!(
                        cap = slots.cap.load(Ordering::SeqCst),
                        chat = %handle.chat_id,
                        "chat room budget reached; chats nobody is watching or running wait for a room"
                    );
                }
            }
            self.evict_for_rooms();
            tokio::select! {
                _ = &mut freed => {}
                _ = check.notified() => {}
                _ = tokio::time::sleep(ROOM_WAIT_RECHECK) => {}
            }
        }
    }

    /// An eviction pass on behalf of waiting joins, at most once a second
    /// however many wait.
    fn evict_for_rooms(&self) {
        let slots = &self.inner.room_slots;
        let now = now_ms();
        let last = slots.last_evict.load(Ordering::SeqCst);
        if now - last < ROOM_EVICT_EVERY_MS
            || slots
                .last_evict
                .compare_exchange(last, now, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        {
            return;
        }
        self.evict(true);
    }

    #[cfg(test)]
    pub(super) fn set_room_cap(&self, cap: usize) {
        self.inner.room_slots.cap.store(cap, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    struct Rig {
        host: DocHost,
        _dir: tempfile::TempDir,
        runtime: Option<tokio::runtime::Runtime>,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            if let Some(runtime) = self.runtime.take() {
                runtime.shutdown_background();
            }
        }
    }

    /// A host with an edge nobody answers on: joins get their (local-first)
    /// client and keep redialing in the background, as offline ones do.
    fn rig(cap: usize) -> Rig {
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
                edge: Some(EdgeConfig::with_static_token("http://127.0.0.1:9", "t")),
            },
        );
        host.set_room_cap(cap);
        Rig {
            host,
            _dir: dir,
            runtime: Some(runtime),
        }
    }

    impl Rig {
        /// Seed an already-synced epoch-2 snapshot (`cursor = 1`) so opening
        /// `chat` represents a synced idle doc rather than a brand-new offline
        /// chat with an unacked first-contact outbox batch.
        fn seed_synced(&self, chat: &str) {
            let doc = SessionDoc::init(chat).unwrap();
            let snap = doc.export_snapshot().unwrap();
            self.host
                .inner
                .store
                .save_snapshot_with_cursor(chat, &snap, 1, crate::host::chat2_host::CHAT2_DOC_EPOCH)
                .unwrap();
        }

        fn open(&self, chat: &str) -> Arc<ChatDocHandle> {
            let _entered = self.runtime.as_ref().unwrap().enter();
            self.host.open(chat).unwrap()
        }

        fn joined(&self, chat: &str) -> bool {
            lock(&self.host.inner.handles)
                .get(chat)
                .is_some_and(|handle| lock(&handle.chat2).is_some())
        }

        fn open_chats(&self) -> Vec<String> {
            let mut chats: Vec<String> = lock(&self.host.inner.handles).keys().cloned().collect();
            chats.sort();
            chats
        }

        /// Wait (bounded) for `what`; the joins run on the rig's runtime.
        fn until(&self, what: &str, mut done: impl FnMut() -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(std::time::Instant::now() < deadline, "never: {what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        /// Stays false for a while (the join really waits).
        fn stays(&self, what: &str, mut held: impl FnMut() -> bool) {
            for _ in 0..40 {
                assert!(held(), "{what}");
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }

    fn age(handle: &ChatDocHandle, idle_s: i64) {
        handle
            .last_access
            .store(now_ms() - idle_s * 1000, Ordering::Relaxed);
    }

    /// The budget full of idle docs: a new idle chat waits, works locally
    /// meanwhile, and gets its room once the oldest idle doc is evicted for
    /// it. Only that one goes.
    #[test]
    fn a_waiting_join_gets_the_room_of_an_evicted_idle_doc() {
        let rig = rig(2);
        for (chat, idle) in [("idle-a", 900), ("idle-b", 600)] {
            rig.seed_synced(chat);
            let handle = rig.open(chat);
            rig.until("an idle doc joins", || rig.joined(chat));
            age(&handle, idle);
        }
        assert_eq!(rig.host.inner.room_slots.used(), 2);

        let late = rig.open("late");
        // Within its first 30 s nothing may be evicted for it but the old
        // ones; meanwhile it is a working local doc.
        late.write_user_message("m-1", "written while waiting", now_ms())
            .unwrap();
        rig.until("the late chat joins", || rig.joined("late"));
        assert_eq!(
            rig.open_chats(),
            vec!["idle-b".to_string(), "late".to_string()],
            "only the oldest idle doc gave up its room"
        );
        assert_eq!(rig.host.inner.room_slots.used(), 2);
        // What it wrote while waiting is queued for the room it joined.
        assert!(
            late.doc()
                .read_entries()
                .unwrap()
                .iter()
                .any(|e| e.id == "m-1")
        );
    }

    /// A doc opened less than 30 s ago is never evicted for a room (the
    /// open→attach guard): the waiter waits instead.
    #[test]
    fn a_fresh_doc_keeps_its_room() {
        let rig = rig(1);
        let _fresh = rig.open("fresh");
        rig.until("the fresh doc joins", || rig.joined("fresh"));
        let _late = rig.open("late");
        rig.stays("the late chat waits", || !rig.joined("late"));
        assert_eq!(
            rig.open_chats(),
            vec!["fresh".to_string(), "late".to_string()]
        );
    }

    /// Pinned docs hold every slot: a watched chat still joins at once (past
    /// the cap), a chat already waiting joins the moment it is watched, and
    /// the pinned ones keep their rooms.
    #[test]
    fn a_watched_chat_never_waits_behind_the_budget() {
        let rig = rig(2);
        let mut watches = Vec::new();
        for chat in ["pinned-a", "pinned-b"] {
            let handle = rig.open(chat);
            watches.push(handle.watch_messages());
            rig.until("a pinned doc joins", || rig.joined(chat));
            age(&handle, 900);
        }
        // Opened and watched straight away (the UI's open → attach).
        let watched = rig.open("watched");
        watches.push(watched.watch_messages());
        rig.until("the watched chat joins past the cap", || {
            rig.joined("watched")
        });

        // An idle chat waits for a slot ...
        let idle = rig.open("idle");
        rig.stays("the idle chat waits", || !rig.joined("idle"));
        // ... until somebody opens its transcript.
        watches.push(idle.watch_messages());
        rig.until("the idle chat joins once watched", || rig.joined("idle"));
        for chat in ["pinned-a", "pinned-b", "watched", "idle"] {
            assert!(rig.joined(chat), "{chat} lost its room");
        }
        assert_eq!(rig.host.inner.room_slots.used(), 4);
    }

    /// Eviction and purge give the slot back at once, so one waiting chat
    /// costs exactly one idle doc, not every doc the pass looks at.
    #[test]
    fn purge_frees_the_slot() {
        let rig = rig(1);
        let _a = rig.open("a");
        rig.until("a joins", || rig.joined("a"));
        let _b = rig.open("b");
        rig.stays("b waits", || !rig.joined("b"));
        rig.host.purge_chat("a");
        rig.until("b joins in a's room", || rig.joined("b"));
        assert_eq!(rig.host.inner.room_slots.used(), 1);
    }
}
