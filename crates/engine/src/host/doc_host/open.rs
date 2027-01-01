//! Opening chat docs: load the stored snapshot (or seed a new doc), join the
//! chat room, and register the handle; plus temporary Side Chat docs.

use super::*;

impl DocHost {
    /// Open (or return) the chat's doc handle: load the local snapshot (or init fresh),
    /// start the change-driven task, and join the edge room when configured.
    pub fn open(&self, chat_id: &str) -> Result<Arc<ChatDocHandle>, EngineError> {
        // Every chat syncs through its chat2 room. The registry's `roomGen`
        // stays on the wire (iOS gates on it), but the host no longer reads
        // it: a row still marked gen 1, or no row at all (a chat being born
        // while its CreateChat mint races this open), opens as chat2 too.
        {
            let handles = lock(&self.inner.handles);
            if let Some(handle) = handles.get(chat_id) {
                handle.touch();
                return Ok(handle.clone());
            }
        }
        let stored = self.inner.store.load_doc(chat_id)?;
        let persister = Arc::new(DocPersister::new(self.inner.store.clone(), chat_id));
        let mut snapshot_len = 0usize;
        let mut chat2_cursor = 0u64;
        // With whether each may be signed again (`may_resign`).
        let mut requeue_commands: Vec<(SessionCommandEntry, bool)> = Vec::new();
        // Import the stored base + deltas and let the persister continue
        // them. The version is read right after the import: everything later
        // (outbox replay, requeues) is not stored yet and rides the next save.
        let load = |stored: &cypher_sync::StoredDoc| -> Result<SessionDoc, EngineError> {
            let raw = loro::LoroDoc::new();
            if persist::import_stored(&raw, stored)? {
                persister.adopt(stored, raw.oplog_vv());
            }
            Ok(SessionDoc::from_doc(raw))
        };
        let doc = match stored {
            Some(stored) if stored.epoch >= crate::host::chat2_host::CHAT2_DOC_EPOCH => {
                snapshot_len = stored.stored_len();
                chat2_cursor = stored.cursor;
                load(&stored)?
            }
            Some(stored) if self.inner.config.edge.is_none() => {
                // Offline/edge-less: adopting would blank a readable
                // transcript with no way to catch up. Keep the old doc
                // read-only-ish; the adopt runs on the next online open.
                tracing::info!(chat = %chat_id, old_epoch = stored.epoch,
                    "chat2 adopt deferred (no edge configured)");
                snapshot_len = stored.stored_len();
                load(&stored)?
            }
            Some(stored) => {
                let epoch = stored.epoch;
                let bytes = stored.into_snapshot()?;
                // Discard-and-adopt: this device's doc predates the
                // chat2 lineage. Keep the old snapshot under a suffixed
                // id for rollback, carry over OUR OWN unresolved
                // commands, and start fresh — the chat2 catch-up
                // (checkpoint + rows) repopulates the transcript. This
                // is the self-repair path: no user action, ever.
                tracing::info!(chat = %chat_id, old_epoch = epoch,
                    "chat2 adopt: discarding pre-chat2 local doc (rollback copy kept)");
                let rollback_id = format!("{chat_id}.pre-chat2");
                // A re-adopt after a mid-catch-up crash reruns this path
                // with a near-empty doc under `chat_id` — the FIRST
                // rollback copy is the real transcript; never overwrite
                // it.
                if matches!(self.inner.store.load_snapshot(&rollback_id), Ok(None)) {
                    let _ = self.inner.store.save_snapshot(&rollback_id, &bytes);
                }
                if let Ok(raw) = {
                    let old = loro::LoroDoc::new();
                    old.import(&bytes).map(|_| old)
                } {
                    let old_doc = SessionDoc::from_doc(raw);
                    if let Ok(commands) = old_doc.read_commands_with_auth(chat_id) {
                        // Signed again only when this device signed them:
                        // `issuedBy` alone is just a field anyone can write.
                        requeue_commands = commands
                            .into_iter()
                            .filter(|(c, _)| {
                                c.status == SessionCommandStatus::Pending
                                    && c.issued_by == self.inner.config.device_id
                            })
                            .map(|(c, auth)| (c, self.may_resign(&auth)))
                            .collect();
                    }
                }
                SessionDoc::init(chat_id)?
            }
            None => {
                // Born on chat2 (or a cold reader's first open): stamp
                // the epoch-2 lineage NOW. Plain snapshot saves preserve
                // an existing row's epoch but default a NEW row to 0 —
                // without this stamp, the next open reads "pre-chat2
                // doc" and the adopt DISCARDS everything written
                // since (caught by the restart_resume suite: first-turn
                // transcripts vanished on reopen).
                let doc = SessionDoc::init(chat_id)?;
                if let Err(err) = persister.save_full_with_cursor(doc.doc(), 0) {
                    tracing::warn!(chat = %chat_id, error = %err, "initial snapshot save failed");
                }
                doc
            }
        };
        // Replay before installing subscriptions or handing the document to
        // journal recovery. This works offline, not just on a successful dial.
        // Never advance the cloud cursor for local replay.
        for (_, bytes) in self.inner.store.load_outbox(chat_id)? {
            doc.doc()
                .import(&bytes)
                .map_err(|e| EngineError::Other(format!("outbox recovery import failed: {e}")))?;
        }
        let doc = Arc::new(doc);

        let (changed_tx, changed_rx) = watch::channel(0u64);
        let sub = doc.doc().subscribe_root(Arc::new(move |_diff| {
            changed_tx.send_modify(|v| *v = v.wrapping_add(1));
        }));
        // The mirror starts dirty and empty: many opens (command queueing,
        // drains, nudges) never watch the transcript, and the first
        // watch_messages attach materializes it on demand.
        let (messages_tx, _) = watch::channel(Vec::new());
        let (commands_tx, _) = watch::channel(Vec::new());

        let handle = Arc::new(ChatDocHandle {
            preview: OnceLock::new(),
            chat_id: chat_id.to_string(),
            device_id: self.inner.config.device_id.clone(),
            doc: doc.clone(),
            messages_tx,
            commands_tx,
            commands_dirty: AtomicBool::new(true),
            mirror_dirty: AtomicBool::new(true),
            last_access: AtomicI64::new(now_ms()),
            snapshot_bytes: AtomicUsize::new(snapshot_len),
            persister,
            ephemeral: AtomicBool::new(false),
            checkpointing: Arc::new(AtomicBool::new(false)),
            chat2: Mutex::new(None),
            chat2_pending_local: Mutex::new(Vec::new()),
            chat2_feed_queued: Arc::new(AtomicUsize::new(0)),
            chat2_feed_tx: Mutex::new(None),
            chat2_local_sub: Mutex::new(None),
            e2e_cipher: Mutex::new(None),
            e2e_stubbed: AtomicBool::new(false),
            room_check: Arc::new(tokio::sync::Notify::new()),
            room_slot: Mutex::new(None),
            _sub: sub,
        });
        {
            let mut handles = lock(&self.inner.handles);
            if let Some(existing) = handles.get(chat_id) {
                return Ok(existing.clone()); // racing open — keep the first
            }
            handles.insert(chat_id.to_string(), handle.clone());
        }

        // Edge room join — offline-tolerant AND supervised. `ChatClient` only
        // self-reconnects AFTER a first successful join; a one-shot attempt
        // here (the pre-LRU design) left the doc silently local-only until
        // app restart whenever the dial hit a transient gap — a post-wake
        // network, `Auth::token()` momentarily `None` around a refresh, an
        // edge deploy. The LRU made that dice-roll constant (every reopen),
        // and a watched doc is pinned against eviction, so nothing ever
        // retried: the exact "transcript frozen until restart" report.
        // Retry on the workspace host's capped, jittered backoff; a system
        // wake redials immediately; eviction/purge ends the loop via `weak`.
        if let Some(edge) = &self.inner.config.edge {
            // Subscription BEFORE the dial: every local
            // commit lands in the client when connected, else in the
            // pending buffer the join drains — nothing composed during
            // (or before) the dial is lost to the room.
            self.install_chat2_local_feed(&handle);
            // Re-queue survives the adopt: our own pending commands
            // become fresh entries in the new lineage (the
            // processed_commands ledger still guards double execution).
            // Committed AFTER the local-update subscription above — a
            // commit before it never enters the pending buffer or the
            // client, so the requeued command would sit in the local doc
            // and never reach the room (the host would never see it).
            let trust = self.command_trust();
            for (command, resign) in &requeue_commands {
                let _ = doc.queue_signed_command(chat_id, command, |bytes| {
                    trust
                        .as_ref()
                        .filter(|_| *resign)
                        .and_then(|trust| trust.sign(bytes))
                });
            }
            // First contact with the room (cursor 0): everything
            // committed BEFORE the subscription above — SessionDoc::
            // init's container/meta ops, an adopt's fresh doc — is
            // invisible to the push path, yet every later commit
            // causally DEPENDS on it. Rows built on unpushed deps import
            // into peers' loro pending-buffers and never materialize:
            // born-chat2 cross-device runs sat invisible on every other
            // device (host never saw the command, viewers never saw the
            // transcript). Push the doc's full update log as the join's
            // first batch; once acked the cursor moves and this never
            // re-arms.
            // A cursor of another room (the chat turned out encrypted, or
            // its cursor is still `chat2`'s) is no cursor here (§5.3 of
            // docs/design/e2e-chats.md): this is first contact.
            let room = if self.chat_encrypted(chat_id) {
                cypher_e2e::envelope::ROOM
            } else {
                "chat2"
            };
            if self
                .inner
                .store
                .cursor_room(chat_id)
                .is_ok_and(|stored| stored != room)
            {
                chat2_cursor = 0;
            }
            if chat2_cursor == 0 {
                match doc
                    .doc()
                    .export(loro::ExportMode::updates(&loro::VersionVector::default()))
                {
                    Ok(bytes) if !bytes.is_empty() => {
                        lock(&handle.chat2_pending_local).push(bytes);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(chat = %chat_id, error = %err,
                            "chat2 first-contact export failed; peers may stall on missing deps");
                    }
                }
            }
            // This open's own doc ref goes before the join looks at the
            // doc: held, it reads as a run writing into it (rooms.rs).
            drop(doc);
            self.spawn_chat2_join(edge.clone(), &handle, chat2_cursor);
        }
        self.spawn_worker(chat_task(self.clone(), Arc::downgrade(&handle), changed_rx));
        self.ensure_idle_sweeper();
        self.evict_over_budget();
        Ok(handle)
    }
}

