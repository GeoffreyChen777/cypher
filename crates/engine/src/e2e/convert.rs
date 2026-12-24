//! Converting a plaintext chat, workspace or memory store into an encrypted
//! one (docs/design/e2e-chats.md §9): a host-run, resumable state machine.
//!
//! ```text
//! requested → keyed → seeded → switched → draining → stubbed → done
//!     └──────────┴────────┴──→ cancelled (only before the switch)
//! ```
//!
//! - **requested**: the owner wrote `encryptRequestedAt` on the chats row
//!   (any device; "Encrypt this workspace" writes it on the workspace's own
//!   chat). The host notices and keeps a row in its store
//!   (`e2e_conversions`, [`cypher_sync::ConversionRow`]), so a restart
//!   resumes where it stopped.
//! - **keyed**: the row's `e2e` field holds a fresh key, `state:
//!   converting` (an existing one is reused: the same key across
//!   restarts). Writes still go to `chat2`.
//! - **seeded**: once the host's `chat2` client has caught up, its doc's
//!   snapshot at version V goes up sealed as the `e2e1/{id}` checkpoint
//!   (skipped when the room's frontier already includes V).
//! - **switched**: `e2e.state = on`, the row's text sealed with stand-ins
//!   in the same op, the rows its key seals rewritten; every current client
//!   (this one included) redials into `e2e1`.
//! - **draining**: rows that still arrive in `chat2` (clients that hadn't
//!   seen the switch) are forwarded, sealed, into `e2e1` under batch ids
//!   derived from their `chat2` seq (so a retry is a duplicate), until the
//!   room was quiet for [`ConvertOptions::drain_quiet`] and at least
//!   [`ConvertOptions::drain_min`] passed, at most
//!   [`ConvertOptions::drain_max`]. A closed topic is immutable: no drain.
//! - **stubbed**: `POST /chat2/{id}/stub` with the frontier "V ∪ doc ∪
//!   stub": the plaintext room's rows, checkpoint, R2 backup and the chat's
//!   tool-output blobs are deleted by the Edge (the same `internalWipe` and
//!   `deleteChatR2` paths cloud delete uses).
//! - **done**: the store row is deleted; a second request on an encrypted
//!   chat does nothing.
//!
//! **Cancel**: the owner clears `encryptRequestedAt` before the switch; the
//! host drops `e2e` and resets `e2e1/{id}`.
//!
//! **Workspaces** (§9.4) convert as one: the workspace row is keyed first
//! (new topics and threads are created encrypted from then on), then each
//! chat whose `bot` marker names it, one at a time up to its switch:
//! closed topics, threads, the current topic last. Once all are switched
//! the `bots` row switches, which seals its name and every record of the
//! workspace. The chats' drains run on in parallel.
//!
//! **Memory stores** (§9.5) are converted the same way, on their host,
//! before the first write from an encrypted chat or workspace lands
//! ([`Converter::encrypt_store_before_write`]).
//!
//! **A row's other docs** (a memory store's archive: every doc the row owns
//! by `cypher_proto::rooms::ROOM_OWNERS` besides its own) follow it. Each one
//! this host holds is seeded into its `e2e1` room before the row switches,
//! under the row's key; then it has a conversion of its own (`parent` =
//! `{kind}/{row id}`) that waits for the switch, drains and posts its stub.
//! A doc of a row that was switched before its docs followed (an archive of
//! a store encrypted by an older version) gets the same conversion,
//! seeded from this host's copy.
//!
//! Failed steps retry after [`ConvertOptions::retry`] (1 min, 15 min, 1 h,
//! then hourly).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use cypher_proto::{
    BotSegment, BotThread, KIND_BOT_SEGMENTS, KIND_MEMORY_STORES, MemoryStore, SegmentState,
};
use cypher_sync::chat_client::RoomCipher;
use cypher_sync::chat_frames::{self as wire, frame_type};
use cypher_sync::{ConversionRow, DocsStore};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::{ChatRoomKeys, E2e};
use crate::host::doc_host::{DocHost, EdgeConfig, WeakDocHost};
use crate::host::workspace_host::WorkspaceHost;
use crate::util::lock;

const KIND_CHATS: &str = "chats";
const KIND_BOTS: &str = "bots";
const E2E1: &str = cypher_e2e::envelope::ROOM;
/// `GET /rows?after=` past any real seq: the state frame only.
const AFTER_EVERYTHING: u64 = 9_007_199_254_740_991;

/// One state of a conversion (§9.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    Requested,
    Keyed,
    Seeded,
    Switched,
    Draining,
    Stubbed,
}

impl Step {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Keyed => "keyed",
            Self::Seeded => "seeded",
            Self::Switched => "switched",
            Self::Draining => "draining",
            Self::Stubbed => "stubbed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "requested" => Self::Requested,
            "keyed" => Self::Keyed,
            "seeded" => Self::Seeded,
            "switched" => Self::Switched,
            "draining" => Self::Draining,
            "stubbed" => Self::Stubbed,
            _ => return None,
        })
    }
}

/// How conversions pace themselves.
#[derive(Debug, Clone)]
pub struct ConvertOptions {
    /// The drain lasts at least this long after the switch (§9.3: 10 min)…
    pub drain_min: Duration,
    /// …and until no row arrived in `chat2` for this long (10 min)…
    pub drain_quiet: Duration,
    /// …but never longer than this (24 h).
    pub drain_max: Duration,
    /// How often a draining room is pulled, and the background tick.
    pub poll: Duration,
    /// Waits after the 1st, 2nd and 3rd failure of a step; the last one
    /// repeats (§9.2: 1 min, 15 min, 1 h, then hourly).
    pub retry: [Duration; 3],
    /// Tests: stop every conversion right after this state was stored, as
    /// if the process died there.
    pub halt_after: Option<Step>,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            drain_min: Duration::from_secs(10 * 60),
            drain_quiet: Duration::from_secs(10 * 60),
            drain_max: Duration::from_secs(24 * 60 * 60),
            poll: Duration::from_secs(30),
            retry: [
                Duration::from_secs(60),
                Duration::from_secs(15 * 60),
                Duration::from_secs(60 * 60),
            ],
            halt_after: None,
        }
    }
}

