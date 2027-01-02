//! When the current topic closes and how (docs/design/workspace-segments.md
//! §3.2–§3.4): the triggers, the facts they read, and the rollover's steps
//! with its progress file, so an engine killed anywhere in between resumes
//! where it stopped and ends as an uninterrupted run would have.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use cypher_doc::{
    ForwardedFrom, MessagePart, MessageRole, SessionCommandEntry, SessionCommandPayload,
    SessionCommandStatus, SessionMessageEntry,
};
use cypher_proto::{
    self as p, Bot, BotChat, BotOrigin, BotPost, BotSegment, BotThread, Chat, SegmentReason,
    SegmentSeal, SegmentState, SessionStatus, SummaryState, TopicSettings,
};

use super::{OwnerRequest, TOPIC_POST_TEXT, TopicFault, read_json, segment, write_json};
use crate::EngineError;
use crate::bots::Bots;
use crate::host::doc_host::DocHost;
use crate::host::workspace_host::{Fields, record_fields};
use crate::util::{lock, new_id};

/// What a fault stop answers (tests).
pub(super) const FAULT: &str = "topics: stopped by a test fault";

/// The last turns of the closing topic a size or owner rollover hands the
/// new topic's first turn, and their budget (§5.3).
const TAIL_TURNS: usize = 3;
pub(super) const TAIL_MAX: usize = 8_000;

/// What the triggers read about the current topic.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::bots) struct Facts {
    pub bytes: u64,
    pub entries: u32,
    pub owner_messages: u32,
    /// Owner messages that are not slash commands (`/topic` itself, a
    /// `/compact`): what the owner has said in the topic.
    pub owner_said: u32,
    pub first_at: Option<i64>,
    pub last_at: Option<i64>,
    pub last_owner_at: Option<i64>,
    pub first_owner_message: Option<String>,
    /// A turn is in flight.
    pub running: bool,
    /// The chat asks the owner something.
    pub asking: bool,
    /// A command waits in its ledger (the owner's `/topic` aside).
    pub pending: bool,
}

/// Which trigger is due (§3.2), `None` when none. Nothing rolls while the
/// chat asks; the owner's request and the hard cap wait for the turn and
/// the queue; idle and the soft cap also wait for a quiet stretch, counted
/// from the topic's opening at the earliest (`opened_at`: a message dated
/// before it, from a device whose clock is off, never closes a topic that
/// just opened).
pub(super) fn due(
    facts: &Facts,
    settings: &TopicSettings,
    owner: bool,
    opened_at: i64,
    now: i64,
) -> Option<SegmentReason> {
    if facts.asking || facts.running || facts.pending {
        return None;
    }
    if owner {
        return Some(SegmentReason::Owner);
    }
    if facts.bytes >= p::HARD_BYTES {
        return Some(SegmentReason::Size);
    }
    let quiet_for = now - facts.last_at.unwrap_or(opened_at).max(opened_at);
    if facts.bytes >= p::SOFT_BYTES && quiet_for >= p::SOFT_QUIET_MS {
        return Some(SegmentReason::Size);
    }
    if let (Some(idle), Some(last)) = (settings.idle_ms(), facts.last_owner_at)
        && now - last.max(opened_at) >= idle
        && (facts.owner_messages >= p::IDLE_MIN_OWNER_MESSAGES || facts.bytes >= p::IDLE_MIN_BYTES)
    {
        return Some(SegmentReason::Idle);
    }
    None
}

/// The message ids the engine's own agents wrote in a ledger.
pub(super) fn agent_message_ids(commands: &[SessionCommandEntry]) -> HashSet<String> {
    commands
        .iter()
        .filter(|c| c.author.is_some())
        .filter_map(|c| message_id(&c.payload).map(str::to_owned))
        .collect()
}

pub(super) fn message_id(payload: &SessionCommandPayload) -> Option<&str> {
    match payload {
        SessionCommandPayload::Run { message_id, .. } => Some(message_id),
        SessionCommandPayload::Steer { message_id, .. } => message_id.as_deref(),
        _ => None,
    }
}

/// An owner message (§3.1): a user entry no agent wrote: not one whose
/// command has an author, not a notice turn (`bot-event-`), not an id the
/// engine's agents minted before commands said who wrote them.
pub(super) fn is_owner_entry(entry: &SessionMessageEntry, agents: &HashSet<String>) -> bool {
    entry.role == MessageRole::User
        && !entry.id.starts_with(p::BOT_EVENT_PREFIX)
        && !entry.id.starts_with("bot-answer-")
        && !entry.id.starts_with("peer-")
        && !entry.id.ends_with("-brief")
        && !agents.contains(&entry.id)
}