impl DocHost {
    /// Read a chat's local doc without opening it or dialing its room (CH1):
    /// if `chat_id` is already in warm `handles`, reads from it without
    /// triggering eviction; otherwise loads from `store.load_doc(chat_id)` and
    /// replays `store.load_outbox(chat_id)` into a transient `SessionDoc`
    /// without inserting into `handles` and without calling `spawn_chat2_join`.
    /// `None` when this device stores nothing for the chat (or holds only a
    /// pre-chat2 doc that an online open would discard). Blocking (SQLite).
    pub fn read_local_readonly<T>(
        &self,
        chat_id: &str,
        f: impl FnOnce(&SessionDoc) -> T,
    ) -> Result<Option<T>, EngineError> {
        let open = lock(&self.inner.handles).get(chat_id).cloned();
        if let Some(handle) = open {
            return Ok(Some(f(handle.doc())));
        }
        let raw = loro::LoroDoc::new();
        let mut found = false;
        if let Some(stored) = self.inner.store.load_doc(chat_id)? {
            let discarded_on_open = stored.epoch < crate::host::chat2_host::CHAT2_DOC_EPOCH
                && self.inner.config.edge.is_some();
            if discarded_on_open {
                return Ok(None);
            }
            persist::import_stored(&raw, &stored)?;
            found = true;
        }
        for (_, bytes) in self.inner.store.load_outbox(chat_id)? {
            raw.import(&bytes)
                .map_err(|e| EngineError::Other(format!("outbox import failed: {e}")))?;
            found = true;
        }
        if !found {
            return Ok(None);
        }
        Ok(Some(f(&SessionDoc::from_doc(raw))))
    }

