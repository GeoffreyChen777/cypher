//! An existing workspace chat meets topics (docs/design/workspace-segments.md
//! §9): a small one just gets its `seq: 1` row; one of 1 MiB or more is cut
//! logically, not copied: the host seals it whole, writes one closed row per
//! idle-gap range of its entries (`<chatId>:<n>`, the cut of
//! `cypher_proto::cut_ranges`) and rolls over to a fresh chat. Idempotent
//! (deterministic ids and values, the cut saved before any row is written)
//! and resumable; nothing is ever deleted, so a kill can only leave work
//! undone. `PreviewTopicCut` is the dry run, `revertTopicMigration` the undo.

use serde::{Deserialize, Serialize};

use cypher_doc::SessionMessageEntry;
use cypher_proto::{
    self as p, Bot, BotChat, BotSegment, Chat, CutEntry, SegmentRange, SegmentReason, SegmentSeal,
    SegmentState, SummaryState,
};

use super::rollover::{Progress, agent_message_ids, entry_text, is_owner_entry};
use super::{PreviewRange, PreviewReply, TopicFault, segments};
use crate::EngineError;
use crate::bots::Bots;
use crate::host::workspace_host::{Fields, record_fields};
use crate::util::new_id;

/// Range rows per registry batch.
const ROWS_PER_BATCH: usize = 20;

/// The cut a migration saved before writing any row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SavedCut {
    /// The legacy doc's version when it was cut.
    pub version: String,
    pub bytes: u64,
    pub ranges: Vec<SavedRange>,
    /// The range rows are written.
    #[serde(default)]
    pub rows_written: bool,
    /// The first range's `seq`.
    pub first_seq: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SavedRange {
    pub n: u32,
    pub from: String,
    pub to: String,
    pub first_at: i64,
    pub last_at: i64,
    pub entries: u32,
    pub owner_messages: u32,
    pub bytes: u64,
    #[serde(default)]
    pub first_owner_message: Option<String>,
}

/// Idle-gap threshold for splitting a pre-topics legacy monolithic doc into
/// historical ranges: honors an explicit non-zero setting, and falls back to
/// [`p::LEGACY_MIGRATION_IDLE_MINUTES`] when idle auto-archive is off (`0`).
fn migration_idle_minutes(bot: &Bot) -> u32 {
    if bot.topics.idle_minutes == 0 {
        p::LEGACY_MIGRATION_IDLE_MINUTES
    } else {
        bot.topics.idle_minutes
    }
}

/// The cut of `entries` (a doc's joined transcript) with `idle_minutes`.
pub(super) fn cut_of(
    entries: &[SessionMessageEntry],
    agents: &std::collections::HashSet<String>,
    idle_minutes: u32,
) -> Vec<SavedRange> {
    let cut: Vec<CutEntry> = entries
        .iter()
        .map(|e| CutEntry {
            id: e.id.clone(),
            at: e.created_at,
            owner: is_owner_entry(e, agents),
            bytes: entry_bytes(e),
        })
        .collect();
    p::cut_ranges(&cut, idle_minutes)
        .into_iter()
        .enumerate()
        .map(|(i, range)| {
            let slice = &entries[range.from..=range.to];
            let owners: Vec<&SessionMessageEntry> =
                slice.iter().filter(|e| is_owner_entry(e, agents)).collect();
            SavedRange {
                n: i as u32 + 1,
                from: slice[0].id.clone(),
                to: slice[slice.len() - 1].id.clone(),
                first_at: slice[0].created_at,
                last_at: slice
                    .iter()
                    .map(|e| e.completed_at.unwrap_or(e.created_at))
                    .max()
                    .unwrap_or(slice[0].created_at),
                entries: slice.len() as u32,
                owner_messages: owners.len() as u32,
                bytes: cut[range.from..=range.to].iter().map(|e| e.bytes).sum(),
                first_owner_message: owners
                    .first()
                    .map(|e| p::clip(&entry_text(e).replace('\n', " "), 200))
                    .filter(|t| !t.is_empty()),
            }
        })
        .collect()
}

/// About what an entry weighs in its doc: its parts' text.
fn entry_bytes(entry: &SessionMessageEntry) -> u64 {
    entry
        .parts
        .iter()
        .map(|part| part.byte_len() as u64)
        .sum::<u64>()
        + 64
}

impl Bots {
    fn reverted_path(&self, bot_id: &str) -> std::path::PathBuf {
        self.topics_dir()
            .join(format!("{}.reverted", super::file_name(bot_id)))
    }

    /// The owner undid this workspace's migration: its chat rolls over only
    /// on `/topic` from now on.
    pub(super) fn topics_reverted(&self, bot_id: &str) -> bool {
        self.reverted_path(bot_id).exists()
    }

