//! Memory (docs/design/memory.md): what agents learn and keep between
//! sessions, as small trees of markdown files.
//!
//! Each store is one Loro doc opened through the [`DocHost`] like a chat, so
//! it persists offline and syncs through its own chat2 room; its files live
//! in root containers of their own ([`doc`]). The registry holds a small
//! [`MemoryStore`] row per store. This service resolves which stores a chat
//! sees ([`access`]), answers the `memory`, `search_history` and
//! `read_history` tools ([`tool`]), builds each run's memory section of the
//! prompt ([`prompt`]), marks writes from runs that read untrusted content
//! and refuses them after another workspace's answer ([`taint`]), applies
//! the app's edits, and runs consolidation passes ([`passes`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use sha2::{Digest, Sha256};

use cypher_proto::{
    self as p, KIND_MEMORY_STORES, MEMORY_INDEX, MEMORY_PREVIEW_MAX, MemoryAction, MemoryAuthor,
    MemoryChange, MemoryEdit, MemoryFile, MemoryPending, MemoryScope, MemoryStore, MemoryView,
};

use crate::EngineError;
use crate::bots::Bots;
use crate::host::doc_host::{ChatDocHandle, DocHost};
use crate::host::workspace_host::{Fields, WorkspaceHost};
use crate::pi::runtime::PiRuntimePaths;
use crate::util::{lock, new_id};

mod access;
mod archive;
mod doc;
pub(crate) mod passes;
mod prompt;
mod taint;
#[cfg(test)]
mod tests;
mod tool;

use access::{Reader, Root};
use doc::StoreDoc;

/// How long a write waits for a store this device opens for the first time
/// to catch up with its room, so it never writes over a copy it hasn't got.
const FIRST_OPEN_CATCH_UP: Duration = Duration::from_secs(5);

/// The row fields any engine that changes a store's doc rewrites.
const COUNT_FIELDS: [&str; 8] = [
    "id",
    "scope",
    "files",
    "bytes",
    "pending",
    "held",
    "preview",
    "updatedAt",
];

/// This engine's memory service.
#[derive(Clone)]
pub struct Memory {
    inner: Arc<Inner>,
}

/// Weak handle to [`Memory`] stored on [`Bots`] so topic digests and Turn 1
/// recall can read visible memory stores without forming an `Arc` cycle.
#[derive(Clone)]
pub(crate) struct WeakMemory(std::sync::Weak<Inner>);

impl WeakMemory {
    pub(crate) fn upgrade(&self) -> Option<Memory> {
        self.0.upgrade().map(|inner| Memory { inner })
    }
}

/// Snapshot of one visible store's `/MEMORY.md` for cross-topic incremental sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MemoryIndexState {
    /// Virtual path, e.g. `"/workspace/MEMORY.md"`.
    pub display_path: String,
    /// Content fingerprint (SHA-256 hex), empty when absent or blank.
    pub fingerprint: String,
    /// Latest non-undone change summary on `/MEMORY.md`, if recorded.
    pub change_summary: Option<String>,
}

/// One non-`MEMORY.md` file in a store visible to a workspace topic, used by
/// Turn 1 local relevance recall.
#[derive(Debug, Clone)]
pub(crate) struct MemorySubfile {
    /// Full virtual path, e.g. `"/workspace/testing.md"`.
    pub display_path: String,
    /// File text.
    pub text: String,
    /// Epoch ms when last updated.
    pub updated_at: i64,
}

struct Inner {
    workspace: WorkspaceHost,
    doc_host: DocHost,
    bots: Bots,
    /// Identifies the user in user-level store ids (a hash of org and user).
    user_key: String,
    /// `<store>/memory`: the empty folders consolidation passes run in.
    root: PathBuf,
    /// One writer per store at a time on this engine.
    store_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Per-workspace (`bot_id`) write mutex serializing `/workspace` memory
    /// writes across concurrent open Topics. Always acquired before
    /// `store_locks`.
    workspace_write_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pi_runtime: Mutex<Option<PiRuntimePaths>>,
    passes: passes::PassState,
    /// Runs that read untrusted content, and passes' token use.
    taint: taint::Taint,
    /// Hold such runs' writes for review (tests only; see
    /// [`Memory::hold_untrusted_writes`]).
    hold_untrusted: AtomicBool,
    cancel: tokio_util::sync::CancellationToken,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

/// What a write did, for the tool's answer.
#[derive(Debug, PartialEq)]
enum Written {
    Applied(String),
    /// Kept for review instead ([`Memory::hold_untrusted_writes`]).
    Held(String),
}

/// What untrusted content the writing run had read.
enum Untrusted {
    /// A web page or search, an MCP tool, a fetching command: the write is
    /// saved and marked.
    Content(String),
    /// Another user's workspace answered: memory is read-only for the run.
    Peer(String),
}

/// A write in store terms: the file's new text (`None`: removed), and the
/// path it moved from.
#[derive(Debug, Clone, PartialEq)]
struct Planned {
    path: String,
    text: Option<String>,
    from: Option<String>,
}

impl Memory {
    pub fn new(workspace: WorkspaceHost, doc_host: DocHost, bots: Bots, root: PathBuf) -> Self {
        let user_key = user_key(workspace.org_id(), workspace.user_id());
        let memory = Self {
            inner: Arc::new(Inner {
                workspace,
                doc_host,
                bots,
                user_key,
                root,
                store_locks: Default::default(),
                workspace_write_locks: Default::default(),
                pi_runtime: Default::default(),
                passes: Default::default(),
                taint: Default::default(),
                hold_untrusted: AtomicBool::new(false),
                cancel: Default::default(),
                tasks: Default::default(),
            }),
        };
        memory.inner.bots.attach_memory(memory.downgrade());
        memory
    }

    pub(crate) fn downgrade(&self) -> WeakMemory {
        WeakMemory(Arc::downgrade(&self.inner))
    }

    /// Snapshot every visible non-archive store's `/MEMORY.md` for a workspace
    /// owner topic (used by digest open-time capture and per-turn incremental
    /// change detection).
    pub(crate) fn workspace_index_states(&self, bot: &cypher_proto::Bot) -> Vec<MemoryIndexState> {
        self.workspace_roots(bot)
            .into_iter()
            .map(|root| {
                let display_path = format!("{}{}", root.path, MEMORY_INDEX);
                let store_id = self.store_id(&root.scope);
                let (fingerprint, change_summary) = match self.open(&store_id).ok().flatten() {
                    Some(handle) => {
                        let store = StoreDoc::new(handle.doc().doc());
                        let text = store.file(MEMORY_INDEX).map(|f| f.text).unwrap_or_default();
                        let fingerprint = if text.trim().is_empty() {
                            String::new()
                        } else {
                            text_fingerprint(&text)
                        };
                        let summary = store
                            .changes()
                            .into_iter()
                            .find(|c| !c.undone && c.path == MEMORY_INDEX)
                            .map(|c| c.summary.trim().to_string())
                            .filter(|s| !s.is_empty());
                        (fingerprint, summary)
                    }
                    None => (String::new(), None),
                };
                MemoryIndexState {
                    display_path,
                    fingerprint,
                    change_summary,
                }
            })
            .collect()
    }