/// The text a user entry shows.
pub(super) fn entry_text(entry: &SessionMessageEntry) -> String {
    entry
        .parts
        .iter()
        .filter_map(|part| match part {
            MessagePart::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a session row waits on the owner: its `asking` (an open
/// question, a subagent's mirrored into it, or a blocked goal,
/// docs/design/commands.md §14.5), or, from a host that writes no
/// `asking`, its status. The one fact Needs you reads.
pub(super) fn row_asks(row: &p::Session) -> bool {
    row.asking.is_some() || row.status == SessionStatus::AwaitingInput
}

/// Whether a session row is actively executing (its own turn is working, or a
/// background subagent launched from it is still running).
fn row_working(row: &p::Session) -> bool {
    row.status == SessionStatus::Working
        || row
            .subagents
            .iter()
            .any(|run| run.status == p::SubagentRunStatus::Running)
}

/// Whether `chat_id` waits on the owner: its row asks ([`row_asks`]) or its
/// doc holds an unanswered question. Reads local state without opening the
/// handle, touching `last_access`, or dialing a room (CH1).
pub(super) fn has_open_question(doc_host: &DocHost, chat_id: &str) -> bool {
    let asking = doc_host
        .sessions()
        .and_then(|s| s.session_status(chat_id))
        .is_some_and(|s| row_asks(&s));
    asking
        || doc_host
            .read_local_readonly(chat_id, |doc| {
                doc.read_entries().ok().is_some_and(|entries| {
                    entries.iter().any(|e| {
                        e.parts.iter().any(|part| {
                            matches!(
                                part,
                                MessagePart::Input {
                                    resolved: false,
                                    ..
                                }
                            )
                        })
                    })
                })
            })
            .ok()
            .flatten()
            .unwrap_or(false)
}

/// Where a rollover stands, saved after each step
/// (`<store>/topics/<botId>.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Progress {
    pub bot_id: String,
    #[serde(default)]
    pub migration: bool,
    /// The closing topic's chat.
    pub from: String,
    /// The closing topic's row (none for a migrated legacy doc, whose rows
    /// are its ranges).
    #[serde(default)]
    pub from_segment: Option<String>,
    /// The new topic's `prev` and `seq`.
    pub prev: String,
    pub seq: u32,
    /// The new topic's chat id, minted before anything is written.
    pub to: String,
    pub reason: SegmentReason,
    /// The last step done.
    pub step: u8,
    /// When it began: the closing topic's `closedAt`, the new one's
    /// `openedAt`.
    pub at: i64,
    /// `/topic`'s text: the new topic's first message.
    #[serde(default)]
    pub first: Option<FirstMessage>,
    /// A migration's cut (§9.3).
    #[serde(default)]
    pub cut: Option<super::migrate::SavedCut>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FirstMessage {
    pub text: String,
    /// The `/topic` command it came with (its id, or the message id when
    /// the ledger no longer has it).
    pub command_id: String,
}

impl Bots {
    fn progress_path(&self, bot_id: &str) -> std::path::PathBuf {
        self.topics_dir()
            .join(format!("{}.json", super::file_name(bot_id)))
    }

    pub(super) fn read_progress(&self, bot_id: &str) -> Option<Progress> {
        read_json(&self.progress_path(bot_id))
    }

    pub(super) fn save_progress(&self, progress: &Progress) -> Result<(), EngineError> {
        write_json(&self.progress_path(&progress.bot_id), progress)?;
        Ok(())
    }

    fn clear_progress(&self, bot_id: &str) {
        let path = self.progress_path(bot_id);
        if let Err(err) = std::fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %path.display(), error = %err, "topics: progress not removed");
        }
    }

    /// Stop here when a test asked to (as if killed after `step`).
    pub(super) fn fault_after(&self, fault: TopicFault) -> Result<(), EngineError> {
        let mut slot = lock(&self.inner.topics.fault);
        if *slot == Some(fault) {
            *slot = None;
            return Err(EngineError::Other(FAULT.into()));
        }
        Ok(())
    }

    /// What the triggers read about `chat_id` now. `ignore` is a message id
    /// whose command doesn't count as pending (the `/topic` being handled).
    /// Reads local state without opening the handle, touching `last_access`,
    /// or dialing a room (CH1).
    pub(in crate::bots) fn facts(
        &self,
        chat_id: &str,
        ignore: Option<&str>,
    ) -> Result<Facts, EngineError> {
        let doc_host = &self.inner.doc_host;
        let row = doc_host.sessions().and_then(|s| s.session_status(chat_id));
        let status = row.as_ref().map(|s| s.status);
        let row_asking = row.as_ref().is_some_and(row_asks);
        let running = status == Some(SessionStatus::Working);
        let Some(facts) = doc_host
            .read_local_readonly(chat_id, |doc| -> Result<Facts, EngineError> {
                let entries = doc.read_entries()?;
                let commands = doc.read_commands()?;
                let agents = agent_message_ids(&commands);
                let pending = commands.iter().any(|c| {
                    c.status == SessionCommandStatus::Pending
                        && (ignore.is_none() || message_id(&c.payload) != ignore)
                });
                let owners: Vec<&SessionMessageEntry> = entries
                    .iter()
                    .filter(|e| is_owner_entry(e, &agents))
                    .collect();
                let asking = row_asking
                    || entries.iter().any(|e| {
                        e.parts.iter().any(|part| {
                            matches!(
                                part,
                                MessagePart::Input {
                                    resolved: false,
                                    ..
                                }
                            )
                        })
                    });
                let version = crate::host::doc_host::version_hex(doc.doc());
                let cached = lock(&self.inner.topics.sizes)
                    .get(chat_id)
                    .filter(|(at, _)| *at == version)
                    .map(|(_, bytes)| *bytes);
                let bytes = match cached {
                    Some(bytes) => bytes,
                    None => {
                        let bytes = doc.export_snapshot()?.len() as u64;
                        lock(&self.inner.topics.sizes)
                            .insert(chat_id.to_string(), (version, bytes));
                        bytes
                    }
                };
                let activity = |e: &SessionMessageEntry| e.completed_at.unwrap_or(e.created_at);
                Ok(Facts {
                    bytes,
                    entries: entries.len() as u32,
                    owner_messages: owners.len() as u32,
                    owner_said: owners
                        .iter()
                        .filter(|e| !entry_text(e).trim_start().starts_with('/'))
                        .count() as u32,
                    first_at: entries.iter().map(|e| e.created_at).min(),
                    last_at: entries.iter().map(activity).max(),
                    last_owner_at: owners.iter().map(|e| e.created_at).max(),
                    first_owner_message: owners
                        .first()
                        .map(|e| entry_text(e))
                        .filter(|t| !t.trim().is_empty()),
                    running,
                    asking,
                    pending,
                })
            })?
            .transpose()?
        else {
            return Ok(Facts {
                running,
                asking: row_asking,
                ..Default::default()
            });
        };
        Ok(facts)
    }

    /// Evaluate idle timeout, size rollover, and explicit `/topic` requests
    /// independently per open topic.
    ///
    /// Only opens a replacement fresh topic when closing the LAST open topic
    /// (or on an explicit `/topic` command); when other open topics remain,
    /// an idle/oversized topic closes cleanly (promoting its active scoped
    /// routines & advancing `Bot.chatId` if needed) without forcing a new
    /// empty topic.
    pub(super) async fn roll_if_due(
        &self,
        bot: &Bot,
        rows: &[BotSegment],
        now: i64,
    ) -> Result<Vec<(String, String)>, EngineError> {
        let mut newly_closed_unsealed = Vec::new();
        let open_ids: Vec<String> = p::all_open_topics(rows, &bot.id)
            .into_iter()
            .map(|s| s.chat_id.clone())
            .collect();
        for chat_id in open_ids {
            let live_bot = self
                .inner
                .workspace
                .bot(&bot.id)?
                .unwrap_or_else(|| bot.clone());
            let live_rows = super::segments(&self.inner.workspace, &live_bot.id);
            let Some(current) = live_rows
                .iter()
                .find(|s| s.id == chat_id && !s.is_range() && s.state == SegmentState::Open)
                .cloned()
            else {
                continue;
            };
            let Some(chat) = self.inner.workspace.chat(&chat_id)? else {
                continue;
            };
            if chat.device_id != self.device_id() {
                continue;
            }
            let request = lock(&self.inner.topics.requests).get(&chat_id).cloned();
            if request.is_none() && self.topics_reverted(&live_bot.id) {
                continue;
            }
            // A turn in flight: nothing can roll; skip reading the doc.
            let working = self
                .inner
                .doc_host
                .sessions()
                .and_then(|s| s.session_status(&chat_id))
                .is_some_and(|s| s.status == SessionStatus::Working);
            if working {
                continue;
            }
            let ignore = request.as_ref().and_then(|r| r.message_id.as_deref());
            let facts = self.facts(&chat_id, ignore)?;
            let Some(reason) = due(
                &facts,
                &live_bot.topics,
                request.is_some(),
                current.opened_at,
                now,
            ) else {
                continue;
            };
            if self.auto_close_blocked_by_children(&live_bot.id, &chat_id, reason) {
                continue;
            }
            let remaining: Vec<&BotSegment> = p::all_open_topics(&live_rows, &live_bot.id)
                .into_iter()
                .filter(|s| s.chat_id != chat_id)
                .collect();
            if reason == SegmentReason::Idle && !remaining.is_empty() {
                // Other open topics remain: auto-archive this idle topic cleanly
                // without creating a new empty replacement topic.
                let (_, _, did_close) = self.close_open_topic_without_replacement(
                    &live_bot, &current, &remaining, now, true,
                )?;
                if did_close
                    && !lock(&self.inner.topics.sealing).contains(&current.id)
                    && lock(&self.inner.topics.seal_tried).insert(current.id.clone())
                {
                    newly_closed_unsealed.push((current.id.clone(), current.chat_id.clone()));
                }
            } else {
                // Oversized topics (`Size`), explicit `/topic` requests (`Owner`),
                // and idle auto-archive of the sole remaining open topic roll over
                // in-place so the workspace never drops an active conversation or
                // loses its last open chat.
                let first = request.as_ref().and_then(|r| self.first_message(r));
                let next_seq = live_rows.iter().map(|s| s.seq).max().unwrap_or(0) + 1;
                self.roll(&live_bot, &current, next_seq, reason, first, ignore, now)
                    .await?;
            }
        }
        Ok(newly_closed_unsealed)
    }

    /// Whether `reason` is blocked from closing `chat_id` by live or
    /// idle-protected children:
    /// - `SegmentReason::Idle` checks [`Self::topic_has_protected_children`];
    /// - `SegmentReason::Size` checks [`Self::topic_has_active_children`];
    /// - `SegmentReason::Owner` (explicit `/topic`) and other non-automatic
    ///   reasons are never blocked here.
    pub(super) fn auto_close_blocked_by_children(
        &self,
        bot_id: &str,
        chat_id: &str,
        reason: SegmentReason,
    ) -> bool {
        match reason {
            SegmentReason::Idle => self.topic_has_protected_children(bot_id, chat_id),
            SegmentReason::Size => self.topic_has_active_children(bot_id, chat_id),
            _ => false,
        }
    }

    /// Whether `chat_id` currently owns any live or waiting child activity
    /// that must never be interrupted by automatic topic closure (`Size` or
    /// `Idle`):
    /// - live `Work` (`Proposed` or `Running`, both `Delegate` and
    ///   `Orchestrate`), or any associated work session still `Working` /
    ///   asking;
    /// - running or pending-start (`run_requested_at`, unless skipped)
    ///   topic-scoped `Routine`, or any of its sessions still `Working` /
    ///   asking;
    /// - any active session / background subagent on `chat_id` itself;
    /// - any pending `Needs you` item attributed to `chat_id` (direct topic
    ///   question, `BotApproval`, worker/routine session question, or proposed
    ///   plan).
    pub(super) fn topic_has_active_children(&self, bot_id: &str, chat_id: &str) -> bool {
        let records = self.inner.workspace.read_bot_records();
        let sessions = self.inner.workspace.read_sessions().unwrap_or_default();
        self.topic_has_active_children_in(&records, &sessions, bot_id, chat_id)
    }

    fn topic_has_active_children_in(
        &self,
        records: &p::BotRecords,
        sessions: &[p::Session],
        bot_id: &str,
        chat_id: &str,
    ) -> bool {
        let asking = |cid: &str| {
            sessions.iter().any(|s| s.chat_id == cid && row_asks(s))
                || has_open_question(&self.inner.doc_host, cid)
        };
        let working = |cid: &str| {
            self.inner
                .doc_host
                .sessions()
                .and_then(|s| s.session_status(cid))
                .is_some_and(|s| row_working(&s))
                || sessions.iter().any(|s| s.chat_id == cid && row_working(s))
        };

        if working(chat_id) {
            return true;
        }

        // 1. Live Work (Proposed / Running, Delegate or Orchestrate) or any
        //    associated work session still working or asking.
        for work in records
            .work
            .iter()
            .filter(|w| w.bot_id == bot_id && w.chat_id == chat_id)
        {
            if work.is_live() {
                return true;
            }
            if work
                .plan_chat_ids()
                .into_iter()
                .chain(work.thread_chat_id.as_deref())
                .any(|cid| working(cid) || asking(cid))
            {
                return true;
            }
        }

        // 2. Active topic-scoped Routine: currently Running, has an unconsumed
        //    non-skipped manual `run_requested_at`, or any of its sessions is
        //    still working or asking.
        let bot = self.inner.workspace.bot(bot_id).ok().flatten();
        let spaces = self.inner.workspace.read_spaces().unwrap_or_default();
        for routine in records.routines.iter().filter(|r| {
            r.bot_id == bot_id && r.topic_chat_id.as_deref().map(str::trim) == Some(chat_id)
        }) {
            if routine
                .last_run
                .as_ref()
                .is_some_and(|run| run.outcome == p::RunOutcome::Running)
            {
                return true;
            }
            if bot
                .as_ref()
                .is_some_and(|bot| crate::bots::memory::routine_run_pending(bot, routine, &spaces))
            {
                return true;
            }
            if routine
                .session_ids()
                .into_iter()
                .any(|cid| working(cid) || asking(cid))
            {
                return true;
            }
        }

        // 3. Pending `Needs you` items belonging to this topic (direct topic
        //    question, `BotApproval`, asking worker/routine session, proposed
        //    plan).
        p::aggregated_needs_you(records, bot_id, None, asking)
            .into_iter()
            .any(|item| item.topic.topic_chat_id.as_deref() == Some(chat_id))
    }

    /// Whether `chat_id` still owns active children or idle-protected children
    /// (unread finished `Work`, enabled idle topic-scoped `Routine`s) that must
    /// exempt it from idle auto-archiving.
    pub(super) fn topic_has_protected_children(&self, bot_id: &str, chat_id: &str) -> bool {
        let records = self.inner.workspace.read_bot_records();
        let sessions = self.inner.workspace.read_sessions().unwrap_or_default();
        if self.topic_has_active_children_in(&records, &sessions, bot_id, chat_id) {
            return true;
        }
        let asking = |cid: &str| {
            sessions.iter().any(|s| s.chat_id == cid && row_asks(s))
                || has_open_question(&self.inner.doc_host, cid)
        };
        !p::topic_spine_children(chat_id, &records.work, &records.routines, asking).is_empty()
    }

    /// `/topic`'s text with the command it came in.
    fn first_message(&self, request: &OwnerRequest) -> Option<FirstMessage> {
        let text = request.first.clone()?;
        let message_id = request.message_id.clone().unwrap_or_else(new_id);
        let command_id = self
            .inner
            .doc_host
            .open(&request.chat_id)
            .ok()
            .and_then(|h| h.doc().read_commands().ok())
            .and_then(|commands| {
                commands
                    .into_iter()
                    .find(|c| message_id_of(c) == Some(message_id.as_str()))
                    .map(|c| c.id)
            })
            .unwrap_or(message_id);
        Some(FirstMessage { text, command_id })
    }

    /// Close `current` and open a new topic after it (§3.4).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn roll(
        &self,
        bot: &Bot,
        current: &BotSegment,
        next_seq: u32,
        reason: SegmentReason,
        first: Option<FirstMessage>,
        ignore: Option<&str>,
        now: i64,
    ) -> Result<(), EngineError> {
        let from = current.chat_id.clone();
        // 1. Hold the drain, then check again with nothing able to arrive.
        if !self.inner.doc_host.hold_commands(&from) {
            return Ok(());
        }
        let facts = match self.facts(&from, ignore) {
            Ok(facts) => facts,
            Err(err) => {
                self.inner.doc_host.release_commands(&from);
                return Err(err);
            }
        };
        if facts.running
            || facts.asking
            || facts.pending
            || self.auto_close_blocked_by_children(&bot.id, &from, reason)
        {
            self.inner.doc_host.release_commands(&from);
            return Ok(());
        }
        // 2. Mint the new topic and mark the old one closing.
        let progress = Progress {
            bot_id: bot.id.clone(),
            migration: false,
            from: from.clone(),
            from_segment: Some(current.id.clone()),
            prev: current.id.clone(),
            seq: next_seq,
            to: new_id(),
            reason,
            step: 2,
            at: now,
            first,
            cut: None,
        };
        self.save_progress(&progress)?;
        lock(&self.inner.topics.requests).remove(&from);
        let mut closing = current.clone();
        closing.state = SegmentState::Closing;
        closing.next = Some(progress.to.clone());
        self.inner.workspace.put_record(
            p::KIND_BOT_SEGMENTS,
            &closing.id,
            &closing,
            Fields::Only(&["state", "next"]),
        )?;
        tracing::info!(bot = %bot.id, from = %from, to = %progress.to, reason = reason.as_str(),
            bytes = facts.bytes, entries = facts.entries, owner_messages = facts.owner_messages,
            "topic closing");
        self.fault_after(TopicFault::RolloverAfter(2))?;
        self.continue_roll(bot, progress, now).await
    }

    /// Finish a rollover from the step after `progress.step` (a fresh one
    /// from 3; a resumed one wherever it stopped).
    pub(super) async fn continue_roll(
        &self,
        bot: &Bot,
        mut progress: Progress,
        now: i64,
    ) -> Result<(), EngineError> {
        // A migration's own steps are 2 (the cut) and 3 (its rows); its
        // rollover's follow on from 4.
        let fault = |step: u8| {
            if progress.migration {
                TopicFault::MigrationAfter(step + 1)
            } else {
                TopicFault::RolloverAfter(step)
            }
        };
        let doc_host = self.inner.doc_host.clone();
        let workspace = self.inner.workspace.clone();
        // A resumed rollover holds the drain again (a restart dropped it).
        doc_host.hold_commands(&progress.from);
        if progress.step < 3 {
            doc_host.drop_unpublished(&progress.to);
            self.build_new_topic(bot, &progress)?;
            progress.step = 3;
            self.save_progress(&progress)?;
            self.fault_after(fault(3))?;
        }
        if progress.step < 4 {
            self.publish_new_topic(bot, &progress)?;
            progress.step = 4;
            self.save_progress(&progress)?;
            self.fault_after(fault(4))?;
        }
        if progress.step < 5 {
            doc_host.promote_or_open(&progress.to)?;
            progress.step = 5;
            self.save_progress(&progress)?;
            self.fault_after(fault(5))?;
        }
        if progress.step < 6 {
            if let Some(seq) = self.seal_topic_checkpoint(&progress.from).await {
                self.note_seal_checkpoint(&progress, seq)?;
            }
            doc_host.release_commands(&progress.from);
            progress.step = 6;
            self.save_progress(&progress)?;
            self.fault_after(fault(6))?;
        }
        if progress.step < 7 {
            self.after_close(&progress).await?;
            progress.step = 7;
            self.save_progress(&progress)?;
            self.fault_after(fault(7))?;
        }
        doc_host.release_commands(&progress.from);
        self.clear_progress(&progress.bot_id);
        tracing::info!(bot = %bot.id, from = %progress.from, to = %progress.to,
            reason = progress.reason.as_str(), at = now, "new topic opened");
        workspace.flush();
        Ok(())
    }

    /// Step 3: the new topic's doc, unpublished: its opening post, the live
    /// plans' bodies, then a persisted snapshot; and the digest its agent
    /// starts with.
    fn build_new_topic(&self, bot: &Bot, progress: &Progress) -> Result<(), EngineError> {
        let doc_host = &self.inner.doc_host;
        let to = doc_host.open_ephemeral(&progress.to)?;
        let post = crate::bots::notice::post_entry(
            &p::topic_post_id(&progress.to),
            TOPIC_POST_TEXT,
            BotPost::Topic {
                segment_id: progress.to.clone(),
                prev_segment_id: Some(progress.prev.clone()),
                reason: progress.reason,
            },
            self.device_id(),
            progress.at,
        );
        to.doc().push_message(&post)?;
        let from = doc_host.open(&progress.from)?;
        for work in self.live_plans_of(bot, &progress.from) {
            if let Some(bodies) = from.doc().plan_body(&work.id) {
                if let Some(plan) = &bodies.plan {
                    to.doc().put_plan_body(&work.id, plan)?;
                }
                if let Some(result) = &bodies.result {
                    to.doc().put_plan_result(&work.id, result)?;
                }
            }
        }
        doc_host.prepare_promotion(&progress.to)?;
        let is_rollover = matches!(
            progress.reason,
            SegmentReason::Size | SegmentReason::Owner | SegmentReason::HostTransfer
        );
        let tail = is_rollover.then(|| self.tail_of(&progress.from)).flatten();
        self.write_digest(
            bot,
            &progress.to,
            Some(&progress.prev),
            tail,
            is_rollover,
            progress.at,
        )?;
        Ok(())
    }

    /// The last turns of `chat_id`, verbatim (§5.3).
    /// Each turn gets a third of the budget, from its start (the owner's
    /// message, then what answered it).
    pub(in crate::bots) fn tail_of(&self, chat_id: &str) -> Option<String> {
        let entries = self.inner.doc_host.read_transcript(chat_id).ok()??;
        let turns = crate::session::native::brief_turns(&entries);
        let start = turns.len().saturating_sub(TAIL_TURNS);
        let text: Vec<String> = turns[start..]
            .iter()
            .map(|turn| p::clip(turn, TAIL_MAX / TAIL_TURNS))
            .collect();
        let text = text.join("\n\n");
        let text = text.trim();
        (!text.is_empty()).then(|| p::clip(text, TAIL_MAX))
    }

    /// The plans of `bot` proposed in `chat_id` that still run or wait.
    pub(in crate::bots) fn live_plans_of(&self, bot: &Bot, chat_id: &str) -> Vec<p::BotWork> {
        self.inner
            .workspace
            .read_bot_records()
            .work
            .into_iter()
            .filter(|w| w.bot_id == bot.id && w.chat_id == chat_id && w.is_live())
            .collect()
    }

    /// Step 4: one registry batch: the new chat and its row, `Bot.chatId`, the
    /// old chat's marker and row, the live plans' chat. Idempotent upserts.
    fn publish_new_topic(&self, bot: &Bot, progress: &Progress) -> Result<(), EngineError> {
        let workspace = &self.inner.workspace;
        let from_chat = workspace
            .chat(&progress.from)?
            .ok_or_else(|| EngineError::Other("the closing topic's chat is gone".into()))?;
        let mut new_chat = new_topic_chat(bot, &from_chat, &progress.to, progress.at);
        let closing_row = progress
            .from_segment
            .as_deref()
            .and_then(|id| segment(workspace, id));
        let carry_same_topic = progress.reason == SegmentReason::Size;
        let carry_title = carry_same_topic
            .then(|| closing_row.as_ref().and_then(|row| row.title.clone()))
            .flatten();
        if let Some(ref title) = carry_title {
            new_chat.title = Some(title.clone());
        }
        let new_row = BotSegment {
            id: progress.to.clone(),
            bot_id: bot.id.clone(),
            chat_id: progress.to.clone(),
            seq: progress.seq,
            state: SegmentState::Open,
            reason: progress.reason,
            opened_at: progress.at,
            title: carry_title,
            prev: Some(progress.prev.clone()),
            ..Bots::first_row(bot)
        };
        let closed = match &progress.from_segment {
            Some(id) => {
                let facts = self.facts(&progress.from, None)?;
                let mut row = segment(workspace, id)
                    .ok_or_else(|| EngineError::Other("the closing topic's row is gone".into()))?;
                row.state = SegmentState::Closed;
                row.closed_at = Some(progress.at);
                row.entries = facts.entries;
                row.owner_messages = facts.owner_messages;
                row.bytes = facts.bytes;
                row.first_at = facts.first_at;
                row.last_at = facts.last_at;
                row.next = Some(progress.to.clone());
                row.summary_state = SummaryState::Pending;
                row.seal = Some(SegmentSeal {
                    version: self.inner.doc_host.doc_version(&progress.from)?,
                    checkpoint_seq: None,
                    bytes: facts.bytes,
                    at: progress.at,
                });
                Some(record_fields(&row, Fields::All)?)
            }
            None => None,
        };
        let plans = self.live_plans_of(bot, &progress.from);
        let active_routines = self.active_topic_routines(&bot.id, &progress.from);
        let update_primary = progress.migration || bot.chat_id == progress.from;
        let new_row_fields = record_fields(&new_row, Fields::All)?;
        let closed_marker = BotChat::thread(&bot.id, BotOrigin::Owner, BotThread::Segment);
        workspace.batch(|doc| -> Result<(), cypher_doc::DocError> {
            if doc.chat(&progress.to)?.is_none() {
                doc.upsert_chat(&new_chat)?;
            }
            doc.put_record(p::KIND_BOT_SEGMENTS, &progress.to, new_row_fields)?;
            if update_primary {
                doc.set_bot_chat_id(&bot.id, &progress.to)?;
            }
            doc.set_chat_bot_marker(&progress.from, &closed_marker)?;
            if let (Some(id), Some(fields)) = (&progress.from_segment, closed) {
                doc.put_record(p::KIND_BOT_SEGMENTS, id, fields)?;
            }
            for work in &plans {
                let mut fields = serde_json::Map::new();
                fields.insert("chatId".into(), serde_json::json!(progress.to));
                doc.update_record(p::KIND_BOT_WORK, &work.id, fields)?;
            }
            for routine in &active_routines {
                let mut fields = serde_json::Map::new();
                let next_topic = if carry_same_topic {
                    serde_json::json!(progress.to)
                } else {
                    serde_json::Value::Null
                };
                fields.insert("topicChatId".into(), next_topic);
                doc.update_record(p::KIND_BOT_ROUTINES, &routine.id, fields)?;
            }
            Ok(())
        })?;
        if !carry_same_topic && let Some(ref closed_seg) = closing_row {
            self.log_promoted_routines(bot, closed_seg, &active_routines);
        }
        self.release_write_leases(&progress.from);
        Ok(())
    }

    /// Step 6: the row(s) of the closed doc learn the checkpoint that seals it.
    fn note_seal_checkpoint(&self, progress: &Progress, seq: u64) -> Result<(), EngineError> {
        let workspace = &self.inner.workspace;
        let ids: Vec<String> = match &progress.from_segment {
            Some(id) => vec![id.clone()],
            None => super::segments(workspace, &progress.bot_id)
                .into_iter()
                .filter(|s| s.chat_id == progress.from && s.id != progress.to)
                .map(|s| s.id)
                .collect(),
        };
        for id in ids {
            if let Some(mut row) = segment(workspace, &id)
                && let Some(seal) = row.seal.as_mut()
            {
                seal.checkpoint_seq = Some(seq);
                workspace.put_record(p::KIND_BOT_SEGMENTS, &id, &row, Fields::Only(&["seal"]))?;
            }
        }
        Ok(())
    }

    /// Step 7: the closed topic's parked process goes; the new topic gets its
    /// first message (the text after `/topic`) and the chat's grants.
    async fn after_close(&self, progress: &Progress) -> Result<(), EngineError> {
        let doc_host = &self.inner.doc_host;
        if let Some(sessions) = doc_host.sessions()
            && let Err(err) = sessions.quiesce_idle_for_fork(&progress.from).await
        {
            tracing::debug!(chat = %progress.from, error = %err, "closed topic: process not stopped");
        }
        self.seed_topic_grants(&progress.from, &progress.to);
        if let Some(first) = &progress.first {
            let request = doc_host
                .request_from_chat_row(&progress.to, &first.text)
                .ok_or_else(|| EngineError::Other("the new topic has no row".into()))?;
            doc_host.queue_forwarded(
                &progress.to,
                SessionCommandPayload::Run {
                    request,
                    message_id: format!("topic-first-{}", progress.to),
                    agent_prompt: None,
                },
                ForwardedFrom {
                    chat_id: progress.from.clone(),
                    command_id: first.command_id.clone(),
                },
                None,
            )?;
        }
        Ok(())
    }

    /// Finish a rollover the progress file says is under way.
    pub(super) async fn resume(
        &self,
        bot: &Bot,
        progress: Progress,
        now: i64,
    ) -> Result<(), EngineError> {
        if progress.bot_id != bot.id {
            return Ok(());
        }
        tracing::info!(bot = %bot.id, step = progress.step, migration = progress.migration,
            "topics: resuming");
        if progress.migration {
            return self.continue_migration(bot, progress, now).await;
        }
        self.continue_roll(bot, progress, now).await
    }

    /// A closing row with no progress file (it was lost): resume from what
    /// the rows say.
    pub(super) async fn resume_from_rows(
        &self,
        bot: &Bot,
        closing: BotSegment,
        now: i64,
    ) -> Result<(), EngineError> {
        let Some(to) = closing.next.clone() else {
            // Never got as far as naming the next topic: open again.
            let mut row = closing.clone();
            row.state = SegmentState::Open;
            return self.inner.workspace.put_record(
                p::KIND_BOT_SEGMENTS,
                &row.id,
                &row,
                Fields::Only(&["state"]),
            );
        };
        let published = self.inner.workspace.chat(&to)?.is_some();
        let progress = Progress {
            bot_id: bot.id.clone(),
            migration: false,
            from: closing.chat_id.clone(),
            from_segment: Some(closing.id.clone()),
            prev: closing.id.clone(),
            seq: closing.seq + 1,
            to,
            reason: SegmentReason::Unknown,
            step: if published { 4 } else { 2 },
            at: now,
            first: None,
            cut: None,
        };
        self.save_progress(&progress)?;
        self.continue_roll(bot, progress, now).await
    }

    /// Collect closed topics whose seal checkpoint never landed (excluding any
    /// currently sealing in a background archive finisher) and mark them tried
    /// once per engine run.
    pub(super) fn unsealed_candidates(&self, rows: &[BotSegment]) -> Vec<(String, String)> {
        let sealing = lock(&self.inner.topics.sealing);
        let mut tried = lock(&self.inner.topics.seal_tried);
        let mut out = Vec::new();
        for row in rows {
            let unsealed = row.state == SegmentState::Closed
                && row
                    .seal
                    .as_ref()
                    .is_some_and(|s| s.checkpoint_seq.is_none())
                && !row.is_range();
            if !unsealed || sealing.contains(&row.id) || !tried.insert(row.id.clone()) {
                continue;
            }
            out.push((row.id.clone(), row.chat_id.clone()));
        }
        out
    }

    /// Perform network checkpoint uploads for `candidates` outside `topics.run`,
    /// recording `seal.checkpoint_seq` only if the segment still exists and has
    /// not been sealed yet.
    pub(super) async fn retry_seals_unlocked(&self, candidates: Vec<(String, String)>) {
        for (row_id, chat_id) in candidates {
            if let Some(seq) = self.seal_topic_checkpoint(&chat_id).await {
                let wrote = self.inner.workspace.update_record_with::<BotSegment>(
                    p::KIND_BOT_SEGMENTS,
                    &row_id,
                    |current| {
                        let mut next = current.clone();
                        let seal = next.seal.as_mut()?;
                        if seal.checkpoint_seq.is_some() {
                            return None;
                        }
                        seal.checkpoint_seq = Some(seq);
                        Some((next, Fields::Only(&["seal"])))
                    },
                );
                if let Err(err) = wrote {
                    tracing::warn!(topic = %row_id, error = %err, "topics: seal not recorded");
                }
            }
        }
    }
}

/// The Pi session entry kinds of a chat's grants (pi-runtime/policy/grants.ts).
const GRANT_ENTRY: &str = "cypher-permissions.grant";
const REVOKE_ENTRY: &str = "cypher-permissions.revoke";

/// The live "allow for this chat" grants in a Pi session file's lines,
/// tagged with `chat_id`: granted, not revoked (§3.6).
pub(super) fn live_chat_grants(session: &str, chat_id: &str) -> Vec<serde_json::Value> {
    let mut grants: Vec<serde_json::Value> = Vec::new();
    let mut revoked = HashSet::new();
    for line in session.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if entry["type"] != "custom" || entry["data"]["chatId"] != chat_id {
            continue;
        }
        let data = &entry["data"];
        match entry["customType"].as_str() {
            Some(GRANT_ENTRY) if data["scope"] == "chat" && data["id"].is_string() => {
                grants.push(data.clone());
            }
            Some(REVOKE_ENTRY) => {
                if let Some(id) = data["id"].as_str() {
                    revoked.insert(id.to_string());
                }
            }
            _ => {}
        }
    }
    grants.retain(|g| !g["id"].as_str().is_some_and(|id| revoked.contains(id)));
    grants
}

