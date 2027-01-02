//! A workspace chat in topics (docs/design/workspace-segments.md): the host
//! side. Each topic is a chat of its own; the index is `botSegments` rows,
//! the owner's decisions `botDecisions` rows, both written here only (a
//! decision's `edit`/`undo` are the owner's).
//!
//! The topics host (one loop per engine, [`Bots::start_topics_host`]) looks
//! at every workspace this device hosts once a minute and whenever its rows
//! or session rows change: it finishes a rollover a killed engine left
//! half-done (the progress file `<store>/topics/<botId>.json` and the rows
//! say where), gives an existing chat its first row or cuts it into topics
//! ([`migrate`]), rolls the current topic over when a trigger is due
//! ([`rollover`]), runs the close passes ([`summary`]) and retires old
//! decisions ([`decisions`]). Every step takes an explicit `now`
//! ([`Bots::topics_tick_at`]), so tests drive the clock.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use cypher_proto::{self as p, Bot, BotSegment, Chat, NoticeLevel};

use super::Bots;
use crate::EngineError;
use crate::host::workspace_host::WorkspaceHost;
use crate::util::lock;

mod decisions;
mod digest;
mod forward;
mod migrate;
mod parallel;
mod recall;
mod rollover;
mod search;
mod summary;

pub use search::{SearchHit, SearchParams, SearchReply};
pub use summary::FINISH_TOPIC_TOOL;

pub(crate) use digest::turn_block_head;
pub(crate) use forward::{ForwardAction, forward_action};
pub(crate) use recall::RECALL_HEAD;

pub(crate) fn recall_block_head() -> &'static str {
    RECALL_HEAD
}

/// How often the host looks without being woken.
const TICK: Duration = Duration::from_secs(60);

/// The text of the post that opens a topic, for shipped clients only (new
/// ones draw a divider instead).
pub const TOPIC_POST_TEXT: &str = "New topic. The earlier conversation is in this workspace's \
                                   history; the latest Cypher shows it here.";

/// `GetTopicDigest`'s reply.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DigestReply {
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_at: Option<i64>,
}

/// One range of `PreviewTopicCut`'s reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRange {
    pub n: u32,
    pub first_at: i64,
    pub last_at: i64,
    pub entries: u32,
    pub owner_messages: u32,
    pub bytes: u64,
    pub first_owner_message: Option<String>,
}

/// `PreviewTopicCut`'s reply.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewReply {
    pub ranges: Vec<PreviewRange>,
}

/// Where a test stops a rollover or a migration, as if the engine were
/// killed right after that step (§3.4 steps 2–7, §9.3 steps 2–4).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopicFault {
    RolloverAfter(u8),
    MigrationAfter(u8),
}

/// The owner's `/topic`, waiting for the chat to be quiet.
#[derive(Debug, Clone)]
pub(super) struct OwnerRequest {
    pub chat_id: String,
    /// The text after `/topic`: the new topic's first message.
    pub first: Option<String>,
    /// The `/topic` message's id (it doesn't count as pending).
    pub message_id: Option<String>,
}