    /// Read all non-`MEMORY.md` files across non-archive stores visible to a
    /// workspace owner topic (used by Turn 1 high-threshold local recall).
    pub(crate) fn workspace_subfiles(&self, bot: &cypher_proto::Bot) -> Vec<MemorySubfile> {
        let mut out = Vec::new();
        for root in self.workspace_roots(bot) {
            let Ok(files) = self.read_files(&root) else {
                continue;
            };
            for file in files {
                if file.path == MEMORY_INDEX || file.text.trim().is_empty() {
                    continue;
                }
                out.push(MemorySubfile {
                    display_path: format!("{}{}", root.path, file.path),
                    text: file.text,
                    updated_at: file.updated_at,
                });
            }
        }
        out
    }

    /// The installed Pi Runtime, for subagent profiles' `memory:`.
    pub fn set_pi_runtime(&self, paths: Option<PiRuntimePaths>) {
        *lock(&self.inner.pi_runtime) = paths;
    }

    /// Start the pass host and move old notebooks in (needs a runtime).
    pub fn start(&self) {
        let memory = self.clone();
        let task = tokio::spawn(async move {
            memory.migrate_notebooks().await;
            memory.run_pass_host().await;
        });
        lock(&self.inner.tasks).push(task);
    }

    pub async fn shutdown(&self) {
        self.inner.cancel.cancel();
        let tasks: Vec<_> = lock(&self.inner.tasks).drain(..).collect();
        for task in tasks {
            task.abort();
            let _ = task.await;
        }
    }

    /// Every event of every run on this engine (the run task calls it):
    /// what the run read decides whether its memory writes are held.
    pub fn observe(&self, chat_id: &str, event: &cypher_proto::AgentEvent) {
        let Some(reason) = self.inner.taint.observe(chat_id, event) else {
            return;
        };
        // What a subagent read comes back in its answer: its parents' writes
        // wait too, until their own next run.
        if let Ok(Some(chat)) = self.inner.workspace.chat(chat_id) {
            for parent in self.ancestors(&chat) {
                self.inner
                    .taint
                    .mark(&parent, &format!("used a subagent that {reason}"));
            }
        }
    }

    pub(crate) fn store_id(&self, scope: &MemoryScope) -> String {
        scope.store_id(&self.inner.user_key)
    }

    fn row(&self, store_id: &str) -> Option<MemoryStore> {
        self.inner
            .workspace
            .record::<MemoryStore>(KIND_MEMORY_STORES, store_id)
    }

    /// The store's doc, to read. Opening a doc dials its sync room, and the
    /// Edge's orphan sweep knows a memory room is someone's only through the
    /// store's `memoryStores` row (`cypher_proto::rooms`,
    /// docs/design/cloud-delete.md §5.1). So a store without a row, which no
    /// one has written, has nothing to read and opens nothing: `None`.
    fn open(&self, store_id: &str) -> Result<Option<Arc<ChatDocHandle>>, EngineError> {
        self.open_owned(store_id, store_id)
    }

    /// [`Self::open`] for any doc the store's row owns (its own, its
    /// archive's).
    fn open_owned(
        &self,
        store_id: &str,
        doc_id: &str,
    ) -> Result<Option<Arc<ChatDocHandle>>, EngineError> {
        if self.row(store_id).is_none() {
            return Ok(None);
        }
        debug_assert!(
            cypher_proto::rooms::room_doc_ids(KIND_MEMORY_STORES, store_id)
                .iter()
                .any(|id| id == doc_id),
            "{doc_id} is not a doc of store {store_id}"
        );
        self.inner.doc_host.open(doc_id).map(Some)
    }

