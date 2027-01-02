//! The state digest (docs/design/workspace-segments.md §5): built by the
//! engine from rows, never from the model's memory.
//!
//! - The **frozen block** (earlier topics catalog for a fresh topic, or the
//!   previous topic's full summary for a rollover continuation) is built once
//!   when a topic opens, kept in `<store>/topics/<chatId>.digest.json`, and
//!   goes into the workspace chat's system prompt, byte-stable for the whole
//!   topic.
//! - The **per-turn block** (what is live + incremental `MEMORY.md` sync +
//!   Turn 1 high-threshold local relevance recall) goes ahead of a turn's
//!   prompt (its `agent_prompt`; the doc keeps the typed words), only when
//!   its text differs from the last one sent in this topic, and on the first
//!   turn when carrying rollover tail or Turn 1 recall.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

use cypher_proto::{
    self as p, Bot, BotRecords, BotSegment, NeedsYou, RunOutcome, SummaryState, WorkState,
};

use super::{day, day_time, read_json, segments, stamp, write_json};
use crate::EngineError;
use crate::bots::Bots;
use crate::memory::MemoryIndexState;
use crate::util::lock;

const FROZEN_MAX: usize = 12_000;
const TURN_MAX: usize = 4_000;
/// Recent topics listed in the single-line catalog for a fresh topic (or
/// alongside the previous topic's summary in a rollover topic).
const RECENT_TOPICS_CATALOG: usize = 8;
/// Items per list in the per-turn block.
const LIST_MAX: usize = 8;
/// On a topic's first turn, "ended since" reaches back at most this far
/// (strictly scoped to work belonging to the current topic).
const ENDED_LOOKBACK_MS: i64 = 24 * 3_600_000;
const RESULT_PREVIEW: usize = 200;
const MEMORY_SUMMARY_PREVIEW: usize = 80;

/// Context fullness threshold (%) at which `[Workspace now]` begins reporting
/// approximate topic fullness to aid routing (docs/design/work-v2.md §4–5).
const TOPIC_CONTEXT_REPORT_MIN_PCT: u8 = 50;

/// The per-turn block's first line, minus its time.
const TURN_HEAD: &str = "[Workspace now, ";

/// How the per-turn block starts (a dispatch never stacks two).
pub(crate) fn turn_block_head() -> &'static str {
    TURN_HEAD
}

/// A topic's digest file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::bots) struct DigestFile {
    pub chat_id: String,
    /// The frozen block; empty when there was nothing to say.
    pub frozen: String,
    pub built_at: i64,
    /// The previous topic's row id.
    #[serde(default)]
    pub prev: Option<String>,
    /// Whether this topic is a rollover continuation (`Size` / `Owner` `/topic`
    /// / `HostTransfer`) rather than a fresh independent topic.
    #[serde(default)]
    pub is_rollover: bool,
    /// The end of the previous topic (or routine seed), verbatim, for the first turn.
    #[serde(default)]
    pub tail: Option<String>,
    /// Per-turn blocks sent in this topic.
    #[serde(default)]
    pub turns: u32,
    /// The last one's body, hashed, and when it went.
    #[serde(default)]
    pub last_hash: Option<u64>,
    #[serde(default)]
    pub last_sent_at: Option<i64>,
    /// The previous topic's summary was in a block already.
    #[serde(default)]
    pub prev_summary_sent: bool,
    /// Last known content fingerprints of visible stores' `/MEMORY.md`
    /// (`display_path` -> SHA-256 hex, or empty string when absent).
    #[serde(default)]
    pub memory_fingerprints: HashMap<String, String>,
    /// Whether Turn 1 local relevance recall has already run for this topic.
    #[serde(default)]
    pub turn1_recalled: bool,
}

impl Bots {
    fn digest_path(&self, chat_id: &str) -> std::path::PathBuf {
        self.topics_dir()
            .join(format!("{}.digest.json", super::file_name(chat_id)))
    }

    pub(super) fn read_digest(&self, chat_id: &str) -> Option<DigestFile> {
        read_json(&self.digest_path(chat_id))
    }

    fn save_digest(&self, file: &DigestFile) -> Result<(), EngineError> {
        write_json(&self.digest_path(&file.chat_id), file)?;
        Ok(())
    }

    /// Build and keep `chat_id`'s digest as its topic opens (`prev`: the
    /// topic before it, if any; `is_rollover`: true for size/owner/host-transfer
    /// rollover continuations, false for fresh independent topics).
    pub(in crate::bots) fn write_digest(
        &self,
        bot: &Bot,
        chat_id: &str,
        prev: Option<&str>,
        tail: Option<String>,
        is_rollover: bool,
        now: i64,
    ) -> Result<DigestFile, EngineError> {
        let mut rows = segments(&self.inner.workspace, &bot.id);
        // A rollover writes the new topic's digest before it publishes the
        // closed row's dates: read the closing topic's from its doc, so its
        // line spans its messages ("28 Nov 20:09–20:10 UTC"), not a bare day.
        for row in rows
            .iter_mut()
            .filter(|s| s.id != chat_id && s.range.is_none() && s.last_at.is_none())
            .filter(|s| s.state == p::SegmentState::Closing)
        {
            if let Ok(facts) = self.facts(&row.chat_id, None) {
                row.first_at = facts.first_at;
                row.last_at = facts.last_at;
            }
        }
        let seq = rows
            .iter()
            .find(|s| s.id == chat_id)
            .map(|s| s.seq)
            .unwrap_or_else(|| rows.iter().map(|s| s.seq).max().unwrap_or(0) + 1);
        let earlier: Vec<&BotSegment> = rows
            .iter()
            .filter(|s| s.id != chat_id && s.seq < seq && s.state != p::SegmentState::Open)
            .rev()
            .collect();
        let frozen = frozen_text(now, seq, &earlier, is_rollover);
        let memory_fingerprints = self
            .memory()
            .map(|m| {
                m.workspace_index_states(bot)
                    .into_iter()
                    .map(|s| (s.display_path, s.fingerprint))
                    .collect()
            })
            .unwrap_or_default();
        let file = DigestFile {
            chat_id: chat_id.to_string(),
            frozen,
            built_at: now,
            prev: prev
                .map(str::to_owned)
                .or_else(|| earlier.first().map(|s| s.id.clone())),
            is_rollover,
            tail,
            turns: 0,
            last_hash: None,
            last_sent_at: None,
            prev_summary_sent: !is_rollover
                || earlier
                    .first()
                    .is_some_and(|s| matches!(s.summary_state, SummaryState::Done)),
            memory_fingerprints,
            turn1_recalled: false,
        };
        self.save_digest(&file)?;
        Ok(file)
    }