impl ConvertOptions {
    /// The defaults, with the drain shortened by `CYPHER_E2E_DRAIN_SECS`
    /// (development and the live test: the minimum and the quiet period
    /// both become that many seconds; the pull runs four times as often).
    pub fn from_env() -> Self {
        let mut options = Self::default();
        if let Some(secs) = std::env::var("CYPHER_E2E_DRAIN_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            options.drain_min = Duration::from_secs(secs);
            options.drain_quiet = Duration::from_secs(secs);
            options.poll = Duration::from_secs((secs / 4).clamp(1, 30));
            tracing::info!(
                secs,
                "e2e: conversion drain shortened (CYPHER_E2E_DRAIN_SECS)"
            );
        }
        options
    }

    fn retry_after(&self, attempts: u32) -> Duration {
        let index = (attempts.max(1) as usize - 1).min(self.retry.len() - 1);
        self.retry[index]
    }
}

/// What one step did.
enum Progress {
    /// Moved to the next state (stored); go on.
    Next,
    /// Nothing to do before this long.
    Wait(Duration),
    /// The conversion is over (done or cancelled): drop its row.
    Done,
}

struct Inner {
    /// Weak: the doc host holds this converter.
    doc_host: WeakDocHost,
    workspace: WorkspaceHost,
    e2e: E2e,
    store: Arc<DocsStore>,
    edge: EdgeConfig,
    http: reqwest::Client,
    options: ConvertOptions,
    wake: tokio::sync::Notify,
    cancel: CancellationToken,
    halted: AtomicBool,
    /// One pass at a time (the background loop and a memory write that
    /// waits for its store).
    active: tokio::sync::Mutex<()>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// The host's conversions. Cheap to clone.
#[derive(Clone)]
pub struct Converter {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Converter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Converter").finish_non_exhaustive()
    }
}

