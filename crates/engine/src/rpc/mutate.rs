//! `Mutate`: workspace-doc row edits (chats, spaces, devices).

use super::*;

/// A request the owner makes on a chat row (`encryptChat`,
/// `cancelEncryptChat`) answers OK only when it was written: the registry
/// writes nothing for a row this device doesn't have yet (a chat created
/// on another device that hasn't synced here), and an OK for that would
/// tell the owner a cancel or a request landed when nothing did.
fn chat_row_written(wrote: bool) -> Result<(), RpcError> {
    if wrote {
        Ok(())
    } else {
        Err(RpcError::Failed(
            "This chat hasn't reached this device yet. Try again in a moment.".into(),
        ))
    }
}

impl EngineRpc {
    /// This device is a receive-only member of its trust group.
    pub(super) fn local_receive_only(&self) -> bool {
        self.trust
            .as_ref()
            .is_some_and(|trust| trust.member_is_receive_only(self.doc_host.device_id()))
    }

    pub(super) fn mutate(&self, params: MutateParams) -> Result<(), RpcError> {
        match params {
            MutateParams::CreateChat {
                chat_id,
                space_id,
                device_id,
                config,
                branch,
                cwd,
                encrypted,
            } => {
                self.workspace
                    .create_chat_encrypted(
                        &chat_id,
                        space_id.as_deref(),
                        device_id.as_deref(),
                        config,
                        cwd,
                        encrypted,
                    )
                    .map_err(failed)?;
                if let Some(branch) = branch.as_deref().filter(|b| !b.is_empty()) {
                    self.workspace
                        .set_chat_branch(&chat_id, branch)
                        .map_err(failed)?;
                }
                // Sign where it runs and how, as created here (a retried
                // create adds nothing).
                self.doc_host.record_chat_launch(&chat_id, true, true, true);
                Ok(())
            }
            MutateParams::CreateSpace {
                space_id,
                device_id,
                path,
                name,
                git_detected,
            } => self
                .workspace
                .create_space(&space_id, &device_id, &path, name, git_detected)
                .map_err(failed),
            MutateParams::RenameSpace { space_id, name } => self
                .workspace
                .rename_space(&space_id, name.as_deref())
                .map_err(failed)
                .map(drop),
            MutateParams::DeleteSpace { space_id } => {
                // The rows are read first: their pi session files are deleted
                // after the rows go.
                let rows = self.workspace.read_chats().map_err(failed)?;
                let deleted = self.workspace.delete_space(&space_id).map_err(failed)?;
                // Best-effort teardown of live runs we host for the deleted chats
                // (the doc rows are already tombstoned; a straggler run would only
                // write into an orphaned session doc).
                let sessions = self.sessions.clone();
                let doc_host = self.doc_host.clone();
                let forks = self.session_forks.clone();
                let chat_ids = deleted.chat_ids;
                tokio::spawn(async move {
                    for chat_id in chat_ids {
                        if let Err(err) = sessions.interrupt(&chat_id).await {
                            tracing::debug!(chat = %chat_id, error = %err, "deleteSpace interrupt skipped");
                        }
                        doc_host.purge_chat(&chat_id);
                        if let Some(chat) = rows.iter().find(|c| c.id == chat_id) {
                            forks.delete_chat_session(chat);
                        }
                    }
                });
                Ok(())
            }
            MutateParams::RenameChat { chat_id, title } => self
                .workspace
                .rename_chat(&chat_id, &title)
                .map_err(failed)
                .map(drop),
            MutateParams::SetChatBranch { chat_id, branch } => self
                .workspace
                .set_chat_branch(&chat_id, &branch)
                .map_err(failed)
                .map(drop),
            MutateParams::SetChatCwd { chat_id, cwd } => {
                self.workspace
                    .set_chat_cwd(&chat_id, &cwd)
                    .map_err(failed)?;
                self.doc_host
                    .record_chat_launch(&chat_id, true, false, false);
                Ok(())
            }
            MutateParams::SetChatActivity {
                chat_id,
                last_message_at,
                created_at,
            } => self
                .workspace
                .set_chat_activity(&chat_id, last_message_at, created_at)
                .map_err(failed)
                .map(drop),
            MutateParams::SetChatHost { chat_id, device_id } => {
                self.workspace
                    .set_chat_host(&chat_id, &device_id)
                    .map_err(failed)?;
                let cwd = self
                    .workspace
                    .chat(&chat_id)
                    .ok()
                    .flatten()
                    .and_then(|c| c.cwd);
                self.doc_host
                    .record_launch(&chat_id, &cypher_doc::LaunchFact::Host { device_id, cwd })
                    .map_err(failed)?;
                Ok(())
            }
            MutateParams::SetChatArchived { chat_id, archived } => self
                .workspace
                .set_chat_archived(&chat_id, archived)
                .map_err(failed)
                .map(drop),
            MutateParams::SetChatPinned { chat_id, pinned } => self
                .workspace
                .set_chat_pinned(&chat_id, pinned)
                .map_err(failed)
                .map(drop),
            MutateParams::EncryptChat { chat_id } => {
                let available = self
                    .doc_host
                    .e2e()
                    .is_some_and(|e2e| e2e.keyring.switch() != cypher_e2e::Switch::Off);
                if !available {
                    return Err(RpcError::Failed(
                        "Encryption isn't available on this server yet.".into(),
                    ));
                }
                // A chat that is already encrypted stays as it is (§9.3
                // step 7: a second "Encrypt" does nothing), unless it is a
                // plaintext workspace's current chat: the request stands for
                // the workspace (§9.4), whatever its topic's own state.
                let plaintext_workspace = || {
                    self.workspace
                        .read_bots()
                        .unwrap_or_default()
                        .iter()
                        .any(|bot| {
                            crate::bots::topics::is_open_workspace_topic_chat(
                                &self.workspace,
                                bot,
                                &chat_id,
                            ) && self.workspace.row_e2e("bots", &bot.id).is_none()
                        })
                };
                if self.workspace.chat_encrypted(&chat_id) && !plaintext_workspace() {
                    return Ok(());
                }
                let wrote = self
                    .workspace
                    .set_chat_encrypt_requested(&chat_id, Some(crate::util::now_ms()))
                    .map_err(failed)?;
                chat_row_written(wrote)?;
                if let Some(converter) = self.doc_host.converter() {
                    converter.wake();
                }
                Ok(())
            }
            MutateParams::CancelEncryptChat { chat_id } => {
                let wrote = self
                    .workspace
                    .set_chat_encrypt_requested(&chat_id, None)
                    .map_err(failed)?;
                chat_row_written(wrote)?;
                if let Some(converter) = self.doc_host.converter() {
                    converter.wake();
                }
                Ok(())
            }
            MutateParams::SetSpacePinned { space_id, pinned } => self
                .workspace
                .set_space_pinned(&space_id, pinned)
                .map_err(failed)
                .map(drop),
            MutateParams::SetSpaceAppearance {
                space_id,
                icon,
                color,
            } => self
                .workspace
                .set_space_appearance(&space_id, icon.as_deref(), color.as_deref())
                .map_err(failed)
                .map(drop),
            MutateParams::SetChatConfig { chat_id, config } => {
                let prev_sandbox = self.workspace.chat_config(&chat_id).map(|c| c.sandbox);
                let prev_desktop = self.sessions.desktop_run_config(&chat_id, false);
                self.workspace
                    .set_chat_config(&chat_id, &config)
                    .map_err(failed)?;
                self.doc_host
                    .record_chat_launch(&chat_id, false, true, false);
                let next_desktop = self.sessions.desktop_run_config(&chat_id, false);
                let desktop_structural_change =
                    prev_sandbox != Some(config.sandbox) || prev_desktop != next_desktop;
                if let Some(desktop) = &self.desktop {
                    if desktop_structural_change {
                        desktop.release_for_chat(
                            &chat_id,
                            crate::computer_use::ReleaseReason::SettingsDisabled,
                        );
                    } else if config
                        .computer_use
                        .as_ref()
                        .and_then(|c| c.show_cursor)
                        == Some(false)
                    {
                        desktop.hide_overlay_for_chat(&chat_id);
                    }
                }
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let sessions = self.sessions.clone();
                    let chat_id = chat_id.clone();
                    handle.spawn(async move {
                        let want = sessions.desktop_run_config(&chat_id, false);
                        if let Err(err) = sessions.retire_stale_desktop_run(&chat_id, &want).await {
                            tracing::debug!(
                                chat = %chat_id,
                                error = %err,
                                "retiring parked run after SetChatConfig failed"
                            );
                        }
                    });
                }
                Ok(())
            }
            MutateParams::DeleteChat { chat_id } => {
                // The chat and every chat below it (subagents at any depth)
                // go in ONE registry batch: no device sees a live child
                // under a deleted parent, and an engine that stops halfway
                // leaves none. A chat's tombstone is final
                // (`cypher_doc::FINAL_TOMBSTONE_KINDS`), so a run still
                // writing can't bring a row back; the runs are interrupted
                // and the docs torn down after, in the background.
                let chats: std::collections::HashMap<String, cypher_proto::Chat> = self
                    .workspace
                    .read_chats()
                    .map_err(failed)?
                    .into_iter()
                    .map(|chat| (chat.id.clone(), chat))
                    .collect();
                let ids = self.workspace.delete_chat_tree(&chat_id).map_err(failed)?;
                if let Some(desktop) = &self.desktop {
                    for id in &ids {
                        desktop.release_for_chat(
                            id,
                            crate::computer_use::ReleaseReason::SettingsDisabled,
                        );
                    }
                }
                self.doc_host.purge_chat(&chat_id);
                let sessions = self.sessions.clone();
                let doc_host = self.doc_host.clone();
                let workspace = self.workspace.clone();
                let forks = self.session_forks.clone();
                let root = chat_id;
                tokio::spawn(async move {
                    for id in ids {
                        let chat = chats.get(&id);
                        // The pi session file goes with the chat (on its
                        // host). Its run stops first: a live pi child would
                        // write the file back on its next append.
                        let hosted_here =
                            chat.is_some_and(|c| c.device_id == workspace.device_id());
                        let child = chat.is_some_and(|c| c.parent_chat_id().is_some());
                        if (hosted_here || child)
                            && let Err(err) = sessions.interrupt(&id).await
                        {
                            tracing::debug!(chat = %id, error = %err, "deleteChat interrupt skipped");
                        }
                        if child {
                            // The host-local channel entry (initial-run only)
                            // dies with the row.
                            sessions.remove_child_channel(&id);
                        }
                        if id != root {
                            doc_host.purge_chat(&id);
                        }
                        if let Some(chat) = chat.filter(|_| hosted_here || child) {
                            forks.delete_chat_session(chat);
                        }
                    }
                });
                Ok(())
            }
            MutateParams::RenameDevice { device_id, name } => {
                if device_id != self.doc_host.device_id() && self.local_receive_only() {
                    return Err(RpcError::Failed(
                        "This device is receive-only, so it can only rename itself.".into(),
                    ));
                }
                self.workspace
                    .rename_device(&device_id, &name)
                    .map_err(failed)
                    .map(drop)
            }
            MutateParams::DeleteDevice { device_id } => {
                // Removing signs that machine out: a receive-only device
                // doesn't get to do that to the devices that control it.
                if self.local_receive_only() {
                    return Err(RpcError::Failed(
                        "This device is receive-only, so it can't remove your other devices."
                            .into(),
                    ));
                }
                self.workspace
                    .delete_device(&device_id)
                    .map_err(failed)
                    .map(drop)
            }
            #[cfg(feature = "development")]
            MutateParams::SeedBotRecord {
                kind,
                id,
                fields,
                delete,
            } => {
                if !cypher_proto::BOT_RECORD_KINDS.contains(&kind.as_str()) {
                    return Err(RpcError::BadParams(format!(
                        "not a bot record kind: {kind}"
                    )));
                }
                if delete {
                    self.workspace.delete_records(&kind, &[id]);
                    return Ok(());
                }
                self.workspace
                    .put_record(
                        &kind,
                        &id,
                        &serde_json::Value::Object(fields),
                        crate::host::workspace_host::Fields::All,
                    )
                    .map_err(failed)
            }
            #[cfg(feature = "development")]
            MutateParams::SeedDevice {
                device_id,
                name,
                platform,
                last_seen_at,
            } => self
                .workspace
                .seed_device(
                    &device_id,
                    &name,
                    &platform,
                    last_seen_at.and_then(chrono::DateTime::from_timestamp_millis),
                )
                .map_err(failed),
            MutateParams::UpdateBot {
                bot_id,
                name,
                icon,
                color,
                instructions,
                scope,
                capabilities,
                plans,
                session_choice,
                topics,
            } => {
                let name = name.trim().to_string();
                cypher_proto::validate_name(&name).map_err(RpcError::BadParams)?;
                scope.validate().map_err(RpcError::BadParams)?;
                if let Some(plans) = &plans {
                    plans.validate().map_err(RpcError::BadParams)?;
                }
                let session_choice = session_choice.map(|mut choice| {
                    choice.clamp();
                    choice
                });
                let instructions = instructions
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                if instructions
                    .as_deref()
                    .is_some_and(|s| s.chars().count() > cypher_proto::BOT_INSTRUCTIONS_MAX_CHARS)
                {
                    return Err(RpcError::BadParams("The instructions are too long.".into()));
                }
                let update = cypher_doc::BotUpdate {
                    name: Some(name),
                    icon: Some(icon.filter(|s| !s.is_empty())),
                    color: Some(color.filter(|s| !s.is_empty())),
                    instructions: Some(instructions),
                    scope: Some(scope),
                    capabilities,
                    paused: None,
                    plans,
                    session_choice,
                    topics,
                };
                if !self
                    .workspace
                    .update_bot(&bot_id, &update)
                    .map_err(failed)?
                {
                    return Err(RpcError::Failed("No such bot.".into()));
                }
                Ok(())
            }
            MutateParams::SetBotPaused { bot_id, paused } => {
                let update = cypher_doc::BotUpdate {
                    paused: Some(paused),
                    ..Default::default()
                };
                if !self
                    .workspace
                    .update_bot(&bot_id, &update)
                    .map_err(failed)?
                {
                    return Err(RpcError::Failed("No such bot.".into()));
                }
                Ok(())
            }
            record @ (MutateParams::ResolveBotPlan { .. }
            | MutateParams::SetBotWorkLevel { .. }
            | MutateParams::StopBotWork { .. }
            | MutateParams::AddBotWorkTime { .. }
            | MutateParams::DeleteBotWork { .. }
            | MutateParams::ResolveBotApproval { .. }
            | MutateParams::SaveBotRoutine { .. }
            | MutateParams::DeleteBotRoutine { .. }
            | MutateParams::RunBotRoutine { .. }
            | MutateParams::DeleteBotShortcut { .. }
            | MutateParams::OrderBotShortcuts { .. }
            | MutateParams::UpdateBotConnection { .. }
            | MutateParams::RevokeBotConnection { .. }
            | MutateParams::RevokeBotInvite { .. }
            | MutateParams::ReviewBotExchange { .. }
            | MutateParams::EditBotDecision { .. }
            | MutateParams::UndoBotDecision { .. }
            | MutateParams::RetryBotTopicSummary { .. }
            | MutateParams::MarkBotWorkSeen { .. }
            | MutateParams::MarkBotRoutineSeen { .. }) => self.mutate_bot_record(record),
            MutateParams::RevertTopicMigration { bot_id } => self.revert_topic_migration(&bot_id),
            MutateParams::DeleteBot { bot_id } => {
                let bot = self.workspace.bot(&bot_id).map_err(failed)?;
                let Some(chat_ids) = self.workspace.delete_bot(&bot_id).map_err(failed)? else {
                    return Ok(());
                };
                for chat_id in &chat_ids {
                    self.doc_host.purge_chat(chat_id);
                }
                if bot.is_some_and(|b| b.host_device_id == self.doc_host.device_id()) {
                    let sessions = self.sessions.clone();
                    let bots = self.bots.clone();
                    tokio::spawn(async move {
                        for chat_id in chat_ids {
                            if let Err(err) = sessions.interrupt(&chat_id).await {
                                tracing::debug!(chat = %chat_id, error = %err, "bot interrupt skipped");
                            }
                        }
                        if let Some(bots) = bots {
                            bots.remove_folder(&bot_id);
                        }
                    });
                }
                Ok(())
            }
            MutateParams::MarkChatSeen { chat_id, at } => {
                self.sessions.note_focused_chat(&chat_id);
                let at = at
                    .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
                    .unwrap_or_else(chrono::Utc::now);
                self.workspace
                    .mark_chat_seen(&chat_id, at)
                    .map_err(failed)
                    .map(drop)
            }
        }
    }
}
