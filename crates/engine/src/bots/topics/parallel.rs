//! Parallel topics lifecycle: opening sibling topics, archiving individual
//! topics (with routine promotion and primary-pointer maintenance), and
//! focusing an open topic (`Bot.chatId`).

use cypher_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandPayload, SessionMessageEntry,
};
use cypher_proto::{
    self as p, ActivityKind, Bot, BotChat, BotOrigin, BotPost, BotRoutine, BotSegment, BotThread,
    Chat, ChatConfig, HarnessId, RunOutcome, SandboxLevel, SegmentReason, SegmentSeal,
    SegmentState, SessionChoice, SummaryState,
};

use super::rollover::{TAIL_MAX, new_topic_chat};
use super::{TOPIC_POST_TEXT, is_open_workspace_topic_chat, segments};
use crate::EngineError;
use crate::bots::Bots;
use crate::host::workspace_host::{Fields, record_fields};
use crate::util::{lock, new_id};

/// Longest routine report text included in a topic's opening seed post.
const ROUTINE_SEED_POST_MAX: usize = 12_000;

struct RoutineSeed {
    default_title: String,
    entry: SessionMessageEntry,
    tail: String,
}

impl Bots {
    /// `OpenWorkspaceTopic`: open a new first-class open topic in `req.bot_id`
    /// on this host device, inheriting Workspace defaults with optional
    /// per-topic overrides, optional `from_routine_id` seeding, and optional
    /// initial `prompt`.
    pub async fn open_workspace_topic(
        &self,
        req: p::OpenWorkspaceTopicRequest,
    ) -> Result<p::OpenWorkspaceTopicReply, EngineError> {
        let _run = self.inner.topics.run.lock().await;
        let ws = &self.inner.workspace;
        let bot = ws
            .bot(&req.bot_id)?
            .ok_or_else(|| EngineError::Other("No such workspace.".into()))?;
        if bot.host_device_id != self.device_id() {
            return Err(EngineError::Other(
                "Topics can only be opened on the workspace's host device.".into(),
            ));
        }

        let now = p::now_ms();
        let rows = segments(ws, &bot.id);
        let prev_primary = bot.chat_id.clone();
        let primary_chat = ws.chat(&prev_primary)?;
        // Legacy workspace without segment rows yet: backfill its primary topic
        // in the same batch so it stays an equal first-class Open topic.
        let legacy_first =
            (rows.is_empty() && primary_chat.is_some()).then(|| Bots::first_row(&bot));

        let next_seq = rows
            .iter()
            .map(|s| s.seq)
            .chain(legacy_first.iter().map(|s| s.seq))
            .max()
            .unwrap_or(0)
            + 1;
        let prev_id = rows
            .last()
            .map(|s| s.id.clone())
            .or_else(|| legacy_first.as_ref().map(|s| s.id.clone()));

        let chat_id = new_id();
        let routine_seed = match req
            .from_routine_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            Some(routine_id) => Some(self.build_routine_seed(&bot, routine_id, &chat_id, now)?),
            None => None,
        };

