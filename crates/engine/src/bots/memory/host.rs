//! The scheduler (docs/design/agent-bots.md §8): runs this device's routines.
//!
//! Everything it knows lives in the rows, so it survives restarts: a pass
//! reads the routines this device runs (a workspace routine where its bot is
//! hosted, a project routine where its project is), writes each one's
//! `nextRunAt`, starts what is due by queueing a durable Run command, and
//! settles runs that ended. A scheduled run continues the routine's standing
//! session; a Run now gets a fresh one, which replaces the last. It wakes every 30 s, on
//! record and bot changes, when a tool saves a job, and while a run it
//! started is in flight, on session status changes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

use cypher_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandPayload, SessionMessageEntry,
    join_continuation_entries,
};
use cypher_proto::{
    self as p, ActivityKind, Bot, BotChat, BotOrigin, BotPost, BotRoutine, BotThread, Chat,
    RoutineTarget, RunOutcome, RunRecord, Space,
};

use super::super::Bots;
use super::super::notice::{Notice, NoticePass, Posted, Wake};
use super::record_activity;
use super::schedule::{self, Progress};
use crate::EngineError;
use crate::host::workspace_host::Fields;
use crate::session::engine::UnattendedListener;
use crate::util::{lock, new_id};

/// How often the scheduler looks without being woken.
const TICK: Duration = Duration::from_secs(30);
/// Lets a burst of row writes land before the next pass.
const SETTLE: Duration = Duration::from_millis(250);
/// The longest routine output posted into the bot chat.
const POST_MAX_CHARS: usize = 12_000;
/// A settled run's output is posted only this long after it ended (a
/// restart long after, or a bot chat busy all day, drops it).
const POST_WITHIN_MS: i64 = 24 * 3_600_000;

/// The scheduler's in-memory state; the rows hold everything durable.
#[derive(Default)]
pub(in crate::bots) struct ScheduleState {
    wake: Notify,
    /// One pass at a time: two would both start a due job.
    pass: tokio::sync::Mutex<()>,
    /// Unattended stops by chat id, waiting for the pass that settles the run.
    stops: Mutex<HashMap<String, String>>,
    /// A run is in flight or a post waits for its bot chat: wake on session
    /// status changes too.
    watching: AtomicBool,
}

/// What a run left in its thread or session.
#[derive(Debug, Default)]
struct RunResult {
    /// The last answer's text.
    text: Option<String>,
    /// The last error the run showed.
    error: Option<String>,
    /// It was stopped mid-answer (an interrupt, an engine restart).
    aborted: bool,
}

impl Bots {
    /// Preserve an unattended stop's reason if it belongs to a tracked run.
    /// Routines now use the ordinary input bridge and wait in Needs you.
    pub fn unattended_listener(&self) -> UnattendedListener {
        let inner = Arc::downgrade(&self.inner);
        Arc::new(move |stop| {
            let Some(inner) = inner.upgrade() else {
                return;
            };
            lock(&inner.schedule.stops).insert(stop.chat_id.clone(), stop.reason.clone());
            inner.schedule.wake.notify_one();
        })
    }

    /// Run a scheduler pass soon.
    pub(in crate::bots) fn wake_schedule(&self) {
        self.inner.schedule.wake.notify_one();
    }

    /// Run the scheduler pass now (tests and callers that just wrote rows).
    pub async fn schedule_now(&self) {
        self.schedule_pass().await;
    }