    /// A doc of `scope`'s store (its own or its archive's), to write: the
    /// row comes first, so the room the open dials is never one no row owns.
    /// Given a moment to catch up when this device has never held a copy,
    /// so the write that follows lands on top of it.
    async fn open_for_write(
        &self,
        scope: &MemoryScope,
        doc_id: &str,
    ) -> Result<Arc<ChatDocHandle>, EngineError> {
        let row = self.ensure_row(scope)?;
        let handle = self
            .open_owned(&row.id, doc_id)?
            .ok_or_else(|| EngineError::Other("the memory store has no row".into()))?;
        let blank = {
            let store = StoreDoc::new(handle.doc().doc());
            store.files_list().is_empty() && store.changes().is_empty()
        };
        if blank && self.inner.doc_host.syncs() {
            let deadline = tokio::time::Instant::now() + FIRST_OPEN_CATCH_UP;
            while !handle.connected() && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if handle.connected() {
                // The join imports the room's rows right after connecting.
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
        }
        Ok(handle)
    }

    /// docs/design/e2e-chats.md §9.5: a store an encrypted chat or
    /// workspace writes to becomes encrypted before the write lands, and a
    /// store made while the account's default is "encrypted" starts so.
    async fn encrypt_before_write(
        &self,
        scope: &MemoryScope,
        from_encrypted: bool,
    ) -> Result<(), EngineError> {
        let (Some(converter), Some(e2e)) =
            (self.inner.doc_host.converter(), self.inner.doc_host.e2e())
        else {
            return Ok(());
        };
        let store_id = self.store_id(scope);
        if self.inner.workspace.doc_encrypted(&store_id) {
            return Ok(());
        }
        let fresh = self.row(&store_id).is_none();
        if !(from_encrypted || (fresh && e2e.keyring.new_chats_encrypted())) {
            return Ok(());
        }
        if !e2e.keyring.holds_key() {
            return Err(EngineError::Other(
                "This device can't read encrypted chats. Unlock it in Settings → Encryption."
                    .into(),
            ));
        }
        self.ensure_row(scope)?;
        converter
            .encrypt_store_before_write(&store_id)
            .await
            .map_err(EngineError::Other)
    }

    fn store_lock(&self, store_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        lock(&self.inner.store_locks)
            .entry(store_id.to_string())
            .or_default()
            .clone()
    }

    /// Per-workspace (`bot_id`) write mutex for `/workspace` memory writes,
    /// serializing concurrent mutations across parallel open Topics. Always
    /// acquired strictly before [`Self::store_lock`].
    pub(super) fn workspace_write_lock(
        &self,
        scope: &MemoryScope,
    ) -> Option<Arc<tokio::sync::Mutex<()>>> {
        match scope {
            MemoryScope::Workspace { bot_id } => Some(
                lock(&self.inner.workspace_write_locks)
                    .entry(bot_id.clone())
                    .or_default()
                    .clone(),
            ),
            _ => None,
        }
    }

    /// Rewrite the row's counts from the doc, creating the row if needed.
    fn sync_row(&self, scope: &MemoryScope, store_id: &str, store: &StoreDoc) {
        let files = store.files_list();
        let pending = store.pending();
        let now = p::now_ms();
        let existing = self.row(store_id);
        let fresh = existing.is_none();
        let mut row = existing.unwrap_or_else(|| {
            MemoryStore::new(
                store_id.to_string(),
                scope.clone(),
                self.inner.workspace.device_id().to_string(),
                now,
            )
        });
        row.files = files.len() as u32;
        row.bytes = files.iter().map(|f| f.text.len() as u64).sum();
        row.pending = pending.len() as u32;
        row.held = pending
            .iter()
            .filter_map(|p| {
                Some(p::HeldWrite {
                    id: p.id.clone(),
                    chat_id: p.author.chat_id()?.to_string(),
                    tool_call_id: p.tool_call_id.clone(),
                    path: p.path.clone(),
                    preview: p.preview.clone(),
                    reason: p.reason.clone(),
                    at: p.at,
                })
            })
            .collect();
        row.preview = files
            .iter()
            .find(|f| f.path == MEMORY_INDEX)
            .map(|f| p::clip(&f.text, MEMORY_PREVIEW_MAX))
            .unwrap_or_default();
        row.updated_at = now;
        row.clamp();
        let fields = if fresh {
            Fields::All
        } else {
            Fields::Only(&COUNT_FIELDS)
        };
        if let Err(err) =
            self.inner
                .workspace
                .put_record(KIND_MEMORY_STORES, store_id, &row, fields)
        {
            tracing::warn!(store = %store_id, error = %err, "memory row write failed");
        }
    }

    /// Write one row's owner-set or host-set fields (no counts).
    fn put_row_fields(&self, row: &MemoryStore, fields: &[&str]) -> Result<(), EngineError> {
        let mut row = row.clone();
        row.clamp();
        self.inner
            .workspace
            .put_record(KIND_MEMORY_STORES, &row.id, &row, Fields::Only(fields))
    }

    /// The row for `scope`, created (with its defaults) when missing.
    fn ensure_row(&self, scope: &MemoryScope) -> Result<MemoryStore, EngineError> {
        let id = self.store_id(scope);
        if let Some(row) = self.row(&id) {
            return Ok(row);
        }
        let row = MemoryStore::new(
            id.clone(),
            scope.clone(),
            self.inner.workspace.device_id().to_string(),
            p::now_ms(),
        );
        self.inner
            .workspace
            .put_record(KIND_MEMORY_STORES, &id, &row, Fields::All)?;
        Ok(row)
    }

    // ── writing ─────────────────────────────────────────────────────────

    /// Apply (or hold) one planned write to `root`'s store as `reader`,
    /// serializing `/workspace` writes per workspace across concurrent topics.
    async fn write(
        &self,
        reader: &Reader,
        root: &Root,
        command: &str,
        args: &serde_json::Value,
        plan: impl FnOnce(&StoreDoc) -> Result<Planned, EngineError>,
    ) -> Result<Written, EngineError> {
        let ws_lock = self.workspace_write_lock(&root.scope);
        let _ws_held = match ws_lock {
            Some(ref lock) => Some(lock.lock().await),
            None => None,
        };
        self.write_with_workspace_held(reader, root, command, args, plan)
            .await
    }

    /// [`Self::write`] when the caller already holds [`Self::workspace_write_lock`]
    /// (for multi-file operations like `delete_folder`).
    async fn write_with_workspace_held(
        &self,
        reader: &Reader,
        root: &Root,
        command: &str,
        args: &serde_json::Value,
        plan: impl FnOnce(&StoreDoc) -> Result<Planned, EngineError>,
    ) -> Result<Written, EngineError> {
        if !root.write {
            return Err(EngineError::Other(access::read_only_hint(reader, root)));
        }
        let store_id = self.store_id(&root.scope);
        let guard = self.store_lock(&store_id);
        let _held = guard.lock().await;
        let from_encrypted = self.inner.doc_host.chat_encrypted(&reader.chat.id)
            || reader
                .bot
                .as_ref()
                .is_some_and(|bot| self.inner.workspace.row_e2e("bots", &bot.id).is_some());
        self.encrypt_before_write(&root.scope, from_encrypted)
            .await?;
        let handle = self.open_for_write(&root.scope, &store_id).await?;
        let store = StoreDoc::new(handle.doc().doc());
        let written = self.write_in(reader, root, &store, command, args, plan)?;
        self.inner.doc_host.flush_chat_sync(&store_id);
        Ok(written)
    }

    /// [`Memory::write`] on a store the caller holds the lock of.
    fn write_in(
        &self,
        reader: &Reader,
        root: &Root,
        store: &StoreDoc,
        command: &str,
        args: &serde_json::Value,
        plan: impl FnOnce(&StoreDoc) -> Result<Planned, EngineError>,
    ) -> Result<Written, EngineError> {
        let store_id = self.store_id(&root.scope);
        let planned = plan(store)?;
        let fit = match check_limits(store, &planned, Room::of(&reader.author)) {
            Ok(fit) => fit,
            Err(refused) => {
                if refused.reclaim {
                    self.request_reclaim(&root.scope, &store_id);
                }
                return Err(refused.into());
            }
        };
        if let Some(text) = &planned.text {
            let (_, secrets) = crate::bots::scrub_secrets(text);
            if secrets > 0 {
                return Err(EngineError::Other(
                    "That looks like it holds a secret (a key, token or password). Memory never \
                     stores secrets: leave it out and write the rest."
                        .into(),
                ));
            }
        }
        let shown = format!("{}{}", root.path, planned.path);
        let untrusted = match self.untrusted(reader) {
            // Another user's workspace may have put words in this run:
            // its memory is read-only until the next one, the way an agent
            // handling outside input gets its stores read-only. Nobody is
            // asked; the workspace's nightly pass rereads the thread.
            Some(Untrusted::Peer(reason)) => {
                let later = if matches!(root.scope, MemoryScope::Workspace { .. }) {
                    " The workspace's nightly consolidation rereads this thread and keeps what \
                     matters."
                } else {
                    ""
                };
                return Err(EngineError::Other(format!(
                    "Not saved: this run {reason}, so memory is read-only until its next run. \
                     Don't retry or ask the user about it.{later}"
                )));
            }
            Some(Untrusted::Content(reason)) => Some(reason),
            None => None,
        };
        if let Some(reason) = untrusted
            .clone()
            .filter(|_| self.inner.hold_untrusted.load(Ordering::Relaxed))
        {
            // A rename keeps its source in store terms; the other commands
            // keep their arguments, so accepting one re-applies it to the
            // file as it is then.
            let args = match &planned.from {
                Some(from) => serde_json::json!({ "from": from }),
                None => args.clone(),
            };
            let pending = MemoryPending {
                id: new_id(),
                at: p::now_ms(),
                author: reader.author.clone(),
                path: planned.path.clone(),
                command: command.to_string(),
                args,
                reason: reason.clone(),
                preview: planned.text.clone(),
                tool_call_id: reader.tool_call_id.clone(),
            };
            store.hold(&pending)?;
            store.commit();
            self.sync_row(&root.scope, &store_id, store);
            self.note_activity(
                root,
                &format!("Memory write held for review: {shown}"),
                reader,
            );
            return Ok(Written::Held(format!(
                "Held for review: this run {reason}, so the user is asked in the chat whether to \
                 save it; until they do, it is not saved and stays out of later prompts. \
                 Nothing else to do."
            )));
        }
        // Saved like any other write (as Claude Code saves its memory):
        // the change keeps what the run had read, for the log and the next
        // consolidation pass, and Undo puts it back.
        let summary = apply(store, &planned, &reader.author, untrusted.as_deref())?;
        store.commit();
        self.sync_row(&root.scope, &store_id, store);
        self.note_activity(root, &format!("{summary}: {shown}"), reader);
        let mut answer = format!("{summary}: {shown}.");
        // Over the target: saved all the same, and tidied in the
        // background; the run is told in a quiet line.
        if let Fit::OverTarget { bytes, files } = fit {
            self.request_reclaim(&root.scope, &store_id);
            answer.push('\n');
            answer.push_str(&over_target_note(bytes, files));
        }
        Ok(Written::Applied(answer))
    }

    /// Ask the store's host for a reclaim pass, at once and whatever the
    /// consolidation setting (it is capacity housekeeping, not
    /// consolidation): unless one is asked for or running already, so a
    /// burst of writes over the target asks once.
    fn request_reclaim(&self, scope: &MemoryScope, store_id: &str) {
        let row = match self.row(store_id) {
            Some(row) => row,
            None => match self.ensure_row(scope) {
                Ok(row) => row,
                Err(err) => {
                    tracing::warn!(store = %store_id, error = %err, "memory reclaim not asked for");
                    return;
                }
            },
        };
        if row.reclaim_outstanding() {
            return;
        }
        let mut row = row;
        row.reclaim_requested_at = Some(p::now_ms());
        match self.put_row_fields(&row, &["reclaimRequestedAt"]) {
            Ok(()) => {
                tracing::info!(store = %store_id, bytes = row.bytes, files = row.files,
                    "memory over its target: reclaim asked for");
                self.wake_passes();
            }
            Err(err) => {
                tracing::warn!(store = %store_id, error = %err, "memory reclaim not asked for")
            }
        }
    }

    /// What untrusted content `reader`, or a parent it was spawned from,
    /// read this run (a child's own taint reaches its parents when it
    /// happens, [`Memory::observe`]). Another workspace's answer wins: it
    /// makes memory read-only, where other content only marks the write.
    fn untrusted(&self, reader: &Reader) -> Option<Untrusted> {
        let ancestors = self.ancestors(&reader.chat);
        let peer = |chat: &str| self.inner.bots.peer_taint(chat);
        if let Some(reason) = peer(&reader.chat.id) {
            return Some(Untrusted::Peer(format!(
                "received another workspace's answer ({reason})"
            )));
        }
        if let Some(reason) = ancestors.iter().find_map(|parent| peer(parent)) {
            return Some(Untrusted::Peer(format!(
                "was started by a thread that received another workspace's answer ({reason})"
            )));
        }
        if let Some(reason) = self.inner.taint.reason(&reader.chat.id) {
            return Some(Untrusted::Content(reason));
        }
        ancestors.into_iter().find_map(|parent| {
            self.inner
                .taint
                .reason(&parent)
                .map(|reason| Untrusted::Content(format!("was started by a session that {reason}")))
        })
    }

    /// Tests: start no pass by the clock. A requested pass still runs. An
    /// engine assembled during a store's consolidation hour otherwise starts
    /// passes over whatever chats a test has just made.
    #[doc(hidden)]
    pub fn hold_nightly_passes(&self, hold: bool) {
        self.inner
            .passes
            .nightly_held
            .store(hold, Ordering::Relaxed);
    }

    /// Tests: hold writes after untrusted content as earlier versions did,
    /// so the held writes they left behind can still be accepted.
    #[doc(hidden)]
    pub fn hold_untrusted_writes(&self, hold: bool) {
        self.inner.hold_untrusted.store(hold, Ordering::Relaxed);
    }

    /// Tests and development seeding: write `path` into `scope`'s store as
    /// the owner, as if made and last changed at `at` (ms) and never read;
    /// no log entry and no limits, so a store can be filled with old notes.
    #[doc(hidden)]
    pub async fn seed_file(
        &self,
        scope: &MemoryScope,
        path: &str,
        text: &str,
        at: i64,
    ) -> Result<(), EngineError> {
        let path = tool::normalize_file(path)?;
        let ws_lock = self.workspace_write_lock(scope);
        let _ws_held = match ws_lock {
            Some(ref lock) => Some(lock.lock().await),
            None => None,
        };
        let store_id = self.store_id(scope);
        let guard = self.store_lock(&store_id);
        let _held = guard.lock().await;
        let handle = self.open_for_write(scope, &store_id).await?;
        let store = StoreDoc::new(handle.doc().doc());
        store.put_file(
            &MemoryFile {
                path,
                text: text.to_string(),
                author: MemoryAuthor::Owner,
                created_at: at,
                updated_at: at,
                last_read_at: None,
                archived_at: None,
            },
            None,
        )?;
        store.commit();
        self.sync_row(scope, &store_id, &store);
        self.inner.doc_host.flush_chat_sync(&store_id);
        Ok(())
    }

    /// The chats `chat` was spawned from, nearest first.
    fn ancestors(&self, chat: &cypher_proto::Chat) -> Vec<String> {
        let mut out = Vec::new();
        let mut next = chat.parent_chat_id().map(str::to_string);
        while let Some(id) = next.filter(|id| !out.contains(id) && out.len() < 16) {
            next = self
                .inner
                .workspace
                .chat(&id)
                .ok()
                .flatten()
                .and_then(|c| c.parent_chat_id().map(str::to_string));
            out.push(id);
        }
        out
    }

    /// A workspace store's changes also go to the workspace's Activity.
    fn note_activity(&self, root: &Root, text: &str, reader: &Reader) {
        if let MemoryScope::Workspace { bot_id } = &root.scope {
            self.inner
                .bots
                .note_memory_activity(bot_id, text, Some(&reader.chat.id));
        }
    }

    // ── the app's view and edits ───────────────────────────────────────

    /// `scope`'s store as one frame (an empty one when it has no doc yet).
    fn view(&self, scope: &MemoryScope) -> Result<MemoryView, EngineError> {
        let id = self.store_id(scope);
        let store = self.row(&id).unwrap_or_else(|| {
            MemoryStore::new(
                id.clone(),
                scope.clone(),
                self.inner.workspace.device_id().to_string(),
                0,
            )
        });
        let archive = self.archive_files(scope, &store).unwrap_or_else(|err| {
            tracing::debug!(store = %id, error = %err, "memory archive not read");
            Vec::new()
        });
        let Some(handle) = self.open(&id)? else {
            return Ok(MemoryView {
                store,
                files: Vec::new(),
                pending: Vec::new(),
                changes: Vec::new(),
                archive,
            });
        };
        let doc = StoreDoc::new(handle.doc().doc());
        Ok(MemoryView {
            store,
            files: doc.files_list(),
            pending: doc.pending(),
            changes: doc.changes(),
            archive,
        })
    }

    /// `tx` ticks on every commit to `scope`'s doc, once the store has a
    /// row ([`Self::open`]); the subscription and the doc it pins.
    fn watch_doc(
        &self,
        scope: &MemoryScope,
        tx: &Arc<tokio::sync::watch::Sender<u64>>,
    ) -> Option<WatchedDoc> {
        let handle = self.open(&self.store_id(scope)).ok()??;
        // Holding the doc pins it against eviction while the view is open.
        let doc = handle.doc_arc();
        let tx = tx.clone();
        let sub = doc.doc().subscribe_root(Arc::new(move |_| {
            tx.send_modify(|v| *v = v.wrapping_add(1));
        }));
        Some((sub, doc))
    }

    /// `WatchMemory`: the view now, then again on every doc or row change.
    pub fn watch(
        &self,
        scope: MemoryScope,
    ) -> Result<BoxStream<'static, serde_json::Value>, EngineError> {
        let (tx, rx) = tokio::sync::watch::channel(0u64);
        let tx = Arc::new(tx);
        // A store without a row has no doc to watch yet; its row appearing
        // is a records change, and the doc is watched from then on.
        let watched = self.watch_doc(&scope, &tx);
        let records = self.inner.workspace.watch_bot_records();
        let memory = self.clone();
        let state = (memory, scope, rx, records, false, tx, watched);
        Ok(futures::stream::unfold(
            state,
            |(memory, scope, mut rx, mut records, emitted, tx, mut watched)| async move {
                if emitted {
                    tokio::select! {
                        changed = rx.changed() => changed.ok()?,
                        changed = records.changed() => changed.ok()?,
                    }
                    // Let a burst of commits land as one frame.
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    rx.borrow_and_update();
                    records.borrow_and_update();
                }
                if watched.is_none() {
                    watched = memory.watch_doc(&scope, &tx);
                }
                let view = memory.view(&scope).ok()?;
                let value = serde_json::to_value(&view).ok()?;
                Some((value, (memory, scope, rx, records, true, tx, watched)))
            },
        )
        .boxed())
    }

