//! Crash and staleness recovery: boot-time journal recovery, orphaned
//! subagent terminalization, and retiring a run that no longer matches its
//! chat's settings.

use super::*;

impl SessionsEngine {
    /// Owner-death terminalization: the harness run for `chat_id` has truly
    /// ended — any subagent run still projected `Running` flips to `Error`
    /// (the owner that would have published its terminal state is gone). The
    /// session row/watch/workspace mirror updates; `status`/`started_at` stay
    /// untouched. Called ONLY when the real harness owner ends (drive_run's
    /// final exit, startup/early-fatal returns) — never on a parked Done,
    /// where a legal background subagent stays Running on the open stream.
    pub fn fail_orphaned_subagents(&self, chat_id: &str, reason: &str) {
        self.inner.fail_orphaned_subagents(chat_id, reason);
    }
}

impl SessionsEngine {
    /// Boot recovery: sweep THIS device's durable session rows and terminalize
    /// any subagent run still projected `Running` (the previous engine died
    /// with them in flight — they can never settle on their own). Remote
    /// device rows are untouched: their owners may still be live. Pure
    /// projection fix — `status`/`started_at` never change. Called right after
    /// [`Self::recover_stale`] at engine assembly.
    ///
    /// A row of an encrypted chat whose sealed fields this device can't open
    /// yet (the key ring is attached after boot recovery, or the key comes
    /// late) is not rewritten from its stand-ins, which would replace every
    /// run's task with the empty stand-in: it waits for
    /// [`Self::recover_orphaned_subagents_held`].
    pub fn recover_orphaned_subagents(&self) -> Result<usize, EngineError> {
        let Some(ws) = self.inner.workspace() else {
            return Ok(0);
        };
        let rows = ws.read_sessions()?;
        let fixed = self.fail_orphaned_rows(&ws, rows, |_| true);
        if fixed > 0 {
            tracing::info!(fixed, "orphaned subagent runs terminalized on boot");
        }
        Ok(fixed)
    }

    /// The rows [`Self::recover_orphaned_subagents`] left for want of a
    /// key, where one opens now. A row this engine has written since (a
    /// status change, a new run) carries its own subagent list and is
    /// dropped from the wait. Returns the runs settled.
    pub fn recover_orphaned_subagents_held(&self) -> usize {
        let waiting: HashSet<String> = lock(&self.inner.orphans_unread).clone();
        if waiting.is_empty() {
            return 0;
        }
        let Some(ws) = self.inner.workspace() else {
            return 0;
        };
        let Ok(rows) = ws.read_sessions() else {
            return 0;
        };
        let fixed = self.fail_orphaned_rows(&ws, rows, |chat_id| {
            if !waiting.contains(chat_id) {
                return false;
            }
            let rewritten =
                self.has_run(chat_id) || lock(&self.inner.statuses).contains_key(chat_id);
            if rewritten {
                lock(&self.inner.orphans_unread).remove(chat_id);
            }
            !rewritten
        });
        if fixed > 0 {
            tracing::info!(
                fixed,
                "orphaned subagent runs terminalized once their key opened"
            );
        }
        fixed
    }

    /// Settle the running subagents of this device's `rows` that `wanted`
    /// picks; a row with a sealed field that doesn't open is remembered
    /// instead. Returns the runs settled.
    fn fail_orphaned_rows(
        &self,
        ws: &crate::host::workspace_host::WorkspaceHost,
        rows: Vec<Session>,
        wanted: impl Fn(&str) -> bool,
    ) -> usize {
        const REASON: &str = "Subagent owner ended before engine restart";
        let mut fixed = 0usize;
        for mut row in rows {
            if row.device_id != self.inner.device_id || !wanted(&row.chat_id) {
                continue; // another device's row: its owner may still be live
            }
            let unopened = ws.sealed_unopened("sessions", &row.chat_id);
            // Any sealed field read as its stand-in would be written back
            // as one (a progress line cleared, a question's text lost).
            if !unopened.is_empty() {
                lock(&self.inner.orphans_unread).insert(row.chat_id.clone());
                continue;
            }
            lock(&self.inner.orphans_unread).remove(&row.chat_id);
            let failed = fail_running_subagents(&mut row.subagents, now_ms(), REASON);
            if failed > 0 {
                ws.record_session(&row);
                fixed += failed;
            }
        }
        fixed
    }
}

