//! Routines (docs/design/agent-bots.md §8, P3): the scheduler and the
//! routine tools. A workspace's memory, which replaced its notebook, is
//! `crate::memory` (docs/design/memory.md).
//!
//! Routines are registry rows (`cypher_proto::bot_records`). The tools here
//! read and write them for a bot's threads; what a thread may do follows its
//! origin and thread kind ([`access`]), checked on every call. The scheduler
//! that runs routines is [`host`].

use chrono::{DateTime, Local, Utc};
use serde::Deserialize;

use cypher_proto::{
    self as p, ActivityKind, Bot, BotActivity, BotChat, BotOrigin, BotRoutine, BotThread,
    RoutineTarget, Schedule,
};

use super::Bots;
use crate::EngineError;
use crate::host::workspace_host::{Fields, WorkspaceHost};
use crate::util::new_id;

mod host;
mod schedule;
#[cfg(test)]
mod tests;

pub(super) use host::ScheduleState;

/// Whether `routine` has a manual "Run now" request (`run_requested_at`) that
/// has not yet been consumed by a run and will not be immediately skipped by
/// the scheduler (paused workspace, missing Coordinate permission, or
/// out-of-scope / deleted project).
pub(super) fn routine_run_pending(bot: &Bot, routine: &BotRoutine, spaces: &[p::Space]) -> bool {
    let unconsumed = routine
        .run_requested_at
        .is_some_and(|asked| routine.last_run.as_ref().is_none_or(|run| run.at < asked));
    if !unconsumed {
        return false;
    }
    if schedule::skip_reason(bot.paused).is_some() {
        return false;
    }
    if let Some(space_id) = routine.target.space_id() {
        if schedule::project_skip(bot.capabilities.coordinate, bot.scope.sees_space(space_id))
            .is_some()
        {
            return false;
        }
        if !spaces.iter().any(|s| s.id == space_id) {
            return false;
        }
    }
    true
}

/// How far a hidden run started at `run_at` has got, from its latest Run
/// command and session status: `None` while it runs, else `(failed,
/// reason)`. The memory service settles consolidation passes with it.
pub(super) fn run_progress(
    run_at: i64,
    now_ms: i64,
    command: Option<&cypher_doc::SessionCommandEntry>,
    status: Option<p::SessionStatus>,
) -> Option<(bool, Option<String>)> {
    match schedule::progress(
        run_at,
        now_ms,
        command.map(|c| (c.status, c.resolution.as_deref())),
        status,
    ) {
        schedule::Progress::Waiting => None,
        schedule::Progress::Ended { failed, reason } => Some((failed, reason)),
    }
}

/// What one thread may do with routines (§8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Access {
    pub list_routines: bool,
    /// Saving, running now and deleting: the owner's say, so the bot chat's.
    pub save_routine: bool,
}

/// Owner and routine threads list routines; routines are made, run by hand
/// and deleted in the bot chat only (one that runs in a project also needs
/// *Coordinate*, [`Bots::save_routine`]); peer threads get nothing.
pub(super) fn access(marker: &BotChat) -> Access {
    match (marker.origin, &marker.thread) {
        (BotOrigin::Owner, BotThread::Main) => Access {
            list_routines: true,
            save_routine: true,
        },
        (BotOrigin::Owner, BotThread::Work { .. })
        | (BotOrigin::Routine, BotThread::Routine { .. }) => Access {
            list_routines: true,
            save_routine: false,
        },
        _ => Access::default(),
    }
}

impl Access {
    fn allows(self, tool: &str) -> bool {
        match tool {
            "list_routines" => self.list_routines,
            "save_routine" | "run_routine" | "delete_routine" => self.save_routine,
            _ => false,
        }
    }

    fn tools(self) -> Vec<&'static str> {
        p::BOT_SCHEDULE_TOOLS
            .into_iter()
            .filter(|tool| self.allows(tool))
            .collect()
    }
}

#[derive(Debug, Deserialize)]
struct RoutineId {
    id: String,
}

#[derive(Debug, Deserialize)]
struct RunRoutine {
    id: String,
    /// Extra instructions for this run only.
    #[serde(default)]
    note: Option<String>,
}