/// The host's in-memory topic state.
#[derive(Default)]
pub(super) struct TopicsState {
    /// Serializes topic lifecycle mutations (open, archive, rollover,
    /// migration) without being held across slow network I/O or close passes.
    pub run: tokio::sync::Mutex<()>,
    /// Serializes background close passes (`tend_passes`) independently of
    /// [`Self::run`] so slow doc syncs or pass-chat teardown never block manual
    /// topic open/archive RPCs.
    pub passes_run: tokio::sync::Mutex<()>,
    pub wake: Notify,
    /// `/topic` requests by topic chat id.
    pub requests: Mutex<HashMap<String, OwnerRequest>>,
    pub fault: Mutex<Option<TopicFault>>,
    /// A doc's size by its version (chat id → (version, bytes)).
    pub sizes: Mutex<HashMap<String, (String, u64)>>,
    /// Closed topics whose seal checkpoint is currently running in a background
    /// archive finisher (skipped by `retry_seals` to avoid duplicate uploads).
    pub sealing: Mutex<HashSet<String>>,
    /// Closed topics whose seal checkpoint was retried in this run.
    pub seal_tried: Mutex<HashSet<String>>,
    /// One digest file update at a time.
    pub digest_lock: Mutex<()>,
    /// Tests: the host loop looks only when asked ([`Bots::topics_tick_at`]).
    pub held: std::sync::atomic::AtomicBool,
    /// Tests: runs inside a failed close pass's settling, after it read the
    /// topic row and before it writes it ([`Bots::set_topic_pass_failed_hook`]).
    pub pass_failed_hook: Mutex<Option<PassFailedHook>>,
    /// Tests: intercepts `seal_checkpoint` calls to test slow or blocked
    /// background checkpoint uploads deterministically.
    pub seal_checkpoint_hook: Mutex<Option<SealCheckpointHook>>,
}

/// What [`TopicsState::pass_failed_hook`] runs, given the topic's id.
pub type PassFailedHook = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// Test hook replacing [`crate::host::doc_host::DocHost::seal_checkpoint`].
pub type SealCheckpointHook = std::sync::Arc<
    dyn Fn(String) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<u64>> + Send>>
        + Send
        + Sync,
>;

impl Bots {
    /// `<store>/topics`: progress files, digests, grants seeds.
    pub(super) fn topics_dir(&self) -> PathBuf {
        self.inner.root.with_file_name("topics")
    }

    /// Start the topics host (needs a tokio runtime).
    pub(super) fn start_topics_host(&self) {
        let bots = self.clone();
        let cancel = self.hosts_cancelled();
        self.keep_host_task(tokio::spawn(async move {
            bots.run_topics_host(cancel).await;
        }));
    }

