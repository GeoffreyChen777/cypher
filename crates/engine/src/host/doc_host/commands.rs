//! The command ledger: queueing and retrying commands, nudging a remote host,
//! draining pending commands, and what each drained command does on this host.

use super::launch::TrustedLaunch;
use super::*;

use crate::session::engine::Stopped;
use crate::session::engine::questions::Holder;

/// The outcome of a command to an encrypted chat whose host can't read it.
pub(crate) const E2E_NO_KEY_OUTCOME: &str =
    "This device can't read encrypted chats. Unlock it in Settings → Encryption.";

/// The outcome of a Run whose chat was deleted before it started.
pub(crate) const CHAT_DELETED_OUTCOME: &str = "the chat was deleted before this run started";

impl DocHost {
    /// Sign the commands this device queues and check every command before
    /// it runs (see `crate::device_trust`). Without it, commands are neither
    /// signed nor checked.
    pub fn set_command_trust(&self, trust: Arc<dyn CommandTrust>) {
        *lock(&self.inner.command_trust) = Some(trust);
    }

    pub(super) fn command_trust(&self) -> Option<Arc<dyn CommandTrust>> {
        lock(&self.inner.command_trust).clone()
    }

    fn is_receive_only(&self, device_id: &str) -> bool {
        self.command_trust()
            .is_some_and(|trust| trust.is_receive_only(device_id))
    }

    /// Append `entry` to `handle`'s ledger, signed when this device can and
    /// `sign` says it may.
    pub(super) fn append_command(
        &self,
        handle: &ChatDocHandle,
        entry: &SessionCommandEntry,
        sign: bool,
    ) -> Result<(), EngineError> {
        let trust = self.command_trust().filter(|_| sign);
        handle
            .doc
            .queue_signed_command(&handle.chat_id, entry, |bytes| {
                trust.as_ref().and_then(|trust| trust.sign(bytes))
            })?;
        Ok(())
    }

    /// Whether a copy of a command signed as `auth` may carry this device's
    /// signature: only when the original carried it.
    pub(super) fn may_resign(&self, auth: &cypher_doc::CommandAuth) -> bool {
        self.command_trust()
            .is_some_and(|trust| trust.is_own_signature(auth))
    }

    /// Refuse to queue a command on a receive-only device for a chat another
    /// device hosts.
    fn check_may_command(&self, chat_id: &str) -> Result<(), EngineError> {
        let device_id = &self.inner.config.device_id;
        if !self.is_receive_only(device_id) {
            return Ok(());
        }
        let hosted_elsewhere = self
            .workspace()
            .and_then(|workspace| workspace.chat(chat_id).ok().flatten())
            .is_some_and(|chat| chat.device_id != *device_id);
        if hosted_elsewhere {
            return Err(EngineError::Other(
                "This device is receive-only: it can't control chats on your other devices.".into(),
            ));
        }
        Ok(())
    }

    /// Host-only outcome write (ledger rule 2).
    pub(super) fn resolve_command(
        &self,
        handle: &ChatDocHandle,
        command_id: &str,
        status: SessionCommandStatus,
        resolution: Option<&str>,
    ) {
        if let Err(err) = handle
            .doc
            .set_command_status(command_id, status, resolution)
        {
            tracing::warn!(
                chat = %handle.chat_id,
                command = %command_id,
                error = %err,
                "command outcome write failed"
            );
        }
    }

    pub(super) async fn execute(
        &self,
        sessions: &SessionsEngine,
        handle: &Arc<ChatDocHandle>,
        entry: &SessionCommandEntry,
    ) -> Result<(SessionCommandStatus, Option<String>), EngineError> {
        let chat_id = &handle.chat_id;
        // A closed topic of a workspace chat runs nothing: a person's send
        // moves to the current topic (docs/design/workspace-segments.md §3.5).
        if let Some(outcome) = self.closed_topic_outcome(handle, entry) {
            return outcome;
        }
        // An engine-run command changes the chat (its permission level):
        // only a person's message runs one, never words the engine's own
        // agents wrote (a plan's prompt, a routine's, a peer's;
        // docs/design/commands.md, Step 2 notes).
        let prompt = match &entry.payload {
            SessionCommandPayload::Run { request, .. } => Some(request.prompt.as_str()),
            SessionCommandPayload::Steer { prompt, .. } => Some(prompt.as_str()),
            _ => None,
        };
        if entry.author.is_some()
            && let Some(name) = prompt.and_then(crate::commands::engine_command_name)
        {
            return Ok((
                SessionCommandStatus::Rejected,
                Some(format!("/{name} runs only when a person sends it")),
            ));
        }
        // Human interaction (author == None) focuses the chat for tiered idle
        // reaping; agent/bot/routine/subagent/goal commands never steal focus.
        if entry.author.is_none()
            && matches!(
                entry.payload,
                SessionCommandPayload::Run { .. }
                    | SessionCommandPayload::Steer { .. }
                    | SessionCommandPayload::RespondInput { .. }
            )
        {
            sessions.note_focused_chat(chat_id);
        }
        // The chat's goal hears every message (docs/design/commands.md §3.5):
        // its own start a goal-owned turn, any other wakes it; a manual
        // message carries the goal contract when the agent lacks it (§3.3).
        if let Some(prompt) = prompt {
            let message_id = match &entry.payload {
                SessionCommandPayload::Run { message_id, .. } => Some(message_id.as_str()),
                SessionCommandPayload::Steer { message_id, .. } => message_id.as_deref(),
                _ => None,
            };
            sessions.goal_note_message(chat_id, prompt, message_id, entry.author.as_deref());
        }
        let with_contract = |prompt: &str, agent_prompt: &Option<String>| -> Option<String> {
            if entry.author.as_deref() == Some(cypher_doc::command_author::GOAL) {
                return agent_prompt.clone();
            }
            match sessions.goal_contract_for(chat_id, prompt) {
                Some(contract) => Some(crate::goal::with_contract(
                    &contract,
                    agent_prompt.as_deref().unwrap_or(prompt),
                )),
                None => agent_prompt.clone(),
            }
        };
        let relayed = lock(&self.inner.relayed_commands).remove(&entry.id);
        let remote_origin = relayed || entry.issued_by != self.inner.config.device_id;
        match &entry.payload {
            SessionCommandPayload::Run {
                request,
                message_id,
                agent_prompt,
            } => {
                let agent_prompt = with_contract(&request.prompt, agent_prompt);
                self.execute_run(
                    sessions,
                    handle,
                    request,
                    message_id,
                    &agent_prompt,
                    remote_origin,
                )
                .await
            }
            SessionCommandPayload::Steer {
                prompt,
                message_id,
                agent_prompt,
            } => {
                let agent_prompt = with_contract(prompt, agent_prompt);
                self.execute_steer(
                    sessions,
                    chat_id,
                    prompt,
                    message_id,
                    &agent_prompt,
                    remote_origin,
                )
                .await
            }
            SessionCommandPayload::Interrupt {} => {
                // A person's Stop pauses the chat's active goal (§3.6).
                if entry.author.is_none() {
                    sessions.goal_on_stop(chat_id);
                }
                let outcome = match sessions.stop(chat_id).await {
                    Ok(Stopped::Run) => Ok((SessionCommandStatus::Applied, None)),
                    Ok(Stopped::NoRun(settled)) => Ok((
                        SessionCommandStatus::Applied,
                        Some(no_run_stop_resolution(settled)),
                    )),
                    Err(err) => Err(err),
                };
                log_outcome("interrupt", chat_id, &entry.id, None, &outcome);
                outcome
            }
            SessionCommandPayload::RespondInput {
                request_id,
                answers,
            } => {
                if request_id.starts_with(cypher_proto::CU_RESUME_PREFIX) {
                    // Never route an expired/duplicate checkpoint through
                    // execute_respond_input's "start next turn" recovery.
                    return Ok(
                        if !remote_origin
                            && entry.author.is_none()
                            && entry.forwarded_from.is_none()
                            && sessions.respond_desktop_checkpoint(chat_id, request_id, answers)
                        {
                            (SessionCommandStatus::Applied, None)
                        } else {
                            (
                                SessionCommandStatus::Rejected,
                                Some("No matching local desktop pause.".into()),
                            )
                        },
                    );
                }
                if (remote_origin || entry.author.is_some() || entry.forwarded_from.is_some())
                    && answers.iter().any(|a| {
                        a.question_id.starts_with("computer-use-app-")
                            && a.labels.iter().any(|l| {
                                matches!(
                                    l.as_str(),
                                    cypher_proto::CU_ALLOW_SESSION_ACK
                                        | cypher_proto::CU_ALLOW_ALL_ACK
                                        | cypher_proto::CU_SYSTEM_ACK
                                        | cypher_proto::CU_ALLOW_SESSION_OPTION
                                        | cypher_proto::CU_ALLOW_ALL_OPTION
                                        | cypher_proto::CU_SYSTEM_OPTION
                                )
                            })
                    })
                {
                    return Ok((
                        SessionCommandStatus::Rejected,
                        Some("Confirm system input on the local Mac.".into()),
                    ));
                }
                let outcome = self
                    .execute_respond_input(sessions, handle, request_id, answers, remote_origin)
                    .await;
                log_outcome(
                    "respond_input",
                    chat_id,
                    &entry.id,
                    Some(request_id),
                    &outcome,
                );
                outcome
            }
        }
    }

