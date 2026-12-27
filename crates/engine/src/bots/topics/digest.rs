//! The state digest (docs/design/workspace-segments.md §5): built by the
//! engine from rows, never from the model's memory.
//!
//! - The **frozen block** (earlier topics, decisions) is built once when a
//!   topic opens (or at its first turn when it opened under an older
//!   engine), kept in `<store>/topics/<chatId>.digest.json`, and goes into
//!   the workspace chat's system prompt, byte-stable for the whole topic.
//! - The **per-turn block** (what is live) goes ahead of a turn's prompt
//!   (its `agent_prompt`; the doc keeps the typed words), only when its text
//!   differs from the last one sent in this topic, and always on the first
//!   turn, which also carries the end of the previous topic after a size or
//!   owner rollover (§5.3).

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

use cypher_proto::{
    self as p, Bot, BotDecision, BotRecords, BotSegment, NeedsYou, RunOutcome, SummaryState,
    WorkState,
};

use super::{day, day_time, read_json, segments, stamp, write_json};
use crate::EngineError;
use crate::bots::Bots;
use crate::util::lock;

const FROZEN_MAX: usize = 12_000;
const TURN_MAX: usize = 4_000;
/// Older topics after the newest, one line each.
const OLDER_TOPICS: usize = 4;
const OLDER_SUMMARY: usize = 200;
/// Decisions the frozen block lists at most (the rest: list_decisions).
const DIGEST_DECISIONS: usize = 40;
/// Items per list in the per-turn block.
const LIST_MAX: usize = 8;
/// On a topic's first turn, "ended since" reaches back at most this far.
const ENDED_LOOKBACK_MS: i64 = 24 * 3_600_000;
const RESULT_PREVIEW: usize = 200;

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
    /// The end of the previous topic, verbatim, for the first turn.
    #[serde(default)]
    pub tail: Option<String>,
    /// The decisions as the frozen block saw them: id → shown text, or
    /// `None` when inactive.
    #[serde(default)]
    pub decisions: HashMap<String, Option<String>>,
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
    /// Decisions a block named new in this topic.
    #[serde(default)]
    pub announced: std::collections::HashSet<String>,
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
    /// topic before it, closing now).
    pub(in crate::bots) fn write_digest(
        &self,
        bot: &Bot,
        chat_id: &str,
        prev: Option<&str>,
        tail: Option<String>,
        now: i64,
    ) -> Result<DigestFile, EngineError> {
        let records = self.inner.workspace.read_bot_records();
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
        let decisions = p::active_decisions(&records.decisions, &bot.id);
        let total = decisions.len();
        let frozen = frozen_text(now, seq, &earlier, &decisions, total);
        let file = DigestFile {
            chat_id: chat_id.to_string(),
            frozen,
            built_at: now,
            prev: prev
                .map(str::to_owned)
                .or_else(|| earlier.first().map(|s| s.id.clone())),
            tail,
            decisions: records
                .decisions
                .iter()
                .filter(|d| d.bot_id == bot.id)
                .map(|d| {
                    (
                        d.id.clone(),
                        d.is_active().then(|| d.shown_text().to_string()),
                    )
                })
                .collect(),
            turns: 0,
            last_hash: None,
            last_sent_at: None,
            prev_summary_sent: earlier
                .first()
                .is_some_and(|s| matches!(s.summary_state, SummaryState::Done)),
            announced: Default::default(),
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
        match self.write_digest(&bot, chat_id, None, None, p::now_ms()) {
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
    /// says something the last one didn't (always on the topic's first
    /// turn). Records it as sent.
    pub(crate) fn turn_block(&self, chat_id: &str, message_id: Option<&str>) -> Option<String> {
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
        let since = match file.last_sent_at {
            Some(at) => at,
            None => prev
                .and_then(|s| s.closed_at)
                .unwrap_or(0)
                .max(now - ENDED_LOOKBACK_MS),
        };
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
        let summary_ready = prev
            .filter(|_| !file.prev_summary_sent)
            .filter(|s| matches!(s.summary_state, SummaryState::Done | SummaryState::Fallback))
            .and_then(|s| s.summary.clone());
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
        let first = file.turns == 0;
        let body = turn_body(&TurnInputs {
            bot: &bot,
            records: &records,
            needs: &needs,
            blocked_goals: &blocked_goals,
            since,
            opened_with: &file.decisions,
            announced: &file.announced,
            summary_ready: summary_ready.as_deref(),
            sibling_topics: sibling_topics.as_deref(),
            topic_context_pct: topic_context,
            sibling_write_leases: sibling_leases.as_deref(),
        });
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        body.state.hash(&mut hasher);
        let hash = hasher.finish();
        // Nothing to say (a quiet workspace's first turn too, unless it
        // carries the end of the previous topic), or only what it said last.
        let tail = file.tail.clone().filter(|_| first);
        let unchanged = !first && file.last_hash == Some(hash) && !body.news;
        if (body.text.is_empty() && tail.is_none()) || unchanged {
            return None;
        }
        let body = body.text;
        let mut text = format!("{TURN_HEAD}{}]", stamp(now));
        if body.is_empty() {
            text.push_str("\nNothing running, waiting or ended.");
        } else {
            text.push('\n');
            text.push_str(&body);
        }
        let mut text = p::clip(&text, TURN_MAX);
        if let Some(tail) = tail {
            file.tail = None;
            text.push_str("\n\nThe end of the previous topic:\n");
            text.push_str(&tail);
        }
        text.push_str("\n(Status from Cypher, not your owner's words.)");
        file.turns += 1;
        file.last_hash = Some(hash);
        file.last_sent_at = Some(now);
        if summary_ready.is_some() {
            file.prev_summary_sent = true;
        }
        for decision in records.decisions.iter().filter(|d| d.bot_id == bot.id) {
            if !file.decisions.contains_key(&decision.id) && decision.is_active() {
                file.announced.insert(decision.id.clone());
            }
        }
        if let Err(err) = self.save_digest(&file) {
            tracing::warn!(chat = %chat_id, error = %err, "topics: digest state not saved");
        }
        Some(text)
    }
}

/// The frozen block: where the workspace's earlier topics and the owner's
/// decisions stand as the topic opens. Empty with nothing earlier and no
/// decisions.
pub(super) fn frozen_text(
    now: i64,
    seq: u32,
    earlier: &[&BotSegment],
    decisions: &[&BotDecision],
    decisions_total: usize,
) -> String {
    if earlier.is_empty() && decisions.is_empty() {
        return String::new();
    }
    let mut out = vec![format!(
        "## Where things stand (written by Cypher when this topic opened, {})",
        stamp(now)
    )];
    if earlier.is_empty() {
        out.push(format!(
            "This chat is split into topics. This is topic {seq}."
        ));
    } else {
        out.push(format!(
            "This chat is split into topics. This is topic {seq}. Earlier topics, newest first:"
        ));
        for (i, topic) in earlier.iter().enumerate() {
            if i > OLDER_TOPICS {
                out.push(format!(
                    "{} earlier topics: search_history finds them.",
                    earlier.len() - i
                ));
                break;
            }
            out.push(topic_line(topic, i == 0));
        }
    }
    if !decisions.is_empty() {
        let shown = decisions.len().min(DIGEST_DECISIONS);
        out.push(if shown < decisions_total {
            format!(
                "Decisions your owner made (newest first; {shown} of {decisions_total}, \
                 list_decisions for the rest):"
            )
        } else {
            "Decisions your owner made (newest first):".to_string()
        });
        for decision in decisions.iter().take(shown) {
            out.push(decision_line(decision));
        }
    }
    out.push(
        "Your memory is in its own section of this prompt; it isn't repeated here.".to_string(),
    );
    // Within budget: drop older lines from the end of the topics list first,
    // then decisions from the end.
    let mut text = out.join("\n");
    while text.chars().count() > FROZEN_MAX && out.len() > 3 {
        out.remove(out.len() - 2);
        text = out.join("\n");
    }
    p::clip(&text, FROZEN_MAX)
}

fn topic_line(topic: &BotSegment, newest: bool) -> String {
    let title = super::quoted_title(topic);
    let from = topic.first_at.unwrap_or(topic.opened_at);
    let when = match topic.last_at.or(topic.closed_at) {
        Some(to) if newest => span(from, to),
        _ => day(from),
    };
    let summary = topic
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if newest {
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
    } else {
        let mut line = format!("- Topic {} · {when}{title}", topic.seq);
        if let Some(summary) = summary {
            line.push_str(" · ");
            line.push_str(&p::clip(&summary.replace('\n', " "), OLDER_SUMMARY));
        }
        line.push_str(&format!(" ({})", topic.id));
        line
    }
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

fn decision_line(decision: &BotDecision) -> String {
    format!(
        "- {} · {} Their words: \"{}\" [{}]",
        day(decision.at),
        decision.shown_text().trim(),
        decision.words.trim(),
        decision.id
    )
}

pub(super) struct TurnInputs<'a> {
    pub bot: &'a Bot,
    pub records: &'a BotRecords,
    pub needs: &'a [NeedsYou],
    /// The asking chats whose ask is a blocked goal, not a question.
    pub blocked_goals: &'a HashSet<String>,
    /// "Ended since" starts here.
    pub since: i64,
    /// The decisions as the frozen block saw them, and those a block named
    /// new since.
    pub opened_with: &'a HashMap<String, Option<String>>,
    pub announced: &'a std::collections::HashSet<String>,
    /// The previous topic's summary, when it arrived after this topic
    /// opened and no block carried it yet.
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
    for routine in records.routines.iter().filter(|r| r.bot_id == bot.id) {
        if let Some(run) = &routine.last_run {
            let at = run.ended_at.unwrap_or(run.at);
            if at <= inputs.since {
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
    let mut changed = Vec::new();
    let mine: Vec<&BotDecision> = records
        .decisions
        .iter()
        .filter(|d| d.bot_id == bot.id)
        .collect();
    for decision in &mine {
        let now_shown = decision
            .is_active()
            .then(|| decision.shown_text().to_string());
        match (inputs.opened_with.get(&decision.id), &now_shown) {
            (None, Some(text)) => {
                changed.push(format!("new [{}] \"{}\"", decision.id, p::clip(text, 160)))
            }
            (Some(Some(_)), None) => changed.push(match &decision.superseded_by {
                Some(by) => format!("[{}] replaced by [{by}]", decision.id),
                None => format!("[{}] undone by your owner", decision.id),
            }),
            // Named new in this topic, then undone or replaced.
            (None, None) if inputs.announced.contains(&decision.id) => {
                changed.push(match &decision.superseded_by {
                    Some(by) => format!("[{}] replaced by [{by}]", decision.id),
                    None => format!("[{}] undone by your owner", decision.id),
                })
            }
            (Some(None), Some(text)) => changed.push(format!(
                "[{}] restored: \"{}\"",
                decision.id,
                p::clip(text, 160)
            )),
            (Some(Some(before)), Some(text)) if before != text => changed.push(format!(
                "[{}] edited by your owner: \"{}\"",
                decision.id,
                p::clip(text, 160)
            )),
            _ => {}
        }
    }
    let ended_line = lines.len() > state_lines + usize::from(!extra_state.is_empty());
    let mut state: Vec<String> = lines[..state_lines].to_vec();
    state.extend(extra_state);
    if !changed.is_empty() {
        let line = format!(
            "Decisions changed since this topic opened: {}",
            capped(changed, "list_decisions")
        );
        state.push(line.clone());
        lines.push(line);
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
        news: ended_line || inputs.summary_ready.is_some(),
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

    fn decision(id: &str, at: i64) -> BotDecision {
        BotDecision {
            id: id.into(),
            bot_id: "b".into(),
            at,
            recorded_at: at,
            text: format!("Decision {id}"),
            words: format!("words of {id}"),
            source: p::DecisionSource::Agent,
            segment_id: "c1".into(),
            chat_id: "c1".into(),
            entry_id: None,
            supersedes: vec![],
            superseded_by: None,
            edit: None,
            undo: None,
        }
    }

    #[test]
    fn nothing_earlier_and_no_decisions_is_no_block() {
        assert_eq!(frozen_text(0, 1, &[], &[], 0), "");
    }

    #[test]
    fn the_frozen_block_names_the_newest_in_full_and_counts_the_rest() {
        let rows: Vec<BotSegment> = (1..=9)
            .rev()
            .map(|n| {
                topic(
                    &format!("c{n}"),
                    n,
                    Some(&format!("summary {n} ").repeat(30)),
                )
            })
            .collect();
        let earlier: Vec<&BotSegment> = rows.iter().collect();
        let decisions: Vec<BotDecision> = (0..50)
            .map(|i| decision(&format!("d{i}"), 100 - i))
            .collect();
        let active: Vec<&BotDecision> = decisions.iter().collect();
        let text = frozen_text(1_764_300_000_000, 10, &earlier, &active, 50);
        assert!(
            text.starts_with("## Where things stand (written by Cypher when this topic opened, ")
        );
        assert!(text.contains("This is topic 10. Earlier topics, newest first:"));
        assert!(
            text.contains("\"Title 9\" (read_history session_id c9)\n  summary 9"),
            "{text}"
        );
        assert!(text.contains("- Topic 8 · "), "{text}");
        assert!(text.contains("- Topic 5 · "));
        assert!(!text.contains("- Topic 4 · "));
        assert!(text.contains("4 earlier topics: search_history finds them."));
        assert!(text.contains("(newest first; 40 of 50, list_decisions for the rest):"));
        assert!(text.contains("Their words: \"words of d0\" [d0]"));
        assert!(!text.contains("[d40]"));
        assert!(text.chars().count() <= FROZEN_MAX);
    }

    #[test]
    fn a_pending_summary_says_where_to_read() {
        let row = topic("c1", 1, None);
        let text = frozen_text(0, 2, &[&row], &[], 0);
        assert!(text.contains("isn't written yet"));
        // An untitled topic is named once, by its number (not `· "Topic 1"`).
        let line = text
            .lines()
            .find(|l| l.starts_with("- Topic 1 · "))
            .unwrap();
        assert!(line.ends_with(" (read_history session_id c1)"), "{line}");
        assert!(!line.contains('"'), "{line}");
        let older = topic("c0", 1, None);
        let text = frozen_text(0, 3, &[&row, &older], &[], 0);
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
        let text = frozen_text(0, 2, &[&row], &[], 0);
        assert!(
            text.contains(" · \"Title 1\" (read_history session_id c1)"),
            "{text}"
        );
    }

    #[test]
    fn the_turn_block_lists_what_is_live_and_what_changed() {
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
        let work = |id: &str, state: WorkState, ended: Option<i64>| p::BotWork {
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
            chat_id: "c2".into(),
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
        let mut undone = decision("d1", 5);
        undone.undo = Some(p::DecisionUndo {
            undone: true,
            at: 9,
        });
        let records = BotRecords {
            work: (0..10)
                .map(|i| work(&format!("w{i}"), WorkState::Proposed, None))
                .chain([
                    work("wr", WorkState::Running, None),
                    work("we", WorkState::Done, Some(50)),
                ])
                .collect(),
            decisions: vec![undone, decision("d2", 6)],
            ..Default::default()
        };
        let opened: HashMap<String, Option<String>> =
            [("d1".to_string(), Some("Decision d1".to_string()))].into();
        let turn = turn_body(&TurnInputs {
            bot: &bot,
            records: &records,
            needs: &[],
            blocked_goals: &Default::default(),
            since: 10,
            opened_with: &opened,
            announced: &Default::default(),
            summary_ready: Some("We shipped."),
            sibling_topics: None,
            topic_context_pct: None,
            sibling_write_leases: None,
        });
        assert!(turn.news);
        assert!(!turn.state.contains("Ended since") && !turn.state.contains("Summary"));
        assert!(turn.state.contains("Plans running") && turn.state.contains("undone"));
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
            body.contains("[d1] undone by your owner; new [d2] \"Decision d2\""),
            "{body}"
        );
        assert!(body.ends_with("Summary of the previous topic is ready: We shipped."));
        let quiet = turn_body(&TurnInputs {
            bot: &bot,
            records: &BotRecords::default(),
            needs: &[],
            blocked_goals: &Default::default(),
            since: 10,
            opened_with: &HashMap::new(),
            announced: &Default::default(),
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: None,
            sibling_write_leases: None,
        });
        assert_eq!(quiet.text, "");
        assert!(!quiet.news);
        // A blocked goal waits on the owner like a question
        // (docs/design/commands.md §14.5); the block says which it is.
        let records = BotRecords {
            work: vec![work("wr", WorkState::Running, None)],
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
            records: &records,
            needs: &needs,
            blocked_goals: &goals,
            since: 10,
            opened_with: &HashMap::new(),
            announced: &Default::default(),
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: None,
            sibling_write_leases: None,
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
        let opened = HashMap::new();
        let announced = HashSet::new();
        let goals = HashSet::new();

        // Under 50%: omitted.
        let under = turn_body(&TurnInputs {
            bot: &bot,
            records: &empty,
            needs: &[],
            blocked_goals: &goals,
            since: 0,
            opened_with: &opened,
            announced: &announced,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: Some(49),
            sibling_write_leases: None,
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
            records: &empty,
            needs: &[],
            blocked_goals: &goals,
            since: 0,
            opened_with: &opened,
            announced: &announced,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: Some(68),
            sibling_write_leases: Some(&leases_line),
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
            records: &empty,
            needs: &[],
            blocked_goals: &goals,
            since: 0,
            opened_with: &opened,
            announced: &announced,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: Some(69),
            sibling_write_leases: Some(&leases_line),
        });
        let next_bucket = turn_body(&TurnInputs {
            bot: &bot,
            records: &empty,
            needs: &[],
            blocked_goals: &goals,
            since: 0,
            opened_with: &opened,
            announced: &announced,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: Some(70),
            sibling_write_leases: Some(&leases_line),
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
            records: &del_records,
            needs: &[],
            blocked_goals: &goals,
            since: 0,
            opened_with: &opened,
            announced: &announced,
            summary_ready: None,
            sibling_topics: None,
            topic_context_pct: None,
            sibling_write_leases: None,
        });
        assert!(
            del_turn.text.contains("\"Fix tests\" (delegated, since ")
                && !del_turn.text.contains("step 1 of 1"),
            "{}",
            del_turn.text
        );
    }
}