    /// Read a chat's doc without opening it. Alias for
    /// [`Self::read_local_readonly`].
    pub fn peek<T>(
        &self,
        chat_id: &str,
        read: impl FnOnce(&SessionDoc) -> T,
    ) -> Result<Option<T>, EngineError> {
        self.read_local_readonly(chat_id, read)
    }

    /// Open (or return) a temporary Side Chat doc: a FRESH
    /// in-memory [`SessionDoc`] with no snapshot load/save, no chat2/edge
    /// room, no maintenance and no LRU eviction — host-memory only until
    /// promotion. The handle is registered in the same map so `WatchDocMessages`
    /// (which routes through [`Self::open`]) streams its transcript, and
    /// `purge_chat` tears it down. The worker is the standard `chat_task`,
    /// which skips persistence for ephemeral handles.
    pub fn open_ephemeral(&self, chat_id: &str) -> Result<Arc<ChatDocHandle>, EngineError> {
        {
            let handles = lock(&self.inner.handles);
            if let Some(handle) = handles.get(chat_id) {
                handle.touch();
                return Ok(handle.clone());
            }
        }
        let doc = Arc::new(SessionDoc::init(chat_id)?);
        let (changed_tx, changed_rx) = watch::channel(0u64);
        let sub = doc.doc().subscribe_root(Arc::new(move |_diff| {
            changed_tx.send_modify(|v| *v = v.wrapping_add(1));
        }));
        let (messages_tx, _) = watch::channel(Vec::new());
        let (commands_tx, _) = watch::channel(Vec::new());
        let handle = Arc::new(ChatDocHandle {
            preview: OnceLock::new(),
            chat_id: chat_id.to_string(),
            device_id: self.inner.config.device_id.clone(),
            doc: doc.clone(),
            messages_tx,
            commands_tx,
            commands_dirty: AtomicBool::new(true),
            mirror_dirty: AtomicBool::new(true),
            last_access: AtomicI64::new(now_ms()),
            snapshot_bytes: AtomicUsize::new(0),
            persister: Arc::new(DocPersister::new(self.inner.store.clone(), chat_id)),
            ephemeral: AtomicBool::new(true),
            checkpointing: Arc::new(AtomicBool::new(false)),
            chat2: Mutex::new(None),
            chat2_pending_local: Mutex::new(Vec::new()),
            chat2_feed_queued: Arc::new(AtomicUsize::new(0)),
            chat2_feed_tx: Mutex::new(None),
            chat2_local_sub: Mutex::new(None),
            e2e_cipher: Mutex::new(None),
            e2e_stubbed: AtomicBool::new(false),
            room_check: Arc::new(tokio::sync::Notify::new()),
            room_slot: Mutex::new(None),
            _sub: sub,
        });
        {
            let mut handles = lock(&self.inner.handles);
            if let Some(existing) = handles.get(chat_id) {
                return Ok(existing.clone()); // racing open — keep the first
            }
            handles.insert(chat_id.to_string(), handle.clone());
        }
        self.spawn_worker(chat_task(self.clone(), Arc::downgrade(&handle), changed_rx));
        Ok(handle)
    }
}
