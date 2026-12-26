//! Agent bots: creation on the host and the bot tool surface.

use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BotToolParams {
    chat_id: String,
    tool: String,
    #[serde(default)]
    args: serde_json::Value,
    /// The Pi tool call this is (the plan card is drawn at it).
    #[serde(default)]
    tool_call_id: Option<String>,
}

pub(super) fn create_bot(rpc: &EngineRpc, params: serde_json::Value) -> Result<RpcReply, RpcError> {
    let request: crate::bots::CreateBot = parse_params(strip_target(params))?;
    let bot = rpc.bots()?.create(request).map_err(failed)?;
    RpcReply::value(&bot)
}

pub(super) async fn migrate_bot(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let request: cypher_proto::MigrateBotRequest = parse_params(strip_target(params))?;
    let reply = rpc.bots()?.migrate_host(request).await.map_err(failed)?;
    RpcReply::value(&reply)
}

/// `{text}`, or `{text, isError: true}` for a refusal or failure: still an
/// answer the model should read, so it comes back as text, flagged so the
/// bot tools extension returns it as an error result (the chat draws a
/// failed chip, not the plan card a refused `propose_plan` would get). Only
/// a malformed call is an RPC error.
pub(super) async fn bot_tool(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let p: BotToolParams = parse_params(params)?;
    let mut args = if p.args.is_null() {
        serde_json::json!({})
    } else {
        p.args
    };
    // Set from the call itself, over anything the model put in its args.
    if let Some(object) = args.as_object_mut() {
        object.remove(crate::bots::TOOL_CALL_ID_ARG);
        if let Some(id) = p.tool_call_id.filter(|id| !id.is_empty()) {
            object.insert(crate::bots::TOOL_CALL_ID_ARG.into(), id.into());
        }
    }
    match rpc.bots()?.tool_with_hint(&p.chat_id, &p.tool, args).await {
        Ok(out) => match out.hint {
            Some(hint) => RpcReply::value(&serde_json::json!({
                "text": out.text,
                "hint": hint,
            })),
            None => RpcReply::value(&serde_json::json!({ "text": out.text })),
        },
        Err(err) => {
            RpcReply::value(&serde_json::json!({ "text": err.to_string(), "isError": true }))
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateBotInviteParams {
    bot_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RedeemBotInviteParams {
    bot_id: String,
    code: String,
}

/// `CreateBotInvite` on the bot's host: `{inviteId, code, expiresAt}`.
pub(super) async fn create_bot_invite(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let p: CreateBotInviteParams = parse_params(strip_target(params))?;
    let invite = rpc.bots()?.create_invite(&p.bot_id).await.map_err(failed)?;
    RpcReply::value(&invite)
}

/// `RedeemBotInvite` on the bot's host: the new `BotConnection`.
pub(super) async fn redeem_bot_invite(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let p: RedeemBotInviteParams = parse_params(strip_target(params))?;
    let connection = rpc
        .bots()?
        .redeem_invite(&p.bot_id, &p.code)
        .await
        .map_err(failed)?;
    RpcReply::value(&connection)
}

/// `SearchWorkspaceHistory` on the workspace's host.
pub(super) async fn search_workspace_history(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let p: crate::bots::topics::SearchParams = parse_params(strip_target(params))?;
    let reply = rpc
        .bots()?
        .search_workspace_history(&p)
        .await
        .map_err(failed)?;
    RpcReply::value(&reply)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TopicChatParams {
    chat_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TopicBotParams {
    bot_id: String,
}

/// `GetTopicDigest` on the workspace's host.
pub(super) fn get_topic_digest(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let p: TopicChatParams = parse_params(strip_target(params))?;
    let reply = rpc.bots()?.topic_digest(&p.chat_id).map_err(failed)?;
    RpcReply::value(&reply)
}

/// `PreviewTopicCut` on the workspace's host.
pub(super) fn preview_topic_cut(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let p: TopicBotParams = parse_params(strip_target(params))?;
    let reply = rpc.bots()?.preview_topic_cut(&p.bot_id).map_err(failed)?;
    RpcReply::value(&reply)
}

/// `OpenWorkspaceTopic` on the workspace's host.
pub(super) async fn open_workspace_topic(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let req: cypher_proto::OpenWorkspaceTopicRequest = parse_params(strip_target(params))?;
    let reply = rpc
        .bots()?
        .open_workspace_topic(req)
        .await
        .map_err(failed)?;
    RpcReply::value(&reply)
}

/// `ArchiveWorkspaceTopic` on the workspace's host.
pub(super) async fn archive_workspace_topic(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let req: cypher_proto::ArchiveWorkspaceTopicRequest = parse_params(strip_target(params))?;
    let reply = rpc
        .bots()?
        .archive_workspace_topic(req)
        .await
        .map_err(failed)?;
    RpcReply::value(&reply)
}

/// `FocusWorkspaceTopic` on the workspace's host.
pub(super) fn focus_workspace_topic(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let req: cypher_proto::FocusWorkspaceTopicRequest = parse_params(strip_target(params))?;
    let reply = rpc.bots()?.focus_workspace_topic(req).map_err(failed)?;
    RpcReply::value(&reply)
}

/// `SteerBotWork` on the workspace's host (docs/design/work-v2.md §7).
///
/// **E2E invariant:** `prompt` is delivered ONLY over the E2E-encrypted
/// `SessionCommandPayload::Steer` channel on `BotWork::steer_target_chat_id()`,
/// NEVER stored in plaintext on `BotWork` registry rows or `BotActivity`.
pub(super) async fn steer_bot_work(
    rpc: &EngineRpc,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    let p: super::params::SteerBotWorkParams = parse_params(strip_target(params))?;
    let req = cypher_proto::SteerBotWorkRequest {
        work_id: p.work_id,
        prompt: p.prompt,
        message_id: p.message_id,
    };
    if req.work_id.trim().is_empty() {
        return Err(RpcError::BadParams("workId must not be empty".into()));
    }
    if req.prompt.trim().is_empty() {
        return Err(RpcError::BadParams("prompt must not be empty".into()));
    }
    let reply = rpc.bots()?.steer_work(req).await.map_err(failed)?;
    RpcReply::value(&reply)
}

impl EngineRpc {
    /// `Mutate revertTopicMigration`: on the workspace's host, which owns
    /// every field it writes back.
    pub(super) fn revert_topic_migration(&self, bot_id: &str) -> Result<(), RpcError> {
        self.bots()?.revert_topic_migration(bot_id).map_err(failed)
    }

    /// A receive-only device may lower a plan's level, never raise it: the
    /// same rule as a chat's own level, whose raise such a device can't
    /// sign (`DocHost::launch_hook`).
    fn refuse_raise_from_receive_only(
        &self,
        work: &cypher_proto::BotWork,
        level: cypher_proto::SandboxLevel,
    ) -> Result<(), RpcError> {
        if level.above(work.effective_level()) && self.local_receive_only() {
            return Err(RpcError::Failed(
                "This device is receive-only, so it can't raise a plan's permission level.".into(),
            ));
        }
        Ok(())
    }

    /// The owner's edits of bot records: each writes only the fields an
    /// owner device owns (docs/design/agent-bots.md §13.1); the bot's host
    /// watches the rows and acts on them.
    pub(super) fn mutate_bot_record(&self, params: MutateParams) -> Result<(), RpcError> {
        use crate::host::workspace_host::Fields;
        use cypher_proto as p;
        let ws = &self.workspace;
        let now = p::now_ms();
        let fields =
            |pairs: &[(&str, serde_json::Value)]| -> serde_json::Map<String, serde_json::Value> {
                pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.clone()))
                    .collect()
            };
        let missing = |what: &str| RpcError::Failed(format!("No such {what}."));
        let decision = |approve: bool| serde_json::json!(p::PlanDecision { approve, at: now });
        match params {
            MutateParams::ResolveBotPlan {
                work_id,
                approve,
                level,
            } => {
                let work: p::BotWork = ws
                    .record(p::KIND_BOT_WORK, &work_id)
                    .ok_or_else(|| missing("plan"))?;
                if !work.awaiting_approval() {
                    return Err(RpcError::Failed("This plan was already decided.".into()));
                }
                let mut set = vec![("decision", decision(approve))];
                // Approving confirms a level: the one picked on the card,
                // else the one it was proposed at.
                if approve {
                    let level = level.unwrap_or_else(|| work.effective_level());
                    self.refuse_raise_from_receive_only(&work, level)?;
                    set.push(("level", serde_json::json!(level)));
                }
                ws.update_record(p::KIND_BOT_WORK, &work_id, fields(&set))
                    .map_err(failed)?;
            }
            MutateParams::SetBotWorkLevel { work_id, level } => {
                let work: p::BotWork = ws
                    .record(p::KIND_BOT_WORK, &work_id)
                    .ok_or_else(|| missing("plan"))?;
                if !work.is_live() {
                    return Err(RpcError::BadParams(
                        "Only a proposed or running plan's permission level can change.".into(),
                    ));
                }
                self.refuse_raise_from_receive_only(&work, level)?;
                ws.update_record(
                    p::KIND_BOT_WORK,
                    &work_id,
                    fields(&[("level", serde_json::json!(level))]),
                )
                .map_err(failed)?;
            }
            MutateParams::StopBotWork { work_id } => {
                if !ws
                    .update_record(
                        p::KIND_BOT_WORK,
                        &work_id,
                        fields(&[("stopRequestedAt", now.into())]),
                    )
                    .map_err(failed)?
                {
                    return Err(missing("task"));
                }
            }
            MutateParams::AddBotWorkTime { work_id, minutes } => {
                let work = ws
                    .record::<p::BotWork>(p::KIND_BOT_WORK, &work_id)
                    .ok_or_else(|| missing("task"))?;
                if work.state != p::WorkState::Running {
                    return Err(RpcError::BadParams(
                        "Only a running plan can be given more time.".into(),
                    ));
                }
                let added = work.time_added_minutes.unwrap_or(0);
                if minutes == 0 || added + minutes > p::PLAN_TIME_ADDED_MAX_MINUTES {
                    return Err(RpcError::BadParams(format!(
                        "A plan can be given at most {} more in all.",
                        p::describe_minutes(p::PLAN_TIME_ADDED_MAX_MINUTES)
                    )));
                }
                ws.update_record(
                    p::KIND_BOT_WORK,
                    &work_id,
                    fields(&[("timeAddedMinutes", (added + minutes).into())]),
                )
                .map_err(failed)?;
            }
            MutateParams::DeleteBotWork { work_id } => {
                let work = ws
                    .record::<p::BotWork>(p::KIND_BOT_WORK, &work_id)
                    .ok_or_else(|| missing("task"))?;
                if work.is_live() {
                    return Err(RpcError::BadParams(
                        "Stop or cancel this work before deleting it.".into(),
                    ));
                }
                ws.delete_records(p::KIND_BOT_WORK, &[work_id]);
                // Its background session goes with it; the sessions it
                // started in projects are ordinary sessions and stay.
                if let Some(thread) = &work.thread_chat_id
                    && let Err(err) = ws.delete_chat(thread)
                {
                    tracing::warn!(chat = %thread, error = %err, "work session not deleted");
                }
            }
            MutateParams::ResolveBotApproval {
                approval_id,
                approve,
            } => {
                if !ws
                    .update_record(
                        p::KIND_BOT_APPROVALS,
                        &approval_id,
                        fields(&[("decision", decision(approve))]),
                    )
                    .map_err(failed)?
                {
                    return Err(missing("approval"));
                }
            }
            MutateParams::SaveBotRoutine { mut routine } => {
                // Before the clamp: a prompt over its cap is refused, not cut.
                routine.validate().map_err(RpcError::BadParams)?;
                routine.clamp();
                if let Some(space_id) = routine.target.space_id() {
                    let bot = ws
                        .bot(&routine.bot_id)
                        .map_err(failed)?
                        .ok_or_else(|| missing("workspace"))?;
                    if !bot.capabilities.coordinate {
                        return Err(RpcError::BadParams(
                            "Running a routine in a project needs the workspace's Coordinate \
                             permission."
                                .into(),
                        ));
                    }
                    if !bot.scope.sees_space(space_id) {
                        return Err(RpcError::BadParams(
                            "The workspace has no access to that project.".into(),
                        ));
                    }
                }
                routine.updated_at = now;
                ws.put_record(
                    p::KIND_BOT_ROUTINES,
                    &routine.id.clone(),
                    &routine,
                    Fields::ExceptClearing {
                        drop: &[
                            p::BotRoutine::HOST_FIELDS,
                            p::BotRoutine::OWNER_CONTROL_FIELDS,
                        ]
                        .concat(),
                        clear: p::BotRoutine::OWNER_OPTIONAL_FIELDS,
                    },
                )
                .map_err(failed)?;
            }
            MutateParams::DeleteBotRoutine { routine_id } => {
                // Its sessions go with it; a worktree it made stays on disk.
                let sessions = ws
                    .record::<p::BotRoutine>(p::KIND_BOT_ROUTINES, &routine_id)
                    .map(|r| [r.thread_chat_id, r.manual_chat_id])
                    .unwrap_or_default();
                ws.delete_records(p::KIND_BOT_ROUTINES, &[routine_id]);
                let sessions: Vec<String> = sessions.into_iter().flatten().collect();
                for chat in &sessions {
                    if let Err(err) = ws.delete_chat(chat) {
                        tracing::warn!(chat = %chat, error = %err, "routine session not deleted");
                    }
                }
                // A run still going claims its deleted row back with its
                // next write: stop it, then take the row again.
                let engine = self.sessions.clone();
                let workspace = ws.clone();
                tokio::spawn(async move {
                    for chat in sessions {
                        if matches!(engine.interrupt(&chat).await, Ok(true))
                            && let Err(err) = workspace.delete_chat(&chat)
                        {
                            tracing::warn!(chat = %chat, error = %err, "routine session not deleted");
                        }
                    }
                });
            }
            MutateParams::DeleteBotShortcut { shortcut_id } => {
                ws.delete_records(p::KIND_BOT_SHORTCUTS, &[shortcut_id]);
            }
            MutateParams::OrderBotShortcuts {
                bot_id,
                shortcut_ids,
            } => {
                for (order, id) in shortcut_ids.iter().enumerate() {
                    let Some(shortcut) = ws.record::<p::BotShortcut>(p::KIND_BOT_SHORTCUTS, id)
                    else {
                        continue;
                    };
                    if shortcut.bot_id != bot_id || shortcut.order == order as i64 {
                        continue;
                    }
                    ws.update_record(
                        p::KIND_BOT_SHORTCUTS,
                        id,
                        fields(&[("order", (order as i64).into())]),
                    )
                    .map_err(failed)?;
                }
            }
            MutateParams::RunBotRoutine { routine_id, note } => {
                let note = note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
                if note
                    .as_deref()
                    .is_some_and(|n| n.chars().count() > p::RUN_NOTE_MAX)
                {
                    return Err(RpcError::BadParams(format!(
                        "Keep the note under {} characters.",
                        p::RUN_NOTE_MAX
                    )));
                }
                let mut set = vec![("runRequestedAt", now.into())];
                if let Some(text) = note {
                    set.push(("runNote", serde_json::json!({ "at": now, "text": text })));
                }
                if !ws
                    .update_record(p::KIND_BOT_ROUTINES, &routine_id, fields(&set))
                    .map_err(failed)?
                {
                    return Err(missing("routine"));
                }
            }
            MutateParams::UpdateBotConnection {
                connection_id,
                reply_mode,
                scope,
            } => {
                if let Some(scope) = &scope {
                    scope.validate().map_err(RpcError::BadParams)?;
                }
                let scope = match scope {
                    Some(scope) => {
                        serde_json::to_value(scope).map_err(|e| RpcError::Failed(e.to_string()))?
                    }
                    None => serde_json::Value::Null,
                };
                if !ws
                    .update_record(
                        p::KIND_BOT_CONNECTIONS,
                        &connection_id,
                        fields(&[
                            ("replyMode", serde_json::json!(reply_mode)),
                            ("scope", scope),
                        ]),
                    )
                    .map_err(failed)?
                {
                    return Err(missing("connection"));
                }
            }
            MutateParams::RevokeBotConnection { connection_id } => {
                if !ws
                    .update_record(
                        p::KIND_BOT_CONNECTIONS,
                        &connection_id,
                        fields(&[("revokeRequestedAt", now.into())]),
                    )
                    .map_err(failed)?
                {
                    return Err(missing("connection"));
                }
            }
            MutateParams::RevokeBotInvite { invite_id } => {
                if !ws
                    .update_record(
                        p::KIND_BOT_INVITES,
                        &invite_id,
                        fields(&[("revokeRequestedAt", now.into())]),
                    )
                    .map_err(failed)?
                {
                    return Err(missing("invite"));
                }
            }
            MutateParams::ReviewBotExchange {
                exchange_id,
                send,
                text,
            } => {
                // Refused over its cap rather than cut before it is sent.
                if let Some(text) = &text {
                    p::check_review_text(text).map_err(RpcError::BadParams)?;
                }
                let text = text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
                let review = p::ReviewDecision {
                    send,
                    text,
                    at: now,
                };
                if !ws
                    .update_record(
                        p::KIND_BOT_EXCHANGES,
                        &exchange_id,
                        fields(&[("review", serde_json::json!(review))]),
                    )
                    .map_err(failed)?
                {
                    return Err(missing("question"));
                }
            }
            MutateParams::EditBotDecision { decision_id, text } => {
                let text = text.trim().to_string();
                if text.is_empty() {
                    return Err(RpcError::BadParams(
                        "A decision needs some text; undo it instead.".into(),
                    ));
                }
                if text.chars().count() > p::DECISION_TEXT_MAX {
                    return Err(RpcError::BadParams(format!(
                        "Keep a decision under {} characters.",
                        p::DECISION_TEXT_MAX
                    )));
                }
                let edit = p::DecisionEdit { text, at: now };
                if !ws
                    .update_record(
                        p::KIND_BOT_DECISIONS,
                        &decision_id,
                        fields(&[("edit", serde_json::json!(edit))]),
                    )
                    .map_err(failed)?
                {
                    return Err(missing("decision"));
                }
            }
            MutateParams::UndoBotDecision {
                decision_id,
                undone,
            } => {
                let undo = p::DecisionUndo { undone, at: now };
                if !ws
                    .update_record(
                        p::KIND_BOT_DECISIONS,
                        &decision_id,
                        fields(&[("undo", serde_json::json!(undo))]),
                    )
                    .map_err(failed)?
                {
                    return Err(missing("decision"));
                }
            }
            MutateParams::RetryBotTopicSummary { segment_id } => {
                let segment: p::BotSegment = ws
                    .record(p::KIND_BOT_SEGMENTS, &segment_id)
                    .ok_or_else(|| missing("topic"))?;
                crate::bots::topics::retry_summary(ws, &segment).map_err(failed)?;
            }
            MutateParams::MarkBotWorkSeen { work_id, at } => {
                let work = ws
                    .record::<p::BotWork>(p::KIND_BOT_WORK, &work_id)
                    .ok_or_else(|| missing("task"))?;
                let prev = work.last_seen_at.unwrap_or(i64::MIN);
                let seen_at = match at {
                    Some(at) => at.max(prev),
                    None => now.max(work.finished_at()).max(prev),
                };
                if !ws
                    .update_record(
                        p::KIND_BOT_WORK,
                        &work_id,
                        fields(&[("lastSeenAt", seen_at.into())]),
                    )
                    .map_err(failed)?
                {
                    return Err(missing("task"));
                }
            }
            MutateParams::MarkBotRoutineSeen { routine_id, at } => {
                let routine = ws
                    .record::<p::BotRoutine>(p::KIND_BOT_ROUTINES, &routine_id)
                    .ok_or_else(|| missing("routine"))?;
                let prev = routine.last_seen_run_at.unwrap_or(i64::MIN);
                let run_end = routine
                    .last_run
                    .as_ref()
                    .map(|run| run.ended_at.unwrap_or(run.at))
                    .unwrap_or(0);
                let seen_at = match at {
                    Some(at) => at.max(prev),
                    None => now.max(run_end).max(prev),
                };
                if !ws
                    .update_record(
                        p::KIND_BOT_ROUTINES,
                        &routine_id,
                        fields(&[("lastSeenRunAt", seen_at.into())]),
                    )
                    .map_err(failed)?
                {
                    return Err(missing("routine"));
                }
            }
            _ => unreachable!("only bot record edits are routed here"),
        }
        Ok(())
    }
}