    /// `chat_id`'s digest when it is an open topic of a workspace hosted here,
    /// built now when it has none yet.
    fn current_digest(&self, chat_id: &str) -> Option<(Bot, DigestFile)> {
        let ws = &self.inner.workspace;
        let chat = ws.chat(chat_id).ok().flatten()?;
        let bot = super::bot_for_owner_chat(ws, &chat)?;
        if let Some(file) = self.read_digest(chat_id) {
            return Some((bot, file));
        }
        match self.write_digest(&bot, chat_id, None, None, false, p::now_ms()) {
            Ok(file) => Some((bot, file)),
            Err(err) => {
                tracing::warn!(chat = %chat_id, error = %err, "topics: digest not built");
                None
            }
        }
    }

    /// The frozen block for the system prompt of `chat_id`'s runs.
    pub(crate) fn frozen_block(&self, chat_id: &str) -> Option<String> {
        let (_, file) = self.current_digest(chat_id)?;
        (!file.frozen.trim().is_empty()).then_some(file.frozen)
    }

    /// The per-turn block for the Run about to start in `chat_id`, when it
    /// says something the last one didn't (or carries rollover tail / Turn 1
    /// local relevance recall). Records it as sent.
    pub(crate) fn turn_block(
        &self,
        chat_id: &str,
        message_id: Option<&str>,
        user_prompt: Option<&str>,
    ) -> Option<String> {
        // A notice turn (a job ended, a late answer) is itself the news;
        // the owner's next turn carries the rest.
        if message_id
            .is_some_and(|id| id.starts_with(p::BOT_EVENT_PREFIX) || id.starts_with("bot-answer-"))
        {
            return None;
        }
        let _guard = lock(&self.inner.topics.digest_lock);
        let (bot, mut file) = self.current_digest(chat_id)?;
        let ws = &self.inner.workspace;
        let now = p::now_ms();
        let records = ws.read_bot_records();
        let rows = segments(ws, &bot.id);
        let prev = file
            .prev
            .as_deref()
            .and_then(|id| rows.iter().find(|s| s.id == id));
        // Scope "ended since" for current-topic work up to 24h on the first
        // turn (so work created/ended in this topic before its lazy digest
        // still reports), while standing routines only report runs after this
        // topic opened (never dumping 24h of unrelated routine history).
        let since = file.last_sent_at.unwrap_or_else(|| now - ENDED_LOOKBACK_MS);
        let standing_routine_since = file.last_sent_at.unwrap_or(file.built_at);
        let sessions = ws.read_sessions().unwrap_or_default();
        let asking = |id: &str| {
            sessions
                .iter()
                .any(|s| s.chat_id == id && super::rollover::row_asks(s))
        };
        let needs = records.needs_you(&bot.id, asking);
        let blocked_goals: HashSet<String> = sessions
            .iter()
            .filter(|s| s.asking.as_ref().is_some_and(|a| a.goal.is_some()))
            .map(|s| s.chat_id.clone())
            .collect();
        let summary_ready = file
            .is_rollover
            .then(|| {
                prev.filter(|_| !file.prev_summary_sent)
                    .filter(|s| {
                        matches!(s.summary_state, SummaryState::Done | SummaryState::Fallback)
                    })
                    .and_then(|s| s.summary.clone())
            })
            .flatten();
        let live_sessions = self.inner.doc_host.sessions();
        let sibling_topics = sibling_topics_line(&bot.id, chat_id, &rows, |id| {
            let row = sessions.iter().find(|s| s.chat_id == id);
            let live = live_sessions.as_ref().and_then(|s| s.session_status(id));
            if row.is_some_and(super::rollover::row_asks)
                || live
                    .as_ref()
                    .is_some_and(|s| s.status == p::SessionStatus::AwaitingInput)
            {
                "Asking"
            } else if live
                .as_ref()
                .is_some_and(|s| s.status == p::SessionStatus::Working)
                || row.is_some_and(|s| s.status == p::SessionStatus::Working)
            {
                "Working"
            } else {
                "Idle"
            }
        });
        let spaces = ws.read_spaces().unwrap_or_default();
        let topic_context_pct = self.topic_context_percent_of(chat_id);
        let topic_context =
            (topic_context_pct >= TOPIC_CONTEXT_REPORT_MIN_PCT).then_some(topic_context_pct);
        let sibling_leases =
            sibling_write_leases_line(&self.sibling_write_leases(&bot.id, chat_id, &rows, &spaces));

        // Real-time incremental Memory sync: detect `/MEMORY.md` changes across
        // visible stores since this topic opened (or since last notified).
        let current_memory = self
            .memory()
            .map(|m| m.workspace_index_states(&bot))
            .unwrap_or_default();
        let mut memory_dirty = false;
        let memory_updated = if file.memory_fingerprints.is_empty() && file.turns > 0 {
            // Backfill legacy digest files opened before incremental sync without
            // firing a spurious first-turn upgrade notification.
            if !current_memory.is_empty() {
                file.memory_fingerprints = current_memory
                    .iter()
                    .map(|s| (s.display_path.clone(), s.fingerprint.clone()))
                    .collect();
                memory_dirty = true;
            }
            None
        } else {
            let line = memory_updates_line(&file.memory_fingerprints, &current_memory);
            if line.is_some() {
                file.memory_fingerprints = current_memory
                    .iter()
                    .map(|s| (s.display_path.clone(), s.fingerprint.clone()))
                    .collect();
                memory_dirty = true;
            }
            line
        };

        let first = file.turns == 0;
        let body = turn_body(&TurnInputs {
            bot: &bot,
            current_chat_id: chat_id,
            records: &records,
            needs: &needs,
            blocked_goals: &blocked_goals,
            since,
            standing_routine_since,
            summary_ready: summary_ready.as_deref(),
            sibling_topics: sibling_topics.as_deref(),
            topic_context_pct: topic_context,
            sibling_write_leases: sibling_leases.as_deref(),
            memory_updated: memory_updated.as_deref(),
        });
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        body.state.hash(&mut hasher);
        let hash = hasher.finish();

        // Turn 1 high-threshold local relevance recall: only once on a fresh
        // topic's first real user turn (skipped for rollover/tail-seeded topics).
        let should_recall =
            first && !file.turn1_recalled && !file.is_rollover && file.tail.is_none();
        let recall = should_recall
            .then(|| {
                user_prompt
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .and_then(|prompt| self.turn1_recall(&bot, chat_id, prompt, now))
            })
            .flatten();
        let recall_flag_flipped = first && !file.turn1_recalled;
        if recall_flag_flipped {
            file.turn1_recalled = true;
        }

        let tail = file.tail.clone().filter(|_| first);
        let unchanged = !first && file.last_hash == Some(hash) && !body.news;
        let emit_workspace_now = !((body.text.is_empty() && tail.is_none()) || unchanged);

        if !emit_workspace_now && recall.is_none() {
            if first || recall_flag_flipped || memory_dirty {
                if first {
                    file.turns += 1;
                    file.last_hash = Some(hash);
                    file.last_sent_at = Some(now);
                }
                if let Err(err) = self.save_digest(&file) {
                    tracing::warn!(chat = %chat_id, error = %err, "topics: digest state not saved");
                }
            }
            return None;
        }

        let mut parts: Vec<String> = Vec::new();
        if emit_workspace_now {
            let mut text = format!("{TURN_HEAD}{}]", stamp(now));
            if body.text.is_empty() {
                text.push_str("\nNothing running, waiting or ended.");
            } else {
                text.push('\n');
                text.push_str(&body.text);
            }
            let mut text = p::clip(&text, TURN_MAX);
            if let Some(tail) = tail {
                file.tail = None;
                text.push_str("\n\nThe end of the previous topic:\n");
                text.push_str(&tail);
            }
            text.push_str("\n(Status from Cypher, not your owner's words.)");
            parts.push(text);
        }
        if let Some(recall_text) = recall {
            parts.push(recall_text);
        }

        file.turns += 1;
        file.last_hash = Some(hash);
        file.last_sent_at = Some(now);
        if summary_ready.is_some() {
            file.prev_summary_sent = true;
        }
        if let Err(err) = self.save_digest(&file) {
            tracing::warn!(chat = %chat_id, error = %err, "topics: digest state not saved");
        }
        Some(parts.join("\n\n"))
    }
}