fn args<T: serde::de::DeserializeOwned>(value: &serde_json::Value) -> Result<T, EngineError> {
    serde_json::from_value(value.clone())
        .map_err(|err| EngineError::Other(format!("Invalid arguments: {err}")))
}

fn refuse(tool: &str) -> EngineError {
    EngineError::Other(match tool {
        "save_routine" | "run_routine" | "delete_routine" => {
            "Routines are made, run by hand and deleted in the workspace chat, when your owner \
             asks."
                .into()
        }
        _ => format!("{tool} isn't available in this session."),
    })
}

impl Bots {
    /// Start this track's host loop (called once at engine start).
    pub(super) fn start_schedule_host(&self) {
        let bots = self.clone();
        let cancel = self.hosts_cancelled();
        self.keep_host_task(tokio::spawn(async move {
            bots.run_schedule_host(cancel).await;
        }));
    }

    /// Answer `tool` when it is one of this track's; `None` otherwise.
    pub(super) async fn memory_tool(
        &self,
        chat: &p::Chat,
        marker: &BotChat,
        tool: &str,
        args: &serde_json::Value,
    ) -> Option<Result<String, EngineError>> {
        if !p::BOT_SCHEDULE_TOOLS.contains(&tool) {
            return None;
        }
        Some(self.schedule_tool_call(chat, marker, tool, args).await)
    }

    async fn schedule_tool_call(
        &self,
        chat: &p::Chat,
        marker: &BotChat,
        tool: &str,
        raw: &serde_json::Value,
    ) -> Result<String, EngineError> {
        let workspace = &self.inner.workspace;
        // Any open topic chat of this workspace, or one of its hidden threads
        // (only the host writes a thread's marker), like every bot tool.
        let bot = super::topics::bot_for_thread(workspace, chat, marker)?
            .ok_or_else(|| EngineError::Other("This workspace has been deleted.".into()))?;
        if !access(marker).allows(tool) {
            return Err(refuse(tool));
        }
        match tool {
            "list_routines" => self.list_routines(&chat.id),
            "save_routine" => self.save_routine(&bot, &chat.id, args::<p::SaveRoutineParams>(raw)?),
            "run_routine" => {
                let args = args::<RunRoutine>(raw)?;
                let note = args
                    .note
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(String::from);
                if let Some(note) = &note
                    && note.chars().count() > p::RUN_NOTE_MAX
                {
                    return Err(EngineError::Other(format!(
                        "The note has {} characters; keep it under {}.",
                        note.chars().count(),
                        p::RUN_NOTE_MAX
                    )));
                }
                let routine = self.own_routine(&bot, RoutineId { id: args.id })?;
                self.gate_owner(
                    &bot,
                    chat,
                    match &note {
                        Some(note) => format!(
                            "Run the routine \"{}\" now, for this run: {}",
                            routine.name,
                            p::clip(note, 200)
                        ),
                        None => format!("Run the routine \"{}\" now", routine.name),
                    },
                )
                .await?;
                self.run_routine_now(&bot, &routine, note)
            }
            "delete_routine" => {
                let routine = self.own_routine(&bot, args::<RoutineId>(raw)?)?;
                self.gate_owner(
                    &bot,
                    chat,
                    format!("Delete the routine \"{}\"", routine.name),
                )
                .await?;
                self.delete_routine(&bot, chat, &routine).await
            }
            _ => Err(refuse(tool)),
        }
    }

    /// One of `bot`'s routines, by id.
    fn own_routine(&self, bot: &Bot, args: RoutineId) -> Result<BotRoutine, EngineError> {
        let id = args.id.trim();
        self.inner
            .workspace
            .record::<BotRoutine>(p::KIND_BOT_ROUTINES, id)
            .filter(|r| r.bot_id == bot.id)
            .ok_or_else(|| {
                EngineError::Other(format!("No routine {id}. list_routines shows their ids."))
            })
    }

    /// The taint rule for an acting call in the bot chat (§4.3): after
    /// another workspace's answer, the owner approves it first.
    pub(super) async fn gate_owner(
        &self,
        bot: &Bot,
        chat: &p::Chat,
        action: String,
    ) -> Result<(), EngineError> {
        match self.inner.taint.reason(&chat.id) {
            Some(reason) => self.ask_owner(bot, chat, None, action, reason).await,
            None => Ok(()),
        }
    }