impl SessionsEngine {
    /// Keep a chat's live run from serving a turn that wants different model
    /// settings than its harness process was launched with (a mid-session
    /// model/reasoning/harness or permission-level switch). A PARKED run ends cleanly — the idle
    /// reaper's path, no aborted stamp — so the caller's turn spawns fresh
    /// (engine-owned resume keeps the conversation). A BUSY run keeps its
    /// current turn (anything routed into it now still lands there); its
    /// launch config is unchanged, so the first send after it parks ends it.
    /// Either way the retained run config takes the new settings, so an
    /// orphaned-steer re-dispatch or steer fallback uses them too.
    pub async fn retire_stale_run(
        &self,
        chat_id: &str,
        wanted: &LaunchConfig,
    ) -> Result<(), EngineError> {
        self.retire_stale_run_with_desktop(chat_id, wanted, None)
            .await
    }

    /// Retire a parked run when its launch settings OR Computer Use desktop
    /// config (`want_desktop`: eligibility, direct vs delegated mode, or dedicated
    /// sub-runner harness/model/reasoning) no longer match the incoming turn.
    pub(crate) async fn retire_stale_run_with_desktop(
        &self,
        chat_id: &str,
        wanted: &LaunchConfig,
        want_desktop: Option<&DesktopRunConfig>,
    ) -> Result<(), EngineError> {
        let (target, desktop_changed_from) = {
            let runs = lock(&self.inner.runs);
            match runs.get(chat_id) {
                Some(h) => {
                    let desktop_changed =
                        want_desktop.is_some_and(|desired| h.desktop_config != *desired);
                    let prev_mode = desktop_changed.then_some(h.desktop_config.mode);
                    let target = (h.launch != *wanted || desktop_changed).then(|| {
                        (
                            h.run_id.clone(),
                            h.interrupt_token.clone(),
                            h.launch.clone(),
                        )
                    });
                    (target, prev_mode)
                }
                None => (None, None),
            }
        };
        if let Some(prev_mode) = desktop_changed_from {
            self.inner.ensure_last_desktop_mode(chat_id, prev_mode);
            self.inner.notify_desktop_config_changed(chat_id);
        }
        let Some((run_id, token, launched)) = target else {
            return Ok(());
        };
        if let Some(request) = lock(&self.inner.last_requests).get_mut(chat_id) {
            wanted.apply_to(request);
        }
        let parked = self
            .session_status(chat_id)
            .is_some_and(|session| session.status == SessionStatus::Idle);
        if !parked {
            return Ok(());
        }
        tracing::info!(
            chat = %chat_id,
            from = ?launched.model,
            to = ?wanted.model,
            from_level = ?launched.sandbox,
            to_level = ?wanted.sandbox,
            want_desktop = ?want_desktop,
            "launch settings changed; ending parked session so the next turn respawns"
        );
        // Harness token only: flipping the engine cancel watch would stamp
        // the parked turn aborted. Mark evicting under `runs` so concurrent
        // steers cannot race the retiring process.
        {
            let mut runs = lock(&self.inner.runs);
            if let Some(h) = runs.get_mut(chat_id).filter(|h| h.run_id == run_id) {
                h.evicting = true;
                h.parked_since = None;
            }
        }
        token.cancel();
        for _ in 0..500 {
            if !self.is_live(chat_id, &run_id) {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        tracing::warn!(chat = %chat_id, "parked session ignored clean end; interrupting");
        self.interrupt(chat_id).await.map(drop)
    }

    /// Retire a parked run when ONLY its Computer Use desktop config changed
    /// (e.g. a remote steer arriving for a locally parked desktop-enabled session,
    /// or `SetChatConfig` toggling/reconfiguring `computer_use`).
    pub(crate) async fn retire_stale_desktop_run(
        &self,
        chat_id: &str,
        want_desktop: &DesktopRunConfig,
    ) -> Result<(), EngineError> {
        let launch = lock(&self.inner.runs)
            .get(chat_id)
            .filter(|h| h.desktop_config != *want_desktop)
            .map(|h| h.launch.clone());
        if let Some(launch) = launch {
            self.retire_stale_run_with_desktop(chat_id, &launch, Some(want_desktop))
                .await?;
        }
        Ok(())
    }

    /// Retire every parked run whose resolved Computer Use desktop config
    /// changed (e.g. after `SetComputerUseSettings` toggles global Computer Use
    /// or changes the host-default execution model).
    pub(crate) async fn retire_all_stale_desktop_runs(&self) {
        let parked: Vec<(String, bool)> = {
            let runs = lock(&self.inner.runs);
            runs.iter()
                .filter(|(_, h)| h.parked_since.is_some() && !h.evicting)
                .map(|(chat_id, h)| (chat_id.clone(), h.remote_origin))
                .collect()
        };
        for (chat_id, remote_origin) in parked {
            let want = self.desktop_run_config(&chat_id, remote_origin);
            if let Err(err) = self.retire_stale_desktop_run(&chat_id, &want).await {
                tracing::debug!(
                    chat = %chat_id,
                    error = %err,
                    "retiring parked run after SetComputerUseSettings failed"
                );
            }
        }
    }
}

impl SessionsEngine {
    /// Boot recovery: for every journal whose last event is not `Done` (a run died
    /// mid-stream), stamp this device's abandoned `streaming` doc entries `aborted`
    /// with a VISIBLE "Run interrupted by engine restart" error part, close the
    /// journal with a synthetic `Done{interrupted}` — and then PICK THE RUN BACK
    /// UP: a fresh crashed turn with revival budget left is re-dispatched against
    /// the remembered harness session (zeron: "not just eulogized";
    /// `MAX_AUTO_RESUME` = 3 consecutive revivals, fresh = crashed < 12h ago).
    pub fn recover_stale(&self) -> Result<usize, EngineError> {
        const MAX_AUTO_RESUME: u32 = 3;
        const RESUME_FRESH_MS: i64 = 12 * 60 * 60 * 1000;

        let stale = self.inner.journal.stale_sessions()?;
        let mut recovered = 0usize;
        let mut reopened = HashSet::new();
        for chat_id in stale {
            if lock(&self.inner.runs).contains_key(&chat_id) {
                continue; // a live run owns this journal
            }
            let handle = self.doc_handle(&chat_id)?;
            // Harness continuity first: the crashed run's session id may only
            // exist in the journal (the debounced workspace-row write may
            // never have landed) — remember it so the revived run resumes the
            // same harness conversation.
            if let Some((session_id, cwd)) = self.inner.journal_harness_session(&chat_id) {
                self.inner
                    .remember_harness_session(&chat_id, &session_id, &cwd);
            }
            // The revival prompt: the last user message (idempotent re-dispatch
            // under the SAME id — `write_user_message` dedupes by id, so the
            // transcript never shows a duplicate).
            let prompt = handle.doc().read_entries().ok().and_then(|entries| {
                entries
                    .iter()
                    .rev()
                    .find(|e| e.role == MessageRole::User)
                    .and_then(|e| {
                        e.parts.iter().find_map(|p| match p {
                            MessagePart::Text { text, .. } => Some((e.id.clone(), text.clone())),
                            _ => None,
                        })
                    })
            });
            let attempts = self.inner.journal.resume_attempts(&chat_id);
            let fresh = handle
                .doc()
                .read_entries()
                .ok()
                .and_then(|entries| {
                    entries
                        .iter()
                        .rev()
                        .find(|e| e.status == Some(MessageStatus::Streaming))
                        .map(|e| now_ms() - e.created_at < RESUME_FRESH_MS)
                })
                .unwrap_or(false);
            let will_resume = fresh && prompt.is_some() && attempts < MAX_AUTO_RESUME;

            let note = if will_resume {
                "Run interrupted by engine restart — resuming"
            } else {
                "Run interrupted by engine restart"
            };
            let done = AgentEvent::Done {
                status: DoneStatus::Interrupted,
                result: None,
                error: Some(note.into()),
                session_id: None,
            };
            self.inner.publish(&chat_id, &done);
            // Its questions outlive the run (answerable through the dead-run
            // fallback) unless the run is picked back up, which asks again.
            let questions = if will_resume {
                DeadQuestions::Close
            } else {
                DeadQuestions::Keep
            };
            let stamped = self.settle_dead_run(&chat_id, note, questions)?.stamped;
            self.set_status(&chat_id, SessionStatus::Idle, false);
            reopened.insert(chat_id.clone());
            tracing::info!(chat = %chat_id, stamped, will_resume, attempts, "recovered stale session journal");
            recovered += 1;

            if !will_resume {
                continue;
            }
            let attempt = self.inner.journal.note_resume_attempt(&chat_id);
            let (user_id, prompt_text) = prompt.expect("gated by will_resume");
            let sessions = self.clone();
            tokio::spawn(async move {
                let Some(host) = sessions.inner.doc_host() else {
                    return;
                };
                let request = sessions
                    .last_request(&chat_id)
                    .or_else(|| host.request_from_chat_row(&chat_id, &prompt_text))
                    // Last resort: the journal's own cwd (zeron's draft config)
                    // — a crash can predate the debounced workspace-row write.
                    .or_else(|| {
                        let (_, cwd) = sessions.inner.journal_harness_session(&chat_id)?;
                        Some(RunRequest {
                            prompt: String::new(),
                            harness: None,
                            model: None,
                            reasoning: None,
                            model_options: Default::default(),
                            cwd,
                            sandbox: cypher_proto::SandboxLevel::WorkspaceWrite,
                            auto_approve: false,
                            attachments: Vec::new(),
                            pending_attachments: Vec::new(),
                            resume: None,
                            worktree: None,
                        })
                    });
                let Some(mut request) = request else {
                    tracing::warn!(chat = %chat_id, "auto-resume skipped: no run config");
                    return;
                };
                request.prompt = prompt_text;
                request.resume = None; // dispatch re-injects the remembered session
                request.attachments = Vec::new();
                // Routed like any send (a Claude-subscription chat runs on
                // the Claude runtime, §15.14).
                let harness_id = host.route_run(&sessions, &chat_id, &mut request);
                match sessions
                    .dispatch(&chat_id, harness_id, request, Some(user_id))
                    .await
                {
                    Ok(_) => {
                        tracing::info!(chat = %chat_id, attempt, "auto-resumed crashed run")
                    }
                    Err(err) => {
                        tracing::warn!(chat = %chat_id, error = %err, "auto-resume dispatch failed")
                    }
                }
            });
        }
        if let Err(err) = self.recover_open_questions(&reopened) {
            tracing::error!(error = %err, "open-question recovery failed");
        }
        Ok(recovered)
    }

    /// Boot recovery for rows the journal sweep did not reach
    /// (docs/design/plan-asks.md, e1/e2). The previous engine's runs and open
    /// questions were memory, so every row of this device that still says a
    /// run was going (`Working`, awaiting input, or `asking`) and has no run
    /// now lost its run, whatever its journal says: a journal can already
    /// end on the run's `Done` while the doc never stored the settle (the
    /// debounced snapshot, or a quit cut short before the shutdown flush).
    /// Each is settled like a crash ([`Self::settle_dead_run`]): its
    /// streaming entries stamped aborted, its own questions kept open and
    /// answerable, a forwarded mirror whose subagent died with the engine
    /// resolved, and the root's awaiting-input hold ended. `skip`: chats
    /// [`Self::recover_stale`] already did. Returns the rows rewritten.
    pub fn recover_open_questions(&self, skip: &HashSet<String>) -> Result<usize, EngineError> {
        const NOTE: &str = "Run interrupted by engine restart";
        let Some(ws) = self.inner.workspace() else {
            return Ok(0);
        };
        let mut fixed = 0usize;
        for row in ws.read_sessions()? {
            let claimed_a_run = matches!(
                row.status,
                SessionStatus::Working | SessionStatus::AwaitingInput
            ) || row.asking.is_some();
            if row.device_id != self.inner.device_id
                || skip.contains(&row.chat_id)
                || !claimed_a_run
                || self.has_run(&row.chat_id)
            {
                continue;
            }
            let settled = self.settle_dead_run(&row.chat_id, NOTE, DeadQuestions::Keep)?;
            let status = match row.status {
                SessionStatus::Errored => SessionStatus::Errored,
                _ => SessionStatus::Idle,
            };
            self.set_status(&row.chat_id, status, false);
            tracing::info!(chat = %row.chat_id, stamped = settled.stamped,
                kept = settled.kept, closed = settled.closed, "lost run recovered on boot");
            fixed += 1;
        }
        if fixed > 0 {
            tracing::info!(fixed, "lost runs recovered on boot");
        }
        Ok(fixed)
    }

    /// Stop a chat (the `Interrupt` command): interrupt its live run, or —
    /// with no run — settle what a lost run left behind: its streaming
    /// entries are stamped aborted, every question no live run holds is
    /// closed (resolved in the doc, gone from the row's `asking`), and the
    /// row goes Idle. Stop is never a silent no-op.
    pub async fn stop(&self, chat_id: &str) -> Result<Stopped, EngineError> {
        const NOTE: &str = "Stopped after its run had already ended";
        if self.interrupt(chat_id).await? {
            return Ok(Stopped::Run);
        }
        let settled = self.settle_dead_run(chat_id, NOTE, DeadQuestions::Close)?;
        let active = self.session_status(chat_id).is_some_and(|s| {
            matches!(
                s.status,
                SessionStatus::Working | SessionStatus::AwaitingInput
            )
        });
        if active {
            self.set_status(chat_id, SessionStatus::Idle, false);
        } else {
            self.inner.sync_asking(chat_id);
        }
        Ok(Stopped::NoRun(settled))
    }

    /// The chat's open questions as [`questions::open_questions`] reads them
    /// from its doc now, against what is live: its run and the live forwards
    /// of subagent questions mirrored into it.
    pub(crate) fn open_questions(
        &self,
        chat_id: &str,
    ) -> Result<Vec<questions::OpenQuestion>, EngineError> {
        let handle = self.doc_handle(chat_id)?;
        let entries = handle.doc().read_entries()?;
        let live_mirrors = self.live_mirrors(chat_id);
        Ok(questions::open_questions(
            &entries,
            questions::Liveness {
                run_live: self.has_run(chat_id),
                live_mirrors: &live_mirrors,
            },
        ))
    }

    fn live_mirrors(&self, chat_id: &str) -> HashSet<String> {
        lock(&self.inner.forwarded)
            .iter()
            .filter(|(_, from)| from.root == chat_id)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Settle `chat_id` after its run was lost (no live owner will ever
    /// settle it): stamp this device's streaming entries aborted with
    /// `note`, then rebuild its open questions from the doc
    /// ([`Self::open_questions`]). A question a live run still holds (a
    /// subagent's live forward) stays as it is. Every other one is resolved
    /// in the doc when `questions` says close, when it is a mirror (its
    /// subagent died with the run), or when the chat is a child chat (its
    /// subagent run, the parent's tool call, died with it); otherwise it
    /// stays open, answered as the next turn. The row picks the result up
    /// on its next write. A no-op while the chat has a run.
    pub(crate) fn settle_dead_run(
        &self,
        chat_id: &str,
        note: &str,
        questions: DeadQuestions,
    ) -> Result<DeadRunSettled, EngineError> {
        let mut settled = DeadRunSettled::default();
        if self.has_run(chat_id) {
            return Ok(settled);
        }
        let handle = self.doc_handle(chat_id)?;
        settled.stamped = handle.mark_abandoned_streams(note)?.len();
        let child = self
            .inner
            .workspace()
            .and_then(|ws| ws.chat(chat_id).ok().flatten())
            .is_some_and(|chat| chat.is_child());
        let live_mirrors = self.live_mirrors(chat_id);
        let mut own = Vec::new();
        for open in self.open_questions(chat_id)? {
            if open.holder == questions::Holder::LiveRun {
                continue;
            }
            if open.mirror || child || questions == DeadQuestions::Close {
                if let Err(err) = handle.doc().resolve_input(&open.request_id) {
                    tracing::warn!(chat = %chat_id, request = %open.request_id, error = %err,
                        "dead question resolve failed");
                }
                settled.closed += 1;
                continue;
            }
            own.push(cypher_proto::SessionAsk {
                request_id: open.request_id,
                asked_at: open.asked_at,
                permission: super::ask_permission(&open.questions),
                tone: super::ask_tone(&open.questions),
                asked_by: None,
                from_chat_id: None,
                goal: None,
            });
        }
        settled.kept = own.len();
        {
            let mut open = lock(&self.inner.open_asks);
            let mut asks = own;
            asks.extend(
                open.remove(chat_id)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|a| live_mirrors.contains(&a.request_id)),
            );
            if !asks.is_empty() {
                open.insert(chat_id.to_string(), asks);
            }
        }
        if live_mirrors.is_empty() {
            lock(&self.inner.held_statuses).remove(chat_id);
        }
        Ok(settled)
    }
}

/// What [`SessionsEngine::settle_dead_run`] does with the questions no live
/// run holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeadQuestions {
    /// They stay open: the answer runs as the next turn.
    Keep,
    /// They are closed: the user stopped the chat, or the turn is
    /// dispatched again and asks anew.
    Close,
}

/// What settling a lost run changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeadRunSettled {
    /// Streaming entries stamped aborted.
    pub stamped: usize,
    /// Questions resolved in the doc.
    pub closed: usize,
    /// Questions left open (answerable as the next turn).
    pub kept: usize,
}

/// What [`SessionsEngine::stop`] stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// The live run was interrupted (it settles itself).
    Run,
    /// There was no run; what its loss left behind was settled.
    NoRun(DeadRunSettled),
}