    async fn execute_run(
        &self,
        sessions: &SessionsEngine,
        handle: &Arc<ChatDocHandle>,
        request: &cypher_proto::RunRequest,
        message_id: &str,
        agent_prompt: &Option<String>,
        remote_origin: bool,
    ) -> Result<(SessionCommandStatus, Option<String>), EngineError> {
        let chat_id = &handle.chat_id;
        let mut request = request.clone();
        // Worktree directive (WorktreeSpec): materialize on THIS host at
        // drain time — the durable command plane replaces the sender's
        // old blocking CreateWorktree relay RPC, whose lost reply wedged
        // the composer on "Sending…" while the run proceeded anyway.
        // `take()` resolves the request before dispatch, so the journal
        // and steer→new-turn fallbacks reuse the created path instead of
        // minting another checkout. Creation failure Rejects the command
        // — a request for a new worktree never silently runs in the base
        // checkout.
        let fresh_worktree = match request.worktree.take() {
            Some(spec) => {
                let (cwd, fresh) = self
                    .materialize_worktree(chat_id, &spec)
                    .await
                    .map_err(|err| EngineError::Other(format!("worktree create failed: {err}")))?;
                request.cwd = cwd;
                fresh
            }
            None => None,
        };
        // A Run queued before the chat moved here names the old host's
        // folder; it runs where the chat lives now.
        if fresh_worktree.is_none()
            && let Some(cwd) = self.moved_cwd(chat_id, &request.cwd)
        {
            request.cwd = cwd;
        }
        // Queue-first attachments: the Run was queued with PENDING
        // upload ids (never the bytes, never pending refs in the
        // transcript). The drain only executes after every id is
        // sealed in the doc, so resolve them to their final paths
        // here: `attachments` gets the paths (harness image blocks)
        // and the visible + effective prompts get the refs trailer.
        let pending_attachments = std::mem::take(&mut request.pending_attachments);
        if !pending_attachments.is_empty() {
            let mut sealed_paths = Vec::with_capacity(pending_attachments.len());
            for pending in &pending_attachments {
                let (path, _file_name) = handle
                    .doc
                    .sealed_attachment(&pending.upload_id)
                    .map_err(|err| {
                        EngineError::Other(format!(
                            "attachment seal read failed for {}: {err}",
                            pending.upload_id
                        ))
                    })?
                    .ok_or_else(|| {
                        EngineError::Other(format!(
                            "attachment {} not sealed before run",
                            pending.upload_id
                        ))
                    })?;
                sealed_paths.push(path);
            }
            request.attachments = sealed_paths;
            request.prompt = attachment_refs_trailer(&request.prompt, &request.attachments);
        }
        // The annotated (comments/session-refs) effective prompt also
        // needs the refs — the composer couldn't build them before the
        // uploads sealed. Appending the same trailer keeps the agent's
        // view identical to the visible transport.
        let effective_agent_prompt = if !request.attachments.is_empty() {
            agent_prompt
                .as_ref()
                .map(|ap| attachment_refs_trailer(ap, &request.attachments))
        } else {
            agent_prompt.clone()
        };
        // Claim-on-first-command: a run for a chat with no workspace row
        // creates the row under our device id (we are about to host it).
        if let Some(ws) = self.workspace() {
            // A chat deleted since this Run was queued (a routine deleted
            // before its run started) stays deleted, and the run does not run.
            if !ws.claim_chat(chat_id, Some(&request.cwd))? {
                return Ok((
                    SessionCommandStatus::Rejected,
                    Some(CHAT_DELETED_OUTCOME.into()),
                ));
            }
            // A pre-existing row (the client's createChat raced ahead)
            // still carries the repo folder — repoint it at the fresh
            // worktree, and stamp the actual `cypher/<name>` branch and
            // checkout identity so the footer, title-rename flow, and
            // diff grouping see the real checkout.
            if let Some(wt) = &fresh_worktree {
                if let Err(err) = ws.set_chat_cwd(chat_id, &wt.path) {
                    tracing::warn!(chat = %chat_id, error = %err, "worktree cwd stamp failed");
                }
                let fact = cypher_doc::LaunchFact::Host {
                    device_id: self.inner.config.device_id.clone(),
                    cwd: Some(wt.path.clone()),
                };
                if let Err(err) = self.record_launch(chat_id, &fact) {
                    tracing::warn!(chat = %chat_id, error = %err, "worktree host record failed");
                }
                if let Err(err) = ws.set_chat_branch(chat_id, &wt.branch) {
                    tracing::warn!(chat = %chat_id, error = %err, "worktree branch stamp failed");
                }
                if let Some(checkout_id) = &wt.checkout_id
                    && let Err(err) = ws.set_chat_checkout(chat_id, checkout_id)
                {
                    tracing::warn!(chat = %chat_id, error = %err, "worktree checkout stamp failed");
                }
            }
        }
        let harness = self.route_run(sessions, chat_id, &mut request);
        // A row with no config renders no harness glyph (and every
        // later dispatch falls back to the engine default), so stamp
        // what this run actually executes with. Claimed rows and
        // catalog-not-loaded createChats both land here; the racing
        // real createChat carries the same picked values.
        // The chat's permission level is the row's: the composer's
        // permissions picker writes it there with `setChatConfig`, and
        // clients (older ones included) send a fixed default in the
        // request. The Runtime's permission extension reads the level the
        // harness passes from `request.sandbox`.
        if let Some(config) = self.workspace().and_then(|ws| ws.launch_config(chat_id)) {
            request.sandbox = config.sandbox;
        }
        if let Some(ws) = self.workspace()
            && ws.chat_config(chat_id).is_none()
        {
            let config = cypher_proto::ChatConfig {
                harness,
                model: request.model.clone(),
                reasoning: request.reasoning,
                model_options: request.model_options.clone(),
                sandbox: request.sandbox,
                computer_use: None,
            };
            if let Err(err) = ws.set_chat_config(chat_id, &config) {
                tracing::warn!(chat = %chat_id, error = %err, "run-config backfill failed");
            }
        }
        sessions
            .dispatch_for_origin(
                chat_id,
                harness,
                request,
                effective_agent_prompt,
                Some(message_id.to_string()),
                remote_origin,
            )
            .await?;
        Ok((SessionCommandStatus::Applied, None))
    }