    /// Run Now: a fresh run the scheduler starts on its next pass, like the
    /// routine page's button; its result is announced in this chat.
    fn run_routine_now(
        &self,
        bot: &Bot,
        routine: &BotRoutine,
        note: Option<String>,
    ) -> Result<String, EngineError> {
        let now = p::now_ms();
        let mut fields = serde_json::Map::new();
        fields.insert("runRequestedAt".into(), now.into());
        if let Some(text) = &note {
            fields.insert(
                "runNote".into(),
                serde_json::json!({ "at": now, "text": text }),
            );
        }
        self.inner
            .workspace
            .update_record(p::KIND_BOT_ROUTINES, &routine.id, fields)?;
        self.wake_schedule();
        // A request the scheduler will skip is not a run that started.
        if let Some(reason) = schedule::skip_reason(bot.paused).or_else(|| {
            routine.target.space_id().and_then(|id| {
                schedule::project_skip(bot.capabilities.coordinate, bot.scope.sees_space(id))
            })
        }) {
            return Ok(format!("\"{}\" didn't run. {reason}", routine.name));
        }
        let where_posted = if routine.topic_chat_id.is_some() {
            "its result will be posted in its topic when it ends."
        } else {
            "its result will appear in Routines when it ends."
        };
        let mut out = vec![format!(
            "Started \"{}\": a fresh run{}; {where_posted}",
            routine.name,
            if note.is_some() {
                ", with your note for this run only"
            } else {
                ""
            }
        )];
        if schedule::is_running(routine.last_run.as_ref()) {
            out.push("A run is going now; this one starts when it ends.".into());
        }
        Ok(out.join(" "))
    }

    /// Delete a routine, like the routine page's Delete: its sessions go
    /// with it; a worktree it made stays on disk.
    async fn delete_routine(
        &self,
        bot: &Bot,
        chat: &p::Chat,
        routine: &BotRoutine,
    ) -> Result<String, EngineError> {
        let workspace = &self.inner.workspace;
        workspace.delete_records(p::KIND_BOT_ROUTINES, std::slice::from_ref(&routine.id));
        for session in [&routine.thread_chat_id, &routine.manual_chat_id]
            .into_iter()
            .flatten()
        {
            // A run still going stops first: its next write would claim the
            // deleted row back.
            if let Some(sessions) = self.inner.doc_host.sessions()
                && let Err(err) = sessions.interrupt(session).await
            {
                tracing::debug!(chat = %session, error = %err, "routine run not interrupted");
            }
            if let Err(err) = workspace.delete_chat(session) {
                tracing::warn!(chat = %session, error = %err, "routine session not deleted");
            }
        }
        record_activity(
            workspace,
            &bot.id,
            ActivityKind::RoutineRan,
            &format!("Deleted the routine \"{}\"", routine.name),
            Some(&chat.id),
            None,
        );
        Ok(format!("Deleted the routine \"{}\".", routine.name))
    }

    fn list_routines(&self, chat_id: &str) -> Result<String, EngineError> {
        let view = self.view(chat_id)?;
        let records = self.inner.workspace.read_bot_records();
        Ok(render_routines(
            &view.bot,
            &records,
            &view.spaces,
            |id| view.device(id).to_string(),
            Local::now(),
        ))
    }