/// Compare visible stores' `/MEMORY.md` fingerprints against the topic's last
/// known snapshot and format a concise 1-line incremental update hint when any
/// store changed.
pub(super) fn memory_updates_line(
    known: &HashMap<String, String>,
    current: &[MemoryIndexState],
) -> Option<String> {
    let mut updates = Vec::new();
    for state in current {
        let changed = match known.get(&state.display_path) {
            Some(prev) => prev != &state.fingerprint,
            None => !state.fingerprint.is_empty(),
        };
        if !changed {
            continue;
        }
        let path = &state.display_path;
        let item = match state
            .change_summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(summary) => format!(
                "{path} ({}; call memory view {path} if relevant)",
                p::clip(&summary.replace('\n', " "), MEMORY_SUMMARY_PREVIEW)
            ),
            None => format!("{path} (call memory view {path} if relevant)"),
        };
        updates.push(item);
    }
    (!updates.is_empty()).then(|| {
        format!(
            "Memory updated since this topic opened: {}",
            updates.join("; ")
        )
    })
}

/// The frozen block: where the workspace's earlier topics stand as the topic
/// opens.
/// - Fresh / parallel topic (`is_rollover == false`): lightweight single-line
///   catalog of up to [`RECENT_TOPICS_CATALOG`] recent topics (no full
///   summaries) + `search_history` / `read_history` hint.
/// - Rollover continuation (`is_rollover == true`): full summary of the
///   immediately preceding topic (paired with first-turn `tail`) plus a
///   single-line catalog of earlier topics.
///
/// Empty when there are no earlier topics.
pub(super) fn frozen_text(
    now: i64,
    seq: u32,
    earlier: &[&BotSegment],
    is_rollover: bool,
) -> String {
    if earlier.is_empty() {
        return String::new();
    }
    let mut out = vec![format!(
        "## Where things stand (written by Cypher when this topic opened, {})",
        stamp(now)
    )];
    if is_rollover {
        out.push(format!(
            "This chat is split into topics. This is topic {seq}. Earlier topics, newest first:"
        ));
        for (i, topic) in earlier.iter().enumerate() {
            if i >= RECENT_TOPICS_CATALOG {
                out.push(format!(
                    "{} earlier topics: search_history / read_history finds them.",
                    earlier.len() - i
                ));
                break;
            }
            out.push(if i == 0 {
                rollover_prev_line(topic)
            } else {
                catalog_topic_line(topic)
            });
        }
    } else {
        out.push(format!(
            "This chat is split into topics. This is topic {seq}. Recent topics \
             (use search_history or read_history with a session id if you need details):"
        ));
        for (i, topic) in earlier.iter().enumerate() {
            if i >= RECENT_TOPICS_CATALOG {
                out.push(format!(
                    "{} earlier topics: search_history / read_history reaches all earlier topics.",
                    earlier.len() - i
                ));
                break;
            }
            out.push(catalog_topic_line(topic));
        }
    }
    out.push(
        "Your memory is in its own section of this prompt; it isn't repeated here.".to_string(),
    );
    // Within budget: drop older lines from the end of the topics list.
    let mut text = out.join("\n");
    while text.chars().count() > FROZEN_MAX && out.len() > 3 {
        out.remove(out.len() - 2);
        text = out.join("\n");
    }
    p::clip(&text, FROZEN_MAX)
}