    /// `EditMemory`: one edit from the app, as the owner.
    pub async fn edit(&self, scope: MemoryScope, edit: MemoryEdit) -> Result<String, EngineError> {
        let root = Root::owner(scope.clone());
        let owner = Reader::owner();
        let shown = |path: &str| path.trim_start_matches('/').to_string();
        match edit {
            MemoryEdit::Write { path, text } => {
                let path = tool::normalize_file(&path)?;
                let written = self
                    .write(&owner, &root, "write", &serde_json::Value::Null, |_| {
                        Ok(Planned {
                            path: path.clone(),
                            text: Some(text),
                            from: None,
                        })
                    })
                    .await?;
                Ok(match written {
                    Written::Applied(_) | Written::Held(_) => format!("Saved {}.", shown(&path)),
                })
            }
            MemoryEdit::Delete { path } => {
                let path = tool::normalize_file(&path)?;
                self.write(&owner, &root, "delete", &serde_json::Value::Null, |store| {
                    store
                        .file(&path)
                        .ok_or_else(|| EngineError::Other(format!("No file {path}.")))?;
                    Ok(Planned {
                        path: path.clone(),
                        text: None,
                        from: None,
                    })
                })
                .await?;
                Ok(format!("Deleted {}.", shown(&path)))
            }
            MemoryEdit::Rename { from, to } => {
                let from = tool::normalize_file(&from)?;
                let to = tool::normalize_file(&to)?;
                self.write(&owner, &root, "rename", &serde_json::Value::Null, |store| {
                    tool::plan_rename(store, &from, &to)
                })
                .await?;
                Ok(format!("Renamed to {}.", shown(&to)))
            }
            MemoryEdit::Accept { id } => self.accept(&scope, &id).await,
            MemoryEdit::Discard { id } => {
                let ws_lock = self.workspace_write_lock(&scope);
                let _ws_held = match ws_lock {
                    Some(ref lock) => Some(lock.lock().await),
                    None => None,
                };
                let store_id = self.store_id(&scope);
                let guard = self.store_lock(&store_id);
                let _held = guard.lock().await;
                let handle = self.open(&store_id)?.ok_or_else(no_longer_waiting)?;
                let store = StoreDoc::new(handle.doc().doc());
                if !store.pending().iter().any(|p| p.id == id) {
                    return Err(EngineError::Other(
                        "That write is no longer waiting.".into(),
                    ));
                }
                let call = store
                    .pending()
                    .into_iter()
                    .find(|p| p.id == id)
                    .and_then(|p| p.tool_call_id);
                store.release(&id)?;
                store.commit();
                self.sync_row(&scope, &store_id, &store);
                self.decide(&scope, &id, call, false);
                Ok("Discarded.".into())
            }
            MemoryEdit::Undo { change_id } => self.undo_change(&scope, &change_id).await,
            MemoryEdit::UndoPass { pass_id } => self.undo_pass(&scope, &pass_id).await,
            MemoryEdit::SetConsolidation { enabled, hour } => {
                let mut row = self.ensure_row(&scope)?;
                row.consolidation = p::Consolidation {
                    enabled,
                    hour: hour.min(23),
                };
                self.put_row_fields(&row, &["consolidation"])?;
                Ok(if enabled {
                    format!("Consolidation runs nightly at {:02}:00.", hour.min(23))
                } else {
                    "Consolidation is off.".into()
                })
            }
            MemoryEdit::RunPass => {
                let mut row = self.ensure_row(&scope)?;
                if row.last_pass.as_ref().is_some_and(|p| p.is_running()) {
                    return Err(EngineError::Other("A pass is already running.".into()));
                }
                row.pass_requested_at = Some(p::now_ms());
                self.put_row_fields(&row, &["passRequestedAt"])?;
                self.wake_passes();
                Ok("Consolidation will run shortly on the store's device.".into())
            }
        }
    }