    async fn run_topics_host(&self, cancel: tokio_util::sync::CancellationToken) {
        let workspace = self.inner.workspace.clone();
        let mut records = workspace.watch_bot_records();
        let mut bot_rows = workspace.watch_bots();
        let mut sessions = workspace.watch_session_rows();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if !self
                .inner
                .topics
                .held
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                self.topics_tick_at(p::now_ms()).await;
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
                changed = records.changed() => if changed.is_err() { return },
                changed = bot_rows.changed() => if changed.is_err() { return },
                changed = sessions.changed() => if changed.is_err() { return },
                () = self.inner.topics.wake.notified() => {}
            }
            // Let a burst of writes land first.
            tokio::time::sleep(Duration::from_millis(500)).await;
            records.borrow_and_update();
            bot_rows.borrow_and_update();
            sessions.borrow_and_update();
        }
    }

    /// One look at every workspace this device hosts, at `now` (epoch ms).
    pub async fn topics_tick_at(&self, now: i64) {
        let bots: Vec<Bot> = {
            let workspace = &self.inner.workspace;
            workspace
                .read_bots()
                .unwrap_or_default()
                .into_iter()
                .filter(|bot| bot.host_device_id == workspace.device_id())
                .collect()
        };
        let mut unsealed: Vec<(String, String)> = Vec::new();
        let mut faulted = false;
        {
            let _one = self.inner.topics.run.lock().await;
            for bot in &bots {
                match self.tend_topics(bot, now).await {
                    Ok(candidates) => unsealed.extend(candidates),
                    Err(err) => {
                        if err.to_string() == rollover::FAULT {
                            faulted = true;
                            break;
                        }
                        tracing::warn!(bot = %bot.id, error = %err, "topics: tending failed");
                    }
                }
                self.retire_decisions(&bot.id);
            }
            if !faulted {
                self.sweep_topic_orphans();
            }
        }
        if faulted {
            return;
        }
        // Perform network checkpoint sealing outside `topics.run` so slow Edge
        // uploads never stall manual `ArchiveWorkspaceTopic` / `OpenWorkspaceTopic`.
        self.retry_seals_unlocked(unsealed).await;
        // Close passes touch only already-closed segments and are serialized by
        // `passes_run`, so `ensure_topic_doc` and `drop_pass_chat` never hold
        // `topics.run`.
        if let Err(err) = self.tend_passes(now).await {
            tracing::warn!(error = %err, "topics: close pass failed");
        }
    }

    /// Tests: stop the next rollover or migration after a step.
    #[doc(hidden)]
    pub fn set_topic_fault(&self, fault: Option<TopicFault>) {
        *lock(&self.inner.topics.fault) = fault;
    }

    /// Tests: run `hook` while a failed close pass settles, between its read
    /// of the topic row and its write: a write that lands there (the pass's
    /// own `finish_topic`, the owner's retry) is one the settling must not
    /// overwrite.
    #[doc(hidden)]
    pub fn set_topic_pass_failed_hook(&self, hook: Option<PassFailedHook>) {
        *lock(&self.inner.topics.pass_failed_hook) = hook;
    }

    /// Tests: intercept `seal_checkpoint` calls for closed topics.
    #[doc(hidden)]
    pub fn set_seal_checkpoint_hook(&self, hook: Option<SealCheckpointHook>) {
        *lock(&self.inner.topics.seal_checkpoint_hook) = hook;
    }

    /// Seal a closed topic's doc checkpoint (delegating to test hook when set).
    pub(super) async fn seal_topic_checkpoint(&self, chat_id: &str) -> Option<u64> {
        let hook = lock(&self.inner.topics.seal_checkpoint_hook).clone();
        if let Some(hook) = hook {
            return hook(chat_id.to_string()).await;
        }
        self.inner.doc_host.seal_checkpoint(chat_id).await
    }

    /// Tests: keep the host loop from looking by itself (explicit ticks
    /// still run).
    #[doc(hidden)]
    pub fn hold_topics_host(&self, held: bool) {
        self.inner
            .topics
            .held
            .store(held, std::sync::atomic::Ordering::Relaxed);
    }

    /// Wake the topics host now.
    pub(super) fn wake_topics(&self) {
        self.inner.topics.wake.notify_one();
    }

    /// One workspace: finish what a killed engine left, give the chat its
    /// first row (or cut it into topics), then roll over when due. Returns any
    /// unsealed closed `(segment_id, chat_id)` pairs to seal outside
    /// `topics.run`.
    async fn tend_topics(&self, bot: &Bot, now: i64) -> Result<Vec<(String, String)>, EngineError> {
        if let Some(progress) = self.read_progress(&bot.id) {
            self.resume(bot, progress, now).await?;
            return Ok(Vec::new());
        }
        let rows = segments(&self.inner.workspace, &bot.id);
        if let Some(closing) = rows.iter().find(|s| s.state == p::SegmentState::Closing) {
            self.resume_from_rows(bot, closing.clone(), now).await?;
            return Ok(Vec::new());
        }
        let Some(chat) = self.inner.workspace.chat(&bot.chat_id)? else {
            return Ok(Vec::new());
        };
        if chat.device_id != self.device_id() {
            return Ok(Vec::new());
        }
        if !rows.iter().any(|s| s.id == bot.chat_id) {
            self.first_topic(bot, &chat, &rows, now).await?;
            return Ok(Vec::new());
        }
        let mut unsealed = self.unsealed_candidates(&rows);
        unsealed.extend(self.roll_if_due(bot, &rows, now).await?);
        Ok(unsealed)
    }

    /// The `/topic` command in `chat_id` (docs/design/workspace-segments.md
    /// §3.2): the one-line reply. `running`: a turn is in flight there.
    pub(crate) fn topic_command(
        &self,
        chat_id: &str,
        running: bool,
    ) -> (String, NoticeLevel, bool) {
        let info = |text: &str| (text.to_string(), NoticeLevel::Info, false);
        let ws = &self.inner.workspace;
        let chat = ws.chat(chat_id).ok().flatten();
        let Some(marker) = chat
            .as_ref()
            .and_then(|c| c.bot.as_ref())
            .filter(|m| m.is_owner_chat())
        else {
            return info(&format!(
                "/topic: {}",
                crate::commands::table::TOPIC_OUTSIDE_WORKSPACE
            ));
        };
        let Some(bot) = ws.bot(&marker.bot_id).ok().flatten() else {
            return info("This workspace has been deleted.");
        };
        if !is_open_workspace_topic_chat(ws, &bot, chat_id) {
            return info(crate::host::doc_host::TOPIC_CLOSED);
        }
        if rollover::has_open_question(&self.inner.doc_host, chat_id) {
            return (
                "Answer or stop the open question first.".into(),
                NoticeLevel::Warning,
                false,
            );
        }
        // Nothing said here yet: a new topic would close an empty one (an
        // empty card, and a close pass over nothing).
        if !running && self.facts(chat_id, None).is_ok_and(|f| f.owner_said == 0) {
            return info("This topic is new: just write here.");
        }
        let text = if running {
            "New topic after this turn."
        } else {
            "Started a new topic."
        };
        (text.to_string(), NoticeLevel::Info, true)
    }

    /// The new topic a `/topic` in `chat_id` asked for (`topic_command`
    /// said yes), registered once its message and reply are in the chat: the
    /// host closes the topic only after it holds them. Registering it with
    /// the reply still to be written let the host close and seal the topic
    /// first (`owner_topic_command`, step 1's Linux rounds).
    pub(crate) fn request_topic(&self, chat_id: &str, args: &str, message_id: Option<&str>) {
        let ws = &self.inner.workspace;
        let Some(bot_id) = ws
            .chat(chat_id)
            .ok()
            .flatten()
            .and_then(|c| c.bot)
            .filter(|m| m.is_owner_chat())
            .map(|m| m.bot_id)
        else {
            return;
        };
        let _ = bot_id;
        let first = Some(args.trim().to_string()).filter(|t| !t.is_empty());
        lock(&self.inner.topics.requests).insert(
            chat_id.to_string(),
            OwnerRequest {
                chat_id: chat_id.to_string(),
                first,
                message_id: message_id.map(str::to_owned),
            },
        );
        self.wake_topics();
    }

    /// The new bot's first row (`seq: 1`, open), written with it.
    pub(super) fn first_row(bot: &Bot) -> BotSegment {
        BotSegment {
            id: bot.chat_id.clone(),
            bot_id: bot.id.clone(),
            chat_id: bot.chat_id.clone(),
            seq: 1,
            state: p::SegmentState::Open,
            reason: p::SegmentReason::First,
            opened_at: bot.created_at.timestamp_millis(),
            closed_at: None,
            range: None,
            first_at: None,
            last_at: None,
            entries: 0,
            owner_messages: 0,
            bytes: 0,
            title: None,
            summary: None,
            summary_state: p::SummaryState::None,
            pass: None,
            seal: None,
            prev: None,
            next: None,
            worktree_path: None,
        }
    }

    /// `GetTopicDigest`: the frozen block a topic's agent started with.
    pub fn topic_digest(&self, chat_id: &str) -> Result<DigestReply, EngineError> {
        Ok(match self.read_digest(chat_id) {
            Some(file) => DigestReply {
                text: Some(file.frozen),
                built_at: Some(file.built_at),
            },
            None => DigestReply::default(),
        })
    }
}