impl Bots {
    fn grants_seed_path(&self, chat_id: &str) -> std::path::PathBuf {
        self.topics_dir()
            .join(format!("{}.grants.json", super::file_name(chat_id)))
    }

    /// The closing topic's chat grants, for the new topic's first run
    /// (`CYPHER_PERMISSION_SEED`). Pi chats only: a native Claude chat's
    /// grants live in its policy sidecar, which a new topic doesn't read.
    pub(super) fn carry_grants(&self, from: &str, to: &str) {
        let Some(path) = self
            .inner
            .workspace
            .chat(from)
            .ok()
            .flatten()
            .and_then(|chat| chat.harness_session_id)
            .filter(|p| p.ends_with(".jsonl"))
        else {
            return;
        };
        let Ok(session) = std::fs::read_to_string(&path) else {
            return;
        };
        let grants = live_chat_grants(&session, from);
        if grants.is_empty() {
            return;
        }
        if let Err(err) = write_json(&self.grants_seed_path(to), &grants) {
            tracing::warn!(chat = %to, error = %err, "topics: grants seed not written");
        } else {
            tracing::info!(from = %from, to = %to, grants = grants.len(), "topics: chat grants carried");
        }
    }

    /// The grants a new topic's runs are seeded with (JSON), when it has any.
    pub(crate) fn permission_seed(&self, chat_id: &str) -> Option<String> {
        std::fs::read_to_string(self.grants_seed_path(chat_id)).ok()
    }
}