    async fn execute_steer(
        &self,
        sessions: &SessionsEngine,
        chat_id: &str,
        prompt: &str,
        message_id: &Option<String>,
        agent_prompt: &Option<String>,
        remote_origin: bool,
    ) -> Result<(SessionCommandStatus, Option<String>), EngineError> {
        // The chat row carries the composer's current model pick: a
        // parked run launched with other settings (or stale Computer Use
        // desktop eligibility) ends here, so the steer falls through to a
        // fresh turn.
        let wanted = self.chat_launch_config(chat_id);
        let want_desktop = sessions.desktop_run_config(chat_id, remote_origin);
        if let Some(wanted) = &wanted {
            sessions
                .retire_stale_run_with_desktop(chat_id, wanted, Some(&want_desktop))
                .await?;
        } else {
            sessions
                .retire_stale_desktop_run(chat_id, &want_desktop)
                .await?;
        }
        // Steer has no attachments field: every client sends the staged
        // paths only as the prompt's refs trailer.
        let attachments = cypher_proto::attachment_refs::paths(prompt);
        match sessions
            .steer_augmented(
                chat_id,
                prompt,
                agent_prompt.clone(),
                attachments.clone(),
                message_id.clone(),
            )
            .await?
        {
            SteerOutcome::Accepted => Ok((SessionCommandStatus::Applied, None)),
            SteerOutcome::NotSteerable => {
                // No live steerable run: the durable command still delivers —
                // run it as the next turn. After an engine restart
                // `last_request` is empty too, so rebuild the run config from
                // the chat's workspace row; dispatch's engine-owned resume
                // then reattaches the prior harness conversation.
                let request = sessions
                    .last_request(chat_id)
                    .or_else(|| self.request_from_chat_row(chat_id, prompt));
                let Some(mut request) = request else {
                    return Ok((
                        SessionCommandStatus::Rejected,
                        Some("no live run and no prior run config".into()),
                    ));
                };
                request.prompt = prompt.to_string();
                // A remembered request predates any model switch.
                if let Some(wanted) = &wanted {
                    wanted.apply_to(&mut request);
                }
                request.resume = None; // dispatch re-derives the harness session
                // This steer's own attachments — never the PREVIOUS turn's
                // a reused config carries.
                request.attachments = attachments;
                let harness = self.route_run(sessions, chat_id, &mut request);
                sessions
                    .dispatch_for_origin(
                        chat_id,
                        harness,
                        request,
                        agent_prompt.clone(),
                        message_id.clone(),
                        remote_origin,
                    )
                    .await?;
                Ok((
                    SessionCommandStatus::Applied,
                    Some("queued as new turn".into()),
                ))
            }
        }
    }