fn now_ms() -> i64 {
    crate::util::now_ms()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Converter {
    /// `None` without an Edge (nothing to convert to).
    pub fn new(doc_host: &DocHost, workspace: &WorkspaceHost, e2e: &E2e) -> Option<Self> {
        let edge = doc_host.edge()?;
        Some(Self {
            inner: Arc::new(Inner {
                doc_host: doc_host.downgrade(),
                workspace: workspace.clone(),
                e2e: e2e.clone(),
                store: doc_host.store(),
                http: doc_host.http(),
                edge,
                options: e2e.convert.clone(),
                wake: tokio::sync::Notify::new(),
                cancel: CancellationToken::new(),
                halted: AtomicBool::new(false),
                active: tokio::sync::Mutex::new(()),
                task: Mutex::new(None),
            }),
        })
    }

    /// Run in the background: on every registry change, when woken, and on
    /// the tick.
    pub fn start(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let me = self.clone();
        let task = runtime.spawn(async move { me.run().await });
        if let Some(previous) = lock(&self.inner.task).replace(task) {
            previous.abort();
        }
    }

    pub fn shutdown(&self) {
        self.inner.cancel.cancel();
        if let Some(task) = lock(&self.inner.task).take() {
            task.abort();
        }
    }

    fn doc_host(&self) -> Result<DocHost, String> {
        self.inner
            .doc_host
            .upgrade()
            .ok_or_else(|| "the engine is shutting down".to_string())
    }

    /// Look now (a request just landed).
    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }

    /// The conversions under way, as stored (tests, diagnostics).
    pub fn rows(&self) -> Vec<ConversionRow> {
        self.inner.store.conversions().unwrap_or_default()
    }

    async fn run(self) {
        let mut chats = self.inner.workspace.watch_chats();
        let mut bots = self.inner.workspace.watch_bots();
        let mut records = self.inner.workspace.watch_bot_records();
        loop {
            let wait = if self.inner.halted.load(Ordering::Acquire) {
                Duration::from_secs(3600)
            } else {
                self.pass().await
            };
            let registry_changed = tokio::select! {
                _ = self.inner.cancel.cancelled() => return,
                _ = chats.changed() => true,
                _ = bots.changed() => true,
                _ = records.changed() => true,
                _ = self.inner.wake.notified() => false,
                _ = tokio::time::sleep(wait) => false,
            };
            if registry_changed {
                // Registry changes come in bursts (a streaming chat's
                // preview): one pass per burst.
                tokio::select! {
                    _ = self.inner.cancel.cancelled() => return,
                    _ = self.inner.wake.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                }
            }
        }
    }

    /// Find new requests, then advance every conversion that is due.
    /// Returns how long until the next one is.
    async fn pass(&self) -> Duration {
        let _active = self.inner.active.lock().await;
        self.discover();
        let mut wait = self.inner.options.poll;
        let rows = self.inner.store.conversions().unwrap_or_default();
        for row in rows {
            if self.inner.halted.load(Ordering::Acquire) || self.inner.cancel.is_cancelled() {
                break;
            }
            let due = row.next_at - now_ms();
            if due > 0 {
                wait = wait.min(Duration::from_millis(due as u64));
                continue;
            }
            if let Some(next) = self.advance(row).await {
                wait = wait.min(next);
            }
        }
        wait.max(Duration::from_millis(20))
    }

    /// New conversions this host owes: chats it hosts whose owner asked
    /// (a workspace's current chat stands for the whole workspace), rows it
    /// hosts that are mid-conversion without a local row (another host
    /// started them), and memory stores another device asked it to
    /// encrypt.
    fn discover(&self) {
        let keyring = &self.inner.e2e.keyring;
        if !keyring.holds_key() {
            return;
        }
        let me = self.inner.workspace.device_id().to_string();
        let known: Vec<(String, String)> = self
            .inner
            .store
            .conversions()
            .unwrap_or_default()
            .into_iter()
            .map(|row| (row.kind, row.id))
            .collect();
        let has = |kind: &str, id: &str| known.iter().any(|(k, i)| k == kind && i == id);
        let bots = self.inner.workspace.read_bots().unwrap_or_default();
        let chats = self.inner.workspace.read_chats().unwrap_or_default();
        for bot in &bots {
            if bot.host_device_id != me || has(KIND_BOTS, &bot.id) {
                continue;
            }
            let state = self
                .inner
                .workspace
                .row_e2e(KIND_BOTS, &bot.id)
                .map(|e| e.state);
            let asked_chat = self
                .inner
                .workspace
                .read_bot_records()
                .segments
                .into_iter()
                .filter(|s| {
                    s.bot_id == bot.id
                        && !s.is_range()
                        && s.state == cypher_proto::SegmentState::Open
                })
                .map(|s| s.chat_id)
                .chain(std::iter::once(bot.chat_id.clone()))
                .find(|id| self.inner.workspace.encrypt_requested(id));
            if state == Some(cypher_e2e::RowState::Converting)
                || (asked_chat.is_some() && state.is_none())
            {
                let mut row = ConversionRow::new(KIND_BOTS, &bot.id, false);
                row.parent = Some(format!(
                    "chats/{}",
                    asked_chat.unwrap_or_else(|| bot.chat_id.clone())
                ));
                self.create(row);
            }
        }
        for chat in &chats {
            if chat.device_id != me || has(KIND_CHATS, &chat.id) {
                continue;
            }
            // A workspace's chats convert as part of it (a request on its
            // current topic stands for the whole workspace).
            if chat.bot.as_ref().is_some_and(|marker| {
                bots.iter()
                    .any(|bot| bot.id == marker.bot_id && bot.host_device_id == me)
            }) || bots
                .iter()
                .any(|bot| bot.chat_id == chat.id && bot.host_device_id == me)
            {
                continue;
            }
            let state = self
                .inner
                .workspace
                .row_e2e(KIND_CHATS, &chat.id)
                .map(|e| e.state);
            let asked = self.inner.workspace.encrypt_requested(&chat.id);
            if state == Some(cypher_e2e::RowState::Converting) || (asked && state.is_none()) {
                self.create(ConversionRow::new(KIND_CHATS, &chat.id, true));
            }
        }
        for store in self
            .inner
            .workspace
            .records::<MemoryStore>(KIND_MEMORY_STORES)
        {
            if store.host_device_id != me || has(KIND_MEMORY_STORES, &store.id) {
                continue;
            }
            let state = self
                .inner
                .workspace
                .row_e2e(KIND_MEMORY_STORES, &store.id)
                .map(|e| e.state);
            let asked = self.inner.workspace.record_field_set(
                KIND_MEMORY_STORES,
                &store.id,
                "encryptRequestedAt",
            );
            if state == Some(cypher_e2e::RowState::Converting) || (asked && state.is_none()) {
                self.create(ConversionRow::new(KIND_MEMORY_STORES, &store.id, true));
            }
            // A store switched before its other docs followed it (an
            // archive made by an older version): each one this host holds
            // that hasn't been stubbed converts now.
            if state == Some(cypher_e2e::RowState::On)
                && let Ok(doc_host) = self.doc_host()
            {
                for doc_id in owned_docs(KIND_MEMORY_STORES, &store.id) {
                    if has(KIND_MEMORY_STORES, &doc_id)
                        || !doc_host.has_doc(&doc_id)
                        || self.inner.store.stub_posted(&doc_id).unwrap_or(false)
                    {
                        continue;
                    }
                    self.create(owned_doc_row(KIND_MEMORY_STORES, &store.id, &doc_id));
                }
            }
        }
    }

    fn create(&self, row: ConversionRow) {
        tracing::info!(kind = %row.kind, row = %row.id, "e2e: conversion requested");
        if let Err(err) = self.inner.store.put_conversion(&row) {
            tracing::warn!(kind = %row.kind, row = %row.id, error = %err,
                "e2e: conversion row not stored");
            return;
        }
        self.halt_if(Step::Requested);
    }

    fn halt_if(&self, step: Step) -> bool {
        if self.inner.options.halt_after == Some(step) {
            tracing::warn!(step = step.as_str(), "e2e: conversions halted (test)");
            self.inner.halted.store(true, Ordering::Release);
            return true;
        }
        false
    }

    /// Advance one conversion as far as it goes now. Returns when it is
    /// due again (`None`: done).
    async fn advance(&self, mut row: ConversionRow) -> Option<Duration> {
        loop {
            if self.inner.halted.load(Ordering::Acquire) {
                return None;
            }
            let before = row.state.clone();
            match self.step(&mut row).await {
                Ok(Progress::Next) => {
                    row.attempts = 0;
                    row.last_error = None;
                    row.next_at = 0;
                    self.save(&row);
                    tracing::info!(kind = %row.kind, row = %row.id, from = %before,
                        to = %row.state, "e2e: conversion step");
                    if Step::parse(&row.state).is_some_and(|step| self.halt_if(step)) {
                        return None;
                    }
                }
                Ok(Progress::Wait(wait)) => {
                    row.next_at = now_ms() + wait.as_millis() as i64;
                    self.save(&row);
                    return Some(wait);
                }
                Ok(Progress::Done) => {
                    tracing::info!(kind = %row.kind, row = %row.id, "e2e: conversion over");
                    if let Err(err) = self.inner.store.delete_conversion(&row.kind, &row.id) {
                        tracing::warn!(error = %err, "e2e: conversion row not deleted");
                    }
                    self.wake(); // a workspace may wait on it
                    return None;
                }
                Err(err) => {
                    row.attempts += 1;
                    let wait = self.inner.options.retry_after(row.attempts);
                    tracing::warn!(kind = %row.kind, row = %row.id, state = %row.state,
                        attempts = row.attempts, error = %err,
                        retry_in_s = wait.as_secs(), "e2e: conversion step failed; retrying");
                    row.last_error = Some(err);
                    row.next_at = now_ms() + wait.as_millis() as i64;
                    self.save(&row);
                    return Some(wait);
                }
            }
        }
    }

    fn save(&self, row: &ConversionRow) {
        if let Err(err) = self.inner.store.put_conversion(row) {
            tracing::warn!(kind = %row.kind, row = %row.id, error = %err,
                "e2e: conversion state not stored");
        }
    }

    async fn step(&self, row: &mut ConversionRow) -> Result<Progress, String> {
        let Some(step) = Step::parse(&row.state) else {
            return Err(format!("unknown state {}", row.state));
        };
        if row.kind == KIND_BOTS {
            return self.step_workspace(row, step).await;
        }
        if let Some((kind, id)) = owned_doc_of(row) {
            return self.step_owned_doc(row, step, &kind, &id).await;
        }
        self.step_doc(row, step).await
    }

    // ── a chat or a memory store ───────────────────────────────────────────

    /// The owner withdrew the request (a top-level chat), or the workspace
    /// conversion this one belongs to is gone.
    fn cancelled(&self, row: &ConversionRow) -> bool {
        match (&row.parent, row.kind.as_str()) {
            (Some(parent), _) if parent.starts_with("bots/") => {
                let bot = parent.strip_prefix("bots/").unwrap_or(parent);
                self.inner
                    .store
                    .conversion(KIND_BOTS, bot)
                    .ok()
                    .flatten()
                    .is_none()
                    && self.inner.workspace.row_e2e(KIND_BOTS, bot).is_none()
            }
            (None, KIND_CHATS) => !self.inner.workspace.encrypt_requested(&row.id),
            // A store isn't cancelled; a doc of a row follows the row
            // ([`Self::step_owned_doc`]).
            _ => false,
        }
    }

    async fn cancel(&self, row: &ConversionRow) -> Result<Progress, String> {
        tracing::info!(kind = %row.kind, row = %row.id, "e2e: conversion cancelled before the switch");
        self.rooms().reset(E2E1, &row.id).await?;
        self.inner
            .workspace
            .clear_row_e2e(&row.kind, &row.id)
            .map_err(|e| e.to_string())?;
        Ok(Progress::Done)
    }

    fn cipher(&self, id: &str) -> RoomCipher {
        RoomCipher::new(
            id.to_string(),
            ChatRoomKeys::new(
                id,
                self.inner.e2e.keyring.clone(),
                self.inner.workspace.clone(),
            ),
        )
    }

    fn rooms(&self) -> RoomHttp<'_> {
        RoomHttp {
            http: &self.inner.http,
            edge: &self.inner.edge,
            device: self.inner.workspace.device_id(),
        }
    }

    async fn step_doc(&self, row: &mut ConversionRow, step: Step) -> Result<Progress, String> {
        let workspace = &self.inner.workspace;
        let e2e = workspace.row_e2e(&row.kind, &row.id);
        let on = e2e
            .as_ref()
            .is_some_and(|e2e| e2e.state == cypher_e2e::RowState::On);
        match step {
            Step::Requested => {
                if on {
                    return Ok(Progress::Done); // already encrypted
                }
                if self.cancelled(row) {
                    return self.cancel(row).await;
                }
                if !self.row_exists(&row.kind, &row.id) {
                    return Ok(Progress::Done);
                }
                let e2e = match e2e {
                    Some(e2e) => e2e, // reuse: the same key after a restart
                    None => {
                        let minted = self
                            .inner
                            .e2e
                            .keyring
                            .mint_converting(&row.kind, &row.id)
                            .ok_or("This device doesn't hold the key.")?;
                        if !workspace.set_row_e2e(&row.kind, &row.id, &minted) {
                            return Err("the row's key wasn't written".into());
                        }
                        minted
                    }
                };
                row.ck_id = e2e.keys.last().map(|key| hex(&key.id));
                row.state = Step::Keyed.as_str().into();
                Ok(Progress::Next)
            }
            Step::Keyed => {
                if on {
                    row.state = Step::Seeded.as_str().into();
                    return Ok(Progress::Next);
                }
                if self.cancelled(row) {
                    return self.cancel(row).await;
                }
                if e2e.is_none() {
                    return Ok(Progress::Done); // the row went away
                }
                // The row's other docs go into `e2e1` before it switches.
                if let Some(wait) = self.seed_owned_docs(row).await? {
                    return Ok(wait);
                }
                self.seed(row, true).await
            }
            Step::Seeded => {
                if !on {
                    if self.cancelled(row) {
                        return self.cancel(row).await;
                    }
                    if e2e.is_none() {
                        return Ok(Progress::Done);
                    }
                    let at = now_ms().max(0) as u64;
                    if !workspace
                        .switch_row_on(&row.kind, &row.id, at)
                        .map_err(|e| e.to_string())?
                    {
                        return Err("the row wasn't switched".into());
                    }
                }
                row.switched_at = Some(now_ms());
                row.state = Step::Switched.as_str().into();
                // This host's own client follows at once, for every doc of
                // the row.
                let doc_host = self.doc_host()?;
                for doc_id in cypher_proto::rooms::room_doc_ids(&row.kind, &row.id) {
                    doc_host.recheck_room(&doc_id);
                }
                self.wake();
                Ok(Progress::Next)
            }
            Step::Switched => {
                row.state = Step::Draining.as_str().into();
                Ok(Progress::Next)
            }
            Step::Draining => self.drain(row).await,
            Step::Stubbed => {
                let _ = self.inner.store.mark_stub_posted(&row.id);
                Ok(Progress::Done)
            }
        }
    }

    fn row_exists(&self, kind: &str, id: &str) -> bool {
        match kind {
            KIND_CHATS => self.inner.workspace.chat(id).ok().flatten().is_some(),
            _ => self.inner.workspace.record::<Value>(kind, id).is_some(),
        }
    }

    /// §9.3 step 3: the doc at version V, sealed, as the `e2e1` checkpoint.
    /// `caught_up`: wait until this host's `chat2` client has everything the
    /// room has (always, before a switch). Without it (a doc whose row
    /// switched before the doc followed: its client has left `chat2`), the
    /// seed is this host's copy and the drain forwards every `chat2` row.
    async fn seed(&self, row: &mut ConversionRow, caught_up: bool) -> Result<Progress, String> {
        let doc_host = &self.doc_host()?;
        let handle = doc_host.open(&row.id).map_err(|e| e.to_string())?;
        let cursor = if caught_up {
            // Caught up on chat2 first: the seed must hold what the room has.
            let Some((room, stats)) = doc_host.room_stats(&row.id) else {
                return Ok(Progress::Wait(Duration::from_millis(500)));
            };
            if room != "chat2" || !stats.server_known || stats.cursor < stats.head_seq {
                return Ok(Progress::Wait(Duration::from_millis(500)));
            }
            stats.cursor
        } else {
            0
        };
        let doc = handle.doc().doc();
        let version = doc.oplog_vv();
        let snapshot = handle.doc().export_snapshot().map_err(|e| e.to_string())?;
        drop(handle);
        let cipher = self.cipher(&row.id);
        if !cipher.can_write() {
            return Err("no key for the chat yet".into());
        }
        let rooms = self.rooms();
        let state = rooms.pull(E2E1, &row.id, AFTER_EVERYTHING).await?;
        let seeded = state.checkpoint_size > 0
            && cipher
                .open_frontier(state.checkpoint_seq, &state.frontier)
                .ok()
                .and_then(|open| loro::VersionVector::decode(&open.frontier).ok())
                .is_some_and(|vv| vv.includes_vv(&version));
        if !seeded {
            let sealed = cipher
                .seal_checkpoint(state.head_seq, &version.encode(), &snapshot)
                .ok_or("no key for the chat yet")?;
            rooms
                .post_checkpoint(E2E1, &row.id, state.head_seq, sealed.body, &sealed.frontier)
                .await?;
        }
        row.seeded_version = Some(version.encode());
        row.drain_cursor = cursor;
        row.state = Step::Seeded.as_str().into();
        Ok(Progress::Next)
    }

    /// Before `row` switches: seed each other doc of the row this host
    /// holds into its `e2e1` room, and leave it a conversion of its own
    /// (seeded; [`Self::step_owned_doc`] takes it from there). `Some` while
    /// one of them waits for its `chat2` client.
    async fn seed_owned_docs(&self, row: &ConversionRow) -> Result<Option<Progress>, String> {
        let doc_host = self.doc_host()?;
        for doc_id in owned_docs(&row.kind, &row.id) {
            if !doc_host.has_doc(&doc_id)
                || self.inner.store.stub_posted(&doc_id).unwrap_or(false)
                || self
                    .inner
                    .store
                    .conversion(&row.kind, &doc_id)
                    .ok()
                    .flatten()
                    .is_some()
            {
                continue;
            }
            let mut doc = owned_doc_row(&row.kind, &row.id, &doc_id);
            match self.seed(&mut doc, true).await? {
                Progress::Next => {
                    tracing::info!(kind = %row.kind, row = %row.id, doc = %doc_id,
                        "e2e: a doc of the row seeded; it follows the row's switch");
                    self.save(&doc);
                }
                wait => return Ok(Some(wait)),
            }
        }
        Ok(None)
    }

    /// One step of the conversion of `owner_kind/owner_id`'s doc `row.id`
    /// (not the row's own doc): seeded before the row switched (or, for a
    /// row that switched without it, from this host's copy), then the
    /// switch's wait, the drain and the stub, as a chat's.
    async fn step_owned_doc(
        &self,
        row: &mut ConversionRow,
        step: Step,
        owner_kind: &str,
        owner_id: &str,
    ) -> Result<Progress, String> {
        let workspace = &self.inner.workspace;
        let Some(e2e) = workspace.row_e2e(owner_kind, owner_id) else {
            // The row's conversion was given up (or the row is gone): the
            // doc stays where it is, and its seed goes.
            if self
                .inner
                .store
                .conversion(owner_kind, owner_id)
                .ok()
                .flatten()
                .is_some()
            {
                return Ok(Progress::Wait(Duration::from_millis(200)));
            }
            self.rooms().reset(E2E1, &row.id).await?;
            return Ok(Progress::Done);
        };
        let on = e2e.state == cypher_e2e::RowState::On;
        match step {
            Step::Requested | Step::Keyed => {
                if !on {
                    // Seeded with the row, before its switch.
                    return Ok(Progress::Wait(Duration::from_millis(200)));
                }
                self.seed(row, false).await
            }
            Step::Seeded => {
                if !on {
                    return Ok(Progress::Wait(Duration::from_millis(200)));
                }
                row.switched_at = Some(now_ms());
                row.state = Step::Switched.as_str().into();
                self.doc_host()?.recheck_room(&row.id);
                Ok(Progress::Next)
            }
            Step::Switched => {
                row.state = Step::Draining.as_str().into();
                Ok(Progress::Next)
            }
            Step::Draining => self.drain(row).await,
            Step::Stubbed => {
                let _ = self.inner.store.mark_stub_posted(&row.id);
                Ok(Progress::Done)
            }
        }
    }

    /// §9.3 step 5: forward what arrives in `chat2` after the seed into
    /// `e2e1`, then post the stub once the room is quiet.
    async fn drain(&self, row: &mut ConversionRow) -> Result<Progress, String> {
        let options = &self.inner.options;
        let switched = row.switched_at.unwrap_or_else(now_ms);
        let rooms = self.rooms();
        let mut stubbed = false;
        if row.drain {
            let cipher = self.cipher(&row.id);
            let device = self.inner.workspace.device_id().to_string();
            loop {
                let pull = rooms.pull("chat2", &row.id, row.drain_cursor).await?;
                if pull.stub {
                    stubbed = true; // posted before a restart
                    break;
                }
                let mut forwarded = 0usize;
                for straggler in &pull.rows {
                    if straggler.seq <= row.drain_cursor {
                        continue;
                    }
                    let batch = format!("cv-{}", straggler.seq);
                    let sealed = cipher
                        .seal_row(&batch, &device, &straggler.bytes)
                        .ok_or("no key for the chat")?;
                    rooms.push_row(E2E1, &row.id, &batch, sealed).await?;
                    if let Ok(handle) = self.doc_host()?.open(&row.id)
                        && let Err(err) = handle.doc().doc().import(&straggler.bytes)
                    {
                        tracing::warn!(row = %row.id, error = %err,
                            "e2e: a drained row didn't import here");
                    }
                    row.drain_cursor = straggler.seq;
                    row.last_row_at = Some(now_ms());
                    forwarded += 1;
                }
                if forwarded > 0 {
                    tracing::info!(row = %row.id, forwarded, cursor = row.drain_cursor,
                        "e2e: drained rows from chat2 into e2e1");
                    self.save(row);
                }
                if pull.done {
                    break;
                }
            }
            let now = now_ms();
            let since_switch = Duration::from_millis((now - switched).max(0) as u64);
            let last = row.last_row_at.unwrap_or(switched).max(switched);
            let quiet = Duration::from_millis((now - last).max(0) as u64);
            let finished = stubbed
                || since_switch >= options.drain_max
                || (since_switch >= options.drain_min && quiet >= options.drain_quiet);
            if !finished {
                let until_min = options.drain_min.saturating_sub(since_switch);
                let until_quiet = options.drain_quiet.saturating_sub(quiet);
                let wait = until_min.max(until_quiet).min(options.poll);
                return Ok(Progress::Wait(wait.max(Duration::from_millis(50))));
            }
        }
        self.post_stub(row).await?;
        row.state = Step::Stubbed.as_str().into();
        Ok(Progress::Next)
    }

    /// §9.3 step 6, §5.2: the stub, advertising the old doc's version vector
    /// merged with the stub's, so a shipped phone holding the plaintext copy
    /// believes the room has everything and sends nothing up again.
    async fn post_stub(&self, row: &ConversionRow) -> Result<(), String> {
        let created_at = match row.kind.as_str() {
            KIND_CHATS => self
                .inner
                .workspace
                .chat(&row.id)
                .ok()
                .flatten()
                .map(|chat| chat.created_at.timestamp_millis())
                .unwrap_or(0),
            _ => {
                let owner = owned_doc_of(row).map_or_else(|| row.id.clone(), |(_, id)| id);
                self.inner
                    .workspace
                    .record::<MemoryStore>(KIND_MEMORY_STORES, &owner)
                    .map(|store| store.created_at)
                    .unwrap_or(0)
            }
        };
        let (snapshot, stub_frontier) =
            cypher_doc::e2e_stub(&row.id, created_at).map_err(|e| e.to_string())?;
        let mut frontier =
            loro::VersionVector::decode(&stub_frontier).map_err(|e| e.to_string())?;
        if let Some(seeded) = row
            .seeded_version
            .as_deref()
            .and_then(|bytes| loro::VersionVector::decode(bytes).ok())
        {
            frontier.merge(&seeded);
        }
        if let Ok(handle) = self.doc_host()?.open(&row.id) {
            frontier.merge(&handle.doc().doc().oplog_vv());
        }
        self.inner
            .e2e
            .edge
            .post_stub(&row.id, &snapshot, &frontier.encode())
            .await?;
        let _ = self.inner.store.mark_stub_posted(&row.id);
        tracing::info!(row = %row.id, "e2e: stub posted; the plaintext room is wiped");
        Ok(())
    }

    // ── a workspace ────────────────────────────────────────────────────────

    /// The workspace's chats in conversion order (§9.4): closed topics,
    /// then threads, then the current topic. A legacy doc cut into ranges is
    /// one chat. Each with whether it is immutable (a closed topic: no
    /// drain).
    fn workspace_chats(&self, bot_id: &str) -> Vec<(String, bool)> {
        let workspace = &self.inner.workspace;
        let Some(bot) = workspace.bot(bot_id).ok().flatten() else {
            return Vec::new();
        };
        let mut segments: Vec<BotSegment> = workspace
            .records::<BotSegment>(KIND_BOT_SEGMENTS)
            .into_iter()
            .filter(|segment| segment.bot_id == bot_id)
            .collect();
        segments.sort_by_key(|segment| segment.seq);
        let mut out: Vec<(String, bool)> = Vec::new();
        let push = |id: &str, closed: bool, out: &mut Vec<(String, bool)>| {
            if id != bot.chat_id && !out.iter().any(|(known, _)| known == id) {
                out.push((id.to_string(), closed));
            }
        };
        for segment in &segments {
            if segment.state == SegmentState::Closed {
                push(&segment.chat_id, true, &mut out);
            }
        }
        let mut chats: Vec<cypher_proto::Chat> = workspace
            .read_chats()
            .unwrap_or_default()
            .into_iter()
            .filter(|chat| {
                chat.bot
                    .as_ref()
                    .is_some_and(|marker| marker.bot_id == bot_id)
            })
            .collect();
        chats.sort_by_key(|chat| chat.created_at);
        for chat in &chats {
            let closed = chat
                .bot
                .as_ref()
                .is_some_and(|marker| marker.thread == BotThread::Segment);
            if closed {
                push(&chat.id, true, &mut out);
            }
        }
        for chat in &chats {
            push(&chat.id, false, &mut out);
        }
        out.push((bot.chat_id.clone(), false));
        out
    }

    async fn step_workspace(
        &self,
        row: &mut ConversionRow,
        step: Step,
    ) -> Result<Progress, String> {
        let workspace = &self.inner.workspace;
        let bot_id = row.id.clone();
        let Some(bot) = workspace.bot(&bot_id).map_err(|e| e.to_string())? else {
            return Ok(Progress::Done); // deleted
        };
        let e2e = workspace.row_e2e(KIND_BOTS, &bot_id);
        let on = e2e
            .as_ref()
            .is_some_and(|e2e| e2e.state == cypher_e2e::RowState::On);
        let members = self.workspace_chats(&bot_id);
        let parent = format!("bots/{bot_id}");
        let children: Vec<ConversionRow> = self
            .inner
            .store
            .conversions()
            .unwrap_or_default()
            .into_iter()
            .filter(|child| child.parent.as_deref() == Some(parent.as_str()))
            .collect();
        // Once one of its chats switched there is no way back (§9.3): the
        // workspace row remembers it (`switched_at`), its chats' rows are
        // gone once they are done.
        if row.switched_at.is_none()
            && children
                .iter()
                .any(|child| Step::parse(&child.state).is_some_and(|s| s >= Step::Switched))
        {
            row.switched_at = Some(now_ms());
            self.save(row);
        }
        // Cancel: the owner withdrew the request on the chat it was made on
        // (`parent` = `chats/{id}`; the current topic may have moved on
        // since), before any of its chats switched.
        let requested_on = row
            .parent
            .as_deref()
            .and_then(|parent| parent.strip_prefix("chats/"))
            .unwrap_or(&bot.chat_id)
            .to_string();
        if !on && row.switched_at.is_none() && !workspace.encrypt_requested(&requested_on) {
            tracing::info!(workspace = %bot_id, "e2e: workspace conversion cancelled");
            for child in &children {
                self.cancel(child).await?;
                let _ = self.inner.store.delete_conversion(&child.kind, &child.id);
            }
            workspace
                .clear_row_e2e(KIND_BOTS, &bot_id)
                .map_err(|e| e.to_string())?;
            return Ok(Progress::Done);
        }
        match step {
            Step::Requested => {
                if on {
                    return Ok(Progress::Done);
                }
                let e2e = match e2e {
                    Some(e2e) => e2e,
                    None => {
                        let minted = self
                            .inner
                            .e2e
                            .keyring
                            .mint_converting(KIND_BOTS, &bot_id)
                            .ok_or("This device doesn't hold the key.")?;
                        if !workspace.set_row_e2e(KIND_BOTS, &bot_id, &minted) {
                            return Err("the workspace's key wasn't written".into());
                        }
                        minted
                    }
                };
                row.ck_id = e2e.keys.last().map(|key| hex(&key.id));
                row.state = Step::Keyed.as_str().into();
                Ok(Progress::Next)
            }
            Step::Keyed | Step::Seeded => {
                // One chat at a time up to its switch; drains overlap.
                for (chat_id, closed) in &members {
                    if workspace.chat_encrypted(chat_id) {
                        continue;
                    }
                    let hosted = workspace
                        .chat(chat_id)
                        .ok()
                        .flatten()
                        .is_some_and(|chat| chat.device_id == workspace.device_id());
                    if !hosted {
                        tracing::warn!(workspace = %bot_id, chat = %chat_id,
                            "e2e: a workspace chat is hosted elsewhere; it stays as it is");
                        continue;
                    }
                    match children.iter().find(|child| &child.id == chat_id) {
                        Some(_) => return Ok(Progress::Wait(Duration::from_millis(200))),
                        None => {
                            let mut child = ConversionRow::new(KIND_CHATS, chat_id, !closed);
                            child.parent = Some(parent.clone());
                            tracing::info!(workspace = %bot_id, chat = %chat_id, closed,
                                "e2e: converting the workspace's next chat");
                            self.save(&child);
                            self.wake();
                            return Ok(Progress::Wait(Duration::ZERO));
                        }
                    }
                }
                // Every chat switched: the workspace itself, its name and
                // every record (§9.4 steps 3–4).
                if !on {
                    let at = now_ms().max(0) as u64;
                    if !workspace
                        .switch_row_on(KIND_BOTS, &bot_id, at)
                        .map_err(|e| e.to_string())?
                    {
                        return Err("the workspace wasn't switched".into());
                    }
                }
                row.switched_at = Some(now_ms());
                row.state = Step::Switched.as_str().into();
                Ok(Progress::Next)
            }
            Step::Switched | Step::Draining | Step::Stubbed => Ok(Progress::Done),
        }
    }

    // ── memory stores (§9.5) ───────────────────────────────────────────────

    /// Make `store_id` encrypted before a write from an encrypted chat or
    /// workspace lands in it: on its host, convert it now up to the switch
    /// (and wait for this device's room to follow); elsewhere, ask its host
    /// and refuse the write until it is done.
    pub async fn encrypt_store_before_write(&self, store_id: &str) -> Result<(), String> {
        let workspace = &self.inner.workspace;
        if workspace.doc_encrypted(store_id) {
            return Ok(());
        }
        let Some(store) = workspace.record::<MemoryStore>(KIND_MEMORY_STORES, store_id) else {
            return Err("the memory store has no row yet".into());
        };
        if store.host_device_id != workspace.device_id() {
            let _ = workspace.update_record(
                KIND_MEMORY_STORES,
                store_id,
                serde_json::from_value(serde_json::json!({ "encryptRequestedAt": now_ms() }))
                    .unwrap_or_default(),
            );
            return Err(
                "This memory is being encrypted by the device that keeps it; try again once it is online."
                    .into(),
            );
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            {
                let _active = self.inner.active.lock().await;
                let row = match self.inner.store.conversion(KIND_MEMORY_STORES, store_id) {
                    Ok(Some(row)) => row,
                    _ => {
                        let row = ConversionRow::new(KIND_MEMORY_STORES, store_id, true);
                        self.save(&row);
                        row
                    }
                };
                let past_switch =
                    Step::parse(&row.state).is_some_and(|step| step >= Step::Switched);
                if !past_switch {
                    let wait = self.advance_until_switched(row).await;
                    if let Some(Err(err)) = wait {
                        return Err(err);
                    }
                }
            }
            if workspace.doc_encrypted(store_id) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("the memory store couldn't be encrypted in time".into());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // This device's own client must have left `chat2` before the write.
        while tokio::time::Instant::now() < deadline {
            match self.doc_host()?.room_stats(store_id) {
                Some(("chat2", _)) => {
                    self.doc_host()?.recheck_room(store_id);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                _ => break,
            }
        }
        self.wake();
        Ok(())
    }

    /// Step a store conversion until it switched, waited on, or failed.
    async fn advance_until_switched(&self, mut row: ConversionRow) -> Option<Result<(), String>> {
        for _ in 0..64 {
            let step = Step::parse(&row.state)?;
            if step >= Step::Switched {
                return Some(Ok(()));
            }
            match self.step(&mut row).await {
                Ok(Progress::Next) => {
                    row.attempts = 0;
                    row.last_error = None;
                    self.save(&row);
                }
                Ok(Progress::Wait(wait)) => {
                    self.save(&row);
                    tokio::time::sleep(wait.min(Duration::from_millis(500))).await;
                }
                Ok(Progress::Done) => {
                    let _ = self.inner.store.delete_conversion(&row.kind, &row.id);
                    return Some(Ok(()));
                }
                Err(err) => {
                    row.attempts += 1;
                    row.last_error = Some(err.clone());
                    row.next_at =
                        now_ms() + self.inner.options.retry_after(row.attempts).as_millis() as i64;
                    self.save(&row);
                    return Some(Err(err));
                }
            }
        }
        None
    }
}

// ── a row's other docs ───────────────────────────────────────────────────────

/// The docs `kind/id` owns besides its own (a memory store's archive), by
/// the room-owner table.
fn owned_docs(kind: &str, id: &str) -> Vec<String> {
    cypher_proto::rooms::room_doc_ids(kind, id)
        .into_iter()
        .filter(|doc_id| doc_id != id)
        .collect()
}

/// The conversion of `kind/id`'s doc `doc_id`: same kind, the doc's id,
/// `parent` = `{kind}/{id}`.
fn owned_doc_row(kind: &str, id: &str, doc_id: &str) -> ConversionRow {
    let mut row = ConversionRow::new(kind, doc_id, true);
    row.parent = Some(format!("{kind}/{id}"));
    row
}

/// The row a doc conversion belongs to ([`owned_doc_row`]): `None` for a
/// row's own conversion (and a workspace's chats, `parent` = `bots/…`).
fn owned_doc_of(row: &ConversionRow) -> Option<(String, String)> {
    let (kind, id) = row.parent.as_deref()?.split_once('/')?;
    (kind == row.kind && kind != KIND_BOTS && owned_docs(kind, id).contains(&row.id))
        .then(|| (kind.to_string(), id.to_string()))
}

// ── the rooms over HTTP ──────────────────────────────────────────────────────

/// One `GET /{room}/{id}/rows` answer.
struct Pull {
    head_seq: u64,
    checkpoint_seq: u64,
    checkpoint_size: u64,
    frontier: Vec<u8>,
    stub: bool,
    rows: Vec<PulledRow>,
    /// `rowsDone` arrived: nothing more after the last row.
    done: bool,
}

struct PulledRow {
    seq: u64,
    bytes: Vec<u8>,
}

struct RoomHttp<'a> {
    http: &'a reqwest::Client,
    edge: &'a EdgeConfig,
    device: &'a str,
}