    pub(super) async fn run_schedule_host(&self, cancel: CancellationToken) {
        let workspace = &self.inner.workspace;
        let mut records = Some(workspace.watch_bot_records());
        let mut bots = Some(workspace.watch_bots());
        let mut sessions = self
            .inner
            .doc_host
            .sessions()
            .map(|sessions| sessions.watch_sessions());
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            self.schedule_pass().await;
            let watching = self.inner.schedule.watching.load(Ordering::Relaxed);
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
                () = changed(&mut records) => {}
                () = changed(&mut bots) => {}
                () = changed(&mut sessions), if watching => {}
                () = self.inner.schedule.wake.notified() => {}
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(SETTLE) => {}
            }
            if let Some(rx) = &mut records {
                rx.borrow_and_update();
            }
            if let Some(rx) = &mut bots {
                rx.borrow_and_update();
            }
            if let Some(rx) = &mut sessions {
                rx.borrow_and_update();
            }
        }
    }

    /// One look at every job this device runs.
    async fn schedule_pass(&self) {
        let _pass = self.inner.schedule.pass.lock().await;
        let workspace = &self.inner.workspace;
        let records = workspace.read_bot_records();
        let bots: HashMap<String, Bot> = workspace
            .read_bots()
            .unwrap_or_default()
            .into_iter()
            .map(|bot| (bot.id.clone(), bot))
            .collect();
        let spaces = workspace.read_spaces().unwrap_or_default();
        let now = Local::now();
        // One turn for the whole pass, however many runs it announces
        // (`crate::bots::notice`).
        let notices = self.notice_pass();
        let mut watching = false;
        for routine in &records.routines {
            let Some(bot) = bots.get(&routine.bot_id) else {
                continue;
            };
            // A workspace routine runs where its bot is hosted, a project
            // routine where its project is.
            let space = match routine.target.space_id() {
                None if bot.host_device_id == self.device_id() => None,
                None => continue,
                Some(id) => match spaces.iter().find(|s| s.id == id) {
                    Some(space) if space.device_id == self.device_id() => Some(space),
                    _ => continue,
                },
            };
            match self.tend_routine(bot, routine, space, &now, &notices).await {
                Ok(watch) => watching |= watch,
                Err(err) => {
                    tracing::warn!(routine = %routine.id, error = %err, "routine pass failed")
                }
            }
        }
        self.inner
            .schedule
            .watching
            .store(watching, Ordering::Relaxed);
    }

    /// Settle, post, plan and start one routine; `true` while the scheduler
    /// should watch session changes for it.
    async fn tend_routine(
        &self,
        bot: &Bot,
        routine: &BotRoutine,
        space: Option<&Space>,
        now: &DateTime<Local>,
        notices: &NoticePass,
    ) -> Result<bool, EngineError> {
        let now_ms = now.timestamp_millis();
        let mut routine = routine.clone();
        let mut write = self.learn_worktree(&mut routine, space);
        let mut watching = false;
        if let Some(run) = routine
            .last_run
            .clone()
            .filter(|r| r.outcome == RunOutcome::Running)
        {
            match self.run_progress(&run, now_ms) {
                Progress::Waiting => watching = true,
                Progress::Ended { failed, reason } => {
                    let settled = self.settle(&run, failed, reason, now_ms);
                    record_activity(
                        &self.inner.workspace,
                        &bot.id,
                        ActivityKind::RoutineRan,
                        &match settled.outcome {
                            RunOutcome::Failed => format!(
                                "\"{}\" failed: {}",
                                routine.name,
                                settled.summary.as_deref().unwrap_or_default()
                            ),
                            _ => format!("Ran \"{}\"", routine.name),
                        },
                        settled.chat_id.as_deref(),
                        None,
                    );
                    routine.last_run = Some(settled);
                    write = true;
                }
            }
        }
        if let Some(run) = routine.last_run.clone() {
            // Written first, so a post never lands for a run whose row still
            // says it is running.
            if write {
                self.write_routine(&mut routine)?;
                write = false;
            }
            watching |= self.post_routine_output(bot, &routine, &run, now_ms, notices);
        }

        let running = schedule::is_running(routine.last_run.as_ref());
        let mut next =
            schedule::planned_next(&routine.schedule, routine.enabled, routine.next_run_at, now);
        let due = schedule::due(
            next,
            routine.run_requested_at,
            routine.last_run.as_ref(),
            now_ms,
        );
        let after = || {
            routine
                .schedule
                .next_after(now)
                .filter(|_| routine.enabled)
                .map(|at| at.timestamp_millis())
        };
        match due {
            // Never two runs at once: a slot that comes due while the last
            // run is going is skipped; a request waits for it to end.
            Some(schedule::Due::Scheduled) if running => next = after(),
            Some(_) if running => {}
            None => {}
            Some(due) => {
                let manual = due == schedule::Due::Requested;
                next = after();
                routine.next_run_at = next;
                let reason = schedule::skip_reason(bot.paused).or_else(|| {
                    routine.target.space_id().and_then(|id| {
                        schedule::project_skip(
                            bot.capabilities.coordinate,
                            bot.scope.sees_space(id),
                        )
                    })
                });
                match reason {
                    Some(reason) => {
                        routine.last_run = Some(RunRecord {
                            at: now_ms,
                            ended_at: Some(now_ms),
                            outcome: RunOutcome::Skipped,
                            summary: Some(reason),
                            chat_id: None,
                            manual,
                        });
                        self.write_routine(&mut routine)?;
                    }
                    None => {
                        self.start_routine(bot, &mut routine, space, manual, now)
                            .await?;
                        watching = true;
                    }
                }
                return Ok(watching);
            }
        }
        if next != routine.next_run_at {
            routine.next_run_at = next;
            write = true;
        }
        if write {
            self.write_routine(&mut routine)?;
        }
        Ok(watching)
    }

    /// The host's fields of `routine`, onto its row. Never recreates a row
    /// the owner deleted meanwhile (`put_record` would, with the host's
    /// fields alone): `false` then.
    fn write_routine(&self, routine: &mut BotRoutine) -> Result<bool, EngineError> {
        routine.clamp();
        self.inner.workspace.put_existing_record(
            p::KIND_BOT_ROUTINES,
            &routine.id,
            &*routine,
            Fields::Only(BotRoutine::HOST_FIELDS),
        )
    }

    /// A project routine's own worktree, learned from its session once the
    /// run that made it has started (the drain points the chat at it).
    /// `true` when the row needs writing.
    fn learn_worktree(&self, routine: &mut BotRoutine, space: Option<&Space>) -> bool {
        let (Some(space), RoutineTarget::Project { worktree: true, .. }) = (space, &routine.target)
        else {
            return false;
        };
        if routine
            .worktree_path
            .as_deref()
            .is_some_and(|path| std::path::Path::new(path).is_dir())
        {
            return false;
        }
        let Some(cwd) = routine
            .last_run
            .as_ref()
            .and_then(|run| run.chat_id.as_deref())
            .and_then(|id| self.inner.workspace.chat(id).ok().flatten())
            .and_then(|chat| chat.cwd)
            .filter(|cwd| *cwd != space.path && std::path::Path::new(cwd).is_dir())
        else {
            return false;
        };
        routine.worktree_path = Some(cwd);
        true
    }

    /// Start one run: a scheduled one in the routine's standing session, a
    /// Run now in a fresh one that replaces (and deletes) the last. Record
    /// it, then queue the Run.
    async fn start_routine(
        &self,
        bot: &Bot,
        routine: &mut BotRoutine,
        space: Option<&Space>,
        manual: bool,
        now: &DateTime<Local>,
    ) -> Result<(), EngineError> {
        let now_ms = now.timestamp_millis();
        let standing = if manual {
            None
        } else {
            routine.thread_chat_id.clone()
        };
        let session = match space {
            None => self.routine_thread(bot, routine, standing.as_deref())?,
            Some(space) => self.routine_session(bot, routine, space, standing.as_deref())?,
        };
        if manual {
            let previous = routine.manual_chat_id.replace(session.clone());
            if let Some(previous) = previous.filter(|id| {
                *id != session && routine.thread_chat_id.as_deref() != Some(id.as_str())
            }) && let Err(err) = self.inner.workspace.delete_chat(&previous)
            {
                tracing::warn!(chat = %previous, error = %err, "old manual run not deleted");
            }
        } else {
            routine.thread_chat_id = Some(session.clone());
        }
        routine.last_run = Some(RunRecord {
            at: now_ms,
            ended_at: None,
            outcome: RunOutcome::Running,
            summary: None,
            chat_id: Some(session.clone()),
            manual,
        });
        if !self.write_routine(routine)? {
            // Deleted while this run was being set up: it does not run.
            tracing::info!(routine = %routine.id, "routine deleted before its run started");
            return Ok(());
        }
        // A Run now's note applies to that run alone.
        let note = manual
            .then(|| routine.note_for(routine.run_requested_at))
            .flatten()
            .map(|note| format!("\n\nFor this run only: {note}"))
            .unwrap_or_default();
        let prompt = format!(
            "Routine \"{}\" · {}\n\n{}{note}",
            routine.name,
            now.format("%A %B %-d, %Y, %H:%M"),
            routine.prompt
        );
        let queued = match space {
            None => self
                .inner
                .doc_host
                .request_from_chat_row(&session, &prompt)
                .ok_or_else(|| EngineError::Other("the routine thread has no row".into()))
                .map(|mut request| {
                    let prior_runtime = self
                        .inner
                        .workspace
                        .chat(&session)
                        .ok()
                        .flatten()
                        .as_ref()
                        .and_then(crate::session::native::chat_runtime);
                    // The routine's choice, else its topic chat's (or workspace
                    // primary chat's) as it is now.
                    let source_config = self
                        .routine_source_chat(bot, routine)
                        .and_then(|chat| chat.config);
                    if let Some(mut config) = source_config {
                        config.sandbox = request.sandbox;
                        config.model_options.remove(p::SWITCH_RUNTIME_OPTION);
                        routine.session_choice().apply(&mut config);
                        request.harness = Some(config.harness);
                        request.model = config.model;
                        request.reasoning = config.reasoning;
                        request.model_options = config.model_options;
                    } else {
                        request.model_options.remove(p::SWITCH_RUNTIME_OPTION);
                        routine.session_choice().apply_to_run(&mut request);
                    }
                    attach_runtime_switch(&mut request, prior_runtime);
                    (request, None)
                }),
            Some(space) => Ok(self
                .project_request(routine, space, &session, &prompt, &note)
                .await),
        }
        .and_then(|(request, agent_prompt)| {
            self.inner.doc_host.queue_agent_command(
                &session,
                SessionCommandPayload::Run {
                    request,
                    message_id: new_id(),
                    agent_prompt,
                },
                cypher_doc::command_author::ROUTINE,
            )
        });
        if let Err(err) = queued {
            tracing::warn!(routine = %routine.id, error = %err, "routine run did not queue");
            let run = routine.last_run.clone().expect("just recorded");
            routine.last_run = Some(self.settle(
                &run,
                true,
                Some(format!("The run couldn't start: {err}.")),
                p::now_ms(),
            ));
            self.write_routine(routine)?;
        } else {
            tracing::info!(routine = %routine.id, chat = %session, manual, "routine run queued");
        }
        Ok(())
    }

    /// A project routine's Run: an ordinary background session's request,
    /// in the routine's own worktree (made by this run when it has none yet)
    /// or the project's checkout.
    async fn project_request(
        &self,
        routine: &BotRoutine,
        space: &Space,
        session: &str,
        prompt: &str,
        note: &str,
    ) -> (p::RunRequest, Option<String>) {
        let worktree = matches!(
            routine.target,
            RoutineTarget::Project { worktree: true, .. }
        );
        // The routine's choice, else the workspace's for sessions, else the
        // workspace chat's.
        let (source_config, choice) = {
            let workspace = &self.inner.workspace;
            let bot = workspace.bot(&routine.bot_id).ok().flatten();
            let source_config = bot
                .as_ref()
                .and_then(|bot| self.routine_source_chat(bot, routine))
                .and_then(|chat| chat.config);
            let bot_choice = bot.map(|b| b.session_choice).unwrap_or_default();
            (source_config, routine.session_choice().or(&bot_choice))
        };
        let own = routine
            .worktree_path
            .clone()
            .filter(|path| std::path::Path::new(path).is_dir());
        let (cwd, spec) = match (worktree, own) {
            (true, Some(path)) => (path, None),
            (true, None) => {
                let base = self
                    .inner
                    .repos
                    .current_branch(std::path::Path::new(&space.path))
                    .await
                    .ok()
                    .filter(|b| !b.is_empty() && b != "HEAD")
                    .unwrap_or_else(|| "HEAD".into());
                (
                    space.path.clone(),
                    Some(p::WorktreeSpec {
                        repo_path: space.path.clone(),
                        base_ref: base,
                        name_hint: Some(routine.name.clone()),
                    }),
                )
            }
            (false, _) => (space.path.clone(), None),
        };
        // A standing session follows the routine's current checkout.
        if spec.is_none()
            && let Ok(Some(chat)) = self.inner.workspace.chat(session)
            && chat.cwd.as_deref() != Some(cwd.as_str())
            && let Err(err) = self.inner.workspace.set_chat_cwd(session, &cwd)
        {
            tracing::warn!(chat = %session, error = %err, "routine session cwd not moved");
        }
        let prior_runtime = self
            .inner
            .workspace
            .chat(session)
            .ok()
            .flatten()
            .as_ref()
            .and_then(crate::session::native::chat_runtime);
        let mut request = p::RunRequest {
            prompt: prompt.to_string(),
            harness: None,
            model: None,
            reasoning: None,
            model_options: Default::default(),
            cwd,
            sandbox: p::SandboxLevel::WorkspaceWrite,
            auto_approve: false,
            attachments: Vec::new(),
            pending_attachments: Vec::new(),
            resume: None,
            worktree: spec,
        };
        if let Some(mut config) = source_config {
            config.sandbox = p::SandboxLevel::WorkspaceWrite;
            config.model_options.remove(p::SWITCH_RUNTIME_OPTION);
            choice.apply(&mut config);
            request.harness = Some(config.harness);
            request.model = config.model;
            request.reasoning = config.reasoning;
            request.model_options = config.model_options;
        } else {
            choice.apply_to_run(&mut request);
        }
        attach_runtime_switch(&mut request, prior_runtime);
        let agent_prompt = format!(
            "This is a background run of the routine \"{}\". Questions and permission \
             requests pause this run until your owner answers in Needs you. Never bypass \
             approval. For nonessential ambiguities, make the reasonable choice and say \
             what you assumed. Only what you write after your last tool call is delivered to your \
             owner: finish every tool call first, then write the whole answer in one \
             piece.\n\n{}{note}",
            routine.name, routine.prompt
        );
        (request, Some(agent_prompt))
    }

    /// A workspace routine's hidden thread: `standing` while it is still
    /// this routine's, else a new one (origin routine, in the bot's folder
    /// with the bot chat's settings, titled with the routine's name).
    fn routine_thread(
        &self,
        bot: &Bot,
        routine: &BotRoutine,
        standing: Option<&str>,
    ) -> Result<String, EngineError> {
        let workspace = &self.inner.workspace;
        let marker = BotChat::thread(
            &bot.id,
            BotOrigin::Routine,
            BotThread::Routine {
                routine_id: routine.id.clone(),
            },
        );
        if let Some(id) = self.reusable(standing, &marker, &routine.name)? {
            return Ok(id);
        }
        let folder = self.inner.root.join(&bot.id);
        super::super::create_private_dir(&folder)?;
        let mut config = self
            .routine_source_chat(bot, routine)
            .and_then(|chat| chat.config);
        let choice = routine.session_choice();
        if !choice.is_empty() {
            let config = config.get_or_insert_with(|| p::ChatConfig {
                harness: p::HarnessId::Pi,
                model: None,
                reasoning: None,
                model_options: Default::default(),
                sandbox: p::SandboxLevel::ReadOnly,
                computer_use: None,
            });
            choice.apply(config);
        }
        if let Some(config) = config.as_mut() {
            config.model_options.remove(p::SWITCH_RUNTIME_OPTION);
        }
        let chat = hidden_chat(
            self.device_id(),
            &routine.name,
            folder.to_string_lossy().into_owned(),
            None,
            config,
            marker,
        );
        // The plain row write: only the engine writes a thread's marker.
        workspace.import_chat_row(&chat)?;
        tracing::info!(routine = %routine.id, thread = %chat.id, "routine thread created");
        Ok(chat.id)
    }

    /// Source chat whose config a routine inherits when unset: its scoped topic
    /// chat if present, else the workspace's primary chat.
    fn routine_source_chat(&self, bot: &Bot, routine: &BotRoutine) -> Option<Chat> {
        let ws = &self.inner.workspace;
        if let Some(topic_id) = routine
            .topic_chat_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            && let Ok(Some(chat)) = ws.chat(topic_id)
        {
            return Some(chat);
        }
        ws.chat(&bot.chat_id).ok().flatten()
    }

    /// A project routine's session: `standing` while it is still this
    /// routine's, else a new ordinary session in the project, hidden by its
    /// marker and run as a plain session ([`super::super::profile::bot_env`]
    /// gives it none of the bot's).
    fn routine_session(
        &self,
        bot: &Bot,
        routine: &BotRoutine,
        space: &Space,
        standing: Option<&str>,
    ) -> Result<String, EngineError> {
        let marker = BotChat::thread(
            &bot.id,
            BotOrigin::Routine,
            BotThread::RoutineSession {
                routine_id: routine.id.clone(),
            },
        );
        if let Some(id) = self.reusable(standing, &marker, &routine.name)? {
            return Ok(id);
        }
        let chat = hidden_chat(
            self.device_id(),
            &routine.name,
            space.path.clone(),
            Some(space.id.clone()),
            None,
            marker,
        );
        self.inner.workspace.import_chat_row(&chat)?;
        tracing::info!(routine = %routine.id, session = %chat.id, "routine session created");
        Ok(chat.id)
    }

    /// `standing` when it is still a chat with `marker`, renamed to `name`.
    fn reusable(
        &self,
        standing: Option<&str>,
        marker: &BotChat,
        name: &str,
    ) -> Result<Option<String>, EngineError> {
        let workspace = &self.inner.workspace;
        let Some(id) = standing else {
            return Ok(None);
        };
        let Some(chat) = workspace.chat(id)? else {
            return Ok(None);
        };
        if chat.device_id != self.device_id() || chat.bot.as_ref() != Some(marker) {
            return Ok(None);
        }
        if chat.title.as_deref() != Some(name) {
            workspace.rename_chat(id, name)?;
        }
        Ok(Some(chat.id))
    }

    /// How far a recorded run has got.
    fn run_progress(&self, run: &RunRecord, now_ms: i64) -> Progress {
        let Some(chat_id) = run.chat_id.as_deref() else {
            return Progress::Ended {
                failed: true,
                reason: Some("The run never started.".into()),
            };
        };
        // Opening the doc also drains a command queued before a restart.
        let commands = match self.inner.doc_host.open(chat_id) {
            Ok(handle) => handle.doc().read_commands().unwrap_or_default(),
            Err(err) => {
                tracing::warn!(chat = %chat_id, error = %err, "run doc open failed");
                return Progress::Waiting;
            }
        };
        let command = commands.iter().rev().find(|c| {
            c.issued_at >= run.at && matches!(c.payload, SessionCommandPayload::Run { .. })
        });
        let status = self
            .inner
            .doc_host
            .sessions()
            .and_then(|sessions| sessions.session_status(chat_id))
            .map(|session| session.status);
        schedule::progress(
            run.at,
            now_ms,
            command.map(|c| (c.status, c.resolution.as_deref())),
            status,
        )
    }

    /// The record of a run that ended: done with its last answer, or failed
    /// with the best reason known.
    fn settle(
        &self,
        run: &RunRecord,
        failed: bool,
        reason: Option<String>,
        now_ms: i64,
    ) -> RunRecord {
        let result = run
            .chat_id
            .as_deref()
            .map(|chat| self.run_result(chat, run.at))
            .unwrap_or_default();
        let stop = run
            .chat_id
            .as_deref()
            .and_then(|chat| lock(&self.inner.schedule.stops).remove(chat));
        // A run with no answer was cut off (stopped, or the engine went
        // down mid-run): there is nothing to deliver.
        let silent = result.text.is_none();
        let failed = failed || stop.is_some() || result.aborted || silent;
        let summary = if failed {
            Some(stop.or(reason).or(result.error).unwrap_or_else(|| {
                if result.aborted || silent {
                    "The run was stopped before it finished.".into()
                } else {
                    "The run failed.".into()
                }
            }))
        } else {
            result.text
        };
        let mut settled = RunRecord {
            at: run.at,
            ended_at: Some(now_ms),
            outcome: if failed {
                RunOutcome::Failed
            } else {
                RunOutcome::Done
            },
            summary,
            chat_id: run.chat_id.clone(),
            manual: run.manual,
        };
        settled.clamp();
        tracing::info!(chat = ?settled.chat_id, outcome = ?settled.outcome, "scheduled run ended");
        settled
    }

    /// The last answer and the last error of the run in `chat_id` that
    /// started at `run_at`.
    pub(in crate::bots) fn run_text(
        &self,
        chat_id: &str,
        run_at: i64,
    ) -> (Option<String>, Option<String>) {
        let result = self.run_result(chat_id, run_at);
        (result.text.filter(|_| !result.aborted), result.error)
    }

    /// The last answer and error of the run that started at `run_at`.
    fn run_result(&self, chat_id: &str, run_at: i64) -> RunResult {
        let entries = match self.inner.doc_host.read_transcript(chat_id) {
            Ok(Some(entries)) => entries,
            _ => return RunResult::default(),
        };
        run_result(entries, run_at)
    }

    /// Tell a topic-scoped routine's topic chat a settled run ended, once: its
    /// output as a `post` attributed to the routine, and the workspace agent's
    /// turn about it ([`crate::bots::notice`]). Standing routines
    /// (`topic_chat_id: None`) never post into open topic chats; they surface
    /// quietly in Routines via `routine.last_run` / `has_unread_run()`.
    fn post_routine_output(
        &self,
        bot: &Bot,
        routine: &BotRoutine,
        run: &RunRecord,
        now_ms: i64,
        pass: &NoticePass,
    ) -> bool {
        let Some(target_chat_id) = routine
            .topic_chat_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return false;
        };
        let outcome = run.outcome;
        if !matches!(outcome, RunOutcome::Done | RunOutcome::Failed) {
            return false;
        }
        if run.ended_at.is_none_or(|ended| {
            now_ms - ended > POST_WITHIN_MS || crate::bots::notice::before_migration(bot, ended)
        }) {
            return false;
        }
        let entry_id = post_entry_id(&routine.id, run.at);
        if self.notice_posted(&entry_id) {
            return false;
        }
        let text = match outcome {
            RunOutcome::Done => run
                .chat_id
                .as_deref()
                .and_then(|chat| self.run_result(chat, run.at).text)
                .or_else(|| run.summary.clone())
                .unwrap_or_else(|| "The routine finished without a message.".into()),
            _ => run
                .summary
                .clone()
                .unwrap_or_else(|| "The run failed.".into()),
        };
        let text = p::clip(&text, POST_MAX_CHARS);
        let failed = outcome == RunOutcome::Failed;
        let notice = Notice {
            preview: format!("{}: {text}", routine.name),
            from: BotPost::Routine {
                routine_id: routine.id.clone(),
                name: routine.name.clone(),
                outcome,
                run_at: run.at,
                thread_chat_id: run.chat_id.clone(),
                ended_at: run.ended_at,
            },
            text,
            wake: Some(Wake {
                headline: format!(
                    "Routine \"{}\" {}",
                    routine.name,
                    if failed { "failed" } else { "finished" }
                ),
                what: "this routine just ran",
                author: cypher_doc::command_author::ROUTINE,
                whole: None,
            }),
            entry_id,
        };
        self.post_notice(bot, target_chat_id, notice, now_ms, pass) == Posted::Waiting
    }
}