    /// Apply a held write as its author, then drop it: one critical
    /// section, so two accepts of one write apply it once.
    async fn accept(&self, scope: &MemoryScope, id: &str) -> Result<String, EngineError> {
        let ws_lock = self.workspace_write_lock(scope);
        let _ws_held = match ws_lock {
            Some(ref lock) => Some(lock.lock().await),
            None => None,
        };
        let store_id = self.store_id(scope);
        let guard = self.store_lock(&store_id);
        let _held = guard.lock().await;
        let handle = self.open(&store_id)?.ok_or_else(no_longer_waiting)?;
        let store = StoreDoc::new(handle.doc().doc());
        let pending = store
            .pending()
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(no_longer_waiting)?;
        let root = Root::owner(scope.clone());
        let reader = Reader::accepting(pending.author.clone());
        let result = self.write_in(
            &reader,
            &root,
            &store,
            &pending.command,
            &pending.args,
            |store| match pending.command.as_str() {
                "rename" => {
                    let from = pending.args["from"].as_str().unwrap_or_default();
                    tool::plan_rename(store, from, &pending.path)
                }
                "str_replace" | "insert" | "delete" => {
                    tool::plan_command(store, &pending.command, &pending.path, &pending.args)
                }
                _ => Ok(Planned {
                    path: pending.path.clone(),
                    text: pending.preview.clone(),
                    from: None,
                }),
            },
        );
        // Accepted or impossible now (the file changed since): either way it
        // no longer waits.
        store.release(id)?;
        store.commit();
        self.sync_row(scope, &store_id, &store);
        self.inner.doc_host.flush_chat_sync(&store_id);
        self.decide(scope, id, pending.tool_call_id.clone(), result.is_ok());
        match result {
            Ok(_) => Ok(format!(
                "Accepted: {}.",
                pending.path.trim_start_matches('/')
            )),
            Err(err) => Err(EngineError::Other(format!(
                "It can't be applied any more ({err}), so it was dropped."
            ))),
        }
    }

