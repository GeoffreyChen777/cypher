//! DocHost — per-chat `SessionDoc` handles: snapshot persistence (debounced), edge room
//! sync (offline-tolerant), and the HOST-ONLY durable command executor.
//!
//! Ported from zeron's session docs and command executor (spec: ARCHITECTURE §2
//! "command plane"):
//! - the doc IS the outbox: commands and user entries commit locally and sync whenever a
//!   room connection exists; the engine is fully functional with sync disabled;
//! - on every doc change (local commit or remote import) the handle re-emits the joined
//!   transcript to watchers, drains pending commands, and schedules a snapshot save;
//! - command drain: evaluate via `evaluate_command` (with the DocsStore processed
//!   ledger), mark processed BEFORE execute, execute through the sessions engine, then
//!   write the outcome status back into the doc as the sole outcome writer.
//!
//! Chat ownership is gated on the workspace doc (`chats[chat_id].deviceId`), with
//! claim-on-first-command for unknown chats. Queueing a command for a chat hosted on
//! another device POSTs a durable nudge to that device's room (§7 cold-chat delivery);
//! the host's relay receives it and warm-opens the doc, which drains the queue.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use cypher_doc::{
    COMMAND_DEFAULT_TTL_MS, CommandBasedOn, CommandDisposition, DocError, EvaluationContext,
    MessageComment, MessagePart, MessageRole, MessageStatus, SessionCommandEntry,
    SessionCommandPayload, SessionCommandStatus, SessionDoc, SessionMessageEntry, evaluate_command,
    join_continuation_entries,
};
use cypher_proto::{HarnessId, UserInputAnswer, UserInputQuestion};
use cypher_sync::DocsStore;

use crate::EngineError;
use crate::host::workspace_host::WorkspaceHost;
use crate::session::engine::{SessionsEngine, SteerOutcome};
use crate::util::lock;
use crate::util::{new_id, now_ms};

mod blobs;
mod cache;
mod chat2_sync;
mod commands;
mod launch;
mod migration;
mod open;
mod owner_words;
mod persist;
mod rooms;
mod topics;

pub(crate) use owner_words::{ChatOrigin, plan_card};
pub(crate) use persist::DocPersister;
pub(crate) use topics::version_hex;
#[allow(unused_imports)]
pub use topics::{FORWARDED, QUESTION_SETTLED, TOPIC_CLOSED, TOPIC_STARTED};

use cache::{
    DEFAULT_IDLE_EVICT_TTL, DEFAULT_IDLE_SWEEP_INTERVAL, DOC_RESIDENT_FLOOR_BYTES,
    RESIDENT_BYTES_PER_SNAPSHOT_BYTE,
};

/// Debounce window for local snapshot saves after a doc change.
const SNAPSHOT_DEBOUNCE_MS: u64 = 1_000;

/// Edge connection config. The bearer is a **provider**, never a snapshot:
/// every room (re)connect and HTTP request re-reads it, so WorkOS access-token
/// refreshes (~1h expiry) take effect without an engine restart. Dev bearers
/// (which never expire) ride the same seam as a [`cypher_rpc::StaticToken`].
#[derive(Clone)]
pub struct EdgeConfig {
    pub preview: Option<cypher_sync::preview_link::PreviewOptions>,
    /// Edge base URL (`http(s)://…`); [`EdgeConfig::new`] also accepts
    /// `ws(s)://…` origins and normalizes them to `http(s)://…` for HTTP
    /// transports, while [`EdgeConfig::room_url`] rewrites to `ws(s)://…`.
    pub url: String,
    /// Fresh-bearer provider (the relay's `TokenSource`), consulted per
    /// connect/request. `None` from the provider = signed out.
    pub token: Arc<dyn cypher_rpc::TokenSource>,
    /// This engine's device id, carried on room dials (`&device=`) so the
    /// edge can attribute sockets in logs instead of guessing devices from
    /// rotating IPv6 privacy addresses. Empty = omitted (tests).
    pub device_id: String,
    /// The viewport's pending activity refresh, read by the registry presence
    /// beat so that refresh costs no request of its own. Default = an unshared
    /// slot that stays empty (tests, previews, headless sidecars).
    pub viewport_activity: crate::host::viewport_activity::ViewportActivity,
}

impl std::fmt::Debug for EdgeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EdgeConfig")
            .field("url", &self.url)
            .field("token", &"<provider>")
            .finish()
    }
}

impl EdgeConfig {
    pub fn new(url: impl Into<String>, token: Arc<dyn cypher_rpc::TokenSource>) -> Self {
        Self {
            preview: None,
            url: normalize_edge_http_url(&url.into()),
            token,
            device_id: String::new(),
            viewport_activity: Default::default(),
        }
    }

    /// Attribute this engine's room sockets in edge logs.
    /// Share the viewport's activity slot so the presence beat can carry
    /// its periodic refresh instead of spending an HTTP request per beat.
    pub fn with_viewport_activity(
        mut self,
        activity: crate::host::viewport_activity::ViewportActivity,
    ) -> Self {
        self.viewport_activity = activity;
        self
    }

    pub fn with_device(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = device_id.into();
        self
    }

    /// Test seam: a fixed bearer that never expires.
    pub fn with_static_token(url: impl Into<String>, token: impl Into<String>) -> Self {
        Self::new(url, Arc::new(cypher_rpc::StaticToken(token.into())))
    }

    /// The current bearer, refreshed by the provider if stale. `None` = signed out.
    pub async fn bearer(&self) -> Option<String> {
        self.token.token().await
    }

    pub fn token_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        self.token.subscribe()
    }

    /// A per-dial room URL provider for `path` (e.g. `/chat2/{chatId}/ws`):
    /// the bearer is re-fetched before every connect, so reconnects after a
    /// token expiry present a fresh `?token=` instead of the boot-time one.
    pub fn room_url(&self, path: impl Into<String>) -> Arc<dyn cypher_sync::UrlProvider> {
        let ws_base = edge_ws_base(&self.url);
        Arc::new(EdgeRoomUrl {
            base: format!("{ws_base}{}", path.into()),
            token: self.token.clone(),
            device_id: self.device_id.clone(),
        })
    }
}

fn strip_scheme_ci<'a>(url: &'a str, scheme: &str) -> Option<&'a str> {
    url.get(..scheme.len())?
        .eq_ignore_ascii_case(scheme)
        .then(|| &url[scheme.len()..])
}

/// Normalize an Edge origin URL to its canonical `http(s)://` base (no
/// trailing slash). Accepts `http://`, `https://`, `ws://`, and `wss://`
/// (case-insensitive) so callers passing `ws://127.0.0.1:…` work for both
/// HTTP transports and WebSocket room dials.
fn normalize_edge_http_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if let Some(rest) =
        strip_scheme_ci(trimmed, "wss://").or_else(|| strip_scheme_ci(trimmed, "https://"))
    {
        format!("https://{rest}")
    } else if let Some(rest) =
        strip_scheme_ci(trimmed, "ws://").or_else(|| strip_scheme_ci(trimmed, "http://"))
    {
        format!("http://{rest}")
    } else {
        trimmed.to_string()
    }
}

/// Convert an Edge base URL (`http(s)://` or `ws(s)://`) to its `ws(s)://`
/// base without a trailing slash. Only the leading scheme is rewritten, never
/// a substring inside the host or path.
fn edge_ws_base(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if let Some(rest) =
        strip_scheme_ci(trimmed, "https://").or_else(|| strip_scheme_ci(trimmed, "wss://"))
    {
        format!("wss://{rest}")
    } else if let Some(rest) =
        strip_scheme_ci(trimmed, "http://").or_else(|| strip_scheme_ci(trimmed, "ws://"))
    {
        format!("ws://{rest}")
    } else {
        trimmed.to_string()
    }
}

struct EdgeRoomUrl {
    base: String,
    token: Arc<dyn cypher_rpc::TokenSource>,
    device_id: String,
}

impl cypher_sync::UrlProvider for EdgeRoomUrl {
    fn url(&self) -> futures::future::BoxFuture<'static, Result<String, cypher_sync::SyncError>> {
        let token = self.token.clone();
        let base = self.base.clone();
        let device = self.device_id.clone();
        Box::pin(async move {
            let token = token.token().await.ok_or_else(|| {
                cypher_sync::SyncError::Auth("no access token (signed out)".into())
            })?;
            let mut url = format!("{base}?token={token}");
            if !device.is_empty() {
                url.push_str(&format!("&device={device}"));
            }
            Ok(url)
        })
    }
}

#[derive(Debug, Clone)]
pub struct DocHostConfig {
    pub device_id: String,
    /// Harness for doc-command runs on chats without a workspace `config` row.
    pub default_harness: HarnessId,
    /// When present, each opened chat joins its edge session room. `None` = fully
    /// offline operation (local snapshots only).
    pub edge: Option<EdgeConfig>,
}