/// Attach the transient `SWITCH_RUNTIME_OPTION` flag when reusing a standing
/// routine chat whose active runtime is Antigravity and the new request moves
/// off it (or Claude Code moving to Pi's default model), so
/// `doc_host::route_run` performs a clean cross-runtime handoff.
fn attach_runtime_switch(request: &mut p::RunRequest, prior_runtime: Option<p::HarnessId>) {
    request.model_options.remove(p::SWITCH_RUNTIME_OPTION);
    let switching_off_agy = prior_runtime == Some(p::HarnessId::Antigravity)
        && request
            .harness
            .is_some_and(|harness| harness != p::HarnessId::Antigravity);
    let switching_claude_to_default_pi = prior_runtime == Some(p::HarnessId::ClaudeCode)
        && request.harness == Some(p::HarnessId::Pi)
        && request.model.is_none();
    if switching_off_agy || switching_claude_to_default_pi {
        request.model_options.insert(
            p::SWITCH_RUNTIME_OPTION.into(),
            serde_json::Value::Bool(true),
        );
    }
}

/// A hidden routine chat row on this device.
fn hidden_chat(
    device_id: &str,
    title: &str,
    cwd: String,
    space_id: Option<String>,
    config: Option<p::ChatConfig>,
    marker: BotChat,
) -> Chat {
    let now = Utc::now();
    Chat {
        id: new_id(),
        device_id: device_id.to_string(),
        title: Some(title.to_string()),
        archived: false,
        pinned: false,
        cwd: Some(cwd),
        branch: None,
        checkout_id: None,
        config,
        last_message_preview: None,
        last_message_at: None,
        created_at: now,
        harness_session_id: None,
        harness_session_cwd: None,
        space_id,
        last_seen_at: Some(now),
        room_gen: Some(2),
        child: None,
        bot: Some(marker),
        memory: None,
        started_by: None,
        runtime: None,
        encryption: None,
    }
}

