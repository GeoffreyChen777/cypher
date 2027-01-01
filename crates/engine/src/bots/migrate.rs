//! Native in-place workspace host migration (`MigrateBot`).
//!
//! Runs on the **destination host** (routed via `targetDeviceId`, same pattern
//! as `CreateBot`). Pre-flight gates verify ownership, E2E unlock state, idle
//! workspace activity, and old-host liveness (`forceOffline` override). On
//! commit, the destination host pulls the closing topic doc best-effort,
//! creates the new private folder and topic chat, closes the previous
//! `BotSegment` and opens a `SegmentReason::HostTransfer` successor, transfers
//! the `bots` row (setting `migratedAt`) and `memoryStores` row atomically in
//! one `workspace.batch(...)`, writes the new topic digest and `HostMoved`
//! activity record, and wakes all destination host loops.

use std::time::Duration;

use chrono::{DateTime, Utc};
use cypher_doc::{NewRow, RegistryDoc};
use cypher_e2e::RowState;
use cypher_proto::{
    self as p, ActivityKind, Bot, BotActivity, BotChat, BotOrigin, BotPost, BotSegment, BotThread,
    Chat, MemoryScope, ProjectGrant, RoutineTarget, RunOutcome, SegmentReason, SegmentSeal,
    SegmentState, SessionStatus, SummaryState, WorkState,
};

use super::{Bots, make_private_dir, notice, topics};
use crate::EngineError;
use crate::host::workspace_host::{Fields, record_fields};
use crate::util::new_id;

/// Bounded wait when pulling the closing topic doc onto the destination host
/// before rollover/digest extraction.
const DOC_PULL_TIMEOUT: Duration = Duration::from_secs(5);
const KIND_CHATS: &str = "chats";
const KIND_BOTS: &str = "bots";

fn err_code(code: &str, message: impl std::fmt::Display) -> EngineError {
    EngineError::Other(format!("{code}: {message}"))
}

impl Bots {
    /// Whether this device can mint keys for a brand-new encrypted row.
    /// Takes `has_sealer` explicitly so callers already holding the registry
    /// lock (`workspace.batch`) never re-enter it.
    fn can_mint_encrypted_row_with(&self, has_sealer: bool) -> bool {
        match self.inner.doc_host.e2e() {
            Some(e2e) => e2e.keyring.holds_key(),
            None => has_sealer,
        }
    }

    /// Check E2E readiness against `doc` for the workspace's bot row, main
    /// chat row, and workspace memory store row. Returns whether the new main
    /// chat must be created encrypted.
    fn check_migration_e2e(
        &self,
        doc: &RegistryDoc,
        bot_id: &str,
        old_chat_id: &str,
        mem_store_id: &str,
    ) -> Result<bool, EngineError> {
        let bot_e2e = doc.row_e2e(KIND_BOTS, bot_id);
        let chat_e2e = doc.row_e2e(KIND_CHATS, old_chat_id);
        let store_e2e = doc.row_e2e(p::KIND_MEMORY_STORES, mem_store_id);

        for (kind, id, e2e) in [
            (KIND_BOTS, bot_id, bot_e2e.as_ref()),
            (KIND_CHATS, old_chat_id, chat_e2e.as_ref()),
            (p::KIND_MEMORY_STORES, mem_store_id, store_e2e.as_ref()),
        ] {
            let Some(e2e) = e2e else { continue };
            if e2e.state == RowState::Converting {
                return Err(err_code(
                    p::MIGRATE_BOT_E2E_CONVERTING,
                    "This workspace is currently being encrypted; wait for encryption to finish before moving it.",
                ));
            }
            if !doc.can_open_and_seal_row(kind, id) {
                return Err(err_code(
                    p::MIGRATE_BOT_E2E_LOCKED,
                    "This workspace is end-to-end encrypted; unlock encryption on this device before moving it here.",
                ));
            }
        }

        let any_encrypted = bot_e2e.is_some() || chat_e2e.is_some() || store_e2e.is_some();
        if any_encrypted && !self.can_mint_encrypted_row_with(doc.has_sealer()) {
            return Err(err_code(
                p::MIGRATE_BOT_E2E_LOCKED,
                "This workspace is end-to-end encrypted; unlock encryption on this device before moving it here.",
            ));
        }
        Ok(bot_e2e.is_some() || chat_e2e.is_some())
    }