struct DocHostInner {
    store: Arc<DocsStore>,
    config: DocHostConfig,
    /// Set-once (first wins), cleared by `shutdown_workers`: sessions and
    /// doc-host reference each other through Arcs, so a retired runtime's
    /// graph only drops once this back-edge is severed.
    sessions: Mutex<Option<SessionsEngine>>,
    workspace: OnceLock<WorkspaceHost>,
    /// Worktree materialization for Run commands (see `set_repos`).
    repos: OnceLock<crate::git::repos::Repos>,
    /// Cancels every worker spawned through `spawn_worker` — the loops'
    /// own exit conditions (weak handle death, closed channels) don't cover
    /// runtime replacement, where Edge-capable tasks must stop doing
    /// network work even while something still pins the graph.
    shutdown: CancellationToken,
    /// Tracks every spawned worker so `shutdown_workers` can await them.
    tasks: TaskTracker,
    handles: Mutex<HashMap<String, Arc<ChatDocHandle>>>,
    /// Command ids queued via `RelayRpc` (remote device driving this host over
    /// `DeviceRoom` relay) so `execute` withholds local desktop control tools.
    relayed_commands: Mutex<HashSet<String>>,
    /// Command ids between the durable processed-ledger claim and their
    /// outcome write. A pending command in the ledger but not in this set
    /// after a restart is a dead attempt from the mark/execute crash window.
    executing: Mutex<HashSet<String>>,
    /// Runs waiting for their attachments that already have a drain wake
    /// set for the end of their grace window (one timer per command).
    attachment_wakes: Mutex<HashSet<String>>,
    /// Chats a session migration is moving off this device: their drains
    /// stand still until the move commits (the destination hosts them from
    /// then on) or fails (they drain here again).
    held: Mutex<HashSet<String>>,
    /// Chats that moved here: folders a Run queued before the move may still
    /// name, and the folder the chat runs in now.
    moved_cwds: Mutex<HashMap<String, migration::MovedCwd>>,
    /// Shared client for sidecar blob fetches (30s timeout, uploads.rs
    /// discipline — diff_sync's untimed client hung on dead links).
    http: crate::util::LazyHttp,
    /// Device trust for commands (see `set_command_trust`); unset without
    /// it, when commands are neither signed nor checked.
    command_trust: Mutex<Option<Arc<dyn CommandTrust>>>,
    /// End-to-end encryption (docs/design/e2e-chats.md): an encrypted
    /// chat's room, keys and stub. Unset: every chat dials `chat2`.
    e2e: OnceLock<crate::e2e::E2e>,
    converter: Mutex<Option<crate::e2e::Converter>>,
    /// How many chat rooms are joined at once (`rooms.rs`).
    room_slots: Arc<rooms::RoomSlots>,
    /// Idle eviction TTL in milliseconds (default 10 minutes; configurable for tests).
    idle_evict_ttl_ms: AtomicI64,
    /// Periodic idle-eviction sweep interval in milliseconds (default 60s).
    idle_sweep_interval_ms: AtomicU64,
    /// Ensures at most one periodic idle-eviction sweeper runs per host.
    idle_sweeper_started: AtomicBool,
    /// Wakes the idle sweeper when its interval is reconfigured.
    idle_sweep_notify: Arc<tokio::sync::Notify>,
}

impl Drop for DocHostInner {
    fn drop(&mut self) {
        // Cancel weak-held background tasks (such as the idle sweeper) even
        // when callers drop `DocHost` without calling `shutdown_workers()`.
        self.shutdown.cancel();
    }
}

/// Device trust as the command plane uses it (the engine's `device_trust`
/// implements it): signing the commands this device queues, and deciding on
/// each command before the host runs it.
#[async_trait::async_trait]
pub trait CommandTrust: Send + Sync + 'static {
    /// Sign `bytes` with this device's identity key; `None` while this device
    /// isn't paired.
    fn sign(&self, bytes: &[u8]) -> Option<[u8; 64]>;
    /// Whether `auth` carries a valid signature by this device's own key.
    /// Only such a command may be signed again under this device's name (a
    /// retry, a re-queue): anything else could be someone else's payload.
    fn is_own_signature(&self, auth: &cypher_doc::CommandAuth) -> bool;
    /// Whether `device_id` is a receive-only member of the group.
    fn is_receive_only(&self, device_id: &str) -> bool;
    /// Whether this host may run a command `issued_by` queued, signed as
    /// `auth` says; `Err` is the reason the command resolves with.
    async fn check(&self, issued_by: &str, auth: &cypher_doc::CommandAuth) -> Result<(), String>;
    /// "Only paired devices": take a chat's host and launch settings from
    /// signed launch records instead of its workspace row.
    fn strict(&self) -> bool;
    /// Whether a launch record `signer` signed as `auth` says counts here:
    /// a valid signature by this device or by a member with full control.
    fn trusts_record(&self, signer: &str, auth: &cypher_doc::CommandAuth) -> bool;
}

#[derive(Clone)]
pub struct DocHost {
    inner: Arc<DocHostInner>,
}

/// A [`DocHost`] that doesn't keep it alive (for what the host itself holds,
/// like its converter: a strong reference back would be a cycle).
#[derive(Clone)]
pub struct WeakDocHost(Weak<DocHostInner>);

impl WeakDocHost {
    pub fn upgrade(&self) -> Option<DocHost> {
        self.0.upgrade().map(|inner| DocHost { inner })
    }
}

/// Messages delivered in strict FIFO order from the Loro local-update hook and
/// boundary flush callers to the per-handle chat2 feed pump task.
pub(super) enum Chat2FeedMsg {
    Update {
        bytes: Vec<u8>,
        kind: cypher_doc::LocalCommitKind,
    },
    Flush,
}

/// One open chat doc: the `SessionDoc`, its change plumbing, and the room client.
pub struct ChatDocHandle {
    preview: OnceLock<Arc<cypher_sync::preview_link::PreviewLink>>,
    chat_id: String,
    device_id: String,
    doc: Arc<SessionDoc>,
    messages_tx: watch::Sender<Vec<SessionMessageEntry>>,
    /// Durable command ledger watch (WatchDocCommands): current value first,
    /// then re-sent on every doc change. Same lazy-mirror discipline as
    /// `messages_tx` — the ledger is only rebuilt while someone watches.
    commands_tx: watch::Sender<Vec<SessionCommandEntry>>,
    /// True when the doc changed while nobody watched the command ledger: the
    /// mirror rebuild is deferred to the next `watch_commands` attach.
    commands_dirty: AtomicBool,
    /// True when the doc changed while nobody watched: the mirror rebuild is
    /// deferred to the next `watch_messages` attach instead of paid per commit.
    mirror_dirty: AtomicBool,
    /// Epoch ms of the last open/watch touch — the LRU eviction key.
    last_access: AtomicI64,
    /// Last known stored size (base + deltas) — the eviction budget
    /// estimate's input.
    snapshot_bytes: AtomicUsize,
    /// Incremental snapshot writer, shared with the chat2 sink so both
    /// extend the same stored base.
    persister: Arc<DocPersister>,
    /// A threshold checkpoint POST is in flight (the quiesce
    /// tick must not stack concurrent full-snapshot uploads).
    checkpointing: Arc<AtomicBool>,
    /// Temporary Side Chat doc: a fresh in-memory `SessionDoc` with
    /// NO load/save/chat2/edge/eviction. Flipped false at promotion — the same
    /// handle then serves the normal chat (snapshot persisted, chat2 joined,
    /// maintenance runs) so a live run keeps streaming through the transition.
    ephemeral: AtomicBool,
    /// chat2 relay client (docs/design/chat2-sync.md C3) — populated once the
    /// registry names roomGen 2 for this chat and the join resolves.
    chat2: Mutex<Option<cypher_sync::ChatClient>>,
    /// Local commits made before the relay connects (the dial can take up
    /// to a minute; offline, forever): buffered here by the subscription
    /// below and drained into the client on join (a user
    /// message typed during the dial must not silently never sync).
    chat2_pending_local: Mutex<Vec<Vec<u8>>>,
    /// Local commits emitted by the Loro hook that have not yet finished
    /// routing into `chat2` or `chat2_pending_local` on the feed pump task.
    chat2_feed_queued: Arc<AtomicUsize>,
    /// Ordered channel feeding the chat2 pump task so boundary flushes strictly
    /// follow every local commit emitted before them.
    chat2_feed_tx: Mutex<Option<tokio::sync::mpsc::UnboundedSender<Chat2FeedMsg>>>,
    /// Local-update feed into the chat2 client (drop = unsubscribe).
    chat2_local_sub: Mutex<Option<loro::Subscription>>,
    /// The sealing hook of the encrypted chat's `e2e1` room while the client
    /// is joined there (checkpoints are sealed with it); `None` in `chat2`.
    e2e_cipher: Mutex<Option<Arc<cypher_sync::chat_client::RoomCipher>>>,
    /// The `chat2` room answered with a stub: the chat is encrypted even
    /// before its registry row says so (a cold start, §5.3).
    e2e_stubbed: AtomicBool,
    /// Look again at which room the chat lives in (a conversion switched
    /// it, docs/design/e2e-chats.md §9.3 step 4): the joined room's loop
    /// redials when the answer changed.
    room_check: Arc<tokio::sync::Notify>,
    /// This chat's share of the room budget while its room is joined or
    /// dialing (`rooms.rs`); taken back on eviction and purge.
    room_slot: Mutex<Option<rooms::RoomSlot>>,
    /// Doc subscription (drop = unsubscribe) — bumps the change watch on every commit.
    _sub: loro::Subscription,
}