    /// The current chat has no row yet (an older engine made it): give it
    /// one, or cut it into topics when it is long.
    pub(super) async fn first_topic(
        &self,
        bot: &Bot,
        chat: &Chat,
        rows: &[BotSegment],
        now: i64,
    ) -> Result<(), EngineError> {
        let facts = self.facts(&chat.id, None)?;
        if facts.bytes < p::SOFT_BYTES || self.topics_reverted(&bot.id) {
            let row = BotSegment {
                seq: rows.iter().map(|s| s.seq).max().unwrap_or(0) + 1,
                opened_at: chat.created_at.timestamp_millis(),
                ..Bots::first_row(bot)
            };
            tracing::info!(bot = %bot.id, chat = %chat.id, seq = row.seq, "topics: first row");
            return self.inner.workspace.put_record(
                p::KIND_BOT_SEGMENTS,
                &row.id,
                &row,
                Fields::All,
            );
        }
        self.migrate(bot, chat, rows, now).await
    }

    /// §9.3 steps 1–2, then the rest.
    async fn migrate(
        &self,
        bot: &Bot,
        chat: &Chat,
        rows: &[BotSegment],
        now: i64,
    ) -> Result<(), EngineError> {
        let doc_host = &self.inner.doc_host;
        let facts = self.facts(&chat.id, None)?;
        if facts.running || facts.asking || facts.pending {
            return Ok(());
        }
        if !doc_host.hold_commands(&chat.id) {
            return Ok(());
        }
        let (entries, agents) = match self.joined_with_agents(&chat.id) {
            Ok(read) => read,
            Err(err) => {
                doc_host.release_commands(&chat.id);
                return Err(err);
            }
        };
        let ranges = cut_of(&entries, &agents, migration_idle_minutes(bot));
        if ranges.is_empty() {
            doc_host.release_commands(&chat.id);
            return Ok(());
        }
        let first_seq = rows.iter().map(|s| s.seq).max().unwrap_or(0) + 1;
        let k = ranges.len() as u32;
        let cut = SavedCut {
            version: doc_host.doc_version(&chat.id)?,
            bytes: facts.bytes,
            ranges,
            rows_written: false,
            first_seq,
        };
        let progress = Progress {
            bot_id: bot.id.clone(),
            migration: true,
            from: chat.id.clone(),
            from_segment: None,
            prev: range_id(&chat.id, k),
            seq: first_seq + k,
            to: new_id(),
            reason: SegmentReason::Migration,
            step: 2,
            at: now,
            first: None,
            cut: Some(cut),
        };
        self.save_progress(&progress)?;
        tracing::info!(bot = %bot.id, chat = %chat.id, ranges = k, bytes = facts.bytes,
            entries = entries.len(), "topics: migrating a long chat");
        self.fault_after(TopicFault::MigrationAfter(2))?;
        self.continue_migration(bot, progress, now).await
    }

    fn joined_with_agents(
        &self,
        chat_id: &str,
    ) -> Result<(Vec<SessionMessageEntry>, std::collections::HashSet<String>), EngineError> {
        let handle = self.inner.doc_host.open(chat_id)?;
        let agents = agent_message_ids(&handle.doc().read_commands()?);
        let entries = cypher_doc::join_continuation_entries(handle.doc().read_entries()?);
        Ok((entries, agents))
    }

    /// §9.3 step 3 (the range rows), then the rollover from the legacy doc.
    pub(super) async fn continue_migration(
        &self,
        bot: &Bot,
        mut progress: Progress,
        now: i64,
    ) -> Result<(), EngineError> {
        let Some(mut cut) = progress.cut.clone() else {
            return Err(EngineError::Other("a migration without its cut".into()));
        };
        self.inner.doc_host.hold_commands(&progress.from);
        if !cut.rows_written {
            self.write_range_rows(bot, &progress, &cut)?;
            cut.rows_written = true;
            progress.cut = Some(cut);
            self.save_progress(&progress)?;
            self.fault_after(TopicFault::MigrationAfter(3))?;
        }
        self.continue_roll(bot, progress, now).await
    }

    fn write_range_rows(
        &self,
        bot: &Bot,
        progress: &Progress,
        cut: &SavedCut,
    ) -> Result<(), EngineError> {
        let k = cut.ranges.len() as u32;
        let rows: Vec<BotSegment> = cut
            .ranges
            .iter()
            .map(|r| BotSegment {
                id: range_id(&progress.from, r.n),
                bot_id: bot.id.clone(),
                chat_id: progress.from.clone(),
                seq: cut.first_seq + r.n - 1,
                state: SegmentState::Closed,
                reason: SegmentReason::Migration,
                opened_at: r.first_at,
                closed_at: Some(r.last_at),
                range: Some(SegmentRange {
                    from: r.from.clone(),
                    to: r.to.clone(),
                }),
                first_at: Some(r.first_at),
                last_at: Some(r.last_at),
                entries: r.entries,
                owner_messages: r.owner_messages,
                bytes: r.bytes,
                title: None,
                summary: None,
                summary_state: SummaryState::Pending,
                pass: None,
                seal: Some(SegmentSeal {
                    version: cut.version.clone(),
                    checkpoint_seq: None,
                    bytes: cut.bytes,
                    at: progress.at,
                }),
                prev: (r.n > 1).then(|| range_id(&progress.from, r.n - 1)),
                next: Some(if r.n < k {
                    range_id(&progress.from, r.n + 1)
                } else {
                    progress.to.clone()
                }),
                worktree_path: None,
            })
            .collect();
        for batch in rows.chunks(ROWS_PER_BATCH) {
            let fields: Vec<(String, serde_json::Map<String, serde_json::Value>)> = batch
                .iter()
                .map(|row| Ok((row.id.clone(), record_fields(row, Fields::All)?)))
                .collect::<Result<_, EngineError>>()?;
            self.inner
                .workspace
                .batch(|doc| -> Result<(), cypher_doc::DocError> {
                    for (id, fields) in fields {
                        doc.put_record(p::KIND_BOT_SEGMENTS, &id, fields)?;
                    }
                    Ok(())
                })?;
        }
        Ok(())
    }