    async fn execute_respond_input(
        &self,
        sessions: &SessionsEngine,
        handle: &Arc<ChatDocHandle>,
        request_id: &str,
        answers: &[UserInputAnswer],
        remote_origin: bool,
    ) -> Result<(SessionCommandStatus, Option<String>), EngineError> {
        let chat_id = &handle.chat_id;
        if sessions.respond_input(chat_id, request_id, answers.to_vec())? {
            return Ok((SessionCommandStatus::Applied, None));
        }
        // No live resolver. Whether the doc still has this question open,
        // and who answers it, is the one rule every reader of questions
        // uses (`questions::open_questions`): a mismatched or
        // already-resolved id is a stale/buggy answer and rejects; a
        // question a live run holds is that run's (a just-consumed resolver
        // racing a second answer must not spawn a duplicate turn); any
        // other open question — on a settled entry, or on a streaming entry
        // no run is writing any more — gets the next-turn fallback.
        let open = sessions
            .open_questions(chat_id)?
            .into_iter()
            .find(|q| q.request_id == request_id);
        let Some(open) = open else {
            return Ok((
                SessionCommandStatus::Rejected,
                Some("no pending input request".into()),
            ));
        };
        if open.holder == Holder::LiveRun {
            return Ok((
                SessionCommandStatus::Rejected,
                Some("the running turn is no longer waiting on this question".into()),
            ));
        }
        let questions = open.questions;
        // A subagent's question mirrored here is the subagent's to answer:
        // this chat's agent never asked it, so it must not get the answer as
        // a turn. Its mirror is gone with the run; close the question.
        if open.mirror {
            if let Err(err) = handle.doc.resolve_input(request_id) {
                tracing::warn!(chat = %chat_id, request = %request_id, error = %err,
                    "orphaned subagent question resolve failed");
            }
            sessions.input_closed(chat_id, request_id);
            return Ok((
                SessionCommandStatus::Rejected,
                Some("the subagent's question is no longer pending".into()),
            ));
        }
        // The run died under the question (engine restart, crash, a quit
        // cut short). The question is still open in the doc and the command is
        // durable, so honor it anyway — stamp the part resolved and
        // deliver the answers as the next (resumed) turn, the same
        // fallback a dead-run steer takes. The question UI stays up
        // until the user answers (user requirement); this is what
        // makes that answer still WORK.
        let request = sessions
            .last_request(chat_id)
            .or_else(|| self.request_from_chat_row(chat_id, ""));
        let Some(mut request) = request else {
            return Ok((
                SessionCommandStatus::Rejected,
                Some("no pending input request and no prior run config".into()),
            ));
        };
        request.prompt = respond_input_prompt(&questions, answers);
        request.resume = None; // dispatch re-derives the harness session
        request.attachments = Vec::new();
        if let Err(err) = handle
            .doc
            .resolve_input_with_answers(request_id, Some(answers))
        {
            tracing::warn!(chat = %chat_id, request = %request_id, error = %err,
                "orphaned input resolve failed");
        }
        sessions.input_closed(chat_id, request_id);
        // Routed like any send: a Claude-subscription chat runs on the Claude
        // runtime (and a legacy one hands off), whatever the remembered
        // request or the row says (docs/design/runtimes.md §15.14).
        let harness = self.route_run(sessions, chat_id, &mut request);
        sessions
            .dispatch_for_origin(chat_id, harness, request, None, None, remote_origin)
            .await?;
        Ok((
            SessionCommandStatus::Applied,
            Some("answered as new turn".into()),
        ))
    }

    /// Create (or reuse) the isolated worktree a Run's
    /// [`cypher_proto::WorktreeSpec`] asks for, returning the resolved cwd
    /// plus the fresh worktree when one was actually created. Reuse guard: a
    /// chat whose row already points inside a linked worktree of the same
    /// repo keeps it — a duplicate Run (client retry after a lost ack, ledger
    /// reset) must not mint a second checkout.
    async fn materialize_worktree(
        &self,
        chat_id: &str,
        spec: &cypher_proto::WorktreeSpec,
    ) -> Result<(String, Option<cypher_proto::Worktree>), EngineError> {
        let repos = self
            .inner
            .repos
            .get()
            .ok_or_else(|| EngineError::Other("repos engine not wired".into()))?;
        // Reuse: the chat already runs inside a linked worktree of this repo.
        if let Some(ws) = self.workspace()
            && let Ok(Some(chat)) = ws.chat(chat_id)
            && let Some(cwd) = chat.cwd.map(|cwd| crate::git::repos::expand_home(&cwd))
            && cwd != spec.repo_path
            && repos
                .workspace_checkout(
                    std::path::Path::new(&spec.repo_path),
                    std::path::Path::new(&cwd),
                )
                .await
                .is_some()
        {
            tracing::info!(
                chat = %chat_id,
                cwd = %cwd,
                "worktree spec: reusing the chat's existing worktree"
            );
            return Ok((cwd, None));
        }
        let worktree = repos
            .ensure_chat_worktree(
                std::path::Path::new(&spec.repo_path),
                &spec.base_ref,
                chat_id,
                spec.name_hint.as_deref(),
            )
            .await?;
        tracing::info!(
            chat = %chat_id,
            path = %worktree.path,
            branch = %worktree.branch,
            "worktree materialized for run"
        );
        Ok((worktree.path.clone(), Some(worktree)))
    }

    /// The chat row's current launch settings (model and permission level),
    /// if the row has a config.
    fn chat_launch_config(&self, chat_id: &str) -> Option<crate::session::engine::LaunchConfig> {
        let workspace = self.workspace()?;
        let mut launch = workspace
            .launch_config(chat_id)
            .as_ref()
            .map(crate::session::engine::LaunchConfig::of_chat)?;
        // A native Claude chat runs what its row names, as routing
        // dispatches it ([`Self::route_run`]): `claude-code`, the CC model.
        if let Some(chat) = workspace.chat(chat_id).ok().flatten()
            && chat.is_claude_native()
        {
            launch.harness = HarnessId::ClaudeCode;
            launch.model = crate::registry::native_claude_model(
                launch.model.as_deref(),
                launch.model.as_deref(),
            );
        }
        // A bot thread runs at the level the engine decides (dispatch does
        // the same), so a parked bot run is not retired over the row's.
        if let Some(chat) = workspace.chat(chat_id).ok().flatten()
            && let Some(level) = crate::bots::profile::run_sandbox(workspace, &chat)
        {
            launch.sandbox = level;
        }
        Some(launch)
    }

    /// A steer-turned-run with no in-process `last_request` (engine restarted
    /// since the last turn): rebuild the run config from the chat's workspace
    /// row — cwd from the row, model/reasoning/options/sandbox from its config
    /// (composer defaults otherwise). `None` without a workspace host or row.
    /// Also the RespondInput dead-run fallback's config source.
    pub(crate) fn request_from_chat_row(
        &self,
        chat_id: &str,
        prompt: &str,
    ) -> Option<cypher_proto::RunRequest> {
        let workspace = self.workspace()?;
        let chat = match workspace.chat(chat_id) {
            Ok(chat) => chat?,
            Err(err) => {
                tracing::warn!(chat = %chat_id, error = %err, "workspace chat read failed");
                return None;
            }
        };
        let config = workspace.launch_config(chat_id);
        // Under "Only paired devices" the folder is the trusted host
        // record's, like the settings: the row's is anyone's to edit.
        let cwd = match self.trusted_launch(chat_id) {
            Some(TrustedLaunch {
                host: Some((_, Some(cwd))),
                ..
            }) => Some(cwd),
            _ => chat.cwd.clone(),
        };
        Some(cypher_proto::RunRequest {
            prompt: prompt.to_string(),
            harness: config.as_ref().map(|c| c.harness),
            model: config.as_ref().and_then(|c| c.model.clone()),
            reasoning: config.as_ref().and_then(|c| c.reasoning),
            model_options: config
                .as_ref()
                .map(|c| c.model_options.clone())
                .unwrap_or_default(),
            // Never an empty cwd: that would spawn the run in the ENGINE's own
            // working directory instead of the chat's. A row with no cwd means
            // project-less, which is the home directory (expanded at dispatch).
            cwd: cwd.unwrap_or_else(|| "~".into()),
            sandbox: config
                .as_ref()
                .map(|c| c.sandbox)
                .unwrap_or(cypher_proto::SandboxLevel::WorkspaceWrite),
            auto_approve: false,
            attachments: Vec::new(),
            pending_attachments: Vec::new(),
            resume: None,
            worktree: None,
        })
    }
}