    fn save_routine(
        &self,
        bot: &Bot,
        chat_id: &str,
        args: p::SaveRoutineParams,
    ) -> Result<String, EngineError> {
        let workspace = &self.inner.workspace;
        let view = self.view(chat_id)?;
        let now = p::now_ms();
        let existing = match args.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => Some(
                workspace
                    .record::<BotRoutine>(p::KIND_BOT_ROUTINES, id)
                    .filter(|r| r.bot_id == bot.id)
                    .ok_or_else(|| {
                        EngineError::Other(format!("No routine {id}. Use list_routines."))
                    })?,
            ),
            None => None,
        };
        // A model or level left out keeps the routine's; "" clears it.
        let cleared_model = args.model.as_deref().is_some_and(|m| m.trim().is_empty());
        let model = args
            .model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        let thinking = match args.thinking.as_deref().map(str::trim) {
            None => existing.as_ref().and_then(|r| r.thinking),
            Some("") => None,
            Some(word) => Some(
                super::ChoiceArgs {
                    thinking: Some(word.to_string()),
                    ..Default::default()
                }
                .choice()
                .map_err(EngineError::Other)?
                .thinking
                .expect("a level was given"),
            ),
        };
        let fast = args.fast.or(existing.as_ref().and_then(|r| r.fast));
        let target = match args.project.as_deref().map(str::trim) {
            Some("") => RoutineTarget::Workspace,
            Some(project) => {
                let spaces = view.resolve_project(Some(project))?.unwrap_or_default();
                let [space_id] = spaces.as_slice() else {
                    return Err(EngineError::Other(format!(
                        "Several projects are named \"{project}\"; pass the project id."
                    )));
                };
                let previous = existing.as_ref().and_then(|r| match &r.target {
                    RoutineTarget::Project { worktree, .. } => Some(*worktree),
                    RoutineTarget::Workspace => None,
                });
                RoutineTarget::Project {
                    space_id: space_id.clone(),
                    worktree: args.worktree.or(previous).unwrap_or(false),
                    model: None,
                }
            }
            None => existing
                .as_ref()
                .map(|r| r.target.clone())
                .unwrap_or_default(),
        };
        // The model lives on the routine itself, whichever way it runs.
        let model = model.or_else(|| {
            existing
                .as_ref()
                .filter(|_| !cleared_model)
                .and_then(|r| r.chosen_model().map(str::to_string))
        });
        let target = match target {
            RoutineTarget::Project {
                space_id, worktree, ..
            } => RoutineTarget::Project {
                space_id,
                worktree,
                model: None,
            },
            other => other,
        };
        if let Some(space_id) = target.space_id() {
            if !bot.capabilities.coordinate {
                return Err(EngineError::Other(
                    "Running a routine in a project needs the workspace's Coordinate \
                     permission. Ask your owner to turn it on, or run it in this workspace."
                        .into(),
                ));
            }
            if view.space(Some(space_id)).is_none() {
                return Err(EngineError::Other("No such project.".into()));
            }
        }
        let topic_chat_id = if args.scope == Some(p::RoutineScope::Workspace)
            || args
                .topic_chat_id
                .as_deref()
                .is_some_and(|id| id.trim().is_empty())
        {
            None
        } else if args.scope == Some(p::RoutineScope::Topic) || args.topic_chat_id.is_some() {
            let target = args
                .topic_chat_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .unwrap_or(chat_id);
            if !super::topics::is_open_workspace_topic_chat(workspace, bot, target) {
                return Err(EngineError::Other(format!(
                    "Topic \"{target}\" isn't an open topic of this workspace."
                )));
            }
            Some(target.to_string())
        } else if matches!(args.schedule, Schedule::Once { .. }) {
            existing
                .as_ref()
                .and_then(|r| r.topic_chat_id.clone())
                .or_else(|| Some(chat_id.to_string()))
        } else {
            existing.as_ref().and_then(|r| r.topic_chat_id.clone())
        };
        let mut routine = BotRoutine {
            id: existing
                .as_ref()
                .map_or_else(new_id, |routine| routine.id.clone()),
            bot_id: bot.id.clone(),
            name: args.name,
            prompt: args.prompt,
            target,
            model,
            thinking,
            fast,
            schedule: args.schedule,
            enabled: args
                .enabled
                .or(existing.as_ref().map(|r| r.enabled))
                .unwrap_or(true),
            write_notes: args
                .write_notes
                .or(existing.as_ref().map(|r| r.write_notes))
                .unwrap_or(false),
            work_directly: args
                .work_directly
                .or(existing.as_ref().map(|r| r.work_directly))
                .unwrap_or(false),
            topic_chat_id,
            created_at: existing.as_ref().map_or(now, |r| r.created_at),
            updated_at: now,
            run_requested_at: None,
            run_note: None,
            last_seen_run_at: None,
            thread_chat_id: None,
            manual_chat_id: None,
            worktree_path: None,
            last_run: None,
            next_run_at: None,
        };
        // Before the clamp: a prompt over its cap is refused, not cut.
        routine.validate().map_err(EngineError::Other)?;
        routine.clamp();
        if matches!(routine.schedule, Schedule::Once { .. })
            && routine.schedule.next_after(&Local::now()).is_none()
        {
            return Err(EngineError::Other(
                "That time has already passed; pick a later one (list_routines shows the time \
                 now)."
                    .into(),
            ));
        }
        workspace.put_record(
            p::KIND_BOT_ROUTINES,
            &routine.id,
            &routine,
            Fields::ExceptClearing {
                drop: &[BotRoutine::HOST_FIELDS, BotRoutine::OWNER_CONTROL_FIELDS].concat(),
                clear: BotRoutine::OWNER_OPTIONAL_FIELDS,
            },
        )?;
        self.wake_schedule();
        let mut out = vec![format!(
            "Saved routine \"{}\" (id {}): {}{}.",
            routine.name,
            routine.id,
            routine.schedule.describe(),
            next_words(&routine.schedule, routine.enabled, Local::now()),
        )];
        let delivery = if routine.topic_chat_id.is_some() {
            "Its result is posted in its topic when a run ends."
        } else {
            "It is a standing workspace routine: its latest result appears quietly in Routines \
             without interrupting open topics."
        };
        out.push(match &routine.target {
            RoutineTarget::Workspace => format!(
                "It runs in the background as you, in its own thread. {delivery}"
            ),
            RoutineTarget::Project {
                space_id, worktree, ..
            } => {
                let space = view.space(Some(space_id));
                format!(
                    "It runs in the background as an ordinary session in {} on {}, {}; scheduled runs \
                     continue one session and Run now starts a fresh one. {delivery}",
                    space.map(super::prompt::space_name).unwrap_or_default(),
                    space
                        .map(|s| view.device(&s.device_id).to_string())
                        .unwrap_or_default(),
                    if *worktree {
                        "in its own worktree"
                    } else {
                        "in the project's checkout"
                    }
                )
            }
        });
        out.push("Questions and approvals wait for your owner in Needs you.".into());
        if routine.write_notes {
            out.push("It may write to your memory.".into());
        }
        if routine.work_directly {
            out.push(if bot.capabilities.work_directly {
                "It may run commands and edit files in your local projects; anything that \
                 needs approval waits for your owner."
                    .into()
            } else {
                "It asks to work directly, but your owner turned Work directly off for you, \
                 so it reads only."
                    .into()
            });
        }
        if !routine.enabled {
            out.push("It is turned off: it runs only when started by hand.".into());
        }
        if bot.paused {
            out.push(
                "This workspace is paused, so its routines are skipped until it resumes.".into(),
            );
        }
        Ok(out.join(" "))
    }
}