    /// `PreviewTopicCut`: the ranges a migration of `bot_id`'s current chat
    /// would write, writing nothing.
    pub fn preview_topic_cut(&self, bot_id: &str) -> Result<PreviewReply, EngineError> {
        let bot = self
            .inner
            .workspace
            .bot(bot_id)?
            .ok_or_else(|| EngineError::Other("No such workspace.".into()))?;
        let (entries, agents) = self.joined_with_agents(&bot.chat_id)?;
        Ok(PreviewReply {
            ranges: cut_of(&entries, &agents, migration_idle_minutes(&bot))
                .into_iter()
                .map(|r| PreviewRange {
                    n: r.n,
                    first_at: r.first_at,
                    last_at: r.last_at,
                    entries: r.entries,
                    owner_messages: r.owner_messages,
                    bytes: r.bytes,
                    first_owner_message: r.first_owner_message,
                })
                .collect(),
        })
    }

    /// `Mutate revertTopicMigration` (§9.4), on the workspace's host: the
    /// legacy doc is the workspace's chat again, its range rows go, the
    /// topic that was current is an ordinary closed one. From then on the
    /// chat starts a new topic only on `/topic`.
    pub fn revert_topic_migration(&self, bot_id: &str) -> Result<(), EngineError> {
        let ws = &self.inner.workspace;
        let bot = ws
            .bot(bot_id)?
            .ok_or_else(|| EngineError::Other("No such workspace.".into()))?;
        if bot.host_device_id != ws.device_id() {
            return Err(EngineError::Other(
                "Only the workspace's host can undo its topics.".into(),
            ));
        }
        let rows = segments(ws, bot_id);
        let ranges: Vec<&BotSegment> = rows.iter().filter(|s| s.range.is_some()).collect();
        let Some(legacy) = ranges.first().map(|r| r.chat_id.clone()) else {
            return Err(EngineError::Other(
                "This workspace's chat was never cut into topics.".into(),
            ));
        };
        let current = bot.chat_id.clone();
        let now = p::now_ms();
        let closed = rows.iter().find(|s| s.id == current).map(|row| {
            let mut row = row.clone();
            row.state = SegmentState::Closed;
            row.closed_at = Some(now);
            row.summary_state = SummaryState::Pending;
            row
        });
        let closed = closed
            .map(|row| record_fields(&row, Fields::All))
            .transpose()?;
        let range_ids: Vec<String> = ranges
            .iter()
            .filter(|r| r.chat_id == legacy)
            .map(|r| r.id.clone())
            .collect();
        let plans: Vec<String> = ws
            .read_bot_records()
            .work
            .into_iter()
            .filter(|w| w.bot_id == bot_id && w.chat_id == current && w.is_live())
            .map(|w| w.id)
            .collect();
        let segment_marker = BotChat::thread(bot_id, p::BotOrigin::Owner, p::BotThread::Segment);
        super::write_json(
            &self.reverted_path(bot_id),
            &serde_json::json!({ "at": now }),
        )?;
        ws.batch(|doc| -> Result<(), cypher_doc::DocError> {
            doc.set_bot_chat_id(bot_id, &legacy)?;
            doc.set_chat_bot_marker(&legacy, &BotChat::owner(bot_id))?;
            if current != legacy {
                doc.set_chat_bot_marker(&current, &segment_marker)?;
                if let Some(fields) = closed {
                    doc.put_record(p::KIND_BOT_SEGMENTS, &current, fields)?;
                }
            }
            for work in &plans {
                let mut fields = serde_json::Map::new();
                fields.insert("chatId".into(), serde_json::json!(legacy));
                doc.update_record(p::KIND_BOT_WORK, work, fields)?;
            }
            Ok(())
        })?;
        ws.delete_records(p::KIND_BOT_SEGMENTS, &range_ids);
        tracing::info!(bot = %bot_id, chat = %legacy, ranges = range_ids.len(),
            "topics: migration undone");
        self.wake_topics();
        Ok(())
    }
}

/// A legacy doc's `n`th range id.
pub(super) fn range_id(chat_id: &str, n: u32) -> String {
    format!("{chat_id}:{n}")
}