        let explicit_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| p::clip(t, p::TOPIC_TITLE_MAX));
        let title =
            explicit_title.or_else(|| routine_seed.as_ref().map(|s| s.default_title.clone()));

        let folder = self.folder(&bot.id);
        super::super::create_private_dir(&folder)?;
        let mut config = primary_chat
            .as_ref()
            .and_then(|c| c.config.clone())
            .unwrap_or(ChatConfig {
                harness: HarnessId::Pi,
                model: None,
                reasoning: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::ReadOnly,
                computer_use: None,
            });
        let mut choice = SessionChoice {
            model: req
                .model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_string),
            thinking: req.thinking,
            fast: req.fast,
        };
        choice.clamp();
        choice.apply(&mut config);
        config.model_options.remove(p::SWITCH_RUNTIME_OPTION);

        let mut new_chat = match primary_chat.as_ref() {
            Some(from) => new_topic_chat(&bot, from, &chat_id, now),
            None => fresh_topic_chat(&bot, &folder, &chat_id, now),
        };
        let prior_runtime = primary_chat
            .as_ref()
            .and_then(crate::session::native::chat_runtime);
        let switching_to_claude_subscription = choice
            .model
            .as_deref()
            .and_then(p::claude_subscription_model)
            .is_some();
        if prior_runtime != Some(config.harness) || switching_to_claude_subscription {
            new_chat.runtime = None;
        }
        new_chat.cwd = Some(folder.to_string_lossy().into_owned());
        new_chat.config = Some(config);
        if let Some(ref title) = title {
            new_chat.title = Some(title.clone());
        }

        let mut segment = BotSegment {
            id: chat_id.clone(),
            bot_id: bot.id.clone(),
            chat_id: chat_id.clone(),
            seq: next_seq,
            state: SegmentState::Open,
            reason: SegmentReason::Owner,
            opened_at: now,
            closed_at: None,
            range: None,
            first_at: None,
            last_at: None,
            entries: 0,
            owner_messages: 0,
            bytes: 0,
            title,
            summary: None,
            summary_state: SummaryState::None,
            pass: None,
            seal: None,
            prev: prev_id.clone(),
            next: None,
            worktree_path: None,
        };
        segment.clamp();

        // Build the unpublished topic doc, opening post, optional routine seed,
        // and digest before publishing the registry rows in one batch.
        let doc_host = &self.inner.doc_host;
        doc_host.drop_unpublished(&chat_id);
        let handle = doc_host.open_ephemeral(&chat_id)?;
        let opening = crate::bots::notice::post_entry(
            &p::topic_post_id(&chat_id),
            TOPIC_POST_TEXT,
            BotPost::Topic {
                segment_id: chat_id.clone(),
                prev_segment_id: prev_id.clone(),
                reason: SegmentReason::Owner,
            },
            self.device_id(),
            now,
        );
        handle.doc().push_message(&opening)?;
        if let Some(seed) = &routine_seed {
            handle.doc().push_message(&seed.entry)?;
        }
        doc_host.prepare_promotion(&chat_id)?;

        self.write_digest(
            &bot,
            &chat_id,
            prev_id.as_deref(),
            routine_seed.map(|s| s.tail),
            false,
            now,
        )?;

        let seg_fields = record_fields(&segment, Fields::All)?;
        let legacy_fields = legacy_first
            .as_ref()
            .map(|row| record_fields(row, Fields::All))
            .transpose()?;
        ws.batch(|doc| -> Result<(), cypher_doc::DocError> {
            if let (Some(first), Some(fields)) = (&legacy_first, legacy_fields) {
                doc.put_record(p::KIND_BOT_SEGMENTS, &first.id, fields)?;
            }
            doc.upsert_chat(&new_chat)?;
            doc.put_record(p::KIND_BOT_SEGMENTS, &chat_id, seg_fields)?;
            doc.set_bot_chat_id(&bot.id, &chat_id)?;
            Ok(())
        })?;

        doc_host.promote_or_open(&chat_id)?;
        doc_host.record_chat_launch(&chat_id, true, true, true);
        self.seed_topic_grants(&prev_primary, &chat_id);

        if let Some(prompt) = req
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            let request = doc_host
                .request_from_chat_row(&chat_id, prompt)
                .ok_or_else(|| EngineError::Other("the new topic has no chat row".into()))?;
            doc_host.queue_command(
                &chat_id,
                SessionCommandPayload::Run {
                    request,
                    message_id: format!("topic-open-{chat_id}"),
                    agent_prompt: None,
                },
            )?;
        }

        ws.flush();
        let all_rows = segments(ws, &bot.id);
        let cap = p::open_topics_cap(&all_rows, &bot.id);
        let soft_cap_warning = cap.exceeded.then(|| {
            format!(
                "This workspace now has {} open topics (soft cap is {}). Archive finished topics \
                 to stay focused.",
                cap.open_count, cap.soft_cap
            )
        });
        tracing::info!(
            bot = %bot.id,
            chat = %chat_id,
            seq = segment.seq,
            open_topic_count = cap.open_count,
            has_prompt = req.prompt.as_deref().is_some_and(|p| !p.trim().is_empty()),
            has_title = req.title.as_deref().is_some_and(|t| !t.trim().is_empty()),
            from_routine = req
                .from_routine_id
                .as_deref()
                .is_some_and(|r| !r.trim().is_empty()),
            "workspace topic opened"
        );
        Ok(p::OpenWorkspaceTopicReply {
            segment,
            chat_id,
            open_topic_count: cap.open_count,
            soft_cap_warning,
        })
    }

    /// `ArchiveWorkspaceTopic`: close one specific open topic cleanly without
    /// disturbing sibling open topics, promote its active topic-scoped
    /// routines to standing workspace routines, and maintain a valid
    /// `Bot.chatId` (advancing to a remaining open topic or opening a fresh
    /// topic if archiving the last open one).
    ///
    /// Hot-path decoupling: only instantaneous state transitions (write-lease
    /// release, non-blocking cancel/quiesce signal, atomic registry `Closed`
    /// commit + routine promotion + `Bot.chatId` update) execute before
    /// returning `ArchiveWorkspaceTopicReply`. Bounded subprocess teardown,
    /// SQLite snapshot flush, and remote `seal_checkpoint` upload run in a
    /// background task after releasing `topics.run`.
    pub async fn archive_workspace_topic(
        &self,
        req: p::ArchiveWorkspaceTopicRequest,
    ) -> Result<p::ArchiveWorkspaceTopicReply, EngineError> {
        let (bot_id, closed_chat_id, primary_chat_id, promoted_routine_ids, stopping_run_id) = {
            let _run = self.inner.topics.run.lock().await;
            let ws = &self.inner.workspace;
            let bot = ws
                .bot(&req.bot_id)?
                .ok_or_else(|| EngineError::Other("No such workspace.".into()))?;
            if bot.host_device_id != self.device_id() {
                return Err(EngineError::Other(
                    "Topics can only be archived on the workspace's host device.".into(),
                ));
            }

            let now = p::now_ms();
            let mut rows = segments(ws, &bot.id);
            if rows.is_empty() && bot.chat_id == req.chat_id && ws.chat(&req.chat_id)?.is_some() {
                let first = Bots::first_row(&bot);
                ws.put_record(p::KIND_BOT_SEGMENTS, &first.id, &first, Fields::All)?;
                rows.push(first);
            }

            let target = rows
                .iter()
                .find(|s| s.id == req.chat_id && !s.is_range())
                .cloned()
                .ok_or_else(|| {
                    EngineError::Other(format!("No topic {} in this workspace.", req.chat_id))
                })?;
            if target.state != SegmentState::Open {
                return Err(EngineError::Other(
                    "This topic is already closing or archived.".into(),
                ));
            }

            let remaining: Vec<BotSegment> = p::all_open_topics(&rows, &bot.id)
                .into_iter()
                .filter(|s| s.chat_id != req.chat_id)
                .cloned()
                .collect();

            // Release any active direct-work checkout leases held by this topic,
            // drop any queued `/topic` rollover request, and immediately issue
            // a non-blocking cancel/quiesce signal to any live or parked run.
            self.release_write_leases(&req.chat_id);
            lock(&self.inner.topics.requests).remove(&req.chat_id);
            let stopping_run_id = self.begin_stop_and_quiesce_topic(&req.chat_id);

            // Reserve sealing so a concurrent `retry_seals` won't duplicate the
            // checkpoint upload while the background finisher runs.
            lock(&self.inner.topics.sealing).insert(target.id.clone());

            let close_result = if !remaining.is_empty() {
                let remaining_refs: Vec<&BotSegment> = remaining.iter().collect();
                self.close_open_topic_without_replacement(
                    &bot,
                    &target,
                    &remaining_refs,
                    now,
                    false,
                )
                .map(|(primary, promoted, _closed)| (primary, promoted))
            } else {
                self.archive_last_open_topic(&bot, &target, &rows, now)
            };
            let (primary_chat_id, promoted_routine_ids) = match close_result {
                Ok(res) => res,
                Err(err) => {
                    lock(&self.inner.topics.sealing).remove(&target.id);
                    return Err(err);
                }
            };

            (
                bot.id,
                req.chat_id,
                primary_chat_id,
                promoted_routine_ids,
                stopping_run_id,
            )
        };

        // Run SQLite snapshot flush, bounded subprocess teardown wait, and
        // checkpoint sealing in the background after releasing `topics.run`.
        self.spawn_archive_finisher(closed_chat_id.clone(), stopping_run_id);

        self.wake_topics();
        tracing::info!(
            bot = %bot_id,
            closed = %closed_chat_id,
            primary = %primary_chat_id,
            promoted = promoted_routine_ids.len(),
            "workspace topic archived"
        );
        Ok(p::ArchiveWorkspaceTopicReply {
            closed_chat_id,
            promoted_routine_ids,
            primary_chat_id: Some(primary_chat_id),
        })
    }

    /// `FocusWorkspaceTopic`: validate `req.chat_id` is an open topic of
    /// `req.bot_id` and update `Bot.chatId` to it.
    pub fn focus_workspace_topic(
        &self,
        req: p::FocusWorkspaceTopicRequest,
    ) -> Result<p::FocusWorkspaceTopicReply, EngineError> {
        let ws = &self.inner.workspace;
        let bot = ws
            .bot(&req.bot_id)?
            .ok_or_else(|| EngineError::Other("No such workspace.".into()))?;
        if bot.host_device_id != self.device_id() {
            return Err(EngineError::Other(
                "Topics can only be focused on the workspace's host device.".into(),
            ));
        }
        if !is_open_workspace_topic_chat(ws, &bot, &req.chat_id) || ws.chat(&req.chat_id)?.is_none()
        {
            return Err(EngineError::Other(
                "Only an open topic of this workspace can be focused.".into(),
            ));
        }
        if bot.chat_id != req.chat_id {
            ws.batch(|doc| doc.set_bot_chat_id(&bot.id, &req.chat_id).map(drop))?;
        }
        Ok(p::FocusWorkspaceTopicReply {
            primary_chat_id: req.chat_id,
        })
    }

    /// Close `target` (`Open -> Closing -> Closed`), promote its active
    /// topic-scoped routines to standing workspace routines, and advance
    /// `Bot.chatId` to one of `remaining` if `bot.chat_id == target.chat_id`.
    /// Does NOT open a replacement empty topic, and leaves `seal.checkpoint_seq`
    /// as `None` so callers seal asynchronously outside `topics.run`.
    ///
    /// Returns `(primary_chat_id, promoted_routine_ids, did_close)`.
    ///
    /// When `auto_idle` is true (automatic idle archival from `roll_if_due`),
    /// re-checks `facts` and `topic_has_protected_children` after holding
    /// commands to guard against TOCTOU races; manual `ArchiveWorkspaceTopic`
    /// passes `auto_idle = false`.
    pub(super) fn close_open_topic_without_replacement(
        &self,
        bot: &Bot,
        target: &BotSegment,
        remaining: &[&BotSegment],
        now: i64,
        auto_idle: bool,
    ) -> Result<(String, Vec<String>, bool), EngineError> {
        let ws = &self.inner.workspace;
        let doc_host = &self.inner.doc_host;
        let from = target.chat_id.clone();

        let next_primary =
            if bot.chat_id != from && remaining.iter().any(|s| s.chat_id == bot.chat_id) {
                bot.chat_id.clone()
            } else {
                self.pick_next_primary(remaining)
                    .ok_or_else(|| EngineError::Other("no remaining open topic".into()))?
            };

        if auto_idle {
            if !doc_host.hold_commands(&from) {
                return Ok((bot.chat_id.clone(), Vec::new(), false));
            }
        } else {
            doc_host.hold_commands(&from);
        }
        let result: Result<Option<Vec<String>>, EngineError> = (|| {
            let facts = self.facts(&from, None)?;
            if auto_idle
                && (facts.running
                    || facts.asking
                    || facts.pending
                    || self.topic_has_protected_children(&bot.id, &from))
            {
                return Ok(None);
            }
            // Flip Open -> Closing first.
            let mut closing = target.clone();
            closing.state = SegmentState::Closing;
            ws.put_record(
                p::KIND_BOT_SEGMENTS,
                &closing.id,
                &closing,
                Fields::Only(&["state"]),
            )?;

            let version = doc_host.doc_version(&from)?;
            let mut closed = closing;
            closed.state = SegmentState::Closed;
            closed.closed_at = Some(now);
            closed.entries = facts.entries;
            closed.owner_messages = facts.owner_messages;
            closed.bytes = facts.bytes;
            closed.first_at = facts.first_at;
            closed.last_at = facts.last_at;
            closed.summary_state = SummaryState::Pending;
            closed.seal = Some(SegmentSeal {
                version,
                checkpoint_seq: None,
                bytes: facts.bytes,
                at: now,
            });
            let closed_fields = record_fields(&closed, Fields::All)?;
            let closed_marker = BotChat::thread(&bot.id, BotOrigin::Owner, BotThread::Segment);
            let to_promote = self.active_topic_routines(&bot.id, &from);

            ws.batch(|doc| -> Result<(), cypher_doc::DocError> {
                doc.set_chat_bot_marker(&from, &closed_marker)?;
                doc.put_record(p::KIND_BOT_SEGMENTS, &closed.id, closed_fields)?;
                if bot.chat_id != next_primary {
                    doc.set_bot_chat_id(&bot.id, &next_primary)?;
                }
                for routine in &to_promote {
                    let mut fields = serde_json::Map::new();
                    fields.insert("topicChatId".into(), serde_json::Value::Null);
                    doc.update_record(p::KIND_BOT_ROUTINES, &routine.id, fields)?;
                }
                Ok(())
            })?;

            let promoted_ids = self.log_promoted_routines(bot, target, &to_promote);
            self.release_write_leases(&from);
            Ok(Some(promoted_ids))
        })();
        doc_host.release_commands(&from);
        match result? {
            Some(promoted_ids) => Ok((next_primary, promoted_ids, true)),
            None => Ok((bot.chat_id.clone(), Vec::new(), false)),
        }
    }

    /// Archive the LAST open topic of `bot`: close `target` cleanly, promote
    /// its active topic-scoped routines, and automatically open a fresh open
    /// topic so `Bot.chatId` always points at a valid open topic. Leaves
    /// `seal.checkpoint_seq` as `None` so sealing runs off the RPC hot path.
    fn archive_last_open_topic(
        &self,
        bot: &Bot,
        target: &BotSegment,
        rows: &[BotSegment],
        now: i64,
    ) -> Result<(String, Vec<String>), EngineError> {
        let ws = &self.inner.workspace;
        let doc_host = &self.inner.doc_host;
        let from = target.chat_id.clone();
        let next_seq = rows.iter().map(|s| s.seq).max().unwrap_or(0) + 1;
        let fresh_id = new_id();

        doc_host.hold_commands(&from);
        let result: Result<Vec<String>, EngineError> = (|| {
            let mut closing = target.clone();
            closing.state = SegmentState::Closing;
            closing.next = Some(fresh_id.clone());
            ws.put_record(
                p::KIND_BOT_SEGMENTS,
                &closing.id,
                &closing,
                Fields::Only(&["state", "next"]),
            )?;

            // Build the fresh topic doc and digest before publishing.
            doc_host.drop_unpublished(&fresh_id);
            let to = doc_host.open_ephemeral(&fresh_id)?;
            let post = crate::bots::notice::post_entry(
                &p::topic_post_id(&fresh_id),
                TOPIC_POST_TEXT,
                BotPost::Topic {
                    segment_id: fresh_id.clone(),
                    prev_segment_id: Some(target.id.clone()),
                    reason: SegmentReason::Owner,
                },
                self.device_id(),
                now,
            );
            to.doc().push_message(&post)?;
            doc_host.prepare_promotion(&fresh_id)?;
            self.write_digest(bot, &fresh_id, Some(&target.id), None, false, now)?;

            let from_chat = ws
                .chat(&from)?
                .ok_or_else(|| EngineError::Other("the closing topic's chat is gone".into()))?;
            let fresh_chat = new_topic_chat(bot, &from_chat, &fresh_id, now);
            let fresh_row = BotSegment {
                id: fresh_id.clone(),
                bot_id: bot.id.clone(),
                chat_id: fresh_id.clone(),
                seq: next_seq,
                state: SegmentState::Open,
                reason: SegmentReason::Owner,
                opened_at: now,
                prev: Some(target.id.clone()),
                ..Bots::first_row(bot)
            };
            let fresh_row_fields = record_fields(&fresh_row, Fields::All)?;

            let facts = self.facts(&from, None)?;
            let version = doc_host.doc_version(&from)?;
            let mut closed = closing;
            closed.state = SegmentState::Closed;
            closed.closed_at = Some(now);
            closed.entries = facts.entries;
            closed.owner_messages = facts.owner_messages;
            closed.bytes = facts.bytes;
            closed.first_at = facts.first_at;
            closed.last_at = facts.last_at;
            closed.next = Some(fresh_id.clone());
            closed.summary_state = SummaryState::Pending;
            closed.seal = Some(SegmentSeal {
                version,
                checkpoint_seq: None,
                bytes: facts.bytes,
                at: now,
            });
            let closed_fields = record_fields(&closed, Fields::All)?;
            let closed_marker = BotChat::thread(&bot.id, BotOrigin::Owner, BotThread::Segment);
            let to_promote = self.active_topic_routines(&bot.id, &from);

            ws.batch(|doc| -> Result<(), cypher_doc::DocError> {
                if doc.chat(&fresh_id)?.is_none() {
                    doc.upsert_chat(&fresh_chat)?;
                }
                doc.put_record(p::KIND_BOT_SEGMENTS, &fresh_id, fresh_row_fields)?;
                doc.set_bot_chat_id(&bot.id, &fresh_id)?;
                doc.set_chat_bot_marker(&from, &closed_marker)?;
                doc.put_record(p::KIND_BOT_SEGMENTS, &closed.id, closed_fields)?;
                for routine in &to_promote {
                    let mut fields = serde_json::Map::new();
                    fields.insert("topicChatId".into(), serde_json::Value::Null);
                    doc.update_record(p::KIND_BOT_ROUTINES, &routine.id, fields)?;
                }
                Ok(())
            })?;

            doc_host.promote_or_open(&fresh_id)?;
            doc_host.record_chat_launch(&fresh_id, true, true, true);
            self.seed_topic_grants(&from, &fresh_id);

            let promoted_ids = self.log_promoted_routines(bot, target, &to_promote);
            self.release_write_leases(&from);
            Ok(promoted_ids)
        })();
        doc_host.release_commands(&from);
        let promoted_ids = result?;
        Ok((fresh_id, promoted_ids))
    }

    /// Enabled or currently running topic-scoped routines attached to
    /// `(bot_id, topic_chat_id)`, ordered deterministically by `id`.
    pub(super) fn active_topic_routines(
        &self,
        bot_id: &str,
        topic_chat_id: &str,
    ) -> Vec<BotRoutine> {
        let mut out: Vec<BotRoutine> = self
            .inner
            .workspace
            .read_bot_records()
            .routines
            .into_iter()
            .filter(|r| {
                r.bot_id == bot_id
                    && r.topic_chat_id.as_deref().map(str::trim) == Some(topic_chat_id)
                    && (r.enabled
                        || r.last_run
                            .as_ref()
                            .is_some_and(|run| run.outcome == RunOutcome::Running))
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Log one activity entry per promoted routine and return their ids.
    pub(super) fn log_promoted_routines(
        &self,
        bot: &Bot,
        topic: &BotSegment,
        promoted: &[BotRoutine],
    ) -> Vec<String> {
        let topic_title = p::card_title(topic);
        let mut ids = Vec::with_capacity(promoted.len());
        for routine in promoted {
            crate::bots::memory::record_activity(
                &self.inner.workspace,
                &bot.id,
                ActivityKind::RoutineRan,
                &format!(
                    "Promoted routine \"{}\" to a standing workspace routine after archiving topic \"{}\"",
                    routine.name, topic_title
                ),
                Some(&topic.chat_id),
                None,
            );
            ids.push(routine.id.clone());
        }
        ids
    }

    /// Pick the best remaining open topic for `Bot.chatId`: most recently
    /// active first, breaking ties by highest `seq`, then lowest `id`.
    fn pick_next_primary(&self, remaining: &[&BotSegment]) -> Option<String> {
        let ws = &self.inner.workspace;
        remaining
            .iter()
            .copied()
            .max_by(|a, b| {
                let activity = |seg: &BotSegment| {
                    ws.chat(&seg.chat_id)
                        .ok()
                        .flatten()
                        .and_then(|c| c.last_message_at)
                        .map(|t| t.timestamp_millis())
                        .unwrap_or_else(|| seg.last_at.unwrap_or(seg.opened_at))
                };
                activity(a)
                    .cmp(&activity(b))
                    .then_with(|| a.seq.cmp(&b.seq))
                    .then_with(|| b.id.cmp(&a.id))
            })
            .map(|seg| seg.chat_id.clone())
    }

    /// Issue an immediate non-blocking cancel/quiesce signal to any live or
    /// parked run on `chat_id`, returning its `run_id` for background teardown.
    fn begin_stop_and_quiesce_topic(&self, chat_id: &str) -> Option<String> {
        let sessions = self.inner.doc_host.sessions()?;
        sessions.begin_stop_and_quiesce(chat_id)
    }

    /// Background archive finisher: runs after `archive_workspace_topic` has
    /// committed `Closed` and released `topics.run`:
    /// 1. Flushes the registry snapshot to SQLite on a blocking thread.
    /// 2. Waits boundedly for any signalled live/parked run to finish tearing down.
    /// 3. Posts `seal_checkpoint` and writes `seal.checkpoint_seq` if still unset.
    fn spawn_archive_finisher(&self, chat_id: String, stopping_run_id: Option<String>) {
        struct SealingGuard {
            bots: Bots,
            chat_id: String,
        }
        impl Drop for SealingGuard {
            fn drop(&mut self) {
                lock(&self.bots.inner.topics.sealing).remove(&self.chat_id);
            }
        }

        let bots = self.clone();
        let cancel = self.hosts_cancelled();
        tokio::spawn(async move {
            let _guard = SealingGuard {
                bots: bots.clone(),
                chat_id: chat_id.clone(),
            };
            // Persist the Closed registry commit off the async worker thread.
            let ws_flush = bots.inner.workspace.clone();
            let _ = tokio::task::spawn_blocking(move || ws_flush.flush()).await;

            // Wait for any interrupted/parked run to settle before sealing the
            // checkpoint so the final snapshot captures any aborted Done entry.
            if let Some(sessions) = bots.inner.doc_host.sessions() {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = sessions.wait_until_quiesced(&chat_id, stopping_run_id.as_deref()) => {}
                }
            }
            bots.release_write_leases(&chat_id);

            let sealed_seq = tokio::select! {
                () = cancel.cancelled() => return,
                seq = bots.seal_topic_checkpoint(&chat_id) => seq,
            };
            if let Some(seq) = sealed_seq {
                let wrote = bots.inner.workspace.update_record_with::<BotSegment>(
                    p::KIND_BOT_SEGMENTS,
                    &chat_id,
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
                match wrote {
                    Ok(true) => {
                        let ws_flush = bots.inner.workspace.clone();
                        let _ = tokio::task::spawn_blocking(move || ws_flush.flush()).await;
                    }
                    Ok(false) => {}
                    Err(err) => {
                        tracing::warn!(
                            topic = %chat_id,
                            error = %err,
                            "topics: background seal not recorded"
                        );
                    }
                }
            }
        });
    }

    /// Seed workspace permission grants and persisted session-scoped read-root
    /// grants from `from_chat_id` onto a newly opened topic `to_chat_id`.
    pub(super) fn seed_topic_grants(&self, from_chat_id: &str, to_chat_id: &str) {
        if from_chat_id == to_chat_id {
            return;
        }
        self.carry_grants(from_chat_id, to_chat_id);
        let store = self.inner.doc_host.store();
        if let Ok(grants) = store.list_chat_read_roots(from_chat_id) {
            for grant in grants {
                if let Err(err) = store.grant_chat_read_root(to_chat_id, &grant.path) {
                    tracing::warn!(
                        from = %from_chat_id,
                        to = %to_chat_id,
                        path = %grant.path,
                        error = %err,
                        "topics: read-root grant not carried"
                    );
                }
            }
        }
    }

    /// Build the default title, opening seed entry, and first-turn context tail
    /// for `OpenWorkspaceTopic { from_routine_id }`.
    fn build_routine_seed(
        &self,
        bot: &Bot,
        routine_id: &str,
        new_chat_id: &str,
        now: i64,
    ) -> Result<RoutineSeed, EngineError> {
        let routine = self
            .inner
            .workspace
            .record::<BotRoutine>(p::KIND_BOT_ROUTINES, routine_id)
            .filter(|r| r.bot_id == bot.id)
            .ok_or_else(|| {
                EngineError::Other(format!("No routine {routine_id} in this workspace."))
            })?;
        let default_title = p::clip(&format!("Discuss: {}", routine.name), p::TOPIC_TITLE_MAX);
        let (entry, report_text, run_line) = match &routine.last_run {
            Some(run) => {
                let outcome_word = match run.outcome {
                    RunOutcome::Done => "done",
                    RunOutcome::Failed => "failed",
                    RunOutcome::Running => "running",
                    RunOutcome::Skipped => "skipped",
                };
                let raw = run
                    .chat_id
                    .as_deref()
                    .and_then(|chat| self.run_text(chat, run.at).0)
                    .or_else(|| run.summary.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("Routine finished ({outcome_word})."));
                let text = p::clip(&raw, ROUTINE_SEED_POST_MAX);
                let entry = crate::bots::notice::post_entry(
                    &format!("topic-seed-routine-{}-{new_chat_id}", routine.id),
                    &text,
                    BotPost::Routine {
                        routine_id: routine.id.clone(),
                        name: routine.name.clone(),
                        outcome: run.outcome,
                        run_at: run.at,
                        thread_chat_id: run.chat_id.clone(),
                        ended_at: run.ended_at,
                    },
                    self.device_id(),
                    now,
                );
                let when = super::day_time(run.ended_at.unwrap_or(run.at));
                (
                    entry,
                    text,
                    format!("Latest run ({outcome_word}, {when} UTC):"),
                )
            }
            None => {
                let text = format!(
                    "Started a topic from standing routine \"{}\" ({}). It has not run yet.",
                    routine.name,
                    routine.schedule.describe()
                );
                let entry = SessionMessageEntry {
                    id: format!("topic-seed-routine-{}-{new_chat_id}", routine.id),
                    role: MessageRole::Assistant,
                    parts: vec![MessagePart::Text {
                        id: "t0".into(),
                        text: text.clone(),
                        agent_text: None,
                    }],
                    created_at: now,
                    device_id: self.device_id().to_string(),
                    status: Some(MessageStatus::Complete),
                    continuation_of: None,
                    completed_at: Some(now),
                    comments: Vec::new(),
                    models: Vec::new(),
                    turn_changes: None,
                    recovery: None,
                };
                (entry, text, "No runs recorded yet.".to_string())
            }
        };
        let tail = p::clip(
            &format!(
                "Standing routine \"{}\" (id {}, schedule: {}).\nInstruction: {}\n{}\n{}",
                routine.name,
                routine.id,
                routine.schedule.describe(),
                p::clip(&routine.prompt, 800),
                run_line,
                report_text
            ),
            TAIL_MAX,
        );
        Ok(RoutineSeed {
            default_title,
            entry,
            tail,
        })
    }
}

fn fresh_topic_chat(bot: &Bot, folder: &std::path::Path, id: &str, at: i64) -> Chat {
    let at = chrono::DateTime::from_timestamp_millis(at).unwrap_or_default();
    Chat {
        id: id.to_string(),
        device_id: bot.host_device_id.clone(),
        title: Some(bot.name.clone()),
        archived: false,
        pinned: false,
        cwd: Some(folder.to_string_lossy().into_owned()),
        branch: None,
        checkout_id: None,
        config: None,
        last_message_preview: None,
        last_message_at: None,
        created_at: at,
        harness_session_id: None,
        harness_session_cwd: None,
        space_id: None,
        last_seen_at: Some(at),
        room_gen: Some(2),
        child: None,
        bot: Some(BotChat::owner(&bot.id)),
        memory: None,
        started_by: None,
        runtime: None,
        encryption: None,
    }
}