fn same_message_identity(left: &SessionCommandPayload, right: &SessionCommandPayload) -> bool {
    match (left, right) {
        (
            SessionCommandPayload::Run {
                message_id: left, ..
            },
            SessionCommandPayload::Run {
                message_id: right, ..
            },
        ) => left == right,
        (
            SessionCommandPayload::Steer {
                message_id: Some(left),
                ..
            },
            SessionCommandPayload::Steer {
                message_id: Some(right),
                ..
            },
        ) => left == right,
        _ => false,
    }
}

impl DocHost {
    /// Composer path: append an immutable pending command entry (rule 1). Durable by
    /// construction — the change subscription kicks the drain, so a local host executes
    /// immediately and an offline doc simply holds the entry until it syncs.
    pub fn queue_command(
        &self,
        chat_id: &str,
        payload: SessionCommandPayload,
    ) -> Result<String, EngineError> {
        self.queue_command_by(chat_id, payload, None)
    }

    /// [`Self::queue_command`] for a message one of the engine's own agents
    /// wrote (`author`, see [`SessionCommandEntry::author`]): a plan's brief,
    /// the prompts it starts and steers sessions with, a subagent's task, a
    /// routine's prompt, a peer's question. The permission check never
    /// counts it as the owner's words.
    pub fn queue_agent_command(
        &self,
        chat_id: &str,
        payload: SessionCommandPayload,
        author: &str,
    ) -> Result<String, EngineError> {
        self.queue_command_by(chat_id, payload, Some(author))
    }

    fn queue_command_by(
        &self,
        chat_id: &str,
        payload: SessionCommandPayload,
        author: Option<&str>,
    ) -> Result<String, EngineError> {
        self.check_may_command(chat_id)?;
        let handle = self.open(chat_id)?;
        // The host and settings this command runs with, signed from what
        // this device shows when the chat has no record of them yet.
        self.record_chat_launch(chat_id, true, true, true);
        let id = new_id();
        let now = now_ms();
        let based_on = handle.doc.read_entries()?.last().map(|m| CommandBasedOn {
            turn_id: Some(m.id.clone()),
            frontier: None,
        });
        let is_message = matches!(
            payload,
            SessionCommandPayload::Run { .. } | SessionCommandPayload::Steer { .. }
        );
        let relayed = crate::rpc::is_relayed();
        if relayed {
            lock(&self.inner.relayed_commands).insert(id.clone());
        }
        if let Err(err) = self.append_command(
            &handle,
            &SessionCommandEntry {
                id: id.clone(),
                payload,
                issued_by: self.inner.config.device_id.clone(),
                issued_at: now,
                based_on,
                expires_at: Some(now + COMMAND_DEFAULT_TTL_MS),
                status: SessionCommandStatus::Pending,
                resolution: None,
                // The first attempt IS the original send: the UI uses sent_at as
                // the stable message-send clock across retries.
                sent_at: Some(now),
                dismissed: false,
                author: author.map(str::to_string),
                forwarded_from: None,
            },
            true,
        ) {
            if relayed {
                lock(&self.inner.relayed_commands).remove(&id);
            }
            return Err(err);
        }
        // Sending a message revives an archived chat: the user is acting in it
        // again, so the LWW row flips back to active on every device. Best-
        // effort — the command itself is durable regardless.
        if is_message && let Some(workspace) = self.workspace() {
            match workspace.chat(chat_id) {
                Ok(Some(chat)) if chat.archived => {
                    if let Err(err) = workspace.set_chat_archived(chat_id, false) {
                        tracing::warn!(chat = %chat_id, error = %err, "unarchive on send failed");
                    }
                }
                _ => {}
            }
        }
        // User send / steer / interrupt / respond-input is an explicit state
        // boundary: flush any deferred streaming deltas alongside the command.
        handle.flush_chat2_sync();
        // §7 durable delivery: when another device hosts this chat, nudge its device
        // room so a cold host opens the doc and drains the queue. Fire-and-forget —
        // the command is durable in the doc either way (a host that opens the chat
        // for any other reason still executes it).
        self.nudge_remote_host(chat_id);
        Ok(id)
    }
}

impl DocHost {
    /// Re-issue a failed or expired message command as a fresh durable
    /// attempt. The logical message id remains stable so the executor's
    /// idempotent user-entry write cannot duplicate the transcript, while the
    /// command id is new so the processed ledger does not suppress the retry.
    /// The retry inherits the ORIGINAL `sent_at` (the user's send clock) —
    /// only `issued_at` moves forward.
    pub fn retry_command(&self, chat_id: &str, command_id: &str) -> Result<String, EngineError> {
        self.check_may_command(chat_id)?;
        let handle = self.open(chat_id)?;
        // The host and settings this command runs with, signed from what
        // this device shows when the chat has no record of them yet.
        self.record_chat_launch(chat_id, true, true, true);
        let signed = handle.doc.read_commands_with_auth(&handle.chat_id)?;
        let (old, old_auth) = signed
            .iter()
            .find(|(command, _)| command.id == command_id)
            .cloned()
            .ok_or_else(|| EngineError::Other("command not found".into()))?;
        let commands: Vec<SessionCommandEntry> =
            signed.into_iter().map(|(command, _)| command).collect();
        if !matches!(
            old.status,
            SessionCommandStatus::Rejected | SessionCommandStatus::Expired
        ) {
            return Err(EngineError::Other(
                "only failed or expired commands can be retried".into(),
            ));
        }
        if !matches!(
            &old.payload,
            SessionCommandPayload::Run { .. } | SessionCommandPayload::Steer { .. }
        ) {
            return Err(EngineError::Other(
                "only message commands can be retried".into(),
            ));
        }
        // A queue-first Run's files exist only on the device that sent it:
        // when they never reached this chat, a retry would only wait out
        // another grace window with every later command stuck behind it.
        if let SessionCommandPayload::Run { request, .. } = &old.payload {
            let missing = request.pending_attachments.iter().any(|p| {
                handle.doc.upload_failed(&p.upload_id)
                    || handle
                        .doc
                        .sealed_attachment(&p.upload_id)
                        .ok()
                        .flatten()
                        .is_none()
            });
            if missing {
                return Err(EngineError::Other(
                    "its attachment never finished uploading — attach it and send the message again"
                        .into(),
                ));
            }
        }
        let has_live_attempt = |candidate: &SessionCommandEntry| {
            commands.iter().any(|other| {
                other.id != candidate.id
                    && other.status == SessionCommandStatus::Pending
                    && !self.inner.store.is_processed(&other.id).unwrap_or(false)
                    && same_message_identity(&other.payload, &candidate.payload)
            })
        };
        if has_live_attempt(&old) {
            return Err(EngineError::Other(
                "a retry for this message is already pending".into(),
            ));
        }
        let now = now_ms();
        let retry = SessionCommandEntry {
            id: new_id(),
            payload: old.payload,
            issued_by: self.inner.config.device_id.clone(),
            issued_at: now,
            based_on: handle
                .doc
                .read_entries()?
                .last()
                .map(|message| CommandBasedOn {
                    turn_id: Some(message.id.clone()),
                    frontier: None,
                }),
            expires_at: Some(now + COMMAND_DEFAULT_TTL_MS),
            status: SessionCommandStatus::Pending,
            resolution: None,
            // The user's original send time, not the retry's: the message's
            // place in the transcript/order is set by when it was first sent.
            sent_at: old.sent_at.or(Some(old.issued_at)),
            dismissed: false,
            // An agent's message stays the agent's when it is sent again.
            author: old.author,
            forwarded_from: None,
        };
        let retry_id = retry.id.clone();
        // A command this device didn't sign — another device's, or one
        // planted in the doc — is retried unsigned: Retry must not lend this
        // device's signature to someone else's payload.
        let relayed = crate::rpc::is_relayed();
        if relayed {
            lock(&self.inner.relayed_commands).insert(retry_id.clone());
        }
        if let Err(err) = self.append_command(&handle, &retry, self.may_resign(&old_auth)) {
            if relayed {
                lock(&self.inner.relayed_commands).remove(&retry_id);
            }
            return Err(err);
        }
        handle.flush_chat2_sync();
        self.nudge_remote_host(chat_id);
        Ok(retry_id)
    }

