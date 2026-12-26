//! The chat2 room side of [`DocHost`]: the local-update feed, the
//! supervised room join, and the host's checkpoint duties.

use super::*;

/// The room a chat dials (docs/design/e2e-chats.md §5.3).
pub(super) enum ChatRoom {
    Plain,
    Sealed(Arc<cypher_sync::chat_client::RoomCipher>),
    /// Encrypted, and this device holds no key for it yet.
    Locked,
}

impl DocHost {
    /// Feed local commits to the chat2 client through a channel.
    ///
    /// Rule for every Loro hook in this host: the hook only forwards data;
    /// it takes no engine lock and does no I/O. Loro runs subscriptions
    /// synchronously inside commit and export, on whichever thread caused
    /// them, and while a hook runs Loro parks every OTHER thread that tries
    /// to commit to the same doc (a 10ms spin in `loro-internal`
    /// `utils/subscription.rs`). A lock taken inside a hook therefore turns
    /// ordinary contention into a cross-thread stall, and a hook triggered by
    /// the client's own sink (export on ACK) into a self-deadlock. That is
    /// how a headless hang once started: one blocked ACK, then the
    /// agent run parked on the emitter guard, then every runtime worker.
    /// The pump task below does the client/pending routing under the client
    /// lock, outside any Loro hook.
    pub(super) fn install_chat2_local_feed(&self, handle: &Arc<ChatDocHandle>) {
        let (feed_tx, mut feed_rx) = tokio::sync::mpsc::unbounded_channel::<(Vec<u8>, bool)>();
        let queued_hook = handle.chat2_feed_queued.clone();
        let sub = handle
            .doc
            .doc()
            .subscribe_local_update(Box::new(move |bytes: &Vec<u8>| {
                // The deferral mark is read here, inside the commit on the
                // committing thread — a thread-local, so no lock.
                let deferred = cypher_doc::local_commit_is_deferrable();
                queued_hook.fetch_add(1, Ordering::AcqRel);
                // `false` unsubscribes once the pump is gone (handle evicted).
                if feed_tx.send((bytes.clone(), deferred)).is_err() {
                    queued_hook.fetch_sub(1, Ordering::AcqRel);
                    false
                } else {
                    true
                }
            }));
        *lock(&handle.chat2_local_sub) = Some(sub);
        let weak = Arc::downgrade(handle);
        let queued_pump = handle.chat2_feed_queued.clone();
        self.spawn_worker(async move {
            while let Some((bytes, deferred)) = feed_rx.recv().await {
                let Some(handle) = weak.upgrade() else {
                    queued_pump.fetch_sub(1, Ordering::AcqRel);
                    return;
                };
                handle.route_local_update(bytes, deferred);
                queued_pump.fetch_sub(1, Ordering::AcqRel);
            }
        });
    }