/// One-line catalog entry for an earlier topic: `- Topic <seq> · <date> · "<title>" (<id>)`.
fn catalog_topic_line(topic: &BotSegment) -> String {
    let title = super::quoted_title(topic);
    let from = topic.first_at.unwrap_or(topic.opened_at);
    let when = day(from);
    format!("- Topic {} · {when}{title} ({})", topic.seq, topic.id)
}

/// Full summary block for the immediately preceding topic on a rollover continuation.
fn rollover_prev_line(topic: &BotSegment) -> String {
    let title = super::quoted_title(topic);
    let from = topic.first_at.unwrap_or(topic.opened_at);
    let when = match topic.last_at.or(topic.closed_at) {
        Some(to) => span(from, to),
        None => day(from),
    };
    let summary = topic
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut line = format!(
        "- Topic {} · {when}{title} (read_history session_id {})",
        topic.seq, topic.id
    );
    match summary {
        Some(summary) => {
            line.push_str("\n  ");
            line.push_str(&summary.replace('\n', "\n  "));
        }
        None => line.push_str("\n  (Its summary isn't written yet; read_history reads it.)"),
    }
    line
}

/// `27 Nov 08:40–22:05 UTC`, or across days `27 Nov 08:40–28 Nov 01:10 UTC`.
fn span(from: i64, to: i64) -> String {
    let end = if day(from) == day(to) {
        chrono::DateTime::from_timestamp_millis(to)
            .map(|d| d.format("%H:%M").to_string())
            .unwrap_or_default()
    } else {
        day_time(to)
    };
    format!("{}–{end} UTC", day_time(from))
}

pub(super) struct TurnInputs<'a> {
    pub bot: &'a Bot,
    /// Current topic's chat id; used to scope "Ended since the last turn" to
    /// work belonging to this topic instead of broadcasting all workspace work.
    pub current_chat_id: &'a str,
    pub records: &'a BotRecords,
    pub needs: &'a [NeedsYou],
    /// The asking chats whose ask is a blocked goal, not a question.
    pub blocked_goals: &'a HashSet<String>,
    /// "Ended since" starts here for work/routines owned by the current topic.
    pub since: i64,
    /// Standing workspace routines only report runs that ended after this time
    /// (last turn, or topic open time on Turn 1).
    pub standing_routine_since: i64,
    /// The previous topic's summary, when this is a rollover continuation and
    /// its summary arrived after this topic opened.
    pub summary_ready: Option<&'a str>,
    /// Concise 1-line awareness of open sibling topics in the same workspace
    /// (titles + status only, never transcripts).
    pub sibling_topics: Option<&'a str>,
    /// Approximate topic context fullness percentage once `>= 50%` of the
    /// rollover threshold (`SOFT_BYTES` / live context window usage).
    pub topic_context_pct: Option<u8>,
    /// Concise 1-line summary of active local checkout write-leases currently
    /// held by sibling open topics.
    pub sibling_write_leases: Option<&'a str>,
    /// Concise 1-line incremental notice when a visible store's `/MEMORY.md`
    /// changed since this topic opened (or since the previous notice).
    pub memory_updated: Option<&'a str>,
}

/// Format active local checkout write-leases held by sibling open topics into
/// a concise 1-line `[Workspace now]` signal.
pub(super) fn sibling_write_leases_line(leases: &[(String, String)]) -> Option<String> {
    if leases.is_empty() {
        return None;
    }
    let total = leases.len();
    let mut parts: Vec<String> = leases
        .iter()
        .take(LIST_MAX)
        .map(|(checkout, holder)| {
            let clean_holder = holder.split_whitespace().collect::<Vec<_>>().join(" ");
            format!("{checkout} (held by \"{}\")", p::clip(&clean_holder, 60))
        })
        .collect();
    if total > LIST_MAX {
        parts.push(format!("+{} more", total - LIST_MAX));
    }
    Some(format!(
        "Sibling checkout write-leases: {}",
        parts.join(", ")
    ))
}

/// Concise 1-line summary of open sibling topics in the same workspace
/// (sibling titles + `Working` / `Asking` / `Idle` status, never transcripts).
pub(super) fn sibling_topics_line<'a>(
    bot_id: &str,
    current_chat_id: &str,
    rows: &[BotSegment],
    status_of: impl Fn(&str) -> &'a str,
) -> Option<String> {
    let siblings: Vec<&BotSegment> = p::all_open_topics(rows, bot_id)
        .into_iter()
        .filter(|seg| seg.chat_id != current_chat_id)
        .collect();
    if siblings.is_empty() {
        return None;
    }
    let total = siblings.len();
    let mut parts: Vec<String> = siblings
        .into_iter()
        .take(LIST_MAX)
        .map(|seg| {
            let title = p::card_title(seg)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let title = p::clip(&title, 60);
            format!("\"{title}\" ({})", status_of(&seg.chat_id))
        })
        .collect();
    if total > LIST_MAX {
        parts.push(format!("+{} more", total - LIST_MAX));
    }
    Some(format!("Open sibling topics: {}", parts.join(", ")))
}

/// The per-turn block's body (no first line), each list capped, and the part
/// of it that says what *is* (what runs, waits, needs the owner, decisions
/// changed): a block goes again when that part changed, or when the rest
/// (what ended since the last block, a summary that arrived) has news.
/// Empty when nothing is live, waiting or changed.
pub(super) struct TurnBody {
    pub text: String,
    pub state: String,
    pub news: bool,
}