/// `", next Mon Oct 19 09:00"` for a job that will run on its own.
fn next_words(schedule: &Schedule, enabled: bool, now: DateTime<Local>) -> String {
    match schedule.next_after(&now).filter(|_| enabled) {
        Some(next) => format!(", next run {}", next.format("%a %b %-d %H:%M")),
        None => String::new(),
    }
}

/// Write one entry of the bot's activity log, pruning its oldest beyond
/// [`p::KEEP_ACTIVITY`]. Best-effort: the log never fails the action.
pub(super) fn record_activity(
    workspace: &WorkspaceHost,
    bot_id: &str,
    kind: ActivityKind,
    text: &str,
    chat_id: Option<&str>,
    space_id: Option<&str>,
) {
    let mut entry = BotActivity {
        id: new_id(),
        bot_id: bot_id.to_string(),
        at: p::now_ms(),
        kind,
        text: text.to_string(),
        chat_id: chat_id.map(str::to_string),
        work_id: None,
        space_id: space_id.map(str::to_string),
    };
    entry.clamp();
    if let Err(err) = workspace.put_record(p::KIND_BOT_ACTIVITY, &entry.id, &entry, Fields::All) {
        tracing::warn!(bot = %bot_id, error = %err, "bot activity write failed");
        return;
    }
    let mut mine: Vec<(i64, String)> = workspace
        .read_bot_records()
        .activity
        .into_iter()
        .filter(|a| a.bot_id == bot_id)
        .map(|a| (a.at, a.id))
        .collect();
    if mine.len() > p::KEEP_ACTIVITY {
        mine.sort();
        let over = mine.len() - p::KEEP_ACTIVITY;
        let stale: Vec<String> = mine.into_iter().take(over).map(|(_, id)| id).collect();
        workspace.delete_records(p::KIND_BOT_ACTIVITY, &stale);
    }
}