    /// Move an existing workspace onto this device in place.
    pub async fn migrate_host(
        &self,
        request: p::MigrateBotRequest,
    ) -> Result<p::MigrateBotReply, EngineError> {
        let _guard = self.inner.migrate.lock().await;

        if let Some(scope) = &request.scope {
            scope.validate().map_err(EngineError::Other)?;
        }

        let ws = &self.inner.workspace;
        let doc_host = &self.inner.doc_host;
        let me = self.device_id().to_string();

        let bot = ws
            .bot(&request.bot_id)?
            .ok_or_else(|| err_code(p::MIGRATE_BOT_NOT_FOUND, "No such workspace."))?;
        if bot.host_device_id == me {
            return Err(err_code(
                p::MIGRATE_BOT_ALREADY_HOST,
                "This workspace is already hosted on this device.",
            ));
        }

        let previous_host_device_id = bot.host_device_id.clone();
        let previous_chat_id = bot.chat_id.clone();
        let mem_store_id = MemoryScope::Workspace {
            bot_id: bot.id.clone(),
        }
        .store_id("");

        // 1. E2E gate: fail closed if encrypted and unlocked key is missing or
        //    conversion is currently in flight.
        let chat_encrypted = {
            let bot_e2e = ws.row_e2e(KIND_BOTS, &bot.id);
            let chat_e2e = ws.row_e2e(KIND_CHATS, &previous_chat_id);
            let store_e2e = ws.row_e2e(p::KIND_MEMORY_STORES, &mem_store_id);
            for (kind, id, e2e) in [
                (KIND_BOTS, bot.id.as_str(), bot_e2e.as_ref()),
                (KIND_CHATS, previous_chat_id.as_str(), chat_e2e.as_ref()),
                (
                    p::KIND_MEMORY_STORES,
                    mem_store_id.as_str(),
                    store_e2e.as_ref(),
                ),
            ] {
                let Some(e2e) = e2e else { continue };
                if e2e.state == RowState::Converting {
                    return Err(err_code(
                        p::MIGRATE_BOT_E2E_CONVERTING,
                        "This workspace is currently being encrypted; wait for encryption to finish before moving it.",
                    ));
                }
                if !ws.can_open_and_seal_row(kind, id) {
                    return Err(err_code(
                        p::MIGRATE_BOT_E2E_LOCKED,
                        "This workspace is end-to-end encrypted; unlock encryption on this device before moving it here.",
                    ));
                }
            }
            let any_encrypted = bot_e2e.is_some() || chat_e2e.is_some() || store_e2e.is_some();
            if any_encrypted && !self.can_mint_encrypted_row_with(ws.has_sealer()) {
                return Err(err_code(
                    p::MIGRATE_BOT_E2E_LOCKED,
                    "This workspace is end-to-end encrypted; unlock encryption on this device before moving it here.",
                ));
            }
            bot_e2e.is_some() || chat_e2e.is_some()
        };

        // 2. Busy gate: reject active main-chat turn, running plan, or running
        //    workspace routine.
        let main_working = ws
            .read_sessions()?
            .into_iter()
            .any(|s| s.chat_id == previous_chat_id && s.status == SessionStatus::Working)
            || doc_host
                .sessions()
                .and_then(|s| s.session_status(&previous_chat_id))
                .is_some_and(|s| s.status == SessionStatus::Working);
        if main_working {
            return Err(err_code(
                p::MIGRATE_BOT_BUSY,
                "Wait for the active turn in this workspace chat to finish before moving it.",
            ));
        }

        let records = ws.read_bot_records();
        if records
            .work
            .iter()
            .any(|w| w.bot_id == bot.id && w.state == WorkState::Running)
        {
            return Err(err_code(
                p::MIGRATE_BOT_BUSY,
                "Wait for the running plan to finish or stop it before moving this workspace.",
            ));
        }
        if records.routines.iter().any(|r| {
            r.bot_id == bot.id
                && matches!(r.target, RoutineTarget::Workspace)
                && r.last_run
                    .as_ref()
                    .is_some_and(|run| run.outcome == RunOutcome::Running)
        }) {
            return Err(err_code(
                p::MIGRATE_BOT_BUSY,
                "Wait for the running workspace routine to finish before moving this workspace.",
            ));
        }

        // 3. Offline old-host gate.
        let old_host_online = ws.device_online(&previous_host_device_id);
        let mut warnings = Vec::new();
        if !old_host_online {
            if !request.force_offline {
                return Err(err_code(
                    p::MIGRATE_BOT_OFFLINE_HOST,
                    "The current host device is offline. Confirm offline takeover to move this workspace here anyway.",
                ));
            }
            warnings.push(
                "The previous host device was offline; local files in its private workspace folder or unsynced transcript updates on that device were not transferred."
                    .to_string(),
            );
        }

        // 4. Best-effort pull of the closing topic doc and (when it already
        //    has a registry row) the workspace memory store doc (+ archive if
        //    populated), so tail turns, counts, close-pass summarization,
        //    WatchMemory, and the first prompt on the new host all have the
        //    current content locally right when migration completes.
        if doc_host.syncs() {
            let mem_store = records.memory_stores.iter().find(|s| s.id == mem_store_id);
            let archive_id = mem_store
                .filter(|s| s.archive_files > 0)
                .map(|s| p::rooms::MEMORY_ARCHIVE.apply(&s.id));
            let pull_topic = doc_host.sync_doc_best_effort(&previous_chat_id, DOC_PULL_TIMEOUT);
            let pull_memory = async {
                if mem_store.is_some() {
                    let _ = doc_host
                        .sync_doc_best_effort(&mem_store_id, DOC_PULL_TIMEOUT)
                        .await;
                }
            };
            let pull_archive = async {
                if let Some(archive_id) = &archive_id {
                    let _ = doc_host
                        .sync_doc_best_effort(archive_id, DOC_PULL_TIMEOUT)
                        .await;
                }
            };
            let _ = tokio::join!(pull_topic, pull_memory, pull_archive);
        }

        let old_has_doc = doc_host.has_doc(&previous_chat_id);
        let old_facts = if old_has_doc {
            self.facts(&previous_chat_id, None).ok()
        } else {
            None
        };
        let old_version = if old_has_doc {
            doc_host.doc_version(&previous_chat_id).ok()
        } else {
            None
        };
        let tail = if old_has_doc {
            self.tail_of(&previous_chat_id)
        } else {
            None
        };

        // 5. Create destination private workspace folder (0o700) and build the
        //    new main topic chat + opening handoff post.
        let folder = self.inner.root.join(&bot.id);
        make_private_dir(&folder)?;
        let now_ms = p::now_ms();
        let now = DateTime::<Utc>::from_timestamp_millis(now_ms).unwrap_or_else(Utc::now);
        let new_chat_id = new_id();

        let old_chat = ws.chat(&previous_chat_id)?;
        let new_chat = Chat {
            id: new_chat_id.clone(),
            device_id: me.clone(),
            title: Some(bot.name.clone()),
            archived: false,
            pinned: old_chat.as_ref().is_some_and(|c| c.pinned),
            cwd: Some(folder.to_string_lossy().into_owned()),
            branch: None,
            checkout_id: None,
            config: old_chat.as_ref().and_then(|c| c.config.clone()),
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
            runtime: old_chat.as_ref().and_then(|c| c.runtime.clone()),
            encryption: None,
        };

        let existing_segments = topics::segments(ws, &bot.id);
        let mut closed_seg = existing_segments
            .iter()
            .find(|s| s.id == previous_chat_id)
            .cloned()
            .unwrap_or_else(|| BotSegment {
                id: previous_chat_id.clone(),
                bot_id: bot.id.clone(),
                chat_id: previous_chat_id.clone(),
                seq: existing_segments.iter().map(|s| s.seq).max().unwrap_or(0) + 1,
                state: SegmentState::Open,
                reason: SegmentReason::First,
                opened_at: old_chat
                    .as_ref()
                    .map(|c| c.created_at.timestamp_millis())
                    .unwrap_or_else(|| bot.created_at.timestamp_millis()),
                closed_at: None,
                range: None,
                first_at: None,
                last_at: None,
                entries: 0,
                owner_messages: 0,
                bytes: 0,
                title: None,
                summary: None,
                summary_state: SummaryState::None,
                pass: None,
                seal: None,
                prev: existing_segments.last().map(|s| s.id.clone()),
                next: None,
                worktree_path: None,
            });
        closed_seg.state = SegmentState::Closed;
        closed_seg.closed_at = Some(now_ms);
        closed_seg.next = Some(new_chat_id.clone());
        if let Some(facts) = &old_facts
            && facts.entries > 0
        {
            closed_seg.entries = facts.entries;
            closed_seg.owner_messages = facts.owner_messages;
            closed_seg.bytes = facts.bytes;
            closed_seg.first_at = facts.first_at;
            closed_seg.last_at = facts.last_at;
            if let Some(version) = &old_version {
                closed_seg.seal = Some(SegmentSeal {
                    version: version.clone(),
                    checkpoint_seq: None,
                    bytes: facts.bytes,
                    at: now_ms,
                });
            }
        } else if closed_seg.last_at.is_none() {
            closed_seg.last_at = old_chat
                .as_ref()
                .and_then(|c| c.last_message_at)
                .map(|at| at.timestamp_millis());
        }
        let old_non_empty = closed_seg.entries > 0
            || closed_seg.owner_messages > 0
            || old_chat
                .as_ref()
                .is_some_and(|c| c.last_message_at.is_some());
        if old_non_empty
            && matches!(
                closed_seg.summary_state,
                SummaryState::None | SummaryState::Unknown
            )
        {
            closed_seg.summary_state = SummaryState::Pending;
        }

        let new_seg = BotSegment {
            id: new_chat_id.clone(),
            bot_id: bot.id.clone(),
            chat_id: new_chat_id.clone(),
            seq: closed_seg.seq + 1,
            state: SegmentState::Open,
            reason: SegmentReason::HostTransfer,
            opened_at: now_ms,
            closed_at: None,
            range: None,
            first_at: None,
            last_at: None,
            entries: 0,
            owner_messages: 0,
            bytes: 0,
            title: None,
            summary: None,
            summary_state: SummaryState::None,
            pass: None,
            seal: None,
            prev: Some(closed_seg.id.clone()),
            next: None,
            worktree_path: None,
        };

        let devices = ws.read_devices().unwrap_or_default();
        let device_label = |id: &str| {
            devices
                .iter()
                .find(|d| d.id == id)
                .map(|d| d.name.trim())
                .filter(|n| !n.is_empty())
                .unwrap_or(id)
                .to_string()
        };
        let from_label = device_label(&previous_host_device_id);
        let to_label = device_label(&me);

        // Build the new topic doc (unpublished until the registry batch commits).
        let live_plans = self.live_plans_of(&bot, &previous_chat_id);
        let handoff_text = format!(
            "Workspace moved from {from_label} to {to_label}. The earlier conversation is in this workspace's history."
        );
        {
            let to = doc_host.open_ephemeral(&new_chat_id)?;
            let post = notice::post_entry(
                &p::topic_post_id(&new_chat_id),
                &handoff_text,
                BotPost::Topic {
                    segment_id: new_chat_id.clone(),
                    prev_segment_id: Some(closed_seg.id.clone()),
                    reason: SegmentReason::HostTransfer,
                },
                &me,
                now_ms,
            );
            to.doc().push_message(&post)?;
            if old_has_doc && let Ok(from) = doc_host.open(&previous_chat_id) {
                for work in &live_plans {
                    if let Some(bodies) = from.doc().plan_body(&work.id) {
                        if let Some(plan) = &bodies.plan {
                            to.doc().put_plan_body(&work.id, plan)?;
                        }
                        if let Some(result) = &bodies.result {
                            to.doc().put_plan_result(&work.id, result)?;
                        }
                    }
                }
            }
            doc_host.prepare_promotion(&new_chat_id)?;
        }

        let mut activity = BotActivity {
            id: new_id(),
            bot_id: bot.id.clone(),
            at: now_ms,
            kind: ActivityKind::HostMoved,
            text: format!("Moved workspace host from {from_label} to {to_label}"),
            chat_id: Some(new_chat_id.clone()),
            work_id: None,
            space_id: None,
        };
        activity.clamp();

        let closed_seg_fields = record_fields(&closed_seg, Fields::All)?;
        let new_seg_fields = record_fields(&new_seg, Fields::All)?;
        let activity_fields = record_fields(&activity, Fields::All)?;
        let closed_marker = BotChat::thread(&bot.id, BotOrigin::Owner, BotThread::Segment);

        // 6. Atomic registry commit.
        let batch_result: Result<Bot, EngineError> = ws.batch(|doc| {
            let live_bot = doc
                .bot(&bot.id)?
                .ok_or_else(|| err_code(p::MIGRATE_BOT_NOT_FOUND, "No such workspace."))?;
            if live_bot.host_device_id == me {
                return Err(err_code(
                    p::MIGRATE_BOT_ALREADY_HOST,
                    "This workspace is already hosted on this device.",
                ));
            }
            if live_bot.host_device_id != previous_host_device_id
                || live_bot.chat_id != previous_chat_id
            {
                return Err(err_code(
                    p::MIGRATE_BOT_BUSY,
                    "This workspace changed while migration was starting; try again.",
                ));
            }
            let live_encrypted =
                self.check_migration_e2e(doc, &live_bot.id, &previous_chat_id, &mem_store_id)?;

            doc.upsert_chat_with(
                &new_chat,
                NewRow {
                    from: live_encrypted.then_some(previous_chat_id.as_str()),
                    encrypted: Some(live_encrypted),
                },
            )?;
            doc.transfer_bot_host(
                &live_bot.id,
                &me,
                &new_chat_id,
                now_ms,
                live_bot.bot_room_id.as_deref(),
                request.scope.as_ref(),
            )?;
            doc.set_memory_store_host(&mem_store_id, &me)?;
            doc.set_chat_bot_marker(&previous_chat_id, &closed_marker)?;
            doc.put_record(p::KIND_BOT_SEGMENTS, &closed_seg.id, closed_seg_fields)?;
            doc.put_record(p::KIND_BOT_SEGMENTS, &new_seg.id, new_seg_fields)?;
            for work in &live_plans {
                let mut fields = serde_json::Map::new();
                fields.insert("chatId".into(), serde_json::json!(new_chat_id));
                doc.update_record(p::KIND_BOT_WORK, &work.id, fields)?;
            }
            doc.put_record(p::KIND_BOT_ACTIVITY, &activity.id, activity_fields)?;

            let updated = doc
                .bot(&live_bot.id)?
                .ok_or_else(|| EngineError::Other("migrated workspace row disappeared".into()))?;
            Ok(updated)
        });

        let updated_bot = match batch_result {
            Ok(bot) => bot,
            Err(err) => {
                doc_host.drop_unpublished(&new_chat_id);
                return Err(err);
            }
        };

        // 7. Write digest (now that closed & new segments are committed),
        //    promote the new chat doc, flush registry, and wake host loops.
        if let Err(err) = self.write_digest(
            &updated_bot,
            &new_chat_id,
            Some(&closed_seg.id),
            tail,
            true,
            now_ms,
        ) {
            tracing::warn!(bot = %updated_bot.id, chat = %new_chat_id, error = %err, "topics: migration digest not written");
        }
        doc_host.promote_or_open(&new_chat_id)?;
        let mut mine: Vec<(i64, String)> = ws
            .read_bot_records()
            .activity
            .into_iter()
            .filter(|a| a.bot_id == updated_bot.id)
            .map(|a| (a.at, a.id))
            .collect();
        if mine.len() > p::KEEP_ACTIVITY {
            mine.sort();
            let over = mine.len() - p::KEEP_ACTIVITY;
            let stale: Vec<String> = mine.into_iter().take(over).map(|(_, id)| id).collect();
            ws.delete_records(p::KIND_BOT_ACTIVITY, &stale);
        }
        ws.flush();

        if self.prepare_room_takeover(&updated_bot).is_some() {
            self.wake_network();
        }
        self.wake_topics();
        self.wake_schedule();

        // 8. Non-fatal scope warning when selected project grants reside on
        //    the previous host (or another non-destination device).
        if let ProjectGrant::Selected { space_ids } = &updated_bot.scope.projects {
            let spaces = ws.read_spaces().unwrap_or_default();
            let remote_spaces: Vec<String> = space_ids
                .iter()
                .filter_map(|id| spaces.iter().find(|s| &s.id == id && s.device_id != me))
                .map(|s| {
                    s.name
                        .as_deref()
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or(&s.path)
                        .to_string()
                })
                .collect();
            if !remote_spaces.is_empty() {
                warnings.push(format!(
                    "Selected project grants ({}) live on another host device and cannot be edited via Work directly from this host. Review this workspace's project scope if needed.",
                    remote_spaces.join(", ")
                ));
            }
        }

        tracing::info!(
            bot = %updated_bot.id,
            from_host = %previous_host_device_id,
            to_host = %me,
            from_chat = %previous_chat_id,
            to_chat = %new_chat_id,
            force_offline = request.force_offline,
            chat_encrypted,
            warnings = warnings.len(),
            "workspace host migrated"
        );

        Ok(p::MigrateBotReply {
            bot: updated_bot,
            previous_host_device_id,
            previous_chat_id,
            new_chat_id,
            warnings,
        })
    }
}