    /// Remember on the row how a held write was decided, for its card.
    fn decide(&self, scope: &MemoryScope, id: &str, tool_call_id: Option<String>, saved: bool) {
        let Some(mut row) = self.row(&self.store_id(scope)) else {
            return;
        };
        row.decided.push(p::HeldDecision {
            id: id.to_string(),
            tool_call_id,
            saved,
            at: p::now_ms(),
        });
        if let Err(err) = self.put_row_fields(&row, &["decided"]) {
            tracing::warn!(error = %err, "memory decision not recorded");
        }
    }

    async fn undo_change(
        &self,
        scope: &MemoryScope,
        change_id: &str,
    ) -> Result<String, EngineError> {
        let ws_lock = self.workspace_write_lock(scope);
        let _ws_held = match ws_lock {
            Some(ref lock) => Some(lock.lock().await),
            None => None,
        };
        let store_id = self.store_id(scope);
        let guard = self.store_lock(&store_id);
        let _held = guard.lock().await;
        let handle = self
            .open(&store_id)?
            .ok_or_else(|| EngineError::Other("That change is no longer in the log.".into()))?;
        let store = StoreDoc::new(handle.doc().doc());
        let change = store
            .changes()
            .into_iter()
            .find(|c| c.id == change_id)
            .ok_or_else(|| EngineError::Other("That change is no longer in the log.".into()))?;
        if change.undone {
            return Err(EngineError::Other("That change was already undone.".into()));
        }
        let version = change
            .undo
            .as_deref()
            .ok_or_else(|| EngineError::Other("That change can't be undone.".into()))?;
        let undo_version = doc::version_hex(handle.doc().doc());
        // A move to the archive: the note comes back out, as it was.
        if change.archive.is_some() {
            self.take_back_one(scope, &store, &change).await?;
            store.log(&undo_entry(&change, undo_version))?;
            store.mark_undone(std::slice::from_ref(&change.id))?;
            store.commit();
            self.sync_row(scope, &store_id, &store);
            self.inner.doc_host.flush_chat_sync(&store_id);
            return Ok(format!(
                "Took {} back out of the archive.",
                change.path.trim_start_matches('/')
            ));
        }
        let before = store.files_at(version)?;
        let was = |path: &str| before.iter().find(|f| f.path == path).cloned();
        let mut plans = vec![Planned {
            path: change.path.clone(),
            text: was(&change.path).map(|f| f.text),
            from: None,
        }];
        if let MemoryAction::Rename { from } = &change.action {
            plans = vec![
                Planned {
                    path: change.path.clone(),
                    text: None,
                    from: None,
                },
                Planned {
                    path: from.clone(),
                    text: was(from).map(|f| f.text),
                    from: None,
                },
            ];
        }
        for plan in &plans {
            // Back as it was, by whoever wrote it then.
            let author = was(&plan.path).map_or(MemoryAuthor::Owner, |f| f.author);
            restore(&store, plan, &author)?;
        }
        store.log(&undo_entry(&change, undo_version))?;
        store.mark_undone(std::slice::from_ref(&change.id))?;
        store.commit();
        self.sync_row(scope, &store_id, &store);
        Ok(format!("Undid: {}.", change.summary))
    }

    /// Put the whole store back as it was before pass `pass_id`.
    async fn undo_pass(&self, scope: &MemoryScope, pass_id: &str) -> Result<String, EngineError> {
        let mut row = self
            .row(&self.store_id(scope))
            .ok_or_else(|| EngineError::Other("This memory has no passes.".into()))?;
        let pass = row
            .last_pass
            .clone()
            .filter(|p| p.id == pass_id)
            .ok_or_else(|| EngineError::Other("Only the latest pass can be undone.".into()))?;
        if pass.is_running() {
            return Err(EngineError::Other(
                "The pass is still running; undo it when it ends.".into(),
            ));
        }
        let version = pass
            .undo
            .clone()
            .ok_or_else(|| EngineError::Other("That pass can't be undone.".into()))?;
        let ws_lock = self.workspace_write_lock(scope);
        let _ws_held = match ws_lock {
            Some(ref lock) => Some(lock.lock().await),
            None => None,
        };
        let store_id = self.store_id(scope);
        let guard = self.store_lock(&store_id);
        let _held = guard.lock().await;
        let handle = self
            .open(&store_id)?
            .ok_or_else(|| EngineError::Other("That pass can't be undone.".into()))?;
        let store = StoreDoc::new(handle.doc().doc());
        let before = store.files_at(&version)?;
        // Only what the pass changed goes back: a session's write that
        // landed while it ran stays.
        let mine: Vec<MemoryChange> = store
            .changes()
            .into_iter()
            .filter(|c| matches!(&c.author, MemoryAuthor::Consolidation { pass_id: id } if id == pass_id))
            .collect();
        // Notes it moved to the archive come back out exactly as they were
        // (by the archive's own marks, below), not as a rewrite.
        let archived: Vec<&str> = mine
            .iter()
            .filter(|c| c.archive.is_some())
            .map(|c| c.path.as_str())
            .collect();
        let mut touched: Vec<String> = Vec::new();
        for change in mine.iter().filter(|c| c.archive.is_none()) {
            touched.push(change.path.clone());
            if let MemoryAction::Rename { from } = &change.action {
                touched.push(from.clone());
            }
        }
        touched.sort();
        touched.dedup();
        touched.retain(|path| !archived.contains(&path.as_str()));
        let undo_version = doc::version_hex(handle.doc().doc());
        let mut restored = 0;
        let (back, kept) = match pass
            .reclaimed
            .as_ref()
            .and_then(|r| r.archive_undo.as_deref())
        {
            Some(archive_undo) => {
                self.take_back(scope, &store, &version, pass_id, archive_undo)
                    .await?
            }
            None => (0, Vec::new()),
        };
        for path in &touched {
            let then = before.iter().find(|f| &f.path == path);
            let now = store.file(path);
            match (then, now) {
                (None, Some(_)) => store.remove(path)?,
                (Some(then), now) if now.as_ref().is_none_or(|n| n.text != then.text) => {
                    store.put(path, &then.text, &then.author, p::now_ms())?
                }
                _ => continue,
            }
            restored += 1;
        }
        let undone: Vec<String> = mine.into_iter().map(|c| c.id).collect();
        store.mark_undone(&undone)?;
        store.log(&MemoryChange {
            id: new_id(),
            at: p::now_ms(),
            author: MemoryAuthor::Owner,
            path: MEMORY_INDEX.into(),
            action: MemoryAction::Undo {
                change_id: pass_id.to_string(),
            },
            summary: if pass.reclaim {
                "Undid the pass that made room".into()
            } else {
                "Undid the consolidation pass".into()
            },
            before: None,
            owner_text: false,
            undo: Some(undo_version),
            undone: false,
            untrusted: None,
            archive: None,
        })?;
        store.commit();
        self.sync_row(scope, &store_id, &store);
        row.last_pass = row.last_pass.map(|mut p| {
            p.outcome = p::PassOutcome::Undone;
            p
        });
        self.put_row_fields(&row, &["lastPass"])?;
        let files = |n: usize| format!("{n} file{}", if n == 1 { "" } else { "s" });
        let notes = |n: usize| format!("{n} note{}", if n == 1 { "" } else { "s" });
        let mut parts = Vec::new();
        if restored > 0 || back == 0 {
            parts.push(format!("{} restored", files(restored)));
        }
        if back > 0 {
            parts.push(format!("{} back from the archive", notes(back)));
        }
        let done = parts.join(", ");
        let mut answer = format!("Put memory back as it was before the pass ({done}).");
        if !kept.is_empty() {
            answer.push_str(&format!(
                " {} stayed in the archive: memory has a file at that path again ({}).",
                notes(kept.len()),
                kept.join(", ")
            ));
        }
        Ok(answer)
    }