    /// chat2 relay join (docs/design/chat2-sync.md C3): deadline on every dial,
    /// capped jittered backoff, wake redial. With pull-first transport the
    /// client is returned local-first while HTTPS/WS convergence continues;
    /// `server_known` remains the gate for any server-truth recovery action.
    pub(super) fn spawn_chat2_join(
        &self,
        edge: EdgeConfig,
        handle: &Arc<ChatDocHandle>,
        cursor: u64,
    ) {
        if let Some(mut options) = edge.preview.clone() {
            if !self.preview_is_host(&handle.chat_id) {
                options.publisher_token = None;
            }
            let preview = handle
                .preview
                .get_or_init(|| {
                    cypher_sync::preview_link::PreviewLink::new(&handle.chat_id, options)
                })
                .clone();
            let weak = Arc::downgrade(handle);
            preview.on_change(Arc::new(move || {
                if let Some(handle) = weak.upgrade() {
                    handle.publish_messages_if_watched();
                }
            }));
            if preview.options().publisher_token.is_some() {
                handle
                    .doc
                    .set_preview_hook(Arc::new(move |entry, parts, complete| {
                        preview.stage(entry, parts, complete)
                    }));
            }
        }
        let preview = handle.preview.get().cloned();
        let chat = handle.chat_id.clone();
        let store = self.inner.store.clone();
        // The sink holds only a Weak doc ref (a strong one made every chat2
        // handle read as perma-pinned — LRU eviction dead). Built here, so
        // the task never holds the doc either: a strong ref waiting for the
        // task's first poll read as a live writer and made an idle join
        // urgent to the room budget (rooms.rs).
        let sink = Arc::new(
            crate::host::chat2_host::EngineChatSink::new(&handle.doc, store.clone(), chat.clone())
                .with_persister(handle.persister.clone())
                .with_preview(preview),
        );
        let http = self.inner.http.get().clone();
        let device = self.inner.config.device_id.clone();
        let weak = Arc::downgrade(handle);
        let slot_check = handle.room_check.clone();
        let host = self.clone();
        let mut token_changes = edge.token_changes();
        let _ = cursor; // the room's own cursor is read per dial (§5.3)
        // A room held without a client (a failed dial, a locked chat, signed
        // out) gives its slot back.
        let release_slot = |weak: &Weak<ChatDocHandle>| {
            if let Some(handle) = weak.upgrade() {
                lock(&handle.room_slot).take();
            }
        };
        self.spawn_worker(async move {
            let mut wake = cypher_net::wake::subscribe();
            let mut backoff = crate::host::workspace_host::JOIN_RETRY_BASE;
            'dial: loop {
                let Some(handle) = weak.upgrade() else {
                    return; // evicted or purged while dialing
                };
                // Which room (docs/design/e2e-chats.md §5.3): an encrypted
                // chat's content lives in `e2e1/{id}`, sealed; everything
                // else in `chat2/{id}`.
                let room = host.chat_room(&handle);
                drop(handle);
                let (room_name, cipher) = match room {
                    ChatRoom::Plain => ("chat2", None),
                    ChatRoom::Sealed(cipher) => (cypher_e2e::envelope::ROOM, Some(cipher)),
                    ChatRoom::Locked => {
                        // Encrypted, but no key on this device yet: wait for
                        // the key ring (or a registry change) and look again.
                        release_slot(&weak);
                        tracing::info!(chat = %chat, "e2e: no key for this encrypted chat yet; waiting");
                        let mut keys = host.e2e().map(|e2e| e2e.keyring.watch());
                        tokio::select! {
                            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
                            _ = async {
                                match keys.as_mut() {
                                    Some(keys) => { let _ = keys.changed().await; }
                                    None => std::future::pending::<()>().await,
                                }
                            } => {}
                            _ = crate::host::workspace_host::token_changed(&mut token_changes) => {}
                        }
                        continue 'dial;
                    }
                };
                // A room slot before the dial (rooms.rs): a chat nobody is
                // watching or running waits while the budget is full, and
                // keeps working locally meanwhile.
                if !host.wait_room_slot(&weak, &slot_check).await {
                    return; // evicted or purged while waiting
                }
                let cursor = match store.switch_cursor_room(&chat, room_name) {
                    Ok(cursor) => cursor,
                    Err(err) => {
                        tracing::warn!(chat = %chat, error = %err, "chat2: cursor room unreadable; starting at 0");
                        0
                    }
                };
                let local_host = if let Some(handle) = weak.upgrade() {
                    *lock(&handle.e2e_cipher) = cipher.clone();
                    let is_host = host.is_host_of(&handle);
                    if cipher.is_some() && is_host {
                        host.spawn_stub(&chat);
                    }
                    is_host
                } else {
                    false
                };
                let tuning = cypher_sync::ChatTuning {
                    hedge_initial_connect: local_host,
                    ..cypher_sync::ChatTuning::default()
                };
                let fetcher = Arc::new(
                    crate::host::chat2_host::EdgeCheckpointFetcher::new(
                        http.clone(),
                        edge.clone(),
                        chat.clone(),
                    )
                    .in_room(room_name),
                );
                let transport = Arc::new(
                    crate::host::chat2_host::EdgeChatTransport::new(
                        http.clone(),
                        edge.clone(),
                        chat.clone(),
                        device.clone(),
                    )
                    .in_room(room_name),
                );
                let url = edge.room_url(format!("/{room_name}/{chat}/ws"));
                let connect = async {
                    match &cipher {
                        None => {
                            cypher_sync::ChatClient::connect_via_transport_tuned(
                                url.clone(),
                                sink.clone(),
                                fetcher.clone(),
                                &device,
                                cursor,
                                tuning,
                                transport.clone(),
                            )
                            .await
                        }
                        Some(cipher) => {
                            cypher_sync::ChatClient::connect_sealed_via_transport_tuned(
                                url.clone(),
                                sink.clone(),
                                fetcher.clone(),
                                &device,
                                cursor,
                                tuning,
                                transport.clone(),
                                cipher.clone(),
                            )
                            .await
                        }
                    }
                };
                let dial = tokio::time::timeout(std::time::Duration::from_secs(60), connect).await;
                match dial {
                    Ok(Ok(client)) => {
                        if edge.bearer().await.is_none() {
                            release_slot(&weak);
                            return;
                        }
                        let Some(handle) = weak.upgrade() else {
                            return; // evicted mid-dial: drop leaves the room
                        };
                        let mut events = client.events();
                        let mut lifecycle_events = client.events();
                        {
                            // Store + drain under ONE client-lock critical
                            // section: the subscription pushes to the buffer
                            // while holding this same lock, so every commit
                            // is either drained here or enqueued directly
                            // after — never dropped between.
                            let mut client_slot = lock(&handle.chat2);
                            let pending: Vec<Vec<u8>> =
                                std::mem::take(&mut *lock(&handle.chat2_pending_local));
                            for update in pending {
                                client.enqueue_update(update);
                            }
                            *client_slot = Some(client);
                        }
                        tracing::info!(chat = %chat, room = room_name, "chat2 room joined (converged)");
                        // Bootstrap heal: a room with NO checkpoint can't
                        // cover its rows' causal deps for cold readers — a
                        // first contact whose init batch never went up (every reader parks every row on missing
                        // deps, transcript invisible forever), or a host
                        // whose WS pushes strand. The checkpoint is the
                        // universal patch: full doc over plain HTTP. Checked
                        // once, shortly after join (an idle chat never hits
                        // the quiesce tick, so the tick can't be the only
                        // trigger).
                        if host.is_host_of(&handle) {
                            let host = host.clone();
                            let weak = weak.clone();
                            host.clone().spawn_worker(async move {
                                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                                let Some(handle) = weak.upgrade() else { return };
                                let no_checkpoint = lock(&handle.chat2).as_ref().is_some_and(|c| {
                                    let stats = c.stats();
                                    // Pull-first construction is intentionally
                                    // local-first. Never bootstrap-heal from
                                    // placeholder zero stats before HTTP/WS
                                    // has supplied authoritative room state.
                                    stats.server_known && stats.checkpoint_size == 0
                                });
                                let has_content = handle
                                    .doc
                                    .read_entries()
                                    .map(|e| !e.is_empty())
                                    .unwrap_or(false);
                                if no_checkpoint && has_content {
                                    tracing::info!(chat = %handle.chat_id,
                                        "chat2 room has rows but no checkpoint; posting bootstrap checkpoint");
                                    host.spawn_chat2_checkpoint(&handle, "bootstrap");
                                }
                            });
                        }
                        // Host recovery duties (C3): a wiped room needs a
                        // seed checkpoint or fresh readers see only
                        // post-reset rows; rejected pushes reach peers only
                        // through a checkpoint. Watcher dies with the handle.
                        if host.is_host_of(&handle) {
                            let host = host.clone();
                            let weak = weak.clone();
                            let chat = chat.clone();
                            host.clone().spawn_worker(async move {
                                use cypher_sync::chat_client::ChatEvent;
                                loop {
                                    match events.recv().await {
                                        Ok(ChatEvent::ServerReset) => {
                                            let Some(handle) = weak.upgrade() else { return };
                                            tracing::warn!(chat = %chat, "chat2 room reset; posting seed checkpoint");
                                            host.spawn_chat2_checkpoint(&handle, "server-reset");
                                        }
                                        Ok(ChatEvent::PushRejected) => {
                                            let Some(handle) = weak.upgrade() else { return };
                                            tracing::warn!(chat = %chat, "chat2 push rejected; compensating via checkpoint");
                                            host.spawn_chat2_checkpoint(&handle, "push-rejected");
                                        }
                                        Ok(_) => {}
                                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                                    }
                                }
                            });
                        }
                        drop(handle);
                        // An encrypted chat's keys change (a rotation's
                        // re-key, a key that arrived late): refresh them
                        // on every key-ring change and every 30 s.
                        let mut keys = host.e2e().map(|e2e| e2e.keyring.watch());
                        let mut refresh = tokio::time::interval(std::time::Duration::from_secs(30));
                        refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        // A conversion switches the chat's room under a
                        // joined client (§9.3 step 4): look again on every
                        // registry change and when asked.
                        let mut changes = host.workspace().map(|ws| ws.watch_changes());
                        let mut sealed_reported = 0u64;
                        let room_check = weak.upgrade().map(|handle| handle.room_check.clone());
                        loop {
                            // The stub signal can fire before the event
                            // subscription: the flag is the durable one.
                            let stubbed = weak.upgrade().is_some_and(|handle| {
                                lock(&handle.chat2).as_ref().is_some_and(|c| c.stats().stubbed)
                            });
                            if stubbed {
                                if let Some(handle) = weak.upgrade() {
                                    tracing::info!(chat = %chat, "e2e: chat2 is a stub; following the chat to e2e1");
                                    handle.e2e_stubbed.store(true, Ordering::Release);
                                    lock(&handle.chat2).take();
                                }
                                backoff = crate::host::workspace_host::JOIN_RETRY_BASE;
                                continue 'dial;
                            }
                            tokio::select! {
                                event = lifecycle_events.recv() => match event {
                                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                        release_slot(&weak);
                                        return;
                                    }
                                },
                                _ = refresh.tick(), if cipher.is_some() => {
                                    if let Some(cipher) = &cipher {
                                        cipher.refresh();
                                        if let Some(handle) = weak.upgrade() {
                                            host.count_seals(&handle, cipher, &mut sealed_reported);
                                        }
                                    }
                                }
                                _ = async {
                                    match changes.as_mut() {
                                        Some(changes) => { let _ = changes.changed().await; }
                                        None => std::future::pending::<()>().await,
                                    }
                                } => {
                                    if let Some(handle) = weak.upgrade()
                                        && host.wanted_room(&handle) != room_name
                                    {
                                        tracing::info!(chat = %chat, from = room_name,
                                            "e2e: the chat's room changed; dialing it");
                                        lock(&handle.chat2).take();
                                        backoff = crate::host::workspace_host::JOIN_RETRY_BASE;
                                        continue 'dial;
                                    }
                                }
                                _ = async {
                                    match room_check.as_ref() {
                                        Some(check) => check.notified().await,
                                        None => std::future::pending::<()>().await,
                                    }
                                } => {
                                    if let Some(handle) = weak.upgrade()
                                        && host.wanted_room(&handle) != room_name
                                    {
                                        tracing::info!(chat = %chat, from = room_name,
                                            "e2e: the chat's room changed; dialing it");
                                        lock(&handle.chat2).take();
                                        backoff = crate::host::workspace_host::JOIN_RETRY_BASE;
                                        continue 'dial;
                                    }
                                }
                                _ = async {
                                    match keys.as_mut() {
                                        Some(keys) if cipher.is_some() => { let _ = keys.changed().await; }
                                        _ => std::future::pending::<()>().await,
                                    }
                                } => {
                                    if let Some(cipher) = &cipher { cipher.refresh(); }
                                }
                                _ = crate::host::workspace_host::token_changed(&mut token_changes) => {
                                    if edge.bearer().await.is_none() {
                                        if let Some(handle) = weak.upgrade() {
                                            lock(&handle.chat2).take();
                                            lock(&handle.chat2_local_sub).take();
                                            lock(&handle.room_slot).take();
                                        }
                                        tracing::info!(chat = %chat,
                                            "chat2 credentials removed; leaving room");
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        release_slot(&weak);
                        tracing::warn!(chat = %chat, error = %err,
                            backoff_ms = backoff.as_millis() as u64,
                            "chat2 join failed; retrying");
                    }
                    Err(_) => {
                        release_slot(&weak);
                        tracing::warn!(chat = %chat,
                            backoff_ms = backoff.as_millis() as u64,
                            "chat2 join timed out; retrying");
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(backoff + crate::host::workspace_host::join_retry_jitter()) => {
                        backoff = (backoff * 2).min(crate::host::workspace_host::JOIN_RETRY_CAP);
                    }
                    _ = wake.recv() => {
                        backoff = crate::host::workspace_host::JOIN_RETRY_BASE;
                    }
                    _ = crate::host::workspace_host::token_changed(&mut token_changes) => {
                        backoff = crate::host::workspace_host::JOIN_RETRY_BASE;
                    }
                }
            }
        });
    }

    /// The room `handle`'s chat should be joined to now (§5.3).
    fn wanted_room(&self, handle: &ChatDocHandle) -> &'static str {
        if self.doc_in_e2e1(handle) {
            cypher_e2e::envelope::ROOM
        } else {
            "chat2"
        }
    }

    fn doc_in_e2e1(&self, handle: &ChatDocHandle) -> bool {
        handle.e2e_stubbed.load(Ordering::Acquire)
            || self
                .workspace()
                .is_some_and(|ws| ws.doc_encrypted(&handle.chat_id))
    }

    /// §4.1: count the rows sealed since the last look against the write
    /// key, and give the row a fresh key once that key's budget is spent
    /// (only its host writes the row's `e2e`).
    fn count_seals(
        &self,
        handle: &ChatDocHandle,
        cipher: &cypher_sync::chat_client::RoomCipher,
        reported: &mut u64,
    ) {
        let (Some(e2e), Some(workspace)) = (self.e2e(), self.workspace()) else {
            return;
        };
        let sealed = cipher.rows_sealed();
        let delta = sealed.saturating_sub(*reported);
        *reported = sealed;
        let Some(key) = cipher.write_key_id() else {
            return;
        };
        let total = e2e.keyring.note_seals(key, delta);
        if delta == 0 || !e2e.keyring.seal_budget_spent(total) || !self.is_host_of(handle) {
            return;
        }
        let Some(crate::host::workspace_host::DocKey {
            kind,
            id: row_id,
            e2e: row,
        }) = workspace.doc_e2e(&handle.chat_id)
        else {
            return;
        };
        // A store's `e2e` is its row's host's to write.
        if kind == cypher_proto::KIND_MEMORY_STORES
            && workspace
                .record::<cypher_proto::MemoryStore>(kind, &row_id)
                .is_none_or(|store| store.host_device_id != self.inner.config.device_id)
        {
            return;
        }
        if row.keys.last().map(|last| last.id) != Some(key) {
            return; // already re-keyed
        }
        if let Some(next) = e2e.keyring.rekey_row_now(kind, &row_id, &row)
            && workspace.set_row_e2e(kind, &row_id, &next)
        {
            tracing::info!(chat = %handle.chat_id, total,
                "e2e: a chat key sealed its budget of rows; the chat has a fresh key");
            cipher.refresh();
        }
    }

    /// Which room `handle`'s chat lives in, and its keys when sealed.
    fn chat_room(&self, handle: &ChatDocHandle) -> ChatRoom {
        let encrypted = self.doc_in_e2e1(handle);
        if !encrypted {
            return ChatRoom::Plain;
        }
        let (Some(e2e), Some(workspace)) = (self.e2e(), self.workspace()) else {
            return ChatRoom::Locked;
        };
        let keys =
            crate::e2e::ChatRoomKeys::new(&handle.chat_id, e2e.keyring.clone(), workspace.clone());
        if keys.is_empty() {
            return ChatRoom::Locked;
        }
        ChatRoom::Sealed(Arc::new(cypher_sync::chat_client::RoomCipher::new(
            handle.chat_id.clone(),
            keys,
        )))
    }

    /// Post the stub of an encrypted chat this device hosts into its
    /// `chat2` room (§5.2), once; retried in the background until the Edge
    /// takes it.
    pub(super) fn spawn_stub(&self, chat_id: &str) {
        let store = self.inner.store.clone();
        if store.stub_posted(chat_id).unwrap_or(false) {
            return;
        }
        // A chat being converted gets its stub from the conversion, after
        // the drain and with the old doc's frontier (§9.3 step 6).
        if store.converting(chat_id).unwrap_or(false) {
            return;
        }
        // A memory store's stub, and its archive's, is the store row's
        // host's to post (every device reads as the "host" of a store doc).
        if let Some(store_row) = self.workspace().and_then(|ws| {
            let (kind, id) = ws.doc_owner(chat_id)?;
            (kind == cypher_proto::KIND_MEMORY_STORES)
                .then(|| ws.record::<cypher_proto::MemoryStore>(kind, &id))
                .flatten()
        }) && store_row.host_device_id != self.inner.config.device_id
        {
            return;
        }
        let Some(e2e) = self.e2e().cloned() else {
            return;
        };
        let created_at = self
            .workspace()
            .and_then(|ws| ws.chat(chat_id).ok().flatten())
            .map(|chat| chat.created_at.timestamp_millis())
            .unwrap_or(0);
        let chat_id = chat_id.to_string();
        self.spawn_worker(async move {
            let Ok((snapshot, frontier)) = cypher_doc::e2e_stub(&chat_id, created_at) else {
                return;
            };
            let mut delay = std::time::Duration::from_secs(5);
            for _ in 0..12 {
                match e2e.edge.post_stub(&chat_id, &snapshot, &frontier).await {
                    Ok(()) => {
                        let _ = store.mark_stub_posted(&chat_id);
                        tracing::info!(chat = %chat_id, "e2e: stub posted");
                        return;
                    }
                    Err(err) => {
                        tracing::warn!(chat = %chat_id, error = %err, "e2e: stub post failed; retrying");
                    }
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(std::time::Duration::from_secs(600));
            }
        });
    }

    /// chat2 host duties on the doc-quiesce tick (docs/design/chat2-sync.md C3):
    /// threshold checkpoint -- when the room's row log passes 512KB or 200
    /// rows, post a full checkpoint so cold readers load one compact blob
    /// instead of replaying the log (the alert-shaped growth bound).
    ///
    /// It used to publish a last-64 transcript "tail" sidecar here too, for an
    /// iOS fallback that native chat2 support made unnecessary. No client has
    /// ever read it -- no iOS build, no desktop build back to 0.3.18, and none
    /// in production (209 uploads, zero reads, in a 30-minute capture) -- yet
    /// it was 18% of the Durable Object bill. The Edge still serves the route.
    pub(super) async fn chat2_maintenance(&self, handle: &Arc<ChatDocHandle>) {
        let stats = match &*lock(&handle.chat2) {
            Some(client) => client.stats(),
            None => return,
        };
        if self.inner.config.edge.is_none() {
            return;
        }
        // Only the workspace owner can publish chat sidecars/checkpoints;
        // non-host replicas would pay a guaranteed 403 and cannot change the
        // authoritative document anyway.
        if !self.is_host_of(handle) {
            return;
        }
        // A chat being converted keeps its `chat2` rows: the drain forwards
        // them to `e2e1` (§9.3 step 5), and a checkpoint would prune them.
        if lock(&handle.e2e_cipher).is_none()
            && self
                .inner
                .store
                .converting(&handle.chat_id)
                .unwrap_or(false)
        {
            return;
        }
        // Threshold checkpoint (rowBytes > 512KB || rows > 200), one in
        // flight at a time.
        if stats.row_bytes <= 512 * 1024 && stats.row_count <= 200 {
            return;
        }
        self.spawn_chat2_checkpoint(handle, "threshold");
    }

    /// POST a full checkpoint for a chat2 room (one in flight per handle).
    /// Callers: the quiesce-tick threshold above, and the client recovery
    /// events (`ServerReset` — a wiped room needs a seed checkpoint or every
    /// fresh reader sees only post-reset rows; `PushRejected` — the rejected
    /// ops reach peers only through a checkpoint).
    pub(super) fn spawn_chat2_checkpoint(&self, handle: &Arc<ChatDocHandle>, reason: &'static str) {
        use base64::Engine as _;
        let Some(edge) = self.inner.config.edge.clone() else {
            return;
        };
        let stats = match &*lock(&handle.chat2) {
            Some(client) => client.stats(),
            None => return,
        };
        let chat_id = handle.chat_id.clone();
        if lock(&handle.e2e_cipher).is_none()
            && self.inner.store.converting(&chat_id).unwrap_or(false)
        {
            tracing::info!(chat = %chat_id, reason,
                "e2e: chat2 checkpoint skipped while the chat is converted");
            return;
        }
        if handle
            .checkpointing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let in_flight = handle.checkpointing.clone();
        let Ok(snapshot) = handle.doc.export_snapshot() else {
            in_flight.store(false, Ordering::Release);
            return;
        };
        let frontier = handle.doc.doc().oplog_vv().encode();
        let seq_covered = stats.cursor;
        // An encrypted chat's checkpoint and frontier go up sealed, to its
        // `e2e1` room (§4.4).
        let cipher = lock(&handle.e2e_cipher).clone();
        let (room, snapshot, frontier) = match &cipher {
            None => ("chat2", snapshot, frontier),
            Some(cipher) => match cipher.seal_checkpoint(seq_covered, &frontier, &snapshot) {
                Some(sealed) => (cypher_e2e::envelope::ROOM, sealed.body, sealed.frontier),
                None => {
                    tracing::warn!(chat = %chat_id, "e2e: no chat key; checkpoint not posted");
                    in_flight.store(false, Ordering::Release);
                    return;
                }
            },
        };
        let http = self.inner.http.get().clone();
        let weak_note = Arc::downgrade(handle);
        self.spawn_worker(async move {
            let Some(bearer) = edge.bearer().await else {
                in_flight.store(false, Ordering::Release);
                return;
            };
            let url = format!(
                "{}/{}/{}/checkpoint?seqCovered={}",
                edge.url.trim_end_matches('/'),
                room,
                chat_id,
                seq_covered
            );
            let size = snapshot.len() as u64;
            match http
                .post(&url)
                .bearer_auth(&bearer)
                .header(
                    "x-chat2-frontier",
                    base64::engine::general_purpose::STANDARD.encode(&frontier),
                )
                .body(snapshot)
                .send()
                .await
            {
                Ok(res) if res.status().is_success() => {
                    tracing::info!(chat = %chat_id, seq_covered, reason, "chat2 checkpoint posted");
                    if let Some(handle) = weak_note.upgrade()
                        && let Some(client) = &*lock(&handle.chat2)
                    {
                        client.note_checkpoint(seq_covered, size);
                    }
                }
                Ok(res) => {
                    tracing::warn!(chat = %chat_id, status = res.status().as_u16(),
                        "chat2 checkpoint rejected");
                }
                Err(err) => {
                    tracing::warn!(chat = %chat_id, error = %err, "chat2 checkpoint POST failed");
                }
            }
            in_flight.store(false, Ordering::Release);
        });
    }
}