    /// Dismiss a failed or expired message command's "Send failed" row,
    /// together with every earlier failed attempt of the same message (a
    /// retry that failed again leaves the first attempt Rejected too).
    /// Returns the ids dismissed.
    ///
    /// Not an outcome write and not a new command: the ids land in the doc's
    /// `dismissedCommands` map, so the host stays the sole writer of
    /// status/resolution (ledger rule 2), the entries' signed bytes don't
    /// change, nothing is appended for a host to execute, and peers that
    /// predate the map simply ignore it. Same device gate as Retry: a
    /// receive-only device can't act on a chat another device hosts.
    pub fn dismiss_command(
        &self,
        chat_id: &str,
        command_id: &str,
    ) -> Result<Vec<String>, EngineError> {
        self.check_may_command(chat_id)?;
        let handle = self.open(chat_id)?;
        let commands = handle.doc.read_commands()?;
        let target = commands
            .iter()
            .find(|command| command.id == command_id)
            .ok_or_else(|| EngineError::Other("command not found".into()))?;
        let failed = |command: &SessionCommandEntry| {
            matches!(
                command.status,
                SessionCommandStatus::Rejected | SessionCommandStatus::Expired
            )
        };
        if !failed(target) {
            return Err(EngineError::Other(
                "only failed or expired commands can be dismissed".into(),
            ));
        }
        if !matches!(
            &target.payload,
            SessionCommandPayload::Run { .. } | SessionCommandPayload::Steer { .. }
        ) {
            return Err(EngineError::Other(
                "only message commands can be dismissed".into(),
            ));
        }
        // A retry already in flight owns the message now: there is no failed
        // row to dismiss, and hiding its earlier failure would only lose the
        // Retrying state.
        let has_live_attempt = commands.iter().any(|other| {
            other.status == SessionCommandStatus::Pending
                && same_message_identity(&other.payload, &target.payload)
        });
        if has_live_attempt {
            return Err(EngineError::Other(
                "a retry for this message is already pending".into(),
            ));
        }
        let ids: Vec<String> = commands
            .iter()
            .filter(|command| {
                command.id == target.id
                    || (failed(command)
                        && command.issued_at <= target.issued_at
                        && same_message_identity(&command.payload, &target.payload))
            })
            .map(|command| command.id.clone())
            .collect();
        handle.doc.dismiss_commands(&ids, now_ms())?;
        Ok(ids)
    }
}

impl DocHost {
    /// POST `{edge}/device/{host}/nudge {chatId}` when the chat's workspace row names
    /// another device as host. Best-effort: offline/edge-less engines skip silently.
    fn nudge_remote_host(&self, chat_id: &str) {
        let Some(edge) = self.inner.config.edge.clone() else {
            return;
        };
        let Some(workspace) = self.workspace() else {
            return;
        };
        // The trusted host, when records name one: that's who drains it.
        let host_device = match (self.trusted_host(chat_id), workspace.chat(chat_id)) {
            (Some(host), _) => host,
            (None, Ok(Some(chat))) => chat.device_id,
            // Unclaimed chat: whoever drains first claims it — nobody to nudge.
            _ => return,
        };
        if host_device == self.inner.config.device_id {
            return;
        }
        // Only meaningful inside a runtime (RPC handlers, executors); bare sync
        // callers (unit tests) skip rather than panic.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let url = format!(
            "{}/device/{}/nudge",
            edge.url.trim_end_matches('/'),
            host_device
        );
        let chat = chat_id.to_string();
        self.spawn_worker_on(&runtime, async move {
            // Fresh bearer per request — never the boot-time snapshot.
            let Some(bearer) = edge.bearer().await else {
                tracing::warn!(chat = %chat, "nudge skipped: signed out");
                return;
            };
            let send = reqwest::Client::new()
                .post(&url)
                .bearer_auth(&bearer)
                .json(&serde_json::json!({ "chatId": chat }))
                .timeout(std::time::Duration::from_secs(10))
                .send()
                .await;
            match send {
                Ok(res) if res.status().is_success() => {
                    tracing::info!(chat = %chat, device = %host_device, "host nudged");
                }
                Ok(res) => tracing::warn!(chat = %chat, device = %host_device,
                    status = res.status().as_u16(), "nudge rejected"),
                Err(err) => {
                    tracing::warn!(chat = %chat, error = %err, "nudge failed (best-effort)")
                }
            }
        });
    }
}