    // ── the notebook, moved in ──────────────────────────────────────────

    /// Fold each workspace's notebook (hosted here) into its store's
    /// `MEMORY.md`, once, and drop the note rows. Runs at start.
    pub async fn migrate_notebooks(&self) {
        let workspace = &self.inner.workspace;
        let Ok(bots) = workspace.read_bots() else {
            return;
        };
        let records = workspace.read_bot_records();
        for bot in bots
            .iter()
            .filter(|b| b.host_device_id == workspace.device_id())
        {
            let mut notes: Vec<&p::BotNote> = records
                .notes
                .iter()
                .filter(|n| n.bot_id == bot.id)
                .collect();
            if notes.is_empty() {
                continue;
            }
            notes.sort_by_key(|n| std::cmp::Reverse(n.updated_at.max(n.created_at)));
            let scope = MemoryScope::Workspace {
                bot_id: bot.id.clone(),
            };
            match self.fold_notes(&scope, &notes).await {
                Ok(()) => {
                    let ids: Vec<String> = notes.iter().map(|n| n.id.clone()).collect();
                    workspace.delete_records(p::KIND_BOT_NOTES, &ids);
                    tracing::info!(bot = %bot.id, notes = ids.len(), "notebook moved into memory");
                }
                Err(err) => {
                    tracing::warn!(bot = %bot.id, error = %err, "notebook migration failed");
                }
            }
        }
    }

    async fn fold_notes(
        &self,
        scope: &MemoryScope,
        notes: &[&p::BotNote],
    ) -> Result<(), EngineError> {
        let ws_lock = self.workspace_write_lock(scope);
        let _ws_held = match ws_lock {
            Some(ref lock) => Some(lock.lock().await),
            None => None,
        };
        let store_id = self.store_id(scope);
        let guard = self.store_lock(&store_id);
        let _held = guard.lock().await;
        let from_encrypted = notes
            .first()
            .is_some_and(|note| self.inner.workspace.row_e2e("bots", &note.bot_id).is_some());
        self.encrypt_before_write(scope, from_encrypted).await?;
        let handle = self.open_for_write(scope, &store_id).await?;
        let store = StoreDoc::new(handle.doc().doc());
        // Notes an older device wrote after an earlier move join the same
        // section; the rows go once they are in.
        let lines: Vec<String> = notes
            .iter()
            .map(|note| {
                let who = match &note.source {
                    p::NoteSource::Owner => "you".to_string(),
                    p::NoteSource::Bot { title, .. } => title
                        .as_deref()
                        .filter(|t| !t.trim().is_empty())
                        .map_or_else(|| "the workspace".to_string(), |t| format!("“{t}”")),
                };
                let day =
                    chrono::DateTime::from_timestamp_millis(note.updated_at.max(note.created_at))
                        .map(|d| d.format("%Y-%m-%d").to_string())
                        .unwrap_or_default();
                let text = note.text.split_whitespace().collect::<Vec<_>>().join(" ");
                // Memory never holds secrets, a note's included.
                let (text, _) = crate::bots::scrub_secrets(&text);
                format!("- {text} _({who}, {day})_")
            })
            .collect();
        let existing = store.file(MEMORY_INDEX).map(|f| f.text).unwrap_or_default();
        let mut text = String::new();
        if !existing.trim().is_empty() {
            text.push_str(existing.trim_end());
            text.push_str("\n\n");
        }
        if !existing.contains("## From the notebook") {
            text.push_str("## From the notebook\n\n");
        }
        text.push_str(&lines.join("\n"));
        text.push('\n');
        let planned = Planned {
            path: MEMORY_INDEX.into(),
            text: Some(text),
            from: None,
        };
        apply(&store, &planned, &MemoryAuthor::Notebook, None)?;
        store.commit();
        self.sync_row(scope, &store_id, &store);
        Ok(())
    }