impl RoomHttp<'_> {
    fn url(&self, room: &str, id: &str, sub: &str) -> String {
        format!("{}/{room}/{id}/{sub}", self.edge.url.trim_end_matches('/'))
    }

    async fn bearer(&self) -> Result<String, String> {
        self.edge
            .bearer()
            .await
            .ok_or_else(|| "signed out".to_string())
    }

    async fn pull(&self, room: &str, id: &str, after: u64) -> Result<Pull, String> {
        let response = self
            .http
            .get(self.url(room, id, "rows"))
            .query(&[
                ("after", after.to_string()),
                ("device", self.device.to_string()),
                ("excludeOwn", "0".to_string()),
            ])
            .bearer_auth(self.bearer().await?)
            .send()
            .await
            .map_err(|e| format!("couldn't reach the server ({e})"))?;
        if !response.status().is_success() {
            return Err(format!("{room} pull answered {}", response.status()));
        }
        let body = response.bytes().await.map_err(|e| e.to_string())?;
        parse_pull(&body)
    }

    async fn post_checkpoint(
        &self,
        room: &str,
        id: &str,
        seq_covered: u64,
        body: Vec<u8>,
        frontier: &[u8],
    ) -> Result<(), String> {
        let response = self
            .http
            .post(self.url(room, id, "checkpoint"))
            .query(&[("seqCovered", seq_covered.to_string())])
            .bearer_auth(self.bearer().await?)
            .header(
                "x-chat2-frontier",
                base64::engine::general_purpose::STANDARD.encode(frontier),
            )
            .body(body)
            .send()
            .await
            .map_err(|e| format!("couldn't reach the server ({e})"))?;
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            return Err(format!("{room} checkpoint answered {status} {text}"));
        }
        Ok(())
    }

    async fn push_row(
        &self,
        room: &str,
        id: &str,
        batch: &str,
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        let response = self
            .http
            .post(self.url(room, id, "rows"))
            .query(&[("batchId", batch), ("device", self.device)])
            .bearer_auth(self.bearer().await?)
            .body(bytes)
            .send()
            .await
            .map_err(|e| format!("couldn't reach the server ({e})"))?;
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            return Err(format!("{room} push answered {status} {text}"));
        }
        Ok(())
    }

    /// `POST /{room}/{id}/reset`; a room nobody claimed (404) is already
    /// empty.
    async fn reset(&self, room: &str, id: &str) -> Result<(), String> {
        let response = self
            .http
            .post(self.url(room, id, "reset"))
            .bearer_auth(self.bearer().await?)
            .send()
            .await
            .map_err(|e| format!("couldn't reach the server ({e})"))?;
        if response.status().is_success() || response.status().as_u16() == 404 {
            return Ok(());
        }
        Err(format!("{room} reset answered {}", response.status()))
    }
}