/// `bot_id`'s topics, by `seq`.
pub(in crate::bots) fn segments(workspace: &WorkspaceHost, bot_id: &str) -> Vec<BotSegment> {
    let mut rows: Vec<BotSegment> = workspace
        .records::<BotSegment>(p::KIND_BOT_SEGMENTS)
        .into_iter()
        .filter(|s| s.bot_id == bot_id)
        .collect();
    rows.sort_by(|a, b| a.seq.cmp(&b.seq).then(a.id.cmp(&b.id)));
    rows
}

/// The topic row `id` (for the bot track's history tools).
pub(crate) fn segment_row(workspace: &WorkspaceHost, id: &str) -> Option<BotSegment> {
    segment(workspace, id)
}

/// The topic row `id`.
pub(super) fn segment(workspace: &WorkspaceHost, id: &str) -> Option<BotSegment> {
    workspace.record(p::KIND_BOT_SEGMENTS, id)
}

/// The workspace a topic chat belongs to: its owner marker (a current or a
/// closed topic).
pub(super) fn topic_bot(workspace: &WorkspaceHost, chat: &Chat) -> Option<Bot> {
    let marker = chat.bot.as_ref()?;
    if marker.origin != p::BotOrigin::Owner
        || !matches!(marker.thread, p::BotThread::Main | p::BotThread::Segment)
    {
        return None;
    }
    workspace.bot(&marker.bot_id).ok().flatten()
}