impl ChatDocHandle {
    pub fn chat_id(&self) -> &str {
        &self.chat_id
    }

    pub fn doc(&self) -> &SessionDoc {
        &self.doc
    }

    pub fn doc_arc(&self) -> Arc<SessionDoc> {
        self.doc.clone()
    }

    /// True for a temporary Side Chat doc: host-memory only until promotion
    /// (no snapshot load/save, no chat2/edge room, no LRU eviction, no
    /// maintenance). See [`DocHost::open_ephemeral`].
    pub fn is_ephemeral(&self) -> bool {
        self.ephemeral.load(Ordering::Acquire)
    }

    /// Joined transcript watch — re-sent on every doc change (WatchDocMessages).
    ///
    /// Attach-time refresh: the mirror is only maintained while watched, so a
    /// doc that changed unwatched materializes here, once, instead of on every
    /// commit it sat through in the background.
    pub fn watch_messages(&self) -> watch::Receiver<Vec<SessionMessageEntry>> {
        self.touch();
        // Attach is a user signal: verify a quiet room is actually alive
        // (a doc-wedged DO keeps answering pings while delivering nothing,
        // and the background probe cadence can be hours out). Coalescing
        // no-op on a healthy or recently-active room.
        if let Some(chat2) = lock(&self.chat2).as_ref() {
            chat2.probe();
        }
        // A join waiting for a room slot looks again: a watched chat
        // never waits (rooms.rs). A joined room's loop just rechecks its
        // room, which is unchanged.
        self.room_check.notify_one();
        // Subscribe BEFORE the dirty check: a commit racing this attach then
        // sees a live receiver and publishes, instead of re-marking dirty
        // after our refresh and leaving the new watcher a cleared mirror.
        let rx = self.messages_tx.subscribe();
        if self.mirror_dirty.load(Ordering::Acquire) {
            self.publish_messages();
        }
        rx
    }

    /// Durable command ledger watch (WatchDocCommands): current value first,
    /// then re-sent on every doc change. The command ledger is the durable
    /// truth the UI projects Queued/Failed/Retrying from — command-only
    /// commits (a rejection, a retry) wake this watch even though the
    /// transcript delta is empty.
    pub fn watch_commands(&self) -> watch::Receiver<Vec<SessionCommandEntry>> {
        self.touch();
        // Subscribe BEFORE the dirty check, mirroring `watch_messages`: a
        // commit racing this attach then sees a live receiver and publishes.
        let rx = self.commands_tx.subscribe();
        if self.commands_dirty.load(Ordering::Acquire) {
            self.publish_commands();
        }
        rx
    }

    fn touch(&self) {
        self.last_access.store(now_ms(), Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn last_access_ms(&self) -> i64 {
        self.last_access.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn set_last_access_ms(&self, ms: i64) {
        self.last_access.store(ms, Ordering::Relaxed);
    }

    pub fn connected(&self) -> bool {
        lock(&self.chat2).is_some()
    }

    /// Hand one local commit to the chat2 client, or park it until the join
    /// lands. Check-and-route happens under ONE client-lock critical section:
    /// the join stores the client and drains the pending buffer under the
    /// same lock, so a commit is either drained there or enqueued directly
    /// here — never dropped between. Called only from the feed
    /// pump task, never from inside a Loro hook (see
    /// [`DocHost::install_chat2_local_feed`]).
    fn route_local_update(&self, bytes: Vec<u8>, kind: cypher_doc::LocalCommitKind) {
        let client_guard = lock(&self.chat2);
        match &*client_guard {
            Some(client) => match kind {
                cypher_doc::LocalCommitKind::Eager => client.enqueue_update(bytes),
                cypher_doc::LocalCommitKind::Streaming => client.enqueue_streaming_update(bytes),
                cypher_doc::LocalCommitKind::Deferrable => client.enqueue_deferred_update(bytes),
            },
            None => lock(&self.chat2_pending_local).push(bytes),
        }
    }

    /// Force any accumulated durable/streaming batch on this handle's chat2
    /// client, ordered behind every local commit already emitted on the feed
    /// channel.
    pub(super) fn flush_chat2_sync(&self) {
        let sent = lock(&self.chat2_feed_tx)
            .as_ref()
            .is_some_and(|tx| tx.send(Chat2FeedMsg::Flush).is_ok());
        if !sent && let Some(client) = lock(&self.chat2).as_ref() {
            client.flush_pending();
        }
    }

    /// Write a complete user message entry, idempotent by id (the client-minted message
    /// id — a re-executed command or optimistic echo never duplicates the entry).
    pub fn write_user_message(
        &self,
        message_id: &str,
        text: &str,
        created_at: i64,
    ) -> Result<(), DocError> {
        self.write_user_prompt(message_id, text, &[], created_at)
    }

    /// [`Self::write_user_message`] carrying the comments that rode the
    /// prompt (the Comment feature), so the transcript can show them.
    pub fn write_user_prompt(
        &self,
        message_id: &str,
        text: &str,
        comments: &[MessageComment],
        created_at: i64,
    ) -> Result<(), DocError> {
        if self.doc.read_entries()?.iter().any(|e| e.id == message_id) {
            return Ok(());
        }
        self.doc.push_message(&SessionMessageEntry {
            id: message_id.to_string(),
            role: MessageRole::User,
            parts: vec![MessagePart::Text {
                id: "t0".into(),
                text: text.to_string(),
                agent_text: None,
            }],
            created_at,
            device_id: self.device_id.clone(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            completed_at: None,
            comments: comments.to_vec(),
            models: Vec::new(),
            turn_changes: None,
            recovery: None,
        })
    }

    /// Recovery sweep: stamp this device's abandoned `streaming` entries `aborted`, appending
    /// `note` as a visible error part so the transcript says WHY the turn
    /// ended (zeron folded "Run interrupted by backend restart" the same
    /// way). Returns the stamped entries' `(id, created_at)` — recovery uses
    /// them for the resume-freshness check.
    pub fn mark_abandoned_streams(&self, note: &str) -> Result<Vec<(String, i64)>, DocError> {
        let mut stamped = Vec::new();
        for entry in self.doc.read_entries()? {
            if entry.role == MessageRole::Assistant
                && entry.status == Some(MessageStatus::Streaming)
                && entry.device_id == self.device_id
                && self
                    .doc
                    .set_message_status(&entry.id, MessageStatus::Aborted)?
            {
                let part_id = format!("{}-recovery", entry.id);
                if let Err(err) = self.doc.append_error_part(&entry.id, &part_id, note) {
                    tracing::warn!(chat = %self.chat_id, error = %err, "recovery note append failed");
                }
                stamped.push((entry.id.clone(), entry.created_at));
            }
        }
        if !stamped.is_empty() {
            self.publish_messages();
        }
        Ok(stamped)
    }

    fn publish_messages(&self) {
        self.mirror_dirty.store(false, Ordering::Release);
        // Read coverage BEFORE the entries: a newer marker must never retire
        // preview text against an older, asynchronously materialized transcript.
        let coverage = self.preview.get().and_then(|_| self.doc.preview_coverage());
        match self.doc.read_entries() {
            Ok(mut entries) => {
                if let Some(preview) = self.preview.get() {
                    cypher_sync::preview_link::overlay(&mut entries, preview.view(), coverage);
                }
                let joined = join_continuation_entries(entries);
                // send_replace: update the watch even with no subscribers yet, so a
                // late subscriber's first borrow sees the current transcript.
                self.messages_tx.send_replace(joined);
            }
            Err(err) => {
                tracing::warn!(chat = %self.chat_id, error = %err, "transcript read failed");
            }
        }
    }

    /// Per-commit publish path: unwatched docs just mark the mirror dirty —
    /// rebuilding a full transcript nobody reads was a per-tick cost on every
    /// open doc (and kept a second transcript copy hot).
    fn publish_messages_if_watched(&self) {
        if self.messages_tx.receiver_count() == 0 {
            self.mirror_dirty.store(true, Ordering::Release);
            // Shrink the stale mirror: watch_messages rebuilds on attach.
            self.messages_tx.send_replace(Vec::new());
        } else {
            self.publish_messages();
        }
    }

    fn publish_commands(&self) {
        self.commands_dirty.store(false, Ordering::Release);
        match self.doc.read_commands() {
            Ok(commands) => {
                self.commands_tx.send_replace(commands);
            }
            Err(err) => {
                tracing::warn!(chat = %self.chat_id, error = %err, "command ledger read failed");
            }
        }
    }

    /// Per-commit command publish, mirroring [`Self::publish_messages_if_watched`]:
    /// unwatched docs just mark the ledger dirty and hand the next attach a
    /// fresh materialization.
    fn publish_commands_if_watched(&self) {
        if self.commands_tx.receiver_count() == 0 {
            self.commands_dirty.store(true, Ordering::Release);
            // Shrink the stale mirror: watch_commands rebuilds on attach.
            self.commands_tx.send_replace(Vec::new());
        } else {
            self.publish_commands();
        }
    }

    /// Rough resident cost for the LRU budget.
    fn resident_estimate(&self) -> usize {
        (self.snapshot_bytes.load(Ordering::Relaxed) * RESIDENT_BYTES_PER_SNAPSHOT_BYTE)
            .max(DOC_RESIDENT_FLOOR_BYTES)
    }
}

impl DocHost {
    pub fn new(store: Arc<DocsStore>, config: DocHostConfig) -> Self {
        Self {
            inner: Arc::new(DocHostInner {
                store,
                config,
                sessions: Mutex::new(None),
                workspace: OnceLock::new(),
                repos: OnceLock::new(),
                shutdown: CancellationToken::new(),
                tasks: TaskTracker::new(),
                handles: Mutex::new(HashMap::new()),
                executing: Mutex::new(HashSet::new()),
                relayed_commands: Mutex::new(HashSet::new()),
                attachment_wakes: Mutex::new(HashSet::new()),
                held: Mutex::new(HashSet::new()),
                moved_cwds: Mutex::new(HashMap::new()),
                http: crate::util::LazyHttp::new(|| {
                    reqwest::Client::builder()
                        .timeout(std::time::Duration::from_secs(30))
                        .build()
                        .unwrap_or_else(|_| reqwest::Client::new())
                }),
                command_trust: Mutex::new(None),
                e2e: OnceLock::new(),
                converter: Mutex::new(None),
                room_slots: rooms::RoomSlots::new(),
                idle_evict_ttl_ms: AtomicI64::new(DEFAULT_IDLE_EVICT_TTL.as_millis() as i64),
                idle_sweep_interval_ms: AtomicU64::new(
                    DEFAULT_IDLE_SWEEP_INTERVAL.as_millis() as u64
                ),
                idle_sweeper_started: AtomicBool::new(false),
                idle_sweep_notify: Arc::new(tokio::sync::Notify::new()),
            }),
        }
    }

    /// Every background task rides the tracker, raced against the shutdown
    /// token: the loops' own exits stay authoritative in normal operation;
    /// the token is the retirement override.
    fn spawn_worker(&self, fut: impl std::future::Future<Output = ()> + Send + 'static) {
        let cancel = self.inner.shutdown.clone();
        self.inner.tasks.spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = fut => {}
            }
        });
    }

    /// `spawn_worker` for sites that pre-resolve a runtime handle (callers
    /// reachable from bare sync contexts, where `tasks.spawn` would panic).
    fn spawn_worker_on(
        &self,
        runtime: &tokio::runtime::Handle,
        fut: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        let cancel = self.inner.shutdown.clone();
        self.inner.tasks.spawn_on(
            async move {
                tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = fut => {}
                }
            },
            runtime,
        );
    }