/// The bot-chat entry id of one routine run's post: one per run, so a
/// restart never posts twice.
pub(super) fn post_entry_id(routine_id: &str, run_at: i64) -> String {
    format!("routine-{routine_id}-{run_at}")
}

/// The last answer and error among the entries of a run that started at
/// `run_at` (the run's own prompt and everything after it).
fn run_result(entries: Vec<SessionMessageEntry>, run_at: i64) -> RunResult {
    let mut result = RunResult::default();
    for entry in join_continuation_entries(entries)
        .into_iter()
        .filter(|e| e.created_at >= run_at && e.role == MessageRole::Assistant)
    {
        let text: Vec<&str> = entry
            .parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .filter(|text| !text.trim().is_empty())
            .collect();
        if let Some(last) = text.last() {
            result.text = Some(last.trim().to_string());
        }
        if let Some(error) = entry.parts.iter().rev().find_map(|part| match part {
            MessagePart::Error { message, .. } if !message.trim().is_empty() => {
                Some(message.trim().to_string())
            }
            _ => None,
        }) {
            result.error = Some(error);
        }
        result.aborted = entry.status == Some(MessageStatus::Aborted);
    }
    result
}

/// Resolves when `rx` changes; never, once its sender is gone.
async fn changed<T>(rx: &mut Option<watch::Receiver<T>>) {
    match rx {
        Some(receiver) => {
            if receiver.changed().await.is_err() {
                *rx = None;
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, role: MessageRole, at: i64, parts: Vec<MessagePart>) -> SessionMessageEntry {
        let mut e = crate::bots::notice::post_entry(id, "", BotPost::Unknown, "dev", at);
        e.role = role;
        e.parts = parts;
        e
    }

    fn text(t: &str) -> MessagePart {
        MessagePart::Text {
            id: "t".into(),
            text: t.into(),
            agent_text: None,
        }
    }

    #[test]
    fn a_runs_result_is_its_last_answer_and_error() {
        let entries = vec![
            entry("old", MessageRole::Assistant, 5, vec![text("yesterday")]),
            entry("u", MessageRole::User, 10, vec![text("Routine")]),
            entry(
                "a",
                MessageRole::Assistant,
                11,
                vec![text("Looking."), text("Two sessions are stuck.")],
            ),
        ];
        let result = run_result(entries.clone(), 10);
        assert_eq!(result.text.as_deref(), Some("Two sessions are stuck."));
        assert!(result.error.is_none() && !result.aborted);

        let mut failed = entries;
        failed.push(entry(
            "b",
            MessageRole::Assistant,
            12,
            vec![MessagePart::Error {
                id: "e".into(),
                message: "This run is unattended, so it couldn't ask a question. It stopped."
                    .into(),
            }],
        ));
        failed.last_mut().unwrap().status = Some(MessageStatus::Aborted);
        let result = run_result(failed, 10);
        assert!(result.aborted);
        assert!(result.error.unwrap().starts_with("This run is unattended"));
        assert!(run_result(vec![], 10).text.is_none());
    }

    #[test]
    fn attach_runtime_switch_marks_cross_runtime_handoffs_only_when_needed() {
        use p::{HarnessId, RunRequest, SWITCH_RUNTIME_OPTION, SandboxLevel};

        let make_req = |harness: Option<HarnessId>, model: Option<&str>| RunRequest {
            prompt: "p".into(),
            harness,
            model: model.map(str::to_string),
            reasoning: None,
            model_options: Default::default(),
            cwd: "/tmp".into(),
            sandbox: SandboxLevel::WorkspaceWrite,
            auto_approve: false,
            attachments: Vec::new(),
            pending_attachments: Vec::new(),
            resume: None,
            worktree: None,
        };

        // Leaving Antigravity -> Pi or ClaudeCode attaches switchRuntime.
        let mut req = make_req(Some(HarnessId::Pi), Some("openai-codex/gpt-6.3-astra"));
        attach_runtime_switch(&mut req, Some(HarnessId::Antigravity));
        assert_eq!(
            req.model_options.get(SWITCH_RUNTIME_OPTION),
            Some(&serde_json::Value::Bool(true))
        );

        let mut req = make_req(Some(HarnessId::ClaudeCode), Some("claude-opus-5-5"));
        attach_runtime_switch(&mut req, Some(HarnessId::Antigravity));
        assert_eq!(
            req.model_options.get(SWITCH_RUNTIME_OPTION),
            Some(&serde_json::Value::Bool(true))
        );

        // Staying on Antigravity clears any stray switchRuntime.
        let mut req = make_req(Some(HarnessId::Antigravity), Some("gemini-4-neon"));
        req.model_options
            .insert(SWITCH_RUNTIME_OPTION.into(), serde_json::Value::Bool(true));
        attach_runtime_switch(&mut req, Some(HarnessId::Antigravity));
        assert!(!req.model_options.contains_key(SWITCH_RUNTIME_OPTION));

        // ClaudeCode -> Pi default model (model: None) attaches switchRuntime.
        let mut req = make_req(Some(HarnessId::Pi), None);
        attach_runtime_switch(&mut req, Some(HarnessId::ClaudeCode));
        assert_eq!(
            req.model_options.get(SWITCH_RUNTIME_OPTION),
            Some(&serde_json::Value::Bool(true))
        );

        // ClaudeCode -> explicit Pi model or Pi -> Antigravity needs no flag.
        let mut req = make_req(Some(HarnessId::Pi), Some("openai-codex/gpt-6.3-astra"));
        attach_runtime_switch(&mut req, Some(HarnessId::ClaudeCode));
        assert!(!req.model_options.contains_key(SWITCH_RUNTIME_OPTION));

        let mut req = make_req(Some(HarnessId::Antigravity), Some("gemini-4-neon"));
        attach_runtime_switch(&mut req, Some(HarnessId::Pi));
        assert!(!req.model_options.contains_key(SWITCH_RUNTIME_OPTION));

        // No prior runtime -> no switch flag.
        let mut req = make_req(Some(HarnessId::Pi), Some("openai-codex/gpt-6.3-astra"));
        attach_runtime_switch(&mut req, None);
        assert!(!req.model_options.contains_key(SWITCH_RUNTIME_OPTION));
    }
}