/// `Mutate retryBotTopicSummary`: a summarized (or fallback) topic back to
/// `pending`, so its host runs the close pass again.
pub fn retry_summary(workspace: &WorkspaceHost, segment: &BotSegment) -> Result<(), EngineError> {
    if !matches!(
        segment.summary_state,
        p::SummaryState::Fallback | p::SummaryState::Done | p::SummaryState::Unknown
    ) {
        return Err(EngineError::Other(
            "This topic's summary is already on its way.".into(),
        ));
    }
    let mut fields = serde_json::Map::new();
    fields.insert("summaryState".into(), serde_json::json!("pending"));
    fields.insert("pass".into(), serde_json::Value::Null);
    workspace.update_record(p::KIND_BOT_SEGMENTS, &segment.id, fields)?;
    Ok(())
}

/// ` · "<title>"` after a topic's number in what the model reads, or nothing
/// while the topic has no title of its own: "Topic 9 · 27 Nov · \"Topic 9\""
/// said the name twice until a close pass wrote the title.
pub(super) fn quoted_title(segment: &BotSegment) -> String {
    match segment.title.as_deref().map(str::trim) {
        Some(title) if !title.is_empty() => format!(" · \"{title}\""),
        _ => String::new(),
    }
}

/// When `ms` was, as the digest and the cards say it: `27 Nov 08:40`.
pub(super) fn day_time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.format("%-d %b %H:%M").to_string())
        .unwrap_or_default()
}

/// `27 Nov`.
pub(super) fn day(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.format("%-d %b").to_string())
        .unwrap_or_default()
}

/// `2026-11-28 10:42 UTC`.
pub(super) fn stamp(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_default()
}

/// Write `value` as JSON at `path` (atomically: a temp file renamed over).
pub(super) fn write_json<T: Serialize>(path: &std::path::Path, value: &T) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(&tmp, path)
}

pub(super) fn read_json<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> Option<T> {
    let bytes = std::fs::read(path).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(value) => Some(value),
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "topics: unreadable file");
            None
        }
    }
}