    fn wake_passes(&self) {
        self.inner.passes.wake.notify_one();
    }
}

/// The user's key in store ids: a hash of org and user, so it is stable
/// across the user's devices and says nothing about them.
/// A watched store doc: the commit subscription and the doc it pins.
type WatchedDoc = (loro::Subscription, Arc<cypher_doc::SessionDoc>);

fn no_longer_waiting() -> EngineError {
    EngineError::Other("That write is no longer waiting.".into())
}

fn user_key(org: &str, user: &str) -> String {
    let digest = Sha256::digest(format!("{org}\u{0}{user}").as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// How far a write may take a store ([`p::MEMORY_STORE_TARGET`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Room {
    /// A background pass: up to the target, never past it. It is what
    /// makes room, so it may not use the reserve.
    Target,
    /// A run someone waits on (a session, a workspace thread, the owner in
    /// the app): into the reserve above the target, so it never stops to
    /// tidy; going over asks for a reclaim pass instead.
    Reserve,
}

impl Room {
    /// The room `author`'s writes get: a consolidation pass's (a hidden
    /// pass chat writes as one) only the target, anyone else's the reserve.
    fn of(author: &MemoryAuthor) -> Self {
        match author {
            MemoryAuthor::Consolidation { .. } => Self::Target,
            _ => Self::Reserve,
        }
    }
}

/// Where a write that fits leaves the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    Under,
    /// Over its target, within the reserve: saved, and a reclaim is asked
    /// for. The store's size and files after the write.
    OverTarget {
        bytes: usize,
        files: usize,
    },
}

/// A write past the limits: what the run is told, and whether the store
/// needs a reclaim pass for it.
#[derive(Debug)]
struct Refused {
    message: String,
    reclaim: bool,
}

impl From<Refused> for EngineError {
    fn from(refused: Refused) -> Self {
        EngineError::Other(refused.message)
    }
}

/// The note on a saved write that left the store over its target: quiet,
/// and nothing to act on, so the run doesn't start tidying.
fn over_target_note(bytes: usize, files: usize) -> String {
    let over = if bytes > p::MEMORY_STORE_TARGET {
        format!(
            "Memory is now {} KB, over its {} KB target",
            bytes / 1024,
            p::MEMORY_STORE_TARGET / 1024
        )
    } else {
        format!(
            "Memory now has {files} files, over its target of {}",
            p::MEMORY_FILES_TARGET
        )
    };
    format!(
        "({over}; a background pass will tidy it. Nothing to do here: carry on and keep saving \
         as usual.)"
    )
}

/// Check a write against the store's limits (said, never cut silently).
/// A write that doesn't make the store bigger, or add a file, always fits,
/// so a store over its limits can still be edited down. `room`: how far
/// past the target it may go ([`Room`]).
fn check_limits(store: &StoreDoc, planned: &Planned, room: Room) -> Result<Fit, Refused> {
    let refused = |message: String, reclaim: bool| Refused { message, reclaim };
    let files = store.files_list();
    let bytes_now: usize = files.iter().map(|f| f.text.len()).sum();
    let others: usize = files
        .iter()
        .filter(|f| f.path != planned.path && Some(&f.path) != planned.from.as_ref())
        .map(|f| f.text.len())
        .sum();
    let Some(text) = &planned.text else {
        // A delete only makes room.
        return Ok(Fit::Under);
    };
    if text.len() > p::MEMORY_FILE_MAX {
        return Err(refused(
            format!(
                "{} would be {} KB; a memory file holds at most {} KB. Split it into topic files.",
                planned.path,
                text.len() / 1024,
                p::MEMORY_FILE_MAX / 1024
            ),
            false,
        ));
    }
    let bytes = others + text.len();
    let new_file = planned.from.is_none() && !files.iter().any(|f| f.path == planned.path);
    let count = files.len() + usize::from(new_file);
    let grows = bytes > bytes_now;
    let (bytes_max, files_max) = match room {
        Room::Target => (p::MEMORY_STORE_TARGET, p::MEMORY_FILES_TARGET),
        Room::Reserve => (
            p::MEMORY_STORE_TARGET + p::MEMORY_STORE_RESERVE,
            p::MEMORY_FILES_TARGET + p::MEMORY_FILES_RESERVE,
        ),
    };
    let too_big = grows && bytes > bytes_max;
    let too_many = new_file && count > files_max;
    match room {
        Room::Target if too_big => {
            return Err(refused(
                format!(
                    "This memory would hold {} KB, over its {} KB target, which a pass must \
                     leave it under. Fold, shorten or remove what is stale first.",
                    bytes / 1024,
                    p::MEMORY_STORE_TARGET / 1024
                ),
                false,
            ));
        }
        Room::Target if too_many => {
            return Err(refused(
                format!(
                    "This memory has {} files, its target, which a pass must not go past. Merge \
                     some first, or add this to a file there is.",
                    files.len()
                ),
                false,
            ));
        }
        Room::Reserve if too_big => {
            return Err(refused(
                format!(
                    "Not saved: memory is full for now (this would make it {} KB; {} KB is the \
                     most until it is tidied). A background pass has been asked to tidy it; \
                     save this again later. Don't delete or merge notes to make room.",
                    bytes / 1024,
                    bytes_max / 1024
                ),
                true,
            ));
        }
        Room::Reserve if too_many => {
            return Err(refused(
                format!(
                    "Not saved: memory has {} files, the most until it is tidied. A background \
                     pass has been asked to tidy it; save this again later, or add it to a file \
                     there is. Don't delete or merge notes to make room.",
                    files.len()
                ),
                true,
            ));
        }
        _ => {}
    }
    let over =
        (grows && bytes > p::MEMORY_STORE_TARGET) || (new_file && count > p::MEMORY_FILES_TARGET);
    Ok(if over {
        Fit::OverTarget {
            bytes,
            files: count,
        }
    } else {
        Fit::Under
    })
}

/// Apply `planned` and log it; the log line's summary.
/// `untrusted`: what untrusted content the writing run had read, kept on
/// the change.
fn apply(
    store: &StoreDoc,
    planned: &Planned,
    author: &MemoryAuthor,
    untrusted: Option<&str>,
) -> Result<String, EngineError> {
    let now = p::now_ms();
    let version = doc::version_hex(store.raw());
    let old = store.file(&planned.path);
    let moved = planned.from.as_ref().and_then(|from| store.file(from));
    let (action, summary, before, owner_text) = match (&planned.text, &planned.from) {
        (Some(text), Some(from)) => {
            let moved = moved.ok_or_else(|| EngineError::Other(format!("No file {from}.")))?;
            store.remove(from)?;
            store.put(&planned.path, text, author, now)?;
            (
                MemoryAction::Rename { from: from.clone() },
                "Renamed".to_string(),
                None,
                moved.author == MemoryAuthor::Owner && *author != MemoryAuthor::Owner,
            )
        }
        (Some(text), None) => {
            let summary = match &old {
                None => "Created".to_string(),
                Some(old) => line_summary(&old.text, text),
            };
            store.put(&planned.path, text, author, now)?;
            (
                if old.is_some() {
                    MemoryAction::Edit
                } else {
                    MemoryAction::Create
                },
                summary,
                old.as_ref().map(|f| f.text.clone()),
                old.as_ref().is_some_and(|f| {
                    f.author == MemoryAuthor::Owner && *author != MemoryAuthor::Owner
                }),
            )
        }
        (None, _) => {
            let old =
                old.ok_or_else(|| EngineError::Other(format!("No file {}.", planned.path)))?;
            store.remove(&planned.path)?;
            (
                MemoryAction::Delete,
                "Deleted".to_string(),
                Some(old.text.clone()),
                old.author == MemoryAuthor::Owner && *author != MemoryAuthor::Owner,
            )
        }
    };
    store.log(&MemoryChange {
        id: new_id(),
        at: now,
        author: author.clone(),
        path: planned.path.clone(),
        action,
        summary: summary.clone(),
        before: before.map(|text| p::clip(&text, 4_000)),
        owner_text,
        undo: Some(version),
        undone: false,
        untrusted: untrusted.map(|why| p::clip(why, 300)),
        archive: None,
    })?;
    Ok(summary)
}

/// The log entry of the owner's Undo of `change`; `version`: the store's
/// version before the undo.
fn undo_entry(change: &MemoryChange, version: String) -> MemoryChange {
    MemoryChange {
        id: new_id(),
        at: p::now_ms(),
        author: MemoryAuthor::Owner,
        path: change.path.clone(),
        action: MemoryAction::Undo {
            change_id: change.id.clone(),
        },
        summary: format!("Undid \"{}\"", change.summary),
        before: None,
        owner_text: false,
        undo: Some(version),
        undone: false,
        untrusted: None,
        archive: None,
    }
}

/// Write back what a file was (`None`: it didn't exist), unlogged.
fn restore(store: &StoreDoc, planned: &Planned, author: &MemoryAuthor) -> Result<(), EngineError> {
    match &planned.text {
        Some(text) => store.put(&planned.path, text, author, p::now_ms()),
        None if store.file(&planned.path).is_some() => store.remove(&planned.path),
        None => Ok(()),
    }
}

/// "Added 3 lines", "Removed 1 line", "Changed 2 lines".
fn line_summary(old: &str, new: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let kept = old_lines.iter().filter(|l| new_lines.contains(l)).count();
    let removed = old_lines.len() - kept;
    let added = new_lines.iter().filter(|l| !old_lines.contains(l)).count();
    let n = |count: usize, what: &str| {
        format!("{count} line{}{what}", if count == 1 { "" } else { "s" })
    };
    match (added, removed) {
        (0, 0) => "Updated".into(),
        (a, 0) => format!("Added {}", n(a, "")),
        (0, r) => format!("Removed {}", n(r, "")),
        (a, r) if a == r => format!("Changed {}", n(a, "")),
        (a, r) => format!("Added {}, removed {r}", n(a, "")),
    }
}

fn text_fingerprint(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Files listed in prompts and views: path and size.
fn size_label(file: &MemoryFile) -> String {
    let bytes = file.text.len();
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    }
}