impl DocHost {
    /// Wake this chat's drain when `entry`'s attachment grace window ends, so
    /// a Run whose uploads never sealed resolves Expired on time and the
    /// commands queued behind it run. Without it the Run waited for the
    /// chat's next doc change, which a quiet chat (or one whose owner has
    /// stopped sending because it looks stuck) may never get. One timer per
    /// command; the doc is reopened if it was evicted meanwhile.
    fn wake_at_attachment_deadline(
        &self,
        handle: &Arc<ChatDocHandle>,
        entry: &SessionCommandEntry,
    ) {
        let Some(deadline) = cypher_doc::attachment_wait_deadline(entry) else {
            return;
        };
        if !lock(&self.inner.attachment_wakes).insert(entry.id.clone()) {
            return;
        }
        // A beat past the deadline: evaluation expires at `now >= deadline`.
        let wait_ms = (deadline - now_ms()).max(0) as u64 + 50;
        let host = self.clone();
        let weak = Arc::downgrade(handle);
        let chat_id = handle.chat_id.clone();
        let command_id = entry.id.clone();
        self.spawn_worker(async move {
            tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
            lock(&host.inner.attachment_wakes).remove(&command_id);
            match weak.upgrade() {
                Some(handle) => host.drain_commands(&handle).await,
                // Evicted: opening it again runs the chat task's first drain.
                None => {
                    if let Err(err) = host.open(&chat_id) {
                        tracing::warn!(chat = %chat_id, error = %err, "attachment wake: open failed");
                    }
                }
            }
        });
    }

    /// The sender's side of a failed upload: record in the chat doc that
    /// `upload_ids` will never arrive, so the host rejects the Run waiting
    /// on them at once instead of holding the chat's queue for the whole
    /// grace window. With `dismiss_message`, the message's attempts are
    /// dismissed too: the composer that sent it has taken the draft back,
    /// so no "Send failed" row should repeat it. Written from whichever
    /// device sent the message; the host picks it up from the synced doc.
    pub fn fail_uploads(
        &self,
        chat_id: &str,
        upload_ids: &[String],
        dismiss_message: Option<&str>,
    ) -> Result<(), EngineError> {
        self.check_may_command(chat_id)?;
        let handle = self.open(chat_id)?;
        if let Some(message_id) = dismiss_message {
            let ids: Vec<String> = handle
                .doc
                .read_commands()?
                .into_iter()
                .filter(|command| match &command.payload {
                    SessionCommandPayload::Run {
                        message_id: id,
                        request,
                        ..
                    } => {
                        id == message_id
                            && request
                                .pending_attachments
                                .iter()
                                .any(|p| upload_ids.contains(&p.upload_id))
                    }
                    _ => false,
                })
                .map(|command| command.id)
                .collect();
            handle.doc.dismiss_commands(&ids, now_ms())?;
        }
        handle.doc.fail_uploads(upload_ids, now_ms())?;
        self.nudge_remote_host(chat_id);
        Ok(())
    }

    /// Test seam: one drain pass over `chat_id`'s commands, returning when it
    /// is done. Called after a command is queued, it is the barrier a test
    /// waits on before asserting the drain left that command alone (a pass
    /// that began after the queue looked at it), not a span of time.
    #[doc(hidden)]
    pub async fn drain_now(&self, chat_id: &str) -> Result<(), EngineError> {
        let handle = self.open(chat_id)?;
        self.drain_commands(&handle).await;
        Ok(())
    }