    /// The sessions engine, once wired. `None` before assembly or after
    /// `shutdown_workers` — callers treat both as "executor unavailable".
    pub(crate) fn sessions(&self) -> Option<SessionsEngine> {
        lock(&self.inner.sessions).clone()
    }

    /// Wire the sessions engine (engine assembly; see `SessionsEngine::set_doc_host`).
    pub fn set_sessions(&self, sessions: SessionsEngine) {
        {
            // First set wins (the OnceLock contract this slot replaced).
            let mut slot = lock(&self.inner.sessions);
            if slot.is_none() {
                *slot = Some(sessions);
            }
        }
        // Commands may already be pending in warm-opened docs.
        let handles: Vec<_> = lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            let host = self.clone();
            self.spawn_worker(async move { host.drain_commands(&handle).await });
        }
    }

    /// Retire this host's workers (runtime replacement, e.g. sign-out): cancel
    /// and await every spawned task, drop every open chat handle (ending the
    /// weak-keyed room/join loops and watcher streams), and sever the sessions
    /// back-edge so the replaced engine graph can actually drop. Idempotent.
    pub async fn shutdown_workers(&self) {
        if let Some(converter) = lock(&self.inner.converter).take() {
            converter.shutdown();
        }
        // Release any deferred streaming batches while sockets and feed pumps
        // are still live, then cancel and await workers before final snapshots.
        {
            let handles: Vec<_> = lock(&self.inner.handles).values().cloned().collect();
            for handle in handles {
                handle.flush_chat2_sync();
            }
        }
        self.inner.shutdown.cancel();
        self.inner.tasks.close();
        self.inner.tasks.wait().await;
        // Snapshot open docs BEFORE releasing their handles: the handles map
        // holds the only strong doc refs, and an unflushed doc dies with it.
        self.flush_all();
        // Take the map under the lock, drop the handles outside it.
        let handles = std::mem::take(&mut *lock(&self.inner.handles));
        drop(handles);
        lock(&self.inner.sessions).take();
    }

    /// Test seam: a retirement sentinel that reports true once the doc-host graph
    /// has actually been freed.
    #[doc(hidden)]
    pub fn retirement_probe(&self) -> Box<dyn Fn() -> bool + Send + Sync> {
        let weak = Arc::downgrade(&self.inner);
        Box::new(move || weak.upgrade().is_none())
    }

    /// Wire the repos engine (engine assembly) — worktree materialization for
    /// Run commands carrying a [`cypher_proto::WorktreeSpec`].
    pub fn set_repos(&self, repos: crate::git::repos::Repos) {
        let _ = self.inner.repos.set(repos);
    }

    /// Wire the workspace host (engine assembly) — the source of chat-ownership rows.
    pub fn set_workspace(&self, workspace: WorkspaceHost) {
        let _ = self.inner.workspace.set(workspace);
    }

    /// The workspace host, once wired (tests may assemble a DocHost without one).
    pub fn workspace(&self) -> Option<&WorkspaceHost> {
        self.inner.workspace.get()
    }

    /// Attach end-to-end encryption (set once, before chats open).
    pub fn set_e2e(&self, e2e: crate::e2e::E2e) {
        let _ = self.inner.e2e.set(e2e);
    }

    pub fn e2e(&self) -> Option<&crate::e2e::E2e> {
        self.inner.e2e.get()
    }

    /// The conversions this host runs (docs/design/e2e-chats.md §9).
    pub fn set_converter(&self, converter: crate::e2e::Converter) {
        if let Some(previous) = lock(&self.inner.converter).replace(converter) {
            previous.shutdown();
        }
    }

    pub fn converter(&self) -> Option<crate::e2e::Converter> {
        lock(&self.inner.converter).clone()
    }

    /// Whether `chat_id` is encrypted (its row says so, or its `chat2` room
    /// turned out to be a stub). Memory store docs count by their
    /// `memoryStores` row (§9.5).
    pub fn chat_encrypted(&self, chat_id: &str) -> bool {
        self.workspace().is_some_and(|ws| ws.doc_encrypted(chat_id))
            || lock(&self.inner.handles)
                .get(chat_id)
                .is_some_and(|h| h.e2e_stubbed.load(Ordering::Acquire))
    }

    /// Whether docs sync through the Edge (else they stay on this device).
    pub fn syncs(&self) -> bool {
        self.inner.config.edge.is_some()
    }

    pub fn downgrade(&self) -> WeakDocHost {
        WeakDocHost(Arc::downgrade(&self.inner))
    }

    /// The local store (conversions, stubs, cursors).
    pub(crate) fn store(&self) -> Arc<DocsStore> {
        self.inner.store.clone()
    }

    /// The Edge this host syncs through, if any.
    pub(crate) fn edge(&self) -> Option<EdgeConfig> {
        self.inner.config.edge.clone()
    }

    pub(crate) fn http(&self) -> reqwest::Client {
        self.inner.http.get().clone()
    }

    /// The open chat's room client: the room it is joined to (`chat2`,
    /// `e2e1`) and its counters. `None` while it isn't open or joined.
    pub(crate) fn room_stats(
        &self,
        chat_id: &str,
    ) -> Option<(&'static str, cypher_sync::ChatStatsSnapshot)> {
        let handle = lock(&self.inner.handles).get(chat_id).cloned()?;
        let stats = lock(&handle.chat2).as_ref().map(|client| client.stats())?;
        let room = if lock(&handle.e2e_cipher).is_some() {
            cypher_e2e::envelope::ROOM
        } else {
            "chat2"
        };
        Some((room, stats))
    }

    /// Whether this device holds doc `doc_id`: open now, or stored.
    pub(crate) fn has_doc(&self, doc_id: &str) -> bool {
        lock(&self.inner.handles).contains_key(doc_id)
            || self.inner.store.has_snapshot(doc_id).unwrap_or(false)
    }

    #[cfg(test)]
    pub(crate) fn is_open(&self, doc_id: &str) -> bool {
        lock(&self.inner.handles).contains_key(doc_id)
    }

    /// Best-effort catch-up pull for `chat_id` from Edge within `timeout`.
    /// Returns `true` once the room client has heard from the server and
    /// caught up to its `head_seq` (or when no Edge is configured and the doc
    /// is already present locally). Never hangs if Edge is offline or the room
    /// is stubbed.
    pub(crate) async fn sync_doc_best_effort(
        &self,
        chat_id: &str,
        timeout: std::time::Duration,
    ) -> bool {
        if !self.syncs() {
            return self.has_doc(chat_id);
        }
        if self.open(chat_id).is_err() {
            return false;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some((_, stats)) = self.room_stats(chat_id) {
                if stats.stubbed {
                    return false;
                }
                if stats.server_known && stats.cursor >= stats.head_seq {
                    return true;
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    /// Ask an open chat to look again at which room it lives in (a
    /// conversion just switched it).
    pub(crate) fn recheck_room(&self, chat_id: &str) {
        if let Some(handle) = lock(&self.inner.handles).get(chat_id).cloned() {
            handle.room_check.notify_one();
        }
    }

    pub fn device_id(&self) -> &str {
        &self.inner.config.device_id
    }

    /// A chat's joined transcript without opening it: the live handle when
    /// one is open, else the stored snapshot. Joins no room, starts no task
    /// and leaves the warm-doc cache alone, so a bot can scan many chats.
    /// `None` when this device has never stored the chat (or holds only a
    /// pre-chat2 doc). Blocking: callers run it off the runtime.
    pub fn read_transcript(
        &self,
        chat_id: &str,
    ) -> Result<Option<Vec<SessionMessageEntry>>, EngineError> {
        let open = lock(&self.inner.handles).get(chat_id).cloned();
        let entries = match open {
            Some(handle) => handle.doc().read_entries()?,
            None => {
                let Some((bytes, _cursor, epoch)) =
                    self.inner.store.load_snapshot_with_cursor(chat_id)?
                else {
                    return Ok(None);
                };
                if epoch < crate::host::chat2_host::CHAT2_DOC_EPOCH {
                    return Ok(None);
                }
                let raw = loro::LoroDoc::new();
                raw.import(&bytes)
                    .map_err(|e| EngineError::Other(format!("snapshot import failed: {e}")))?;
                SessionDoc::from_doc(raw).read_entries()?
            }
        };
        Ok(Some(cypher_doc::join_continuation_entries(entries)))
    }

    /// When each stored doc snapshot was last saved (epoch ms), by doc id.
    /// The bot search index uses it to notice that another device's chat
    /// gained a fresher local copy. Blocking: callers run it off the runtime.
    pub fn snapshot_saved_times(&self) -> Result<HashMap<String, i64>, EngineError> {
        Ok(self.inner.store.snapshot_saved_times()?)
    }

    /// Watcher-count helper for the stale reaper: how many live transcript-
    /// watch receivers this chat's doc has. A Side Chat panel holds one while
    /// open; the count drops to zero once the tab closes (or the watch RPC
    /// was lost).
    pub fn transcript_watcher_count(&self, chat_id: &str) -> usize {
        lock(&self.inner.handles)
            .get(chat_id)
            .map_or(0, |h| h.messages_tx.receiver_count())
    }

    /// Promotion step 1: persist the temporary doc's
    /// transcript as an epoch-2 snapshot. MUST succeed before any row exposes
    /// the chat — a promotion never leaves a row whose transcript could be
    /// lost (a failed save FAILS the promotion rather than warning and
    /// exposing a lost transcript). Idempotent: an already-promoted handle is
    /// a no-op. The [`Self::finish_promotion`] flip + room join runs only
    /// after the workspace row exists.
    pub fn prepare_promotion(&self, chat_id: &str) -> Result<(), EngineError> {
        let handle = lock(&self.inner.handles)
            .get(chat_id)
            .cloned()
            .ok_or_else(|| EngineError::Other("no open doc to promote".into()))?;
        if !handle.ephemeral.load(Ordering::Acquire) {
            return Ok(()); // already promoted
        }
        handle
            .persister
            .save_full_with_cursor(handle.doc.doc(), 0)?;
        Ok(())
    }

    /// Promote a temporary Side Chat doc into a normal chat doc:
    /// flip the SAME handle to non-ephemeral (so the live run keeps streaming
    /// through the transition and future maintenance/flush/eviction treat it
    /// as a real chat), and join the chat2 room. The transcript snapshot is
    /// persisted by [`Self::prepare_promotion`] BEFORE the workspace row
    /// existed. Idempotent — a repeated call after promotion is a no-op.
    /// Filesystem/sidecar side effects performed before promotion are
    /// deliberately NOT rolled back on a later dispose (dispose-after-promote
    /// is a no-op by contract).
    pub fn finish_promotion(&self, chat_id: &str) -> Result<(), EngineError> {
        let handle = lock(&self.inner.handles)
            .get(chat_id)
            .cloned()
            .ok_or_else(|| EngineError::Other("no open doc to promote".into()))?;
        if !handle.ephemeral.load(Ordering::Acquire) {
            return Ok(()); // already promoted
        }
        // Flip BEFORE the room join: the join's own writes/checkpoints must
        // observe a normal (non-ephemeral) handle.
        handle.ephemeral.store(false, Ordering::Release);
        // Anything written or queued between publishing the row (topic
        // rollover step 4, side-chat promote, session fork) and this flip was
        // skipped by `save_snapshot` and `drain_commands` while ephemeral:
        // persist and drain it now so the first send after promotion is never
        // stranded Pending.
        self.save_snapshot(&handle);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let host = self.clone();
            let handle = handle.clone();
            self.spawn_worker_on(&runtime, async move { host.drain_commands(&handle).await });
        }
        if let Some(edge) = &self.inner.config.edge {
            // Subscription BEFORE the dial: every local commit
            // lands in the client when connected, else in the pending buffer
            // the join drains — nothing composed during the dial is lost.
            self.install_chat2_local_feed(&handle);
            // First contact with the room: everything committed before the
            // subscription above must reach the room as the join's first
            // batch (peers import rows only after their causal deps land).
            match handle
                .doc
                .doc()
                .export(loro::ExportMode::updates(&loro::VersionVector::default()))
            {
                Ok(bytes) if !bytes.is_empty() => {
                    lock(&handle.chat2_pending_local).push(bytes);
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(chat = %chat_id, error = %err,
                        "promotion chat2 first-contact export failed");
                }
            }
            self.spawn_chat2_join(edge.clone(), &handle, 0);
        }
        Ok(())
    }

    /// Probe every open chat's room (window-focus liveness sweep). Each
    /// room ignores the hint unless it has been broadcast-quiet ≥30s.
    pub fn probe_open_chats(&self) {
        let handles: Vec<Arc<ChatDocHandle>> =
            lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            // chat2 rooms verify liveness on user signals — a
            // deaf-but-ponging DO otherwise freezes a watched transcript
            // for the whole background probe quiet window.
            if let Some(chat2) = lock(&handle.chat2).as_ref() {
                chat2.probe();
            }
        }
    }

    /// Per-open-chat room introspection for SyncStatus / `cypher sync`.
    /// `None` room = still dialing (join retry loop) or edge-less.
    pub fn sync_statuses(&self) -> Vec<(String, Option<cypher_sync::ChatStatsSnapshot>)> {
        let handles: Vec<Arc<ChatDocHandle>> =
            lock(&self.inner.handles).values().cloned().collect();
        let mut rows: Vec<(String, Option<cypher_sync::ChatStatsSnapshot>)> = handles
            .iter()
            .map(|h| {
                (
                    h.chat_id.clone(),
                    lock(&h.chat2).as_ref().map(|client| client.stats()),
                )
            })
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    }

    /// Drop a chat's doc unconditionally and delete its local snapshot — the
    /// chat is gone (DeleteChat / DeleteSpace cascade). Watchers see the
    /// stream end; a racing writer keeps its orphaned doc until the run ends.
    pub fn purge_chat(&self, chat_id: &str) {
        let removed = lock(&self.inner.handles).remove(chat_id);
        // Its room slot goes back now, even while a racing writer still
        // holds the handle.
        if let Some(handle) = &removed {
            lock(&handle.room_slot).take();
            // The chat is gone; its client must not hold the outbox for a
            // racing writer's orphaned doc.
            lock(&handle.chat2_feed_tx).take();
            lock(&handle.chat2).take();
        }
        drop(removed);
        if let Err(err) = self.inner.store.delete_snapshot(chat_id) {
            tracing::warn!(chat = %chat_id, error = %err, "snapshot delete failed");
        }
    }

    /// Host-side seal of one upload against a chat (the UploadCommit handler):
    /// write the durable final path into the doc's `sealedAttachments` map.
    /// The doc commit re-triggers the chat's drain, releasing any Run whose
    /// `pending_attachments` names this upload id — the queue-first ordering's
    /// release valve. Best-effort: a chat this device doesn't host isn't open
    /// here (the uploader targeted the host, so this only happens when a chat
    /// moved hosts mid-upload); the id simply stays unsealed and the Run's
    /// grace window resolves it.
    pub fn seal_attachment(&self, chat_id: &str, upload_id: &str, path: &str, file_name: &str) {
        if !self.is_host(chat_id) {
            tracing::warn!(
                chat = %chat_id,
                upload_id,
                "attachment seal skipped: chat not hosted here"
            );
            return;
        }
        let handle = match self.open(chat_id) {
            Ok(handle) => handle,
            Err(err) => {
                tracing::warn!(chat = %chat_id, upload_id, error = %err, "seal: open failed");
                return;
            }
        };
        if let Err(err) = handle.doc.seal_attachment(upload_id, path, file_name) {
            tracing::warn!(chat = %chat_id, upload_id, error = %err, "seal write failed");
        } else {
            // A newly-created top-level Loro map is not guaranteed to wake
            // every root subscription on older runtimes. Explicitly kick the
            // host drain as well as relying on the doc change notification so
            // a queued Run cannot remain parked after its final upload seals.
            let host = self.clone();
            tokio::spawn(async move {
                host.drain_commands(&handle).await;
            });
        }
    }

    /// §2.2 writer discipline: we host a chat iff its workspace row's `deviceId` is
    /// ours; a chat with no row is claimable (claim-on-first-command). Without a
    /// wired workspace host (bare-DocHost tests) every open chat is ours — M2's
    /// behavior, now the degenerate case.
    ///
    /// Under "Only paired devices" a trusted host record decides instead of
    /// the row (`launch`): a device that edits rows can't move a chat.
    fn is_host(&self, chat_id: &str) -> bool {
        let trusted = self.trusted_host(chat_id);
        self.host_decision(chat_id, trusted)
    }

    /// [`Self::is_host`] for a doc the caller already holds: the trusted
    /// host record is read from `handle`, never through `open()`, so this
    /// takes no lock of this host (see [`Self::trusted_launch_of`]).
    fn is_host_of(&self, handle: &ChatDocHandle) -> bool {
        let trusted = self
            .trusted_launch_of(handle)
            .and_then(|launch| launch.host)
            .map(|(host, _)| host);
        self.host_decision(&handle.chat_id, trusted)
    }

    fn host_decision(&self, chat_id: &str, trusted_host: Option<String>) -> bool {
        if let Some(host) = trusted_host {
            return host == self.inner.config.device_id;
        }
        self.workspace().is_none_or(|ws| ws.is_host(chat_id))
    }

    /// Force the accumulated durable batch at a business boundary. Releases
    /// both the 2s coalescing gate and any W3-4 deferred streaming batches.
    pub(crate) fn flush_chat_sync(&self, chat: &str) {
        let handle = lock(&self.inner.handles).get(chat).cloned();
        if let Some(handle) = handle {
            handle.flush_chat2_sync();
        }
    }

    /// Test seam: install a local-update feed and a scripted `ChatClient` on an
    /// already-open handle without dialing a real Edge URL.
    #[cfg(test)]
    pub(crate) fn attach_chat2_client_for_tests(
        &self,
        handle: &Arc<ChatDocHandle>,
        client: cypher_sync::ChatClient,
    ) {
        if lock(&handle.chat2_local_sub).is_none() {
            self.install_chat2_local_feed(handle);
        }
        let mut slot = lock(&handle.chat2);
        let pending: Vec<Vec<u8>> = std::mem::take(&mut *lock(&handle.chat2_pending_local));
        for update in pending {
            client.enqueue_update(update);
        }
        *slot = Some(client);
    }

    /// Chat-config harness when the workspace row carries one, else the default.
    pub(crate) fn harness_for(&self, chat_id: &str) -> HarnessId {
        self.workspace()
            .and_then(|ws| ws.launch_config(chat_id))
            .map(|config| config.harness)
            .unwrap_or(self.inner.config.default_harness)
    }

    /// The harness a request dispatches on: the request's own pick when it
    /// carries one (rides the command plane, immune to registry-row races),
    /// else [`Self::harness_for`].
    pub(crate) fn harness_for_request(
        &self,
        chat_id: &str,
        request: &cypher_proto::RunRequest,
    ) -> HarnessId {
        request.harness.unwrap_or_else(|| self.harness_for(chat_id))
    }

    /// The harness a run dispatches on, after the native-Claude routing
    /// ([`crate::registry::route_claude_native`]): a marked chat runs on
    /// `claude-code` with its CC model id; a chat's first run of a
    /// `claude-bridge/*` pick becomes such a chat, and this stamps the marker
    /// and the row's config (`claude-code`, the CC model). Every dispatch of
    /// a chat goes through here (§15.14).
    pub(crate) fn route_run(
        &self,
        sessions: &SessionsEngine,
        chat_id: &str,
        request: &mut cypher_proto::RunRequest,
    ) -> HarnessId {
        use crate::session::native::RuntimeSwitch;
        // A new client's deliberate runtime switch (docs/design/
        // antigravity.md §Q1); never recorded in a chat's options.
        let switch_requested = request.take_switch_runtime();
        let mut harness = self.harness_for_request(chat_id, request);
        let Some(ws) = self.workspace() else {
            return harness;
        };
        let mut chat = ws.chat(chat_id).ok().flatten();
        // A send that changes runtime class hands the chat off (§8). A child
        // chat stays where it runs, except a Claude-subscription one with
        // history on Pi: no runtime but Claude's can run it since phase 4b.
        if let Some(row) = chat.as_ref()
            && let Some(switch) = crate::session::native::runtime_switch(
                row.is_claude_native(),
                crate::session::native::chat_runtime(row),
                row.harness_session_id.is_none(),
                harness,
                request.model.as_deref().unwrap_or(""),
                switch_requested,
            )
            && (!row.is_child() || switch == RuntimeSwitch::ToClaude)
        {
            // §Q8: a peer's question never runs on agy and never makes the row
            // an Antigravity chat. When a peer thread with history receives an
            // Antigravity pick, never hand off to agy: if it was on Claude Code
            // and Pi is available, hand off to Pi's default model instead; else
            // skip the ToAgy handoff and let the peer guard below route/refuse.
            let peer_route = (switch == RuntimeSwitch::ToAgy).then(|| {
                crate::session::native::route_peer_run(
                    row.bot.as_ref().map(|bot| bot.origin),
                    HarnessId::Antigravity,
                    sessions.pi_available(),
                )
            });
            match peer_route {
                Some(crate::session::native::PeerRoute::Pi) if row.is_claude_native() => {
                    tracing::info!(
                        chat = %chat_id,
                        "a peer question to an Antigravity workspace hands off from Claude to Pi"
                    );
                    request.model = None;
                    harness = self.switch_runtime(sessions, row, RuntimeSwitch::ToPi, request);
                    chat = ws.chat(chat_id).ok().flatten();
                }
                Some(
                    crate::session::native::PeerRoute::Pi
                    | crate::session::native::PeerRoute::Refuse,
                ) => {}
                None | Some(crate::session::native::PeerRoute::Keep) => {
                    harness = self.switch_runtime(sessions, row, switch, request);
                    chat = ws.chat(chat_id).ok().flatten();
                }
            }
        }
        // The chat runs on agy: a send that picked agy (a first run, or the
        // hand-off above), or a chat whose conversation lives there and
        // that this send did not move (§Q1).
        if let Some(row) = chat.as_ref()
            && (harness == HarnessId::Antigravity
                || crate::session::native::chat_runtime(row) == Some(HarnessId::Antigravity))
        {
            let picked = request.harness == Some(HarnessId::Antigravity);
            // §Q8: a peer's question never runs on agy, and never makes the
            // row an Antigravity chat.
            let origin = row.bot.as_ref().map(|bot| bot.origin);
            match crate::session::native::route_peer_run(
                origin,
                HarnessId::Antigravity,
                sessions.pi_available(),
            ) {
                crate::session::native::PeerRoute::Pi => {
                    tracing::info!(chat = %chat_id, "a peer question to an Antigravity workspace runs on Pi");
                    request.harness = Some(HarnessId::Pi);
                    request.model = None;
                    request.resume = None;
                    return HarnessId::Pi;
                }
                crate::session::native::PeerRoute::Refuse => {
                    request.harness = Some(HarnessId::Antigravity);
                    return HarnessId::Antigravity;
                }
                crate::session::native::PeerRoute::Keep => {}
            }
            // The row says where the chat runs: the marker, and a config
            // naming agy. A config a client rewrote without asking to move
            // (no `switchRuntime`) is put back, so every client reads the
            // runtime the chat is really on.
            let agy_config = row
                .config
                .as_ref()
                .filter(|config| config.harness == HarnessId::Antigravity)
                .cloned();
            if agy_config.is_none() {
                let base = row.config.as_ref();
                let config = cypher_proto::ChatConfig {
                    harness: HarnessId::Antigravity,
                    // A send that picked agy names its model; else agy's
                    // default (the rewritten config named another runtime's).
                    model: picked
                        .then(|| cypher_harness::agy::agy_model(request.model.as_deref()))
                        .flatten(),
                    reasoning: if picked {
                        request.reasoning
                    } else {
                        base.and_then(|config| config.reasoning)
                            .or(request.reasoning)
                    },
                    model_options: if picked {
                        request.model_options.clone()
                    } else {
                        Default::default()
                    },
                    sandbox: base.map_or(request.sandbox, |config| config.sandbox),
                    computer_use: base.and_then(|config| config.computer_use.clone()),
                };
                if let Err(err) = ws.set_chat_config(chat_id, &config) {
                    tracing::warn!(chat = %chat_id, error = %err, "Antigravity config failed");
                }
            }
            if row.runtime.as_deref() != Some(crate::session::native::RUNTIME_AGY)
                && let Err(err) = ws.set_chat_runtime(chat_id, crate::session::native::RUNTIME_AGY)
            {
                tracing::warn!(chat = %chat_id, error = %err, "Antigravity marker failed");
            }
            let config = ws
                .chat(chat_id)
                .ok()
                .flatten()
                .and_then(|row| row.config)
                .filter(|config| config.harness == HarnessId::Antigravity);
            // An Antigravity chat runs with its own config unless this send
            // picked agy: a shipped client's send carries its picker's
            // default (Pi), never this chat's model (§Q1).
            if !picked && let Some(config) = config.as_ref() {
                request.model = config.model.clone();
                request.reasoning = config.reasoning.or(request.reasoning);
            }
            request.harness = Some(HarnessId::Antigravity);
            return HarnessId::Antigravity;
        }
        let native = chat
            .as_ref()
            .is_some_and(cypher_proto::Chat::is_claude_native);
        let fresh = chat
            .as_ref()
            .is_none_or(|chat| chat.harness_session_id.is_none());
        let chat_model = chat
            .as_ref()
            .and_then(|chat| chat.config.as_ref())
            .and_then(|config| config.model.clone());
        let (harness, stamp) = crate::registry::route_claude_native(
            native,
            chat_model.as_deref(),
            fresh,
            harness,
            request,
        );
        if stamp {
            if let Err(err) = ws.set_chat_runtime(chat_id, cypher_proto::CLAUDE_SDK_RUNTIME) {
                tracing::warn!(chat = %chat_id, error = %err, "native Claude marker failed");
            }
            let config = cypher_proto::ChatConfig {
                harness,
                model: request.model.clone(),
                ..chat
                    .and_then(|chat| chat.config)
                    .unwrap_or(cypher_proto::ChatConfig {
                        harness,
                        model: None,
                        reasoning: request.reasoning,
                        model_options: request.model_options.clone(),
                        sandbox: request.sandbox,
                        computer_use: None,
                    })
            };
            if let Err(err) = ws.set_chat_config(chat_id, &config) {
                tracing::warn!(chat = %chat_id, error = %err, "native Claude config failed");
            }
            tracing::info!(chat = %chat_id, model = ?request.model, "chat runs on the native Claude runtime");
        }
        harness
    }

    /// Hand a chat off to the other runtime class (§8, D7): keep the session
    /// it leaves under its runtime, resume the target's earlier session when
    /// the doc still starts with what that session saw (else start fresh),
    /// and leave a pending handoff of the doc entries the target has not
    /// seen. Rewrites the row (marker, config, session) and the request.
    fn switch_runtime(
        &self,
        sessions: &SessionsEngine,
        chat: &cypher_proto::Chat,
        switch: crate::session::native::RuntimeSwitch,
        request: &mut cypher_proto::RunRequest,
    ) -> HarnessId {
        use crate::session::native::{PendingHandoff, RuntimeSession, RuntimeSwitch};
        let chat_id = chat.id.as_str();
        let (to, target) = switch.target();
        // The runtime the chat leaves; a legacy chat's old CLI session is not
        // one either runtime resumes, so it is not kept.
        // Read from the marker, never the client-editable config.
        let from = crate::session::native::chat_runtime_key(chat);
        let entries = self
            .open(chat_id)
            .ok()
            .and_then(|handle| handle.doc().read_entries().ok())
            .map(cypher_doc::join_continuation_entries)
            .unwrap_or_default();
        let now = entries.len();
        let last_id = entries.last().map(|e| e.id.clone());
        let model = match switch {
            RuntimeSwitch::ToClaude => crate::registry::native_claude_model(
                request.model.as_deref(),
                chat.config.as_ref().and_then(|c| c.model.as_deref()),
            ),
            // A chat moves to Pi on a Pi model it picked.
            RuntimeSwitch::ToPi => request.model.clone(),
            RuntimeSwitch::ToAgy => cypher_harness::agy::agy_model(request.model.as_deref()),
        };
        let mut resume: Option<RuntimeSession> = None;
        if let Some(store) = sessions.native_store() {
            let current = chat
                .harness_session_id
                .clone()
                .filter(|id| !id.is_empty())
                .map(|id| RuntimeSession {
                    session_id: id,
                    cwd: chat.harness_session_cwd.clone().unwrap_or_default(),
                    doc_entries: now,
                    last_entry_id: last_id.clone(),
                });
            resume = store.update(chat_id, |state| {
                if let (Some(from), Some(current)) = (from, current) {
                    state.sessions.insert(from.to_owned(), current);
                }
                state.pending_fork = None;
                // Resume the target's earlier session only when the doc still
                // starts with what it saw (no edit or rewind since).
                let earlier = state.sessions.get(to).cloned().filter(|earlier| {
                    earlier.doc_entries <= now
                        && (earlier.doc_entries == 0
                            || entries.get(earlier.doc_entries - 1).map(|e| &e.id)
                                == earlier.last_entry_id.as_ref())
                        && store.session_alive(to, earlier)
                });
                let since = earlier.as_ref().map_or(0, |earlier| earlier.doc_entries);
                state.pending_handoff = (since < now).then(|| PendingHandoff {
                    to: to.to_owned(),
                    from: from.map(str::to_owned),
                    since,
                });
                earlier
            });
        }
        match &resume {
            Some(earlier) => {
                sessions.rebind_harness_session(chat_id, Some(&earlier.session_id), &earlier.cwd)
            }
            None => sessions.rebind_harness_session(
                chat_id,
                None,
                chat.harness_session_cwd.as_deref().unwrap_or_default(),
            ),
        }
        if let Some(ws) = self.workspace() {
            let marker = to;
            if let Err(err) = ws.set_chat_runtime(chat_id, marker) {
                tracing::warn!(chat = %chat_id, error = %err, "runtime marker write failed");
            }
            let config = cypher_proto::ChatConfig {
                harness: target,
                model: model.clone(),
                ..chat.config.clone().unwrap_or(cypher_proto::ChatConfig {
                    harness: target,
                    model: None,
                    reasoning: request.reasoning,
                    model_options: request.model_options.clone(),
                    sandbox: request.sandbox,
                    computer_use: None,
                })
            };
            if let Err(err) = ws.set_chat_config(chat_id, &config) {
                tracing::warn!(chat = %chat_id, error = %err, "handoff config write failed");
            }
        }
        request.harness = Some(target);
        request.model = model;
        request.resume = None;
        tracing::info!(chat = %chat_id, to, resumed = resume.is_some(), "chat changes runtime");
        target
    }

    fn save_snapshot(&self, handle: &ChatDocHandle) {
        // Temporary Side Chats never persist until promotion (host-memory
        // only by contract — dispose leaves no durable remnants).
        if handle.ephemeral.load(Ordering::Acquire) {
            return;
        }
        match handle.persister.save(handle.doc.doc()) {
            Ok(stored) => handle.snapshot_bytes.store(stored, Ordering::Relaxed),
            Err(err) => {
                tracing::warn!(chat = %handle.chat_id, error = %err, "snapshot save failed");
            }
        }
    }

    /// Persist every open doc now (shutdown path; bypasses the debounce).
    /// Temporary Side Chat docs are skipped — the side-chat manager disposes
    /// them at shutdown, and `save_snapshot` guards ephemeral handles anyway.
    pub fn flush_all(&self) {
        let handles: Vec<_> = lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            handle.flush_chat2_sync();
            self.save_snapshot(&handle);
        }
    }

    /// Close all account-scoped room memberships before graceful engine
    /// draining. Auth-aware join supervisors will not install a late client.
    pub fn disconnect_edge(&self) {
        let handles: Vec<_> = lock(&self.inner.handles).values().cloned().collect();
        for handle in handles {
            lock(&handle.chat2_feed_tx).take();
            lock(&handle.chat2).take();
            lock(&handle.chat2_local_sub).take();
        }
    }
}