pub(super) fn turn_body(inputs: &TurnInputs<'_>) -> TurnBody {
    let bot = inputs.bot;
    let records = inputs.records;
    let mut work: Vec<&p::BotWork> = records.work_of(&bot.id).collect();
    work.sort_by_key(|w| w.created_at);
    let mut lines = Vec::new();
    let capped = |items: Vec<String>, more: &str| -> String {
        let total = items.len();
        let mut shown: Vec<String> = items.into_iter().take(LIST_MAX).collect();
        if total > LIST_MAX {
            shown.push(format!("{} more: {more}", total - LIST_MAX));
        }
        shown.join("; ")
    };
    let running: Vec<String> = work
        .iter()
        .filter(|w| {
            w.state == WorkState::Running
                || (w.state == WorkState::Proposed && !w.awaiting_approval())
        })
        .map(|w| {
            let since = w
                .started_at
                .map(|at| format!(", since {}", day_time(at)))
                .unwrap_or_default();
            if w.is_delegate() {
                format!("\"{}\" (delegated{since}) [{}]", w.title, w.id)
            } else {
                let (done, total) = w.progress();
                let step = w
                    .current_step()
                    .map(|(i, s)| format!("step {} of {total}, \"{}\"", i + 1, s.title))
                    .unwrap_or_else(|| format!("{done} of {total} steps done"));
                format!("\"{}\" ({step}{since}) [{}]", w.title, w.id)
            }
        })
        .collect();
    if !running.is_empty() {
        lines.push(format!(
            "Plans running: {}",
            capped(running, "list_work / get_work")
        ));
    }
    let waiting: Vec<String> = work
        .iter()
        .filter(|w| w.awaiting_approval())
        .map(|w| format!("\"{}\" [{}]", w.title, w.id))
        .collect();
    if !waiting.is_empty() {
        lines.push(format!(
            "Waiting for your owner's approval: {}",
            capped(waiting, "list_work / get_work")
        ));
    }
    let needs: Vec<String> = inputs
        .needs
        .iter()
        .filter_map(|item| match item {
            NeedsYou::Plan(_) => None,
            NeedsYou::Approval(id) => records.approvals.iter().find(|a| &a.id == id).map(|a| {
                format!(
                    "an approval to {}",
                    p::clip(&a.action.replace('\n', " "), 120)
                )
            }),
            NeedsYou::Asking { chat_id, work_id } => {
                let what = if inputs.blocked_goals.contains(chat_id) {
                    "'s goal is blocked"
                } else {
                    " asks something"
                };
                Some(
                    match work_id
                        .as_ref()
                        .and_then(|id| records.work.iter().find(|w| &w.id == id))
                    {
                        Some(w) => format!("a plan session{what} (in \"{}\")", w.title),
                        None => format!("a routine run{what}"),
                    },
                )
            }
            NeedsYou::Review(id) => records.exchanges.iter().find(|e| &e.id == id).map(|e| {
                let name = records
                    .connections
                    .iter()
                    .find(|c| c.id == e.connection_id)
                    .map(|c| c.peer.name.clone())
                    .unwrap_or_else(|| "a connected workspace".into());
                format!("a review of an answer to {name}")
            }),
        })
        .collect();
    if !needs.is_empty() {
        lines.push(format!(
            "Needs you ({}): {}",
            needs.len(),
            capped(needs, "the Needs you card")
        ));
    }
    if let Some(siblings) = inputs
        .sibling_topics
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(siblings.to_string());
    }
    if let Some(leases) = inputs
        .sibling_write_leases
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(leases.to_string());
    }
    let mut extra_state: Vec<String> = Vec::new();
    if let Some(pct) = inputs
        .topic_context_pct
        .filter(|pct| *pct >= TOPIC_CONTEXT_REPORT_MIN_PCT)
    {
        lines.push(format!("Topic context: ~{pct}%"));
        // Quantize state hash to 5% buckets so 1-2% fluctuations don't emit
        // redundant `[Workspace now]` headers on every turn.
        extra_state.push(format!("Topic context bucket: {}", pct / 5));
    }
    let state_lines = if inputs
        .topic_context_pct
        .is_some_and(|pct| pct >= TOPIC_CONTEXT_REPORT_MIN_PCT)
    {
        lines.len() - 1
    } else {
        lines.len()
    };
    let mut ended: Vec<(i64, String)> = work
        .iter()
        .filter(|w| w.chat_id == inputs.current_chat_id)
        .filter_map(|w| {
            let at = w.ended_at.filter(|at| *at > inputs.since)?;
            let how = match w.state {
                WorkState::Done => "done",
                WorkState::Failed => "failed",
                WorkState::Stopped => "stopped",
                WorkState::Cancelled => "cancelled",
                _ => return None,
            };
            let result = w
                .result
                .as_deref()
                .map(|r| {
                    format!(
                        " (result: {})",
                        p::clip(&r.replace('\n', " "), RESULT_PREVIEW)
                    )
                })
                .unwrap_or_default();
            Some((
                at,
                format!("\"{}\" {how} {}{result} [{}]", w.title, day_time(at), w.id),
            ))
        })
        .collect();
    for routine in records.routines.iter().filter(|r| {
        r.bot_id == bot.id
            && (r.topic_chat_id.is_none()
                || r.topic_chat_id.as_deref() == Some(inputs.current_chat_id))
    }) {
        if let Some(run) = &routine.last_run {
            let at = run.ended_at.unwrap_or(run.at);
            let cutoff = if routine.topic_chat_id.is_some() {
                inputs.since
            } else {
                inputs.standing_routine_since
            };
            if at <= cutoff {
                continue;
            }
            let how = match run.outcome {
                RunOutcome::Done => "ran",
                RunOutcome::Failed => "failed",
                RunOutcome::Running | RunOutcome::Skipped => continue,
            };
            ended.push((
                at,
                format!("routine \"{}\" {how} {}", routine.name, day_time(at)),
            ));
        }
    }
    ended.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    if !ended.is_empty() {
        lines.push(format!(
            "Ended since the last turn: {}",
            capped(
                ended.into_iter().map(|(_, l)| l).collect(),
                "list_work / list_activity"
            )
        ));
    }
    let ended_line = lines.len() > state_lines + usize::from(!extra_state.is_empty());
    let mut state: Vec<String> = lines[..state_lines].to_vec();
    state.extend(extra_state);
    let memory_changed = inputs
        .memory_updated
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(line) = memory_changed {
        lines.push(line.to_string());
    }
    if let Some(summary) = inputs.summary_ready {
        lines.push(format!(
            "Summary of the previous topic is ready: {}",
            summary.trim()
        ));
    }
    TurnBody {
        text: lines.join("\n"),
        state: state.join("\n"),
        news: ended_line || memory_changed.is_some() || inputs.summary_ready.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cypher_proto::SegmentState;

    fn topic(id: &str, seq: u32, summary: Option<&str>) -> BotSegment {
        BotSegment {
            id: id.into(),
            bot_id: "b".into(),
            chat_id: id.into(),
            seq,
            state: SegmentState::Closed,
            reason: p::SegmentReason::Idle,
            opened_at: 1_764_000_000_000 + i64::from(seq) * 86_400_000,
            closed_at: Some(1_764_000_000_000 + i64::from(seq) * 86_400_000 + 3_600_000),
            range: None,
            first_at: None,
            last_at: None,
            entries: 10,
            owner_messages: 4,
            bytes: 1_000,
            title: summary.map(|_| format!("Title {seq}")),
            summary: summary.map(str::to_owned),
            summary_state: if summary.is_some() {
                SummaryState::Done
            } else {
                SummaryState::Pending
            },
            pass: None,
            seal: None,
            prev: None,
            next: None,
            worktree_path: None,
        }
    }

    #[test]
    fn nothing_earlier_is_no_block() {
        assert_eq!(frozen_text(0, 1, &[], false), "");
        assert_eq!(frozen_text(0, 1, &[], true), "");
    }

    #[test]
    fn fresh_topic_frozen_block_is_a_lightweight_catalog_without_summaries_or_decisions() {
        let rows: Vec<BotSegment> = (1..=10)
            .rev()
            .map(|n| {
                topic(
                    &format!("c{n}"),
                    n,
                    Some(&format!("long verbose summary body {n} ").repeat(30)),
                )
            })
            .collect();
        let earlier: Vec<&BotSegment> = rows.iter().collect();
        let text = frozen_text(1_764_300_000_000, 11, &earlier, false);
        assert!(
            text.starts_with("## Where things stand (written by Cypher when this topic opened, ")
        );
        assert!(text.contains("This is topic 11. Recent topics"), "{text}");
        assert!(text.contains("search_history or read_history"), "{text}");
        // Single-line catalog of at most RECENT_TOPICS_CATALOG (8) recent topics: c10..c3.
        assert!(text.contains("- Topic 10 · "), "{text}");
        assert!(text.contains("\"Title 10\" (c10)"), "{text}");
        assert!(text.contains("- Topic 3 · "), "{text}");
        assert!(!text.contains("- Topic 2 · "), "{text}");
        assert!(text.contains("2 earlier topics: search_history / read_history"));
        // Neither full summary bodies nor retired decisions appear in fresh topic digests.
        assert!(!text.contains("long verbose summary body"), "{text}");
        assert!(!text.contains("Decisions your owner made"), "{text}");
        assert!(!text.contains("list_decisions"), "{text}");
        assert!(text.chars().count() <= FROZEN_MAX);
    }

    #[test]
    fn rollover_frozen_block_keeps_previous_summary_and_catalogs_the_rest() {
        let rows: Vec<BotSegment> = (1..=10)
            .rev()
            .map(|n| {
                topic(
                    &format!("c{n}"),
                    n,
                    Some(&format!("summary body {n} ").repeat(10)),
                )
            })
            .collect();
        let earlier: Vec<&BotSegment> = rows.iter().collect();
        let text = frozen_text(1_764_300_000_000, 11, &earlier, true);
        assert!(text.contains("This is topic 11. Earlier topics, newest first:"));
        // Immediately preceding topic keeps its full summary.
        assert!(
            text.contains("\"Title 10\" (read_history session_id c10)\n  summary body 10"),
            "{text}"
        );
        // Older topics are single-line catalog entries (no 200-char summary bodies).
        assert!(text.contains("- Topic 9 · "), "{text}");
        assert!(text.contains("\"Title 9\" (c9)"), "{text}");
        assert!(!text.contains("summary body 9"), "{text}");
        assert!(text.contains("- Topic 3 · "), "{text}");
        assert!(!text.contains("- Topic 2 · "), "{text}");
        assert!(text.contains("2 earlier topics: search_history / read_history finds them."));
        assert!(!text.contains("Decisions your owner made"), "{text}");
        assert!(text.chars().count() <= FROZEN_MAX);
    }

    #[test]
    fn a_pending_summary_says_where_to_read_on_rollover() {
        let row = topic("c1", 1, None);
        let text = frozen_text(0, 2, &[&row], true);
        assert!(text.contains("isn't written yet"));
        // An untitled topic is named once, by its number (not `· "Topic 1"`).
        let line = text
            .lines()
            .find(|l| l.starts_with("- Topic 1 · "))
            .unwrap();
        assert!(line.ends_with(" (read_history session_id c1)"), "{line}");
        assert!(!line.contains('"'), "{line}");
        let older = topic("c0", 1, None);
        let text = frozen_text(0, 3, &[&row, &older], true);
        let line = text
            .lines()
            .filter(|l| l.starts_with("- Topic 1 · "))
            .nth(1)
            .unwrap();
        assert!(line.ends_with(" (c0)") && !line.contains('"'), "{line}");
    }

    #[test]
    fn a_titled_topic_is_quoted_once() {
        let row = topic("c1", 1, Some("did things"));
        let rollover = frozen_text(0, 2, &[&row], true);
        assert!(
            rollover.contains(" · \"Title 1\" (read_history session_id c1)"),
            "{rollover}"
        );
        let fresh = frozen_text(0, 2, &[&row], false);
        assert!(fresh.contains(" · \"Title 1\" (c1)"), "{fresh}");
        assert!(!fresh.contains("did things"), "{fresh}");
    }

    #[test]
    fn legacy_digest_file_json_deserializes_cleanly() {
        let legacy = serde_json::json!({
            "chatId": "c1",
            "frozen": "old frozen",
            "builtAt": 1234,
            "decisions": {"d1": "Old rule"},
            "announced": ["d2"],
            "turns": 2
        });
        let parsed: DigestFile = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.chat_id, "c1");
        assert!(!parsed.is_rollover);
        assert!(parsed.memory_fingerprints.is_empty());
        assert!(!parsed.turn1_recalled);
    }

    #[test]
    fn memory_updates_line_detects_changes_and_skips_unchanged_stores() {
        let known: HashMap<String, String> = [
            ("/you/MEMORY.md".into(), "aaa".into()),
            ("/workspace/MEMORY.md".into(), "bbb".into()),
        ]
        .into();
        let unchanged = vec![
            MemoryIndexState {
                display_path: "/you/MEMORY.md".into(),
                fingerprint: "aaa".into(),
                change_summary: Some("Added 1 line".into()),
            },
            MemoryIndexState {
                display_path: "/workspace/MEMORY.md".into(),
                fingerprint: "bbb".into(),
                change_summary: None,
            },
        ];
        assert!(memory_updates_line(&known, &unchanged).is_none());

        let updated = vec![
            MemoryIndexState {
                display_path: "/you/MEMORY.md".into(),
                fingerprint: "aaa".into(),
                change_summary: None,
            },
            MemoryIndexState {
                display_path: "/workspace/MEMORY.md".into(),
                fingerprint: "ccc".into(),
                change_summary: Some("Added 2 lines".into()),
            },
        ];
        let line = memory_updates_line(&known, &updated).unwrap();
        assert_eq!(
            line,
            "Memory updated since this topic opened: /workspace/MEMORY.md \
             (Added 2 lines; call memory view /workspace/MEMORY.md if relevant)"
        );
    }

    #[test]
    fn the_turn_block_lists_what_is_live_scopes_ended_to_current_topic_and_reports_memory() {
        let bot = Bot {
            id: "b".into(),
            name: "W".into(),
            icon: None,
            color: None,
            host_device_id: "h".into(),
            chat_id: "c2".into(),
            instructions: None,
            scope: Default::default(),
            capabilities: Default::default(),
            paused: false,
            created_at: chrono::Utc::now(),
            plans: Default::default(),
            session_choice: Default::default(),
            topics: Default::default(),
            bot_room_id: None,
            migrated_at: None,
        };
        let work = |id: &str, chat_id: &str, state: WorkState, ended: Option<i64>| p::BotWork {
            id: id.into(),
            bot_id: "b".into(),
            kind: p::WorkKind::Orchestrate,
            context_entry_id: None,
            worktree: None,
            title: format!("Plan {id}"),
            instruction: String::new(),
            summary: None,
            steps: vec![],
            state,
            chat_id: chat_id.into(),
            tool_call_id: None,
            thread_chat_id: None,
            created_at: 1,
            started_at: Some(2),
            ended_at: ended,
            result: ended.map(|_| "All green.".to_string()),
            decision: None,
            stop_requested_at: None,
            notify: false,
            time_limit_minutes: None,
            time_added_minutes: None,
            warned_at: None,
            coordinator_choice: Default::default(),
            body_rev: None,
            result_rev: None,
            level: None,
            proposed_level: None,
            level_quote: None,
            applied_level: None,
            last_seen_at: None,
            steered: Vec::new(),
        };
        let records = BotRecords {
            work: (0..10)
                .map(|i| work(&format!("w{i}"), "c2", WorkState::Proposed, None))
                .chain([
                    work("wr", "c2", WorkState::Running, None),
                    work("we", "c2", WorkState::Done, Some(50)),
                    // Ended in an unrelated sibling topic: must NOT be broadcast here.
                    work("w-other", "c-sibling", WorkState::Done, Some(60)),
                ])
                .collect(),
            ..Default::default()
        };
        let turn = turn_body(&TurnInputs {
            bot: &bot,
            current_chat_id: "c2",
            records: &records,
            needs: &[],
            blocked_goals: &Default::default(),
            since: 10,
            standing_routine_since: 10,
            summary_ready: Some("We shipped."),
            sibling_topics: None,
            topic_context_pct: None,
            sibling_write_leases: None,
            memory_updated: Some(
                "Memory updated since this topic opened: /workspace/MEMORY.md \
                 (Added 1 line; call memory view /workspace/MEMORY.md if relevant)",
            ),
        });
        assert!(turn.news);
        assert!(!turn.state.contains("Ended since") && !turn.state.contains("Summary"));
        assert!(turn.state.contains("Plans running"));
        let body = turn.text;
        assert!(
            body.contains("Plans running: \"Plan wr\" (0 of 0 steps done, since "),
            "{body}"
        );
        assert!(body.contains("Waiting for your owner's approval: \"Plan w0\" [w0]"));
        assert!(body.contains("2 more: list_work / get_work"), "{body}");
        assert!(body.contains("Ended since the last turn: \"Plan we\" done "));
        assert!(body.contains("(result: All green.) [we]"));
        assert!(
            !body.contains("w-other"),
            "other topic's ended work must not leak: {body}"
        );
        assert!(
            !body.contains("Decisions changed"),
            "retired decisions must not broadcast: {body}"
        );
        assert!(
            body.contains("Memory updated since this topic opened: /workspace/MEMORY.md"),
            "{body}"
        );
        assert!(body.ends_with("Summary of the previous topic is ready: We shipped."));
        let quiet = turn_body(&TurnInputs {
            bot: &bot,
            current_chat_id: "c2",
            records: &BotRecords::default(),
            needs: &[],
            blocked_goals: &Default::default(),
            since: 10,
            standing_routine_since: 10,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: None,
            sibling_write_leases: None,
            memory_updated: None,
        });
        assert_eq!(quiet.text, "");
        assert!(!quiet.news);
        // A blocked goal waits on the owner like a question
        // (docs/design/commands.md §14.5); the block says which it is.
        let records = BotRecords {
            work: vec![work("wr", "c2", WorkState::Running, None)],
            ..Default::default()
        };
        let asking = |chat: &str, work: Option<&str>| NeedsYou::Asking {
            chat_id: chat.into(),
            work_id: work.map(Into::into),
        };
        let needs = [
            asking("s1", Some("wr")),
            asking("s2", Some("wr")),
            asking("r1", None),
        ];
        let goals: HashSet<String> = ["s1".to_string(), "r1".to_string()].into();
        let asks = turn_body(&TurnInputs {
            bot: &bot,
            current_chat_id: "c2",
            records: &records,
            needs: &needs,
            blocked_goals: &goals,
            since: 10,
            standing_routine_since: 10,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: None,
            sibling_write_leases: None,
            memory_updated: None,
        });
        let body = asks.text;
        assert!(body.contains("Needs you (3): "), "{body}");
        assert!(
            body.contains("a plan session's goal is blocked (in \"Plan wr\")"),
            "{body}"
        );
        assert!(
            body.contains("a plan session asks something (in \"Plan wr\")"),
            "{body}"
        );
        assert!(body.contains("a routine run's goal is blocked"), "{body}");
    }

    #[test]
    fn turn_block_surfaces_topic_context_fullness_and_sibling_write_leases() {
        let bot = Bot {
            id: "b".into(),
            name: "W".into(),
            icon: None,
            color: None,
            host_device_id: "h".into(),
            chat_id: "c1".into(),
            instructions: None,
            scope: Default::default(),
            capabilities: Default::default(),
            paused: false,
            created_at: chrono::Utc::now(),
            plans: Default::default(),
            session_choice: Default::default(),
            topics: Default::default(),
            bot_room_id: None,
            migrated_at: None,
        };
        let empty = BotRecords::default();
        let goals = HashSet::new();

        // Under 50%: omitted.
        let under = turn_body(&TurnInputs {
            bot: &bot,
            current_chat_id: "c1",
            records: &empty,
            needs: &[],
            blocked_goals: &goals,
            since: 0,
            standing_routine_since: 0,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: Some(49),
            sibling_write_leases: None,
            memory_updated: None,
        });
        assert!(
            !under.text.contains("Topic context:"),
            "below 50% must not emit: {}",
            under.text
        );

        // At 68% + sibling checkout write-lease: both appear cleanly.
        let leases_line = sibling_write_leases_line(&[
            ("billing".into(), "Fix auth".into()),
            ("api".into(), "DB migration".into()),
        ])
        .unwrap();
        let rich = turn_body(&TurnInputs {
            bot: &bot,
            current_chat_id: "c1",
            records: &empty,
            needs: &[],
            blocked_goals: &goals,
            since: 0,
            standing_routine_since: 0,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: Some(68),
            sibling_write_leases: Some(&leases_line),
            memory_updated: None,
        });
        assert!(rich.text.contains("Topic context: ~68%"), "{}", rich.text);
        assert!(
            rich.text.contains(
                "Sibling checkout write-leases: billing (held by \"Fix auth\"), api (held by \"DB migration\")"
            ),
            "{}",
            rich.text
        );
        // Same 5% bucket (68% vs 69%) keeps identical state hash so turns don't spam;
        // crossing to 70% updates the state hash.
        let same_bucket = turn_body(&TurnInputs {
            bot: &bot,
            current_chat_id: "c1",
            records: &empty,
            needs: &[],
            blocked_goals: &goals,
            since: 0,
            standing_routine_since: 0,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: Some(69),
            sibling_write_leases: Some(&leases_line),
            memory_updated: None,
        });
        let next_bucket = turn_body(&TurnInputs {
            bot: &bot,
            current_chat_id: "c1",
            records: &empty,
            needs: &[],
            blocked_goals: &goals,
            since: 0,
            standing_routine_since: 0,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: Some(70),
            sibling_write_leases: Some(&leases_line),
            memory_updated: None,
        });
        assert_eq!(rich.state, same_bucket.state);
        assert_ne!(rich.state, next_bucket.state);

        // Delegate work running omits redundant "step 1 of 1" copy.
        let mut del_work = p::BotWork {
            id: "w-del".into(),
            bot_id: "b".into(),
            kind: p::WorkKind::Delegate,
            context_entry_id: None,
            worktree: Some(true),
            title: "Fix tests".into(),
            instruction: String::new(),
            summary: None,
            steps: vec![p::WorkStep {
                id: "1".into(),
                title: "Fix tests".into(),
                project: Some("sp1".into()),
                detail: None,
                state: p::StepState::Running,
                sessions: vec!["s1".into()],
                note: None,
                started_at: Some(2),
                ended_at: None,
                session_choice: Default::default(),
            }],
            state: WorkState::Running,
            chat_id: "c1".into(),
            tool_call_id: None,
            thread_chat_id: None,
            created_at: 1,
            started_at: Some(2),
            ended_at: None,
            result: None,
            decision: Some(p::PlanDecision {
                approve: true,
                at: 1,
            }),
            stop_requested_at: None,
            notify: false,
            time_limit_minutes: Some(60),
            time_added_minutes: None,
            warned_at: None,
            coordinator_choice: Default::default(),
            body_rev: None,
            result_rev: None,
            level: None,
            proposed_level: None,
            level_quote: None,
            applied_level: None,
            last_seen_at: None,
            steered: Vec::new(),
        };
        del_work.clamp();
        let del_records = BotRecords {
            work: vec![del_work],
            ..Default::default()
        };
        let del_turn = turn_body(&TurnInputs {
            bot: &bot,
            current_chat_id: "c1",
            records: &del_records,
            needs: &[],
            blocked_goals: &goals,
            since: 0,
            standing_routine_since: 0,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: None,
            sibling_write_leases: None,
            memory_updated: None,
        });
        assert!(
            del_turn.text.contains("\"Fix tests\" (delegated, since ")
                && !del_turn.text.contains("step 1 of 1"),
            "{}",
            del_turn.text
        );
    }
}