    /// Drain pending commands (host-only): evaluate → mark processed BEFORE execute →
    /// execute → write the outcome as the sole outcome writer.
    pub async fn drain_commands(&self, handle: &Arc<ChatDocHandle>) {
        let Some(sessions) = self.sessions() else {
            return; // executor not wired yet (or retired); the set_sessions kick re-drains
        };
        // Temporary Side Chat docs carry no durable command ledger — the
        // side-chat manager dispatches sends directly (no SQLite processed-
        // ledger writes, no claim-on-first-command workspace row).
        if handle.is_ephemeral() {
            return;
        }
        if !self.is_host_of(handle) {
            return;
        }
        // A migration is moving the chat away: whatever queues meanwhile
        // runs on whichever device hosts it once the move settles.
        if self.commands_held(&handle.chat_id) {
            return;
        }
        // Entries this pass decided to leave alone (processed dedupe hits).
        let mut skipped: HashSet<String> = HashSet::new();
        loop {
            let signed = match handle.doc.read_commands_with_auth(&handle.chat_id) {
                Ok(signed) => signed,
                Err(err) => {
                    tracing::warn!(chat = %handle.chat_id, error = %err, "command read failed");
                    return;
                }
            };
            let commands: Vec<SessionCommandEntry> =
                signed.iter().map(|(entry, _)| entry.clone()).collect();
            let is_processed = |id: &str| self.inner.store.is_processed(id).unwrap_or(false);

            // Dead-command recovery: a previous process may have committed
            // the processed-ledger claim and died before writing the outcome.
            // Without this sweep every future drain sees the entry as already
            // processed and leaves it Pending forever. The in-memory
            // `executing` set excludes commands currently running in this
            // process.
            //
            // `commands` is a snapshot, and a concurrent drain may resolve a
            // command and leave `executing` after it was taken. So once a
            // candidate is out of `executing`, re-read its status: the
            // executor writes the outcome before it leaves the set, so a
            // command it finished reads resolved here, and a stale Pending
            // never overwrites Applied.
            let dead: Vec<String> = commands
                .iter()
                .filter(|command| {
                    command.status == SessionCommandStatus::Pending
                        && !skipped.contains(&command.id)
                        && is_processed(&command.id)
                        && !lock(&self.inner.executing).contains(&command.id)
                })
                .map(|command| command.id.clone())
                .collect();
            let still_pending: HashSet<String> = if dead.is_empty() {
                HashSet::new()
            } else {
                handle
                    .doc
                    .read_commands()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|command| command.status == SessionCommandStatus::Pending)
                    .map(|command| command.id)
                    .collect()
            };
            for command_id in dead {
                if !still_pending.contains(&command_id) {
                    skipped.insert(command_id);
                    continue;
                }
                tracing::warn!(
                    chat = %handle.chat_id,
                    command = %command_id,
                    "command consumed but never resolved; marking interrupted"
                );
                self.resolve_command(
                    handle,
                    &command_id,
                    SessionCommandStatus::Rejected,
                    Some("interrupted before completion — retry to send again"),
                );
                skipped.insert(command_id);
            }

            // The entry and its signature come from the same list item.
            let Some((entry, auth)) = signed
                .iter()
                .find(|(c, _)| {
                    c.status == SessionCommandStatus::Pending
                        && !skipped.contains(&c.id)
                        && !is_processed(&c.id)
                })
                .cloned()
            else {
                return;
            };
            // An encrypted chat on a host that lost its key (signed out,
            // keys deleted): nothing it would write could be sealed, so it
            // runs nothing and says why (docs/design/e2e-chats.md §10.2).
            if self.chat_encrypted(&handle.chat_id)
                && !self.e2e().is_some_and(|e2e| e2e.keyring.holds_key())
            {
                tracing::warn!(chat = %handle.chat_id, command = %entry.id,
                    "e2e: encrypted chat on a host without the key; refusing the command");
                self.resolve_command(
                    handle,
                    &entry.id,
                    SessionCommandStatus::Rejected,
                    Some(E2E_NO_KEY_OUTCOME),
                );
                skipped.insert(entry.id.clone());
                continue;
            }
            let messages = handle.doc.read_entries().unwrap_or_default();
            let current_turn_id = messages.last().map(|m| m.id.clone());
            let turn_is_past = |turn_id: &str| messages.iter().any(|m| m.id == turn_id);
            let sealed_path = |upload_id: &str| {
                handle
                    .doc
                    .sealed_attachment(upload_id)
                    .ok()
                    .flatten()
                    .map(|(path, _)| path)
            };
            let disposition = evaluate_command(
                &entry,
                &EvaluationContext {
                    is_processed: &is_processed,
                    now_ms: now_ms(),
                    entries: &commands,
                    current_turn_id: current_turn_id.as_deref(),
                    turn_is_past: &turn_is_past,
                    sealed_attachment_path: &sealed_path,
                    failed_upload: &|upload_id| handle.doc.upload_failed(upload_id),
                },
            );
            // Attachments still uploading: hold WITHOUT marking processed so
            // the seal commit (which re-triggers this drain) releases the
            // Run; an expired grace window instead resolves Expired. The
            // `return` (not `continue`) also keeps later commands behind this
            // one — a newer Run must not jump a Run waiting on its uploads.
            if matches!(disposition, CommandDisposition::WaitForAttachments) {
                tracing::debug!(
                    chat = %handle.chat_id,
                    command = %entry.id,
                    "run waiting for attachment seal"
                );
                // Nothing else may touch the doc before the grace window
                // ends, and the Run (with every command behind it) would
                // then wait for whatever change comes next — possibly
                // never. Wake the drain when it ends.
                self.wake_at_attachment_deadline(handle, &entry);
                return;
            }
            // In-flight claim: a concurrent drain must not classify this
            // command as crashed while this task is between mark and resolve.
            if !lock(&self.inner.executing).insert(entry.id.clone()) {
                skipped.insert(entry.id.clone());
                continue;
            }
            // Mark BEFORE executing: a crash mid-execution must never double-run a
            // command whose side effect may already have happened.
            match self.inner.store.mark_processed(&entry.id) {
                Ok(true) => {}
                Ok(false) => {
                    lock(&self.inner.executing).remove(&entry.id);
                    skipped.insert(entry.id.clone());
                    continue;
                }
                Err(err) => {
                    lock(&self.inner.executing).remove(&entry.id);
                    tracing::error!(chat = %handle.chat_id, error = %err, "processed-ledger write failed; halting drain");
                    return;
                }
            }
            match disposition {
                CommandDisposition::Skip => {
                    skipped.insert(entry.id.clone());
                }
                CommandDisposition::Expired => {
                    self.resolve_command(handle, &entry.id, SessionCommandStatus::Expired, None);
                }
                CommandDisposition::Superseded => {
                    self.resolve_command(handle, &entry.id, SessionCommandStatus::Superseded, None);
                }
                CommandDisposition::AttachmentsFailed => {
                    tracing::info!(
                        chat = %handle.chat_id,
                        command = %entry.id,
                        "run rejected: its sender reported an attachment upload failed"
                    );
                    self.resolve_command(
                        handle,
                        &entry.id,
                        SessionCommandStatus::Rejected,
                        Some(cypher_doc::ATTACHMENT_UPLOAD_FAILED),
                    );
                }
                // Returned above (before the processed-ledger mark) — the
                // seal commit re-triggers this drain.
                CommandDisposition::WaitForAttachments => {
                    lock(&self.inner.executing).remove(&entry.id);
                    skipped.insert(entry.id.clone());
                }
                CommandDisposition::Execute => {
                    self.record_hosting(&handle.chat_id);
                    let checked = match self.command_trust() {
                        Some(trust) => trust.check(&entry.issued_by, &auth).await,
                        None => Ok(()),
                    };
                    let (status, resolution) = match checked {
                        Err(why) => {
                            tracing::warn!(
                                chat = %handle.chat_id,
                                command = %entry.id,
                                device = %entry.issued_by,
                                reason = %why,
                                "rejecting a command device trust refused"
                            );
                            (SessionCommandStatus::Rejected, Some(why))
                        }
                        Ok(()) => match self.execute(&sessions, handle, &entry).await {
                            Ok(outcome) => outcome,
                            Err(err) => (SessionCommandStatus::Rejected, Some(err.to_string())),
                        },
                    };
                    self.resolve_command(handle, &entry.id, status, resolution.as_deref());
                }
            }
            lock(&self.inner.executing).remove(&entry.id);
        }
    }
}

/// The resolution of a Stop that found no run: what settling its lost run
/// changed. Pure.
fn no_run_stop_resolution(settled: crate::session::engine::DeadRunSettled) -> String {
    if settled.stamped == 0 && settled.closed == 0 {
        return "no live run".into();
    }
    format!(
        "no live run; settled {} streaming entr{}, closed {} question{}",
        settled.stamped,
        if settled.stamped == 1 { "y" } else { "ies" },
        settled.closed,
        if settled.closed == 1 { "" } else { "s" },
    )
}

/// Log a question/stop command's outcome: applied at INFO, rejected or
/// failed at WARN with the reason.
fn log_outcome(
    kind: &str,
    chat_id: &str,
    command_id: &str,
    request_id: Option<&str>,
    outcome: &Result<(SessionCommandStatus, Option<String>), EngineError>,
) {
    let request = request_id.unwrap_or("-");
    match outcome {
        Ok((SessionCommandStatus::Rejected, reason)) => tracing::warn!(
            chat = %chat_id, command = %command_id, request = %request, kind,
            reason = reason.as_deref().unwrap_or("-"), "command rejected"
        ),
        Ok((status, resolution)) => tracing::info!(
            chat = %chat_id, command = %command_id, request = %request, kind,
            status = ?status, resolution = resolution.as_deref().unwrap_or("-"), "command applied"
        ),
        Err(err) => tracing::warn!(
            chat = %chat_id, command = %command_id, request = %request, kind,
            error = %err, "command failed"
        ),
    }
}