/// A file name for an id (a range id holds a `:`).
pub(super) fn file_name(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The sessions engine's way to the topics host: weak, so the two engines
/// referencing each other never keep each other alive.
struct TopicsLink(std::sync::Weak<super::Inner>);

impl TopicsLink {
    fn bots(&self) -> Option<Bots> {
        self.0.upgrade().map(|inner| Bots { inner })
    }
}

impl crate::session::engine::TopicsHook for TopicsLink {
    fn topic_command(&self, chat_id: &str, running: bool) -> (String, NoticeLevel, bool) {
        match self.bots() {
            Some(bots) => bots.topic_command(chat_id, running),
            None => (
                format!(
                    "/topic: {}",
                    crate::commands::table::TOPIC_OUTSIDE_WORKSPACE
                ),
                NoticeLevel::Info,
                false,
            ),
        }
    }

    fn topic_requested(&self, chat_id: &str, args: &str, message_id: Option<&str>) {
        if let Some(bots) = self.bots() {
            bots.request_topic(chat_id, args, message_id);
        }
    }

    fn turn_block(
        &self,
        chat_id: &str,
        message_id: Option<&str>,
        user_prompt: Option<&str>,
    ) -> Option<String> {
        let bots = self.bots()?;
        match bots.turn_block(chat_id, message_id, user_prompt) {
            Some(block) => Some(block),
            // A thread other than the current topic: where its plans stand,
            // as before.
            None if bots.read_digest(chat_id).is_none() => {
                let ws = &bots.inner.workspace;
                let chat = ws.chat(chat_id).ok().flatten()?;
                if bots.is_current_topic(&chat) {
                    return None;
                }
                super::turn_note(ws, &chat)
            }
            None => None,
        }
    }

    fn frozen_block(&self, chat_id: &str) -> Option<String> {
        self.bots()?.frozen_block(chat_id)
    }

    fn pass_env(&self, chat: &Chat) -> Option<cypher_harness::BotRunEnv> {
        self.bots()?.topic_pass_env(chat)
    }

    fn permission_seed(&self, chat_id: &str) -> Option<String> {
        self.bots()?.permission_seed(chat_id)
    }
}

impl Bots {
    /// The link the sessions engine asks the topics host through.
    pub fn topics_link(&self) -> std::sync::Arc<dyn crate::session::engine::TopicsHook> {
        std::sync::Arc::new(TopicsLink(std::sync::Arc::downgrade(&self.inner)))
    }

    /// `chat` is an open topic of a workspace hosted here.
    pub(super) fn is_current_topic(&self, chat: &Chat) -> bool {
        bot_for_owner_chat(&self.inner.workspace, chat).is_some()
    }
}

/// Whether `chat_id` is a first-class open owner topic chat of `bot`:
/// any chat backed by a whole-doc `Open` [`BotSegment`] of `bot.id`, or
/// `bot.chat_id` itself as fallback before segment rows exist.
pub(crate) fn is_open_workspace_topic_chat(
    workspace: &WorkspaceHost,
    bot: &Bot,
    chat_id: &str,
) -> bool {
    if let Some(seg) = workspace.record::<BotSegment>(p::KIND_BOT_SEGMENTS, chat_id) {
        return seg.bot_id == bot.id
            && seg.chat_id == chat_id
            && !seg.is_range()
            && seg.state == p::SegmentState::Open;
    }
    bot.chat_id == chat_id
}

/// The workspace `chat` is an open owner topic of, when hosted on this device.
pub(crate) fn bot_for_owner_chat(workspace: &WorkspaceHost, chat: &Chat) -> Option<Bot> {
    let marker = chat.bot.as_ref().filter(|m| m.is_owner_chat())?;
    let bot = workspace.bot(&marker.bot_id).ok().flatten()?;
    (bot.host_device_id == workspace.device_id()
        && is_open_workspace_topic_chat(workspace, &bot, &chat.id))
    .then_some(bot)
}

/// Resolve `chat`'s workspace when it is a valid active bot thread:
/// - `Main` (`BotThread::Main`): must be an open owner topic of `bot`.
/// - `Segment` (`BotThread::Segment`): archived topic, rejected.
/// - hidden threads (`Work`, `Routine`, `Peer`): `bot` must exist.
pub(crate) fn bot_for_thread(
    workspace: &WorkspaceHost,
    chat: &Chat,
    marker: &p::BotChat,
) -> Result<Option<Bot>, EngineError> {
    if matches!(marker.thread, p::BotThread::Segment) {
        return Ok(None);
    }
    Ok(workspace.bot(&marker.bot_id)?.filter(|bot| {
        if marker.is_main() {
            is_open_workspace_topic_chat(workspace, bot, &chat.id)
        } else {
            true
        }
    }))
}