fn message_id_of(command: &SessionCommandEntry) -> Option<&str> {
    message_id(&command.payload)
}

/// The new topic's chat row: the closing one's settings, a fresh session.
pub(super) fn new_topic_chat(bot: &Bot, from: &Chat, id: &str, at: i64) -> Chat {
    let at = chrono::DateTime::from_timestamp_millis(at).unwrap_or_default();
    Chat {
        id: id.to_string(),
        device_id: from.device_id.clone(),
        title: Some(bot.name.clone()),
        archived: false,
        pinned: from.pinned,
        cwd: from.cwd.clone(),
        branch: None,
        checkout_id: None,
        config: from.config.clone(),
        last_message_preview: None,
        last_message_at: None,
        created_at: at,
        harness_session_id: None,
        harness_session_cwd: None,
        space_id: from.space_id.clone(),
        last_seen_at: Some(at),
        room_gen: Some(2),
        child: None,
        bot: Some(BotChat::owner(&bot.id)),
        memory: None,
        started_by: None,
        runtime: from.runtime.clone(),
        encryption: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = 3_600_000;

    fn facts() -> Facts {
        Facts {
            bytes: 10_000,
            owner_messages: 5,
            last_owner_at: Some(0),
            last_at: Some(0),
            ..Default::default()
        }
    }

    #[test]
    fn idle_is_off_by_default_and_triggers_when_opted_in() {
        let default_settings = TopicSettings::default();
        assert_eq!(default_settings.idle_minutes, 0);
        assert_eq!(
            due(&facts(), &default_settings, false, 0, 14 * 24 * H),
            None
        );

        let settings = TopicSettings { idle_minutes: 360 };
        assert_eq!(due(&facts(), &settings, false, 0, 5 * H), None);
        assert_eq!(
            due(&facts(), &settings, false, 0, 6 * H),
            Some(SegmentReason::Idle)
        );
        let short = Facts {
            owner_messages: 3,
            ..facts()
        };
        assert_eq!(due(&short, &settings, false, 0, 7 * H), None, "a short day");
        let long = Facts {
            bytes: p::IDLE_MIN_BYTES,
            ..short
        };
        assert_eq!(
            due(&long, &settings, false, 0, 7 * H),
            Some(SegmentReason::Idle)
        );
        // Counted from the topic's opening at the earliest.
        assert_eq!(due(&facts(), &settings, false, 3 * H, 8 * H), None);
        assert_eq!(
            due(&facts(), &settings, false, 3 * H, 9 * H),
            Some(SegmentReason::Idle)
        );
        let three_days = TopicSettings { idle_minutes: 4320 };
        assert_eq!(due(&facts(), &three_days, false, 0, 71 * H), None);
        assert_eq!(
            due(&facts(), &three_days, false, 0, 72 * H),
            Some(SegmentReason::Idle)
        );
    }

    #[test]
    fn sizes_wait_for_the_turn_and_the_soft_one_for_a_quiet_quarter() {
        let settings = TopicSettings { idle_minutes: 0 };
        let soft = Facts {
            bytes: p::SOFT_BYTES,
            last_at: Some(0),
            ..facts()
        };
        assert_eq!(due(&soft, &settings, false, 0, p::SOFT_QUIET_MS - 1), None);
        assert_eq!(
            due(&soft, &settings, false, 0, p::SOFT_QUIET_MS),
            Some(SegmentReason::Size)
        );
        let hard = Facts {
            bytes: p::HARD_BYTES,
            ..soft.clone()
        };
        assert_eq!(
            due(&hard, &settings, false, 0, 1),
            Some(SegmentReason::Size)
        );
        let running = Facts {
            running: true,
            ..hard.clone()
        };
        assert_eq!(due(&running, &settings, false, 0, 1), None);
        let pending = Facts {
            pending: true,
            ..hard
        };
        assert_eq!(due(&pending, &settings, false, 0, 1), None);
    }

    #[test]
    fn a_row_asks_by_its_asking_or_its_status() {
        let mut row: p::Session = serde_json::from_value(serde_json::json!({
            "chatId": "c", "deviceId": "h", "status": "idle",
            "startedAt": null, "updatedAt": "2026-11-28T00:00:00Z",
        }))
        .unwrap();
        assert!(!row_asks(&row));
        // A blocked goal (docs/design/commands.md §14.5): the turn ended, the
        // row is idle, its `asking` says the owner is waited on.
        let goal: p::ChatGoal = serde_json::from_value(serde_json::json!({
            "id": "g1", "objective": "Ship it", "status": "blocked",
            "startedAt": 1, "updatedAt": 2, "stoppedReason": "needs a key",
        }))
        .unwrap();
        row.asking = p::SessionAsk::for_goal(&goal);
        assert!(row.asking.is_some(), "a blocked goal asks");
        assert!(row_asks(&row));
        // An older host writes only the status.
        row.asking = None;
        row.status = SessionStatus::AwaitingInput;
        assert!(row_asks(&row));
    }

    #[test]
    fn nothing_rolls_while_the_chat_asks_and_the_owner_waits_for_the_turn() {
        let settings = TopicSettings::default();
        let asking = Facts {
            asking: true,
            ..facts()
        };
        assert_eq!(due(&asking, &settings, true, 0, 10 * H), None);
        let running = Facts {
            running: true,
            ..facts()
        };
        assert_eq!(due(&running, &settings, true, 0, 0), None);
        assert_eq!(
            due(&facts(), &settings, true, 0, 0),
            Some(SegmentReason::Owner)
        );
    }

    /// What a new topic's chat row carries over (§3.6): every chat setting
    /// (harness, model, thinking, model options with Fast mode, permission
    /// level, the runtime), its folder and project; never run state (the
    /// harness session, a branch or checkout, the last message, unread).
    #[test]
    fn a_new_topic_carries_the_settings_and_not_the_session() {
        let at = chrono::DateTime::from_timestamp_millis(1_000).unwrap();
        let mut options = serde_json::Map::new();
        options.insert(p::FAST_MODEL_OPTION.to_string(), serde_json::json!(true));
        let from = Chat {
            id: "x".into(),
            device_id: "host".into(),
            title: Some("Summarized title".into()),
            archived: true,
            pinned: true,
            cwd: Some("/bots/b".into()),
            branch: Some("main".into()),
            checkout_id: Some("co".into()),
            config: Some(p::ChatConfig {
                harness: p::HarnessId::ClaudeCode,
                model: Some("claude-opus-5-5".into()),
                reasoning: Some(p::ReasoningLevel::High),
                model_options: options,
                sandbox: p::SandboxLevel::WorkspaceWrite,
                computer_use: None,
            }),
            last_message_preview: Some("bye".into()),
            last_message_at: Some(at),
            created_at: at,
            harness_session_id: Some("/s/x.jsonl".into()),
            harness_session_cwd: Some("/bots/b".into()),
            space_id: None,
            last_seen_at: Some(at),
            room_gen: Some(2),
            child: None,
            bot: Some(BotChat::owner("b")),
            memory: None,
            started_by: None,
            runtime: Some(p::CLAUDE_SDK_RUNTIME.into()),
            encryption: None,
        };
        let bot = Bot {
            id: "b".into(),
            name: "Release desk".into(),
            icon: None,
            color: None,
            host_device_id: "host".into(),
            chat_id: "x".into(),
            instructions: None,
            scope: Default::default(),
            capabilities: Default::default(),
            paused: false,
            created_at: at,
            plans: Default::default(),
            session_choice: Default::default(),
            topics: Default::default(),
            bot_room_id: None,
            migrated_at: None,
        };
        let new = new_topic_chat(&bot, &from, "y", 5_000);
        assert_eq!(new.config, from.config);
        assert_eq!(new.runtime, from.runtime);
        assert_eq!(
            (new.cwd, new.space_id, new.pinned),
            (from.cwd, from.space_id, true)
        );
        assert_eq!(new.title.as_deref(), Some("Release desk"));
        assert_eq!(new.harness_session_id, None);
        assert_eq!(new.harness_session_cwd, None);
        assert_eq!((new.branch, new.checkout_id), (None, None));
        assert_eq!(
            (new.last_message_preview, new.last_message_at),
            (None, None)
        );
        assert!(!new.archived);
        assert_eq!(new.last_seen_at, Some(new.created_at), "seen at birth");
        assert!(new.bot.unwrap().is_owner_chat());
    }

    #[test]
    fn a_chats_live_grants_carry_over() {
        let line = |kind: &str, data: serde_json::Value| {
            serde_json::json!({"type": "custom", "customType": kind, "data": data}).to_string()
        };
        let session = [
            line(
                GRANT_ENTRY,
                serde_json::json!({"id": "g1", "scope": "chat", "chatId": "x"}),
            ),
            line(
                GRANT_ENTRY,
                serde_json::json!({"id": "g2", "scope": "chat", "chatId": "x"}),
            ),
            line(REVOKE_ENTRY, serde_json::json!({"id": "g2", "chatId": "x"})),
            line(
                GRANT_ENTRY,
                serde_json::json!({"id": "g3", "scope": "chat", "chatId": "other"}),
            ),
            line(
                GRANT_ENTRY,
                serde_json::json!({"id": "g4", "scope": "once", "chatId": "x"}),
            ),
            "not json".to_string(),
        ]
        .join("\n");
        let ids: Vec<String> = live_chat_grants(&session, "x")
            .iter()
            .map(|g| g["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, ["g1"]);
    }

    #[test]
    fn owner_messages_are_the_persons() {
        let entry = |id: &str, role| SessionMessageEntry {
            id: id.into(),
            role,
            parts: vec![],
            created_at: 0,
            device_id: "d".into(),
            status: None,
            continuation_of: None,
            completed_at: None,
            comments: vec![],
            models: vec![],
            turn_changes: None,
            recovery: None,
        };
        let agents: HashSet<String> = ["m-plan".to_string()].into();
        assert!(is_owner_entry(&entry("m-1", MessageRole::User), &agents));
        for id in ["m-plan", "bot-event-x", "bot-answer-1", "peer-1", "w-brief"] {
            assert!(
                !is_owner_entry(&entry(id, MessageRole::User), &agents),
                "{id}"
            );
        }
        assert!(!is_owner_entry(
            &entry("m-2", MessageRole::Assistant),
            &agents
        ));
    }

    /// `has_open_question` and `Bots::facts` read warm, cold (snapshot +
    /// outbox), and empty/uncreated chats without opening handles, without
    /// updating `last_access`, and without dialing any ChatRoom sockets.
    #[tokio::test]
    async fn readonly_facts_and_open_question_do_not_touch_last_access_or_dial() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use cypher_doc::{MessageStatus, SessionDoc};
        use cypher_proto::HarnessId;
        use cypher_sync::DocsStore;

        use crate::git::repos::Repos;
        use crate::host::doc_host::{DocHost, DocHostConfig, EdgeConfig};
        use crate::host::workspace_host::{WorkspaceHost, WorkspaceHostConfig};

        let dials = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let dial_count = dials.clone();
        let server_task = tokio::spawn(async move {
            while let Ok((_stream, _)) = listener.accept().await {
                dial_count.fetch_add(1, Ordering::SeqCst);
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());

        // Seed a cold topic on disk: snapshot (owner message + unresolved input
        // question) plus an uncompacted outbox update (second owner message).
        let seeded = SessionDoc::init("cold-topic").unwrap();
        seeded
            .push_message(&SessionMessageEntry {
                id: "m-cold-1".into(),
                role: MessageRole::User,
                parts: vec![MessagePart::Text {
                    id: "t1".into(),
                    text: "first cold question".into(),
                    agent_text: None,
                }],
                status: Some(MessageStatus::Complete),
                device_id: "dev".into(),
                created_at: 1_000,
                continuation_of: None,
                completed_at: Some(1_100),
                comments: vec![],
                models: vec![],
                turn_changes: None,
                recovery: None,
            })
            .unwrap();
        seeded
            .push_message(&SessionMessageEntry {
                id: "m-cold-ask".into(),
                role: MessageRole::Assistant,
                parts: vec![MessagePart::Input {
                    id: "q1".into(),
                    request_id: "req-1".into(),
                    questions: vec![],
                    resolved: false,
                    answers: None,
                }],
                status: Some(MessageStatus::Complete),
                device_id: "dev".into(),
                created_at: 1_200,
                continuation_of: None,
                completed_at: Some(1_300),
                comments: vec![],
                models: vec![],
                turn_changes: None,
                recovery: None,
            })
            .unwrap();
        let snap = seeded.export_snapshot().unwrap();
        store
            .save_snapshot_with_cursor(
                "cold-topic",
                &snap,
                1,
                crate::host::chat2_host::CHAT2_DOC_EPOCH,
            )
            .unwrap();
        let vv = seeded.doc().oplog_vv();
        seeded
            .push_message(&SessionMessageEntry {
                id: "m-cold-outbox".into(),
                role: MessageRole::User,
                parts: vec![MessagePart::Text {
                    id: "t2".into(),
                    text: "outbox follow-up".into(),
                    agent_text: None,
                }],
                status: Some(MessageStatus::Complete),
                device_id: "dev".into(),
                created_at: 2_000,
                continuation_of: None,
                completed_at: Some(2_100),
                comments: vec![],
                models: vec![],
                turn_changes: None,
                recovery: None,
            })
            .unwrap();
        let delta = seeded.doc().export(loro::ExportMode::updates(&vv)).unwrap();
        store
            .enqueue_outbox("cold-topic", "b-cold", &delta)
            .unwrap();

        let doc_host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "dev".into(),
                default_harness: HarnessId::Pi,
                edge: Some(EdgeConfig::with_static_token(
                    format!("http://{addr}"),
                    "tok",
                )),
            },
        );
        let workspace = WorkspaceHost::open(
            store,
            WorkspaceHostConfig {
                device_id: "dev".into(),
                device_name: "Test".into(),
                platform: "macos".into(),
                org_id: "org".into(),
                user_id: "user".into(),
                edge: None,
                allow_device_rejoin: false,
            },
        )
        .unwrap();
        let bots = Bots::new(
            workspace,
            doc_host.clone(),
            Repos::new(dir.path(), "dev"),
            dir.path().join("bots"),
        );

        // 1. Empty/uncreated chat: clean default facts, no open question, no handle opened.
        assert!(!has_open_question(&doc_host, "empty-topic"));
        let empty_facts = bots.facts("empty-topic", None).unwrap();
        assert_eq!(empty_facts, Facts::default());
        assert!(!doc_host.is_open("empty-topic"));

        // 2. Cold on-disk chat (snapshot + outbox): sees all messages & open question
        //    without opening a handle or dialing.
        assert!(has_open_question(&doc_host, "cold-topic"));
        let cold_facts = bots.facts("cold-topic", None).unwrap();
        assert_eq!(cold_facts.entries, 3);
        assert_eq!(cold_facts.owner_messages, 2);
        assert_eq!(cold_facts.owner_said, 2);
        assert_eq!(cold_facts.first_at, Some(1_000));
        assert_eq!(cold_facts.last_at, Some(2_100));
        assert_eq!(cold_facts.last_owner_at, Some(2_000));
        assert_eq!(
            cold_facts.first_owner_message.as_deref(),
            Some("first cold question")
        );
        assert!(cold_facts.asking);
        assert!(cold_facts.bytes > 0);
        assert!(
            !doc_host.is_open("cold-topic"),
            "cold readonly reads must not insert into handles"
        );

        // 3. Warm in-memory chat: reads live doc without updating `last_access`.
        let warm = doc_host.open_ephemeral("warm-topic").unwrap();
        warm.write_user_message("m-warm-1", "live warm message", 3_000)
            .unwrap();
        let aged_ms = crate::util::now_ms() - 600_000;
        warm.set_last_access_ms(aged_ms);
        assert!(!has_open_question(&doc_host, "warm-topic"));
        let warm_facts = bots.facts("warm-topic", None).unwrap();
        assert_eq!(warm_facts.entries, 1);
        assert_eq!(warm_facts.owner_messages, 1);
        assert_eq!(warm_facts.owner_said, 1);
        assert_eq!(
            warm_facts.first_owner_message.as_deref(),
            Some("live warm message")
        );
        assert_eq!(
            warm.last_access_ms(),
            aged_ms,
            "readonly reads of a warm handle must not update last_access"
        );

        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            dials.load(Ordering::SeqCst),
            0,
            "rollover readonly checks must dial 0 ChatRoom sockets"
        );
        drop(warm);
        server_task.abort();
        doc_host.shutdown_workers().await;
    }

    #[tokio::test]
    async fn active_and_protected_children_guard_rules_and_toctou_recheck() {
        use std::sync::Arc;

        use cypher_proto::{
            ApprovalState, BotApproval, BotRoutine, BotScope, BotSegment, BotWork, HarnessId,
            ProjectGrant, RoutineTarget, RunOutcome, RunRecord, Schedule, Session, SubagentRun,
            SubagentRunMode, SubagentRunStatus, WorkKind, WorkState, WorkStep,
        };
        use cypher_sync::DocsStore;

        use crate::git::repos::Repos;
        use crate::host::doc_host::{DocHost, DocHostConfig};
        use crate::host::workspace_host::{Fields, WorkspaceHost, WorkspaceHostConfig};

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let doc_host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: "dev".into(),
                default_harness: HarnessId::Pi,
                edge: None,
            },
        );
        let workspace = WorkspaceHost::open(
            store,
            WorkspaceHostConfig {
                device_id: "dev".into(),
                device_name: "Test".into(),
                platform: "macos".into(),
                org_id: "org".into(),
                user_id: "user".into(),
                edge: None,
                allow_device_rejoin: false,
            },
        )
        .unwrap();
        let bots = Bots::new(
            workspace.clone(),
            doc_host.clone(),
            Repos::new(dir.path(), "dev"),
            dir.path().join("bots"),
        );

        let now = chrono::Utc::now();
        let now_ms = now.timestamp_millis();
        workspace
            .create_space("sp-1", "dev", "/tmp/sp-1", Some("Repo".into()), true)
            .unwrap();
        let bot = Bot {
            id: "bot-1".into(),
            name: "Atlas".into(),
            icon: None,
            color: None,
            host_device_id: "dev".into(),
            chat_id: "t1".into(),
            instructions: None,
            scope: BotScope {
                projects: ProjectGrant::Selected {
                    space_ids: vec!["sp-1".into()],
                },
                ..Default::default()
            },
            capabilities: p::BotCapabilities {
                coordinate: true,
                ..Default::default()
            },
            paused: false,
            created_at: now,
            plans: Default::default(),
            session_choice: Default::default(),
            topics: Default::default(),
            bot_room_id: None,
            migrated_at: None,
        };
        let make_chat = |cid: &str, title: &str| Chat {
            id: cid.into(),
            device_id: "dev".into(),
            title: Some(title.into()),
            archived: false,
            pinned: false,
            cwd: Some("/tmp".into()),
            branch: None,
            checkout_id: None,
            config: None,
            last_message_preview: None,
            last_message_at: None,
            created_at: now,
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            last_seen_at: Some(now),
            room_gen: Some(2),
            child: None,
            bot: Some(BotChat::owner(&bot.id)),
            memory: None,
            started_by: None,
            runtime: None,
            encryption: None,
        };
        let chat_t1 = make_chat("t1", "Topic 1");
        workspace.create_bot(&bot, &chat_t1).unwrap();
        workspace
            .import_chat_row(&make_chat("t2", "Topic 2"))
            .unwrap();
        for (idx, cid) in ["t1", "t2"].into_iter().enumerate() {
            let seg = BotSegment {
                id: cid.into(),
                bot_id: bot.id.clone(),
                chat_id: cid.into(),
                seq: (idx + 1) as u32,
                state: SegmentState::Open,
                reason: SegmentReason::Owner,
                opened_at: now_ms,
                ..Bots::first_row(&bot)
            };
            workspace
                .put_record(p::KIND_BOT_SEGMENTS, &seg.id, &seg, Fields::All)
                .unwrap();
        }

        let make_session = |chat_id: &str, status: SessionStatus| Session {
            chat_id: chat_id.into(),
            device_id: "dev".into(),
            status,
            started_at: (status == SessionStatus::Working).then_some(now),
            updated_at: now,
            subagents: Vec::new(),
            context_usage: None,
            throughput: None,
            recovery: None,
            progress: None,
            notice: None,
            asking: None,
        };

        // Baseline: clean topic has neither active nor protected children.
        assert!(!bots.topic_has_active_children(&bot.id, "t1"));
        assert!(!bots.topic_has_protected_children(&bot.id, "t1"));

        // 1. Live background subagent on the topic's own session blocks Size & Idle.
        let mut t1_session = make_session("t1", SessionStatus::Idle);
        t1_session.subagents = vec![SubagentRun {
            run_id: "sub-1".into(),
            tool_call_id: None,
            agent: "research".into(),
            model: None,
            task: "scan".into(),
            mode: SubagentRunMode::Async,
            status: SubagentRunStatus::Running,
            progress: None,
            started_at: now_ms,
            updated_at: now_ms,
            ended_at: None,
            child_chat_id: None,
        }];
        workspace.record_session(&t1_session);
        assert!(bots.topic_has_active_children(&bot.id, "t1"));
        assert!(bots.topic_has_protected_children(&bot.id, "t1"));
        t1_session.subagents[0].status = SubagentRunStatus::Done;
        workspace.record_session(&t1_session);
        assert!(!bots.topic_has_active_children(&bot.id, "t1"));

        // 2. Unconsumed `run_requested_at` blocks when runnable, but NOT when paused
        //    or when a project routine lacks permission / space.
        let mut routine = BotRoutine {
            id: "r-1".into(),
            bot_id: bot.id.clone(),
            name: "Project Check".into(),
            prompt: "check".into(),
            target: RoutineTarget::Project {
                space_id: "sp-1".into(),
                worktree: false,
                model: None,
            },
            model: None,
            thinking: None,
            fast: None,
            schedule: Schedule::Manual,
            enabled: false,
            write_notes: false,
            work_directly: false,
            worktree_path: None,
            topic_chat_id: Some("t1".into()),
            created_at: now_ms,
            updated_at: now_ms,
            run_requested_at: Some(now_ms),
            run_note: None,
            thread_chat_id: None,
            manual_chat_id: None,
            last_run: None,
            last_seen_run_at: None,
            next_run_at: None,
        };
        workspace
            .put_record(p::KIND_BOT_ROUTINES, &routine.id, &routine, Fields::All)
            .unwrap();
        assert!(
            bots.topic_has_active_children(&bot.id, "t1"),
            "runnable pending run_requested_at must protect topic"
        );

        // Paused bot skips run_requested_at -> must NOT block forever.
        workspace
            .update_bot(
                &bot.id,
                &cypher_doc::BotUpdate {
                    paused: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(
            !bots.topic_has_active_children(&bot.id, "t1"),
            "paused workspace skips run_requested_at and must not deadlock auto-close"
        );

        // Unpause, then remove Coordinate capability -> project routine skipped.
        workspace
            .update_bot(
                &bot.id,
                &cypher_doc::BotUpdate {
                    paused: Some(false),
                    capabilities: Some(p::BotCapabilities {
                        coordinate: false,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(
            !bots.topic_has_active_children(&bot.id, "t1"),
            "missing Coordinate skips project routine request"
        );

        // Restore Coordinate, target a missing space -> must not block forever.
        workspace
            .update_bot(
                &bot.id,
                &cypher_doc::BotUpdate {
                    capabilities: Some(p::BotCapabilities {
                        coordinate: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        routine.target = RoutineTarget::Project {
            space_id: "sp-missing".into(),
            worktree: false,
            model: None,
        };
        workspace
            .put_record(p::KIND_BOT_ROUTINES, &routine.id, &routine, Fields::All)
            .unwrap();
        assert!(
            !bots.topic_has_active_children(&bot.id, "t1"),
            "missing space cannot run request"
        );

        // Switch to workspace routine, mark consumed (last_run.at >= run_requested_at)
        // and enabled+idle: active=false (Size allowed), protected=true (Idle blocked).
        routine.target = RoutineTarget::Workspace;
        routine.enabled = true;
        routine.last_run = Some(RunRecord {
            at: now_ms,
            ended_at: Some(now_ms + 10),
            outcome: RunOutcome::Done,
            summary: Some("ok".into()),
            chat_id: None,
            manual: true,
        });
        workspace
            .put_record(p::KIND_BOT_ROUTINES, &routine.id, &routine, Fields::All)
            .unwrap();
        assert!(
            !bots.topic_has_active_children(&bot.id, "t1"),
            "idle enabled routine does not block Size rollover"
        );
        assert!(
            bots.topic_has_protected_children(&bot.id, "t1"),
            "idle enabled routine still blocks Idle archive"
        );

        // 3. Done Work with a child session still Working blocks both Size & Idle.
        routine.enabled = false;
        workspace
            .put_record(p::KIND_BOT_ROUTINES, &routine.id, &routine, Fields::All)
            .unwrap();
        let work = BotWork {
            id: "w-1".into(),
            bot_id: bot.id.clone(),
            kind: WorkKind::Delegate,
            context_entry_id: None,
            worktree: None,
            title: "Sub-task".into(),
            instruction: "do".into(),
            summary: None,
            steps: vec![WorkStep {
                id: "s-1".into(),
                title: "Run".into(),
                project: None,
                detail: None,
                state: p::StepState::Done,
                sessions: vec!["worker-1".into()],
                note: None,
                started_at: Some(now_ms),
                ended_at: Some(now_ms + 5),
                session_choice: Default::default(),
            }],
            state: WorkState::Done,
            chat_id: "t1".into(),
            tool_call_id: None,
            thread_chat_id: None,
            created_at: now_ms,
            started_at: Some(now_ms),
            ended_at: Some(now_ms + 5),
            result: Some("done".into()),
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
            last_seen_at: Some(now_ms + 10),
            steered: Vec::new(),
        };
        workspace
            .put_record(p::KIND_BOT_WORK, &work.id, &work, Fields::All)
            .unwrap();
        assert!(!bots.topic_has_active_children(&bot.id, "t1"));
        workspace.record_session(&make_session("worker-1", SessionStatus::Working));
        assert!(
            bots.topic_has_active_children(&bot.id, "t1"),
            "working child session under Done work still protects topic"
        );

        // 4. Direct TOCTOU recheck inside `roll()` and `close_open_topic_without_replacement(..., true)`:
        //    calling them directly while active children exist must abort cleanly and keep t1 Open.
        let seg_t1 = segment(&workspace, "t1").unwrap();
        let seg_t2 = segment(&workspace, "t2").unwrap();
        bots.roll(&bot, &seg_t1, 3, SegmentReason::Size, None, None, now_ms)
            .await
            .unwrap();
        assert_eq!(
            segment(&workspace, "t1").unwrap().state,
            SegmentState::Open,
            "roll() post-hold recheck must abort Size rollover when active children exist"
        );
        bots.close_open_topic_without_replacement(&bot, &seg_t1, &[&seg_t2], now_ms, true)
            .unwrap();
        assert_eq!(
            segment(&workspace, "t1").unwrap().state,
            SegmentState::Open,
            "auto-idle close post-hold recheck must abort when protected children exist"
        );

        // Clear working worker session, add pending BotApproval on t1 -> still blocks Size!
        workspace.record_session(&make_session("worker-1", SessionStatus::Idle));
        assert!(!bots.topic_has_active_children(&bot.id, "t1"));
        let approval = BotApproval {
            id: "ap-1".into(),
            bot_id: bot.id.clone(),
            thread_chat_id: "t1".into(),
            work_id: None,
            action: "Deploy".into(),
            reason: "Check".into(),
            created_at: now_ms,
            state: ApprovalState::Pending,
            decision: None,
        };
        workspace
            .put_record(p::KIND_BOT_APPROVALS, &approval.id, &approval, Fields::All)
            .unwrap();
        assert!(
            bots.topic_has_active_children(&bot.id, "t1"),
            "pending BotApproval on topic blocks Size & Idle"
        );

        doc_host.shutdown_workers().await;
    }
}