impl Inner {
    /// Owner-death sweep for one chat's live projection: flip every `Running`
    /// subagent to `Error` with a bounded reason (the harness owner that would
    /// have published its terminal state is gone). Only the projection
    /// changes — session `status`/`started_at` are never touched. Updates the
    /// in-memory row + watch + workspace mirror. No-op when nothing is running.
    pub(super) fn fail_orphaned_subagents(&self, chat_id: &str, reason: &str) {
        let now = now_ms();
        // Statuses guard released before publish (publish re-locks it).
        let session = {
            let mut statuses = lock(&self.statuses);
            let Some(entry) = statuses.get_mut(chat_id) else {
                return;
            };
            if fail_running_subagents(&mut entry.subagents, now, reason) == 0 {
                return;
            }
            entry.updated_at = Utc::now();
            entry.clone()
        };
        self.publish_session(chat_id, &session);
    }
}

/// Pure owner-death terminalization of one run list: only `Running` runs flip
/// to `Error` with `updated_at`/`ended_at` stamped now and `progress` set to a
/// length-controlled reason; settled runs (Done/Error) are untouched. Returns
/// how many runs were failed. Never a status/started_at change at the session
/// level — that lives with the caller.
fn fail_running_subagents(runs: &mut [SubagentRun], now_ms: i64, reason: &str) -> usize {
    // Bound the reason so a long owner-death message can never blow the
    // snapshot's per-run progress cap (the publisher caps at 4KiB; this is
    // a defensive reader-side trim for engine-synthesized reasons only).
    let reason: String = reason.chars().take(200).collect();
    let mut failed = 0usize;
    for run in runs {
        if run.status != SubagentRunStatus::Running {
            continue;
        }
        run.status = SubagentRunStatus::Error;
        run.updated_at = now_ms;
        run.ended_at = Some(now_ms);
        run.progress = Some(reason.clone());
        failed += 1;
    }
    failed
}