/// This track's tools a thread may call, beyond the read tools. A routine
/// thread is offered `write_note` whatever its routine says; the call checks
/// the routine (the allowlist is fixed before the routine row is read).
/// This track's tools a thread may call, beyond the read tools.
pub(super) fn memory_tools(marker: &BotChat, bot: Option<&Bot>) -> Vec<&'static str> {
    match bot {
        Some(_) => access(marker).tools(),
        None => Vec::new(),
    }
}

/// The `list_routines` answer: this bot's routines, each with where it
/// runs, its schedule, next run and last result.
pub(super) fn render_routines(
    bot: &Bot,
    records: &p::BotRecords,
    spaces: &[p::Space],
    device: impl Fn(&str) -> String,
    now: DateTime<Local>,
) -> String {
    let time = |ms: i64| {
        DateTime::<Utc>::from_timestamp_millis(ms)
            .map(|at| {
                at.with_timezone(&now.timezone())
                    .format("%a %b %-d %H:%M")
                    .to_string()
            })
            .unwrap_or_default()
    };
    let last = |run: Option<&p::RunRecord>| match run {
        None => "never run".to_string(),
        Some(run) => {
            let outcome = match run.outcome {
                p::RunOutcome::Running => "running",
                p::RunOutcome::Done => "done",
                p::RunOutcome::Failed => "failed",
                p::RunOutcome::Skipped => "skipped",
            };
            let summary = run
                .summary
                .as_deref()
                .map(|s| {
                    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
                    format!(": {}", p::clip(&line, 300))
                })
                .unwrap_or_default();
            format!("last run {} {outcome}{summary}", time(run.at))
        }
    };
    let next = |enabled: bool, schedule: &Schedule, at: Option<i64>| match at {
        Some(at) if enabled => format!("next {}", time(at)),
        _ if !enabled => "off".to_string(),
        _ if *schedule == Schedule::Manual => "runs by hand".to_string(),
        _ => "next run not planned yet".to_string(),
    };
    let mut out = vec![format!(
        "Times are {}'s local time (now {}).",
        device(&bot.host_device_id),
        now.format("%a %b %-d %H:%M")
    )];
    if bot.paused {
        out.push("This workspace is paused: its routines are skipped until it resumes.".into());
    }
    let mut routines: Vec<&BotRoutine> = records
        .routines
        .iter()
        .filter(|r| r.bot_id == bot.id)
        .collect();
    routines.sort_by(|a, b| a.name.cmp(&b.name));
    if routines.is_empty() {
        out.push("No routines yet.".into());
    } else {
        out.push("Routines:".into());
        for r in routines {
            let mut line = format!(
                "- \"{}\" (id {}) · {} · {} · {}",
                r.name,
                r.id,
                r.schedule.describe(),
                next(r.enabled, &r.schedule, r.next_run_at),
                last(r.last_run.as_ref())
            );
            line.push_str(&match &r.target {
                RoutineTarget::Workspace => " · runs as you".to_string(),
                RoutineTarget::Project {
                    space_id, worktree, ..
                } => {
                    let place = spaces.iter().find(|s| &s.id == space_id).map_or_else(
                        || "a project you can't see".to_string(),
                        |s| {
                            format!(
                                "{} on {}",
                                super::prompt::space_name(s),
                                device(&s.device_id)
                            )
                        },
                    );
                    let checkout = if *worktree {
                        "its own worktree"
                    } else {
                        "the project's checkout"
                    };
                    format!(" · a session in {place}, in {checkout}")
                }
            });
            let choice = r.session_choice();
            if !choice.is_empty() {
                line.push_str(&format!(" · runs on {}", choice.describe()));
            }
            if r.write_notes {
                line.push_str(" · writes memory");
            }
            if let Some(topic_chat_id) = &r.topic_chat_id {
                line.push_str(&format!(" · topic {topic_chat_id}"));
            }
            out.push(line);
        }
    }
    out.join("\n")
}