/// The length-prefixed frames of an HTTPS pull: `state`, rows, `rowsDone`.
fn parse_pull(body: &[u8]) -> Result<Pull, String> {
    let mut frames = Vec::new();
    let mut offset = 0usize;
    while offset < body.len() {
        if body.len() - offset < 4 {
            return Err("pull: truncated frame length".into());
        }
        let len =
            u32::from_le_bytes(body[offset..offset + 4].try_into().expect("4 bytes")) as usize;
        offset += 4;
        if len == 0 || len > body.len() - offset {
            return Err("pull: truncated frame".into());
        }
        let frame = wire::decode(&body[offset..offset + len]).ok_or("pull: malformed frame")?;
        frames.push(frame);
        offset += len;
    }
    let mut frames = frames.into_iter();
    let state = frames.next().ok_or("pull: no state")?;
    if state.kind != frame_type::STATE {
        return Err("pull: state is not first".into());
    }
    let number = |key: &str| state.header.get(key).and_then(Value::as_u64).unwrap_or(0);
    let mut pull = Pull {
        head_seq: number("headSeq"),
        checkpoint_seq: number("checkpointSeq"),
        checkpoint_size: number("checkpointSize"),
        frontier: state.payload.clone(),
        stub: state.header.get("stub").is_some_and(|v| !v.is_null()),
        rows: Vec::new(),
        done: false,
    };
    for frame in frames {
        match frame.kind {
            frame_type::ROW => pull.rows.push(PulledRow {
                seq: frame.header.get("seq").and_then(Value::as_u64).unwrap_or(0),
                bytes: frame.payload,
            }),
            frame_type::ROWS_DONE => pull.done = true,
            _ => {}
        }
    }
    Ok(pull)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(kind: u8, header: serde_json::Value, payload: &[u8]) -> Vec<u8> {
        let frame = wire::encode(kind, &header, payload);
        let mut out = (frame.len() as u32).to_le_bytes().to_vec();
        out.extend(frame);
        out
    }

    #[test]
    fn a_pull_reads_state_rows_and_the_end() {
        let mut body = frame(
            frame_type::STATE,
            serde_json::json!({"headSeq": 9, "checkpointSeq": 4, "checkpointSize": 10, "stub": "e2e1"}),
            b"vv",
        );
        body.extend(frame(frame_type::ROW, serde_json::json!({"seq": 5}), b"r5"));
        body.extend(frame(
            frame_type::ROWS_DONE,
            serde_json::json!({"headSeq": 9}),
            b"",
        ));
        let pull = parse_pull(&body).unwrap();
        assert_eq!(
            (pull.head_seq, pull.checkpoint_seq, pull.checkpoint_size),
            (9, 4, 10)
        );
        assert!(pull.stub && pull.done);
        assert_eq!(pull.frontier, b"vv");
        assert_eq!(pull.rows.len(), 1);
        assert_eq!(
            (pull.rows[0].seq, pull.rows[0].bytes.as_slice()),
            (5, &b"r5"[..])
        );
        // A capped answer has no `rowsDone`.
        let body = frame(frame_type::STATE, serde_json::json!({"headSeq": 1}), b"");
        let pull = parse_pull(&body).unwrap();
        assert!(!pull.done && !pull.stub);
        assert!(parse_pull(&body[..3]).is_err());
    }

    #[test]
    fn steps_round_trip_and_order() {
        for step in [
            Step::Requested,
            Step::Keyed,
            Step::Seeded,
            Step::Switched,
            Step::Draining,
            Step::Stubbed,
        ] {
            assert_eq!(Step::parse(step.as_str()), Some(step));
        }
        assert!(Step::Seeded < Step::Switched);
        assert_eq!(Step::parse("done"), None);
    }

    #[test]
    fn retries_back_off_then_stay_hourly() {
        let options = ConvertOptions::default();
        assert_eq!(options.retry_after(1), Duration::from_secs(60));
        assert_eq!(options.retry_after(2), Duration::from_secs(900));
        assert_eq!(options.retry_after(3), Duration::from_secs(3600));
        assert_eq!(options.retry_after(9), Duration::from_secs(3600));
    }
}