/// The attachment-refs trailer the host appends to a Run's visible prompt
/// (and its effective annotated prompt) from SEALED final paths at execute
/// time — the shared [`cypher_proto::attachment_refs`] transport, so it is
/// byte-identical to the composer's `with_attachments`. Pending refs never
/// reach this point: the composer queues the Run without a trailer, and only
/// sealed paths enter the prompt here. Pure.
pub fn attachment_refs_trailer(text: &str, paths: &[String]) -> String {
    cypher_proto::attachment_refs::with_refs(text, paths)
}

/// The resumed-turn prompt for answers to a question whose run died: each
/// answer paired with its question text so the reattached conversation reads
/// naturally. Pure.
pub fn respond_input_prompt(
    questions: &[UserInputQuestion],
    answers: &[UserInputAnswer],
) -> String {
    let mut lines = vec!["Answering your earlier question:".to_string()];
    for answer in answers {
        let picked = answer.labels.join(", ");
        let question = questions
            .iter()
            .find(|q| q.id == answer.question_id)
            .map(|q| q.question.trim())
            .filter(|q| !q.is_empty());
        match question {
            Some(question) => lines.push(format!("{question} — {picked}")),
            None => lines.push(picked),
        }
    }
    lines.join("\n")
}

/// Percent-encode one URL path segment of a sidecar part id. PART_RE's
/// alphabet includes `#` and `:` — legal in R2 keys and doc refs, but a raw
/// `#` in a URL is a fragment delimiter (the request would silently hit the
/// truncated key, colliding parts). The Worker decodes before validating.
fn encode_part_segment(part_id: &str) -> String {
    let mut out = String::with_capacity(part_id.len());
    for byte in part_id.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod part_segment_tests {
    use super::{EdgeConfig, encode_part_segment};

    #[test]
    fn hash_and_colon_are_escaped_unreserved_pass_through() {
        assert_eq!(encode_part_segment("m1#c1"), "m1%23c1");
        assert_eq!(encode_part_segment("tool:call_9"), "tool%3Acall_9");
        assert_eq!(encode_part_segment("plain-id_0.diff~"), "plain-id_0.diff~");
    }

    #[tokio::test]
    async fn edge_config_normalizes_http_and_ws_origins_cleanly() {
        let cases = [
            (
                "http://127.0.0.1:27693",
                "http://127.0.0.1:27693",
                "ws://127.0.0.1:27693",
            ),
            (
                "http://127.0.0.1:27693/",
                "http://127.0.0.1:27693",
                "ws://127.0.0.1:27693",
            ),
            (
                "ws://127.0.0.1:27693",
                "http://127.0.0.1:27693",
                "ws://127.0.0.1:27693",
            ),
            (
                "WS://127.0.0.1:27693/",
                "http://127.0.0.1:27693",
                "ws://127.0.0.1:27693",
            ),
            (
                "https://edge.example/",
                "https://edge.example",
                "wss://edge.example",
            ),
            (
                "wss://edge.example/",
                "https://edge.example",
                "wss://edge.example",
            ),
            (
                "WSS://edge.example",
                "https://edge.example",
                "wss://edge.example",
            ),
            (
                "ws://http-edge.local:8787/",
                "http://http-edge.local:8787",
                "ws://http-edge.local:8787",
            ),
        ];
        for (input, expected_http, expected_ws) in cases {
            let cfg = EdgeConfig::with_static_token(input, "alice@org").with_device("dev-1");
            assert_eq!(cfg.url, expected_http, "http base for {input}");
            let dialed = cfg.room_url("/registry/org/ws").url().await.unwrap();
            assert_eq!(
                dialed,
                format!("{expected_ws}/registry/org/ws?token=alice@org&device=dev-1"),
                "ws dial url for {input}"
            );
        }

        // Direct struct literal with a ws:// scheme and "http" in the host
        // must never rewrite the hostname substring.
        let direct = EdgeConfig {
            preview: None,
            url: "ws://http-edge.local:8787/".into(),
            token: std::sync::Arc::new(cypher_rpc::StaticToken("tok".into())),
            device_id: String::new(),
            viewport_activity: Default::default(),
        };
        assert_eq!(
            direct.room_url("/registry/org/ws").url().await.unwrap(),
            "ws://http-edge.local:8787/registry/org/ws?token=tok"
        );
    }
}

/// Per-chat background task: reacts to doc changes (local commits and remote imports)
/// by re-publishing the transcript watch, draining commands, and debouncing snapshots.
/// Holds only a weak handle so a dropped host tears the task down.
async fn chat_task(host: DocHost, weak: Weak<ChatDocHandle>, mut changed_rx: watch::Receiver<u64>) {
    // Initial pass: the snapshot may already carry pending commands. The
    // mirror stays lazy — it materializes on the first watch attach.
    {
        let Some(handle) = weak.upgrade() else { return };
        host.drain_commands(&handle).await;
    }
    let mut save_deadline: Option<tokio::time::Instant> = None;
    loop {
        let sleep_until = save_deadline.unwrap_or_else(tokio::time::Instant::now);
        tokio::select! {
            changed = changed_rx.changed() => {
                if changed.is_err() {
                    break; // doc handle (and its change sender) is gone
                }
                let Some(handle) = weak.upgrade() else { break };
                handle.publish_messages_if_watched();
                handle.publish_commands_if_watched();
                host.drain_commands(&handle).await;
                if save_deadline.is_none() {
                    save_deadline = Some(
                        tokio::time::Instant::now()
                            + std::time::Duration::from_millis(SNAPSHOT_DEBOUNCE_MS),
                    );
                }
            }
            _ = tokio::time::sleep_until(sleep_until), if save_deadline.is_some() => {
                save_deadline = None;
                let Some(handle) = weak.upgrade() else { break };
                host.save_snapshot(&handle);
                // chat2 host duties ride the same quiesce tick (C3).
                host.chat2_maintenance(&handle).await;
                // Post-quiesce eviction pass: sizes just refreshed.
                host.evict_over_budget();
            }
        }
    }
}

#[cfg(test)]
mod loro_hook_tests {
    use super::*;

    struct SignedOut;

    #[async_trait::async_trait]
    impl cypher_rpc::TokenSource for SignedOut {
        async fn token(&self) -> Option<String> {
            None
        }
    }

    fn edge_host(dir: &std::path::Path) -> DocHost {
        let store = Arc::new(DocsStore::open(dir).unwrap());
        DocHost::new(
            store,
            DocHostConfig {
                device_id: "dev".into(),
                default_harness: HarnessId::Pi,
                edge: Some(EdgeConfig {
                    preview: None,
                    url: "http://127.0.0.1:9".into(),
                    token: Arc::new(SignedOut),
                    device_id: "dev".into(),
                    viewport_activity: Default::default(),
                }),
            },
        )
    }

    /// The headless hang, reduced: a thread that holds the chat2 client
    /// lock must never stall a commit on the same doc. The Loro local-update
    /// hook only forwards to the feed channel; the client/pending routing
    /// happens on the pump task afterwards, under the lock but outside Loro.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn local_commit_never_waits_on_the_chat2_client_lock() {
        let dir = tempfile::tempdir().unwrap();
        let host = edge_host(dir.path());
        let handle = host.open("chat-a").unwrap();
        let parked_before = lock(&handle.chat2_pending_local).len();

        // Park the client lock on a plain thread for the whole commit.
        let (locked_tx, locked_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = handle.clone();
        let parker = std::thread::spawn(move || {
            let _guard = lock(&holder.chat2);
            locked_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });
        locked_rx.recv().unwrap();

        let doc = handle.doc_arc();
        let commit = tokio::task::spawn_blocking(move || {
            doc.doc().get_map("meta").insert("probe", "v").unwrap();
            doc.doc().commit();
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), commit)
            .await
            .expect("a local commit must not wait on the chat2 client lock")
            .unwrap();

        release_tx.send(()).unwrap();
        parker.join().unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while lock(&handle.chat2_pending_local).len() <= parked_before {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the feed pump never routed the commit into the pending buffer"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        drop(handle);
        host.shutdown_workers().await;
    }
}
