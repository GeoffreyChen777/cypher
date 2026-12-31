//! Memory and routines against a real engine (docs/design/agent-bots.md
//! §7–§8): the notebook tools by origin, routines that run in their own
//! thread and post into the bot chat, failures, run-now, the pause switch,
//! and project routines that run as plain sessions (in their own worktree
//! when asked).

use crate::support;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::Notify;

use cypher_doc::MessagePart;
use cypher_engine::EngineCore;
use cypher_proto::{
    self as p, Bot, BotChat, BotOrigin, BotPost, BotRoutine, BotScope, BotThread, HarnessId,
    PermissionPrompt, PermissionPromptKind, ProjectGrant, RunOutcome, RunRequest, Schedule,
    UserInputQuestion,
};

use support::{TestHarness, bot_tool, mutate, wait_for};

/// What each run reached the harness with.
type Runs = Arc<Mutex<Vec<(RunRequest, Option<cypher_harness::BotRunEnv>)>>>;

/// A stand-in Pi: asks for an approval when the prompt says ASK, holds its
/// answer until `hold` is notified when it says HOLD, else answers
/// "Report: <last line of the prompt>".
fn harness(runs: Runs, hold: Arc<Notify>) -> TestHarness {
    TestHarness::new(HarnessId::Pi, "Scheduled", move |request, controls| {
        if controls.host.one_shot {
            return support::reply(HarnessId::Pi, &request, "title", "Title");
        }
        runs.lock()
            .unwrap()
            .push((request.clone(), controls.host.profile.bot().cloned()));
        if request.prompt.contains("HOLD") {
            let hold = hold.clone();
            let started =
                support::session_started(HarnessId::Pi, "mock-1", &request.cwd, "s", "a-1");
            let rest = futures::stream::once(async move {
                hold.notified().await;
                futures::stream::iter([support::text("Held answer."), support::done("s")].map(Ok))
            })
            .flatten();
            return Ok(futures::stream::iter([Ok(started)]).chain(rest).boxed());
        }
        if request.prompt.contains("ASK") {
            let answer = (controls.request_input)(vec![UserInputQuestion {
                id: "perm-1".into(),
                header: "Approval".into(),
                question: "Run this command outside the sandbox?".into(),
                options: vec!["Run once".into(), "Deny".into()],
                multi_select: false,
                permission: Some(PermissionPrompt {
                    kind: PermissionPromptKind::Escalate,
                    tool_call_id: None,
                    card: None,
                }),
                asked_by: None,
            }]);
            let started =
                support::session_started(HarnessId::Pi, "mock-1", &request.cwd, "s", "a-1");
            let rest = futures::stream::once(async move {
                let answers = answer.await.unwrap_or_default();
                if answers.is_empty() {
                    // Stop cancels the dialog, unlike an explicit Deny.
                    let mut done = support::done("s");
                    if let p::AgentEvent::Done { status, .. } = &mut done {
                        *status = p::DoneStatus::Interrupted;
                    }
                    return futures::stream::iter(vec![Ok(done)]);
                }
                let approved = answers
                    .iter()
                    .any(|answer| answer.question_id == "perm-1" && answer.labels == ["Run once"]);
                futures::stream::iter(
                    [
                        support::text(if approved {
                            "Approved command ran."
                        } else {
                            "Command denied; nothing ran."
                        }),
                        support::done("s"),
                    ]
                    .into_iter()
                    .map(Ok)
                    .collect::<Vec<_>>(),
                )
            })
            .flatten();
            return Ok(futures::stream::iter([Ok(started)]).chain(rest).boxed());
        }
        let first = request
            .prompt
            .lines()
            .last()
            .unwrap_or_default()
            .to_string();
        support::reply(HarnessId::Pi, &request, "sess", &format!("Report: {first}"))
    })
}

struct Rig {
    core: EngineCore,
    runs: Runs,
    hold: Arc<Notify>,
    dir: tempfile::TempDir,
}

/// An engine over `root/data` whose worktrees go under `root/worktrees`.
fn engine(root: &Path, runs: Runs, hold: Arc<Notify>) -> EngineCore {
    let core = support::engine_at(&root.join("data"), harness(runs, hold));
    core.repos.set_worktrees_root(root.join("worktrees"));
    core
}

/// One engine with a project "web".
async fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runs: Runs = Arc::default();
    let hold = Arc::new(Notify::new());
    let core = engine(&root, runs.clone(), hold.clone());
    let web = root.join("web");
    support::init_repo(&web, "hello\n").await;
    core.workspace
        .create_space("sp-web", &core.device_id, web.to_str().unwrap(), None, true)
        .unwrap();
    Rig {
        core,
        runs,
        hold,
        dir,
    }
}

async fn create_bot(core: &EngineCore, coordinate: bool) -> Bot {
    let client = cypher_rpc::memory_client(core.rpc_service());
    let value = client
        .call(
            cypher_rpc::methods::CREATE_BOT,
            serde_json::json!({
                "targetDeviceId": core.device_id,
                "name": "Bob",
                "scope": BotScope {
                    projects: ProjectGrant::Selected { space_ids: vec!["sp-web".into()] },
                    ..Default::default()
                },
                "capabilities": { "coordinate": coordinate },
            }),
        )
        .await
        .expect("CreateBot");
    serde_json::from_value(value).expect("a Bot")
}

fn routine_def(id: &str, bot: &Bot, prompt: &str, schedule: Schedule) -> BotRoutine {
    BotRoutine {
        id: id.into(),
        bot_id: bot.id.clone(),
        name: "Morning brief".into(),
        prompt: prompt.into(),
        target: p::RoutineTarget::Workspace,
        model: None,
        schedule,
        enabled: true,
        write_notes: false,
        work_directly: false,
        topic_chat_id: None,
        created_at: 0,
        updated_at: 0,
        run_requested_at: None,
        last_seen_run_at: None,
        thread_chat_id: None,
        manual_chat_id: None,
        worktree_path: None,
        last_run: None,
        next_run_at: None,
        thinking: None,
        fast: None,
        run_note: None,
    }
}

async fn save_routine(core: &EngineCore, routine: &BotRoutine) {
    mutate(
        core,
        serde_json::json!({ "op": "saveBotRoutine", "routine": routine }),
    )
    .await;
}

fn routine(core: &EngineCore, id: &str) -> BotRoutine {
    core.workspace
        .record(p::KIND_BOT_ROUTINES, id)
        .expect("the routine row")
}

fn last_outcome(core: &EngineCore, id: &str) -> Option<RunOutcome> {
    routine(core, id).last_run.map(|run| run.outcome)
}

async fn waiting_approval(core: &EngineCore, id: &str) -> (String, String) {
    wait_for(
        || {
            routine(core, id)
                .last_run
                .as_ref()
                .and_then(|run| run.chat_id.as_deref())
                .is_some_and(|chat| {
                    support::status(core, chat) == Some(p::SessionStatus::AwaitingInput)
                })
        },
        "routine awaiting its owner's approval",
    )
    .await;
    let run = routine(core, id).last_run.unwrap();
    assert_eq!(run.outcome, RunOutcome::Running);
    let chat = run.chat_id.unwrap();
    let request = support::wait_for_some("approval card", || {
        support::entries(core, &chat)
            .into_iter()
            .flat_map(|e| e.parts)
            .find_map(|part| match part {
                MessagePart::Input {
                    request_id,
                    resolved: false,
                    ..
                } => Some(request_id),
                _ => None,
            })
    })
    .await;
    (chat, request)
}

fn answer_approval(core: &EngineCore, chat: &str, request_id: String, label: &str) {
    core.doc_host
        .queue_command(
            chat,
            cypher_doc::SessionCommandPayload::RespondInput {
                request_id,
                answers: vec![p::UserInputAnswer {
                    question_id: "perm-1".into(),
                    labels: vec![label.into()],
                }],
            },
        )
        .unwrap();
}

/// Scheduled workspace and project runs both wait without overlapping a
/// later slot, and an explicit answer (approval or denial) is delivered once.
#[tokio::test(flavor = "multi_thread")]
async fn scheduled_approvals_wait_without_starting_another_run() {
    let Rig {
        core,
        runs,
        dir: _dir,
        ..
    } = rig().await;
    let bot = create_bot(&core, true).await;
    for (id, project, label) in [
        ("workspace-approve", false, "Run once"),
        ("workspace-deny", false, "Deny"),
        ("project-approve", true, "Run once"),
        ("project-deny", true, "Deny"),
    ] {
        let mut def = routine_def(
            id,
            &bot,
            "ASK before a scheduled command",
            Schedule::Interval { minutes: 15 },
        );
        if project {
            def.target = p::RoutineTarget::Project {
                space_id: "sp-web".into(),
                worktree: false,
                model: None,
            };
        }
        save_routine(&core, &def).await;
        wait_for(
            || routine(&core, id).next_run_at.is_some(),
            "the scheduled routine to be planned",
        )
        .await;
        core.workspace
            .put_record(
                p::KIND_BOT_ROUTINES,
                id,
                &serde_json::json!({ "nextRunAt": p::now_ms() - 1 }),
                cypher_engine::RecordFields::All,
            )
            .unwrap();
        core.bots.schedule_now().await;
        let (chat, request) = waiting_approval(&core, id).await;
        let run = routine(&core, id).last_run.unwrap();
        assert!(!run.manual);
        assert!(run.summary.is_none());
        let started = runs.lock().unwrap().len();
        assert!(
            !runs.lock().unwrap().last().unwrap().0.auto_approve,
            "waiting for approval must not turn on auto-approve"
        );
        core.workspace
            .put_record(
                p::KIND_BOT_ROUTINES,
                id,
                &serde_json::json!({ "nextRunAt": p::now_ms() - 1 }),
                cypher_engine::RecordFields::All,
            )
            .unwrap();
        core.bots.schedule_now().await;
        assert_eq!(routine(&core, id).last_run, Some(run));
        assert!(routine(&core, id).next_run_at.unwrap() > p::now_ms());
        assert_eq!(
            runs.lock().unwrap().len(),
            started,
            "no overlapping scheduled run"
        );
        assert_eq!(
            core.workspace
                .read_bot_records()
                .needs_you(&bot.id, |id| support::status(&core, id)
                    == Some(p::SessionStatus::AwaitingInput)),
            vec![p::NeedsYou::Asking {
                chat_id: chat.clone(),
                work_id: None
            }],
        );
        answer_approval(&core, &chat, request, label);
        wait_for(
            || last_outcome(&core, id) == Some(RunOutcome::Done),
            "scheduled run finishes after answer",
        )
        .await;
        assert_eq!(
            routine(&core, id).last_run.unwrap().summary.as_deref(),
            Some(if label == "Run once" {
                "Approved command ran."
            } else {
                "Command denied; nothing ran."
            })
        );
        assert!(
            core.workspace
                .read_bot_records()
                .needs_you(&bot.id, |id| support::status(&core, id)
                    == Some(p::SessionStatus::AwaitingInput))
                .is_empty()
        );
        assert!(
            !support::entries(&core, &chat)
                .iter()
                .flat_map(|e| &e.parts)
                .any(|part| matches!(
                    part,
                    MessagePart::Input {
                        resolved: false,
                        ..
                    }
                ))
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_routine_waiting_for_approval_retires_its_question() {
    let Rig {
        core, dir: _dir, ..
    } = rig().await;
    let bot = create_bot(&core, false).await;
    save_routine(
        &core,
        &routine_def("stop-ask", &bot, "ASK before a command", Schedule::Manual),
    )
    .await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": "stop-ask" }),
    )
    .await;
    let (chat, _) = waiting_approval(&core, "stop-ask").await;
    core.sessions.interrupt(&chat).await.unwrap();
    wait_for(
        || last_outcome(&core, "stop-ask") == Some(RunOutcome::Failed),
        "stopped routine settles",
    )
    .await;
    // The question is retired: nothing asks, so nothing is listed (the
    // routine's session stays a Needs you item only while it asks).
    let sessions = core.workspace.read_sessions().unwrap();
    let asks = |id: &str| {
        sessions
            .iter()
            .any(|s| s.chat_id == id && s.asking.is_some())
    };
    assert!(!asks(&chat));
    assert!(
        core.workspace
            .read_bot_records()
            .needs_you(&bot.id, asks)
            .is_empty()
    );
    assert!(
        !support::entries(&core, &chat)
            .iter()
            .flat_map(|e| &e.parts)
            .any(|part| matches!(
                part,
                MessagePart::Input {
                    resolved: false,
                    ..
                }
            ))
    );
}

/// The post parts in a bot chat, with who posted them.
fn posts(core: &EngineCore, chat_id: &str) -> Vec<(String, BotPost)> {
    support::entries(core, chat_id)
        .into_iter()
        .flat_map(|e| e.parts)
        .filter_map(|part| match part {
            MessagePart::Post { text, from, .. } => Some((text, from)),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_due_routine_runs_in_its_thread_and_posts_to_the_bot_chat() {
    let Rig {
        core,
        runs,
        dir: _dir,
        ..
    } = rig().await;
    let bot = create_bot(&core, false).await;
    let mut def = routine_def(
        "r-brief",
        &bot,
        "Tell me what's stuck.",
        Schedule::Interval { minutes: 60 },
    );
    def.model = Some("pi/routine-model".into());
    def.topic_chat_id = Some(bot.chat_id.clone());
    save_routine(&core, &def).await;

    // The host plans the next run as soon as the routine exists.
    wait_for(
        || routine(&core, "r-brief").next_run_at.is_some(),
        "the next run to be planned",
    )
    .await;
    let planned = routine(&core, "r-brief").next_run_at.unwrap();
    assert!(planned > p::now_ms() + 50 * 60_000, "an hour from now");

    // Due now (a slot the device slept through).
    let due = serde_json::json!({ "nextRunAt": p::now_ms() - 60_000 });
    core.workspace
        .update_record(
            p::KIND_BOT_ROUTINES,
            "r-brief",
            due.as_object().unwrap().clone(),
        )
        .unwrap();
    wait_for(
        || last_outcome(&core, "r-brief") == Some(RunOutcome::Done),
        "the routine run to finish",
    )
    .await;

    let done = routine(&core, "r-brief");
    let thread_id = done.thread_chat_id.clone().expect("its thread");
    let run = done.last_run.clone().unwrap();
    assert_eq!(run.chat_id.as_deref(), Some(thread_id.as_str()));
    assert_eq!(
        run.summary.as_deref(),
        Some("Report: Tell me what's stuck.")
    );
    assert!(
        done.next_run_at.unwrap() > p::now_ms() + 50 * 60_000,
        "the rest is skipped: the next run is planned from now"
    );

    // The thread: hidden, origin routine, in the bot's folder.
    let thread = core.workspace.chat(&thread_id).unwrap().unwrap();
    assert_eq!(
        thread.bot,
        Some(BotChat::thread(
            &bot.id,
            BotOrigin::Routine,
            BotThread::Routine {
                routine_id: "r-brief".into()
            }
        ))
    );
    assert_eq!(thread.title.as_deref(), Some("Morning brief"));
    let bot_chat = core.workspace.chat(&bot.chat_id).unwrap().unwrap();
    assert_eq!(thread.cwd, bot_chat.cwd);
    assert_eq!(thread.device_id, core.device_id);
    let (request, env) = runs
        .lock()
        .unwrap()
        .iter()
        .find(|(r, _)| r.prompt.contains("Tell me what's stuck."))
        .cloned()
        .expect("the run reached the harness");
    assert!(
        request.prompt.starts_with("Routine \"Morning brief\" · "),
        "{}",
        request.prompt
    );
    assert_eq!(
        request.model.as_deref(),
        Some("pi/routine-model"),
        "the routine's model"
    );
    let env = env.expect("a bot run");
    assert_eq!(env.origin, BotOrigin::Routine);
    assert!(env.tools.iter().any(|t| t == "memory"));
    assert!(!env.tools.iter().any(|t| t == "save_routine"));

    // Its output lands in the bot chat as a post attributed to the routine.
    wait_for(|| !posts(&core, &bot.chat_id).is_empty(), "the post").await;
    let posted = posts(&core, &bot.chat_id);
    assert_eq!(
        posted,
        vec![(
            "Report: Tell me what's stuck.".to_string(),
            BotPost::Routine {
                routine_id: "r-brief".into(),
                name: "Morning brief".into(),
                outcome: RunOutcome::Done,
                run_at: run.at,
                thread_chat_id: Some(thread_id.clone()),
                // The card shows when the run ended, not when it was posted.
                ended_at: Some(run.ended_at.expect("the run ended")),
            }
        )]
    );
    let activity = core.workspace.read_bot_records().activity;
    assert!(
        activity
            .iter()
            .any(|a| a.kind == p::ActivityKind::RoutineRan
                && a.bot_id == bot.id
                && a.chat_id.as_deref() == Some(thread_id.as_str())),
        "{activity:?}"
    );
    // The workspace's agent is told, in a turn of its own: the message the
    // chat keeps is a bracketed headline, and the agent's copy carries the
    // output and asks for a short answer.
    let event_id = format!("bot-event-routine-r-brief-{}", run.at);
    wait_for(
        || {
            support::entries(&core, &bot.chat_id)
                .iter()
                .any(|e| e.id == event_id)
        },
        "the notice turn",
    )
    .await;
    let entries = support::entries(&core, &bot.chat_id);
    let post_ix = entries
        .iter()
        .position(|e| {
            e.parts
                .iter()
                .any(|p| matches!(p, MessagePart::Post { .. }))
        })
        .unwrap();
    let event_ix = entries.iter().position(|e| e.id == event_id).unwrap();
    assert!(
        post_ix < event_ix,
        "the card stands before the agent's turn"
    );
    assert!(matches!(
        &entries[event_ix].parts[..],
        [MessagePart::Text { text, .. }] if text == "[Routine \"Morning brief\" finished]"
    ));
    let notice_runs = || -> Vec<String> {
        runs.lock()
            .unwrap()
            .iter()
            .map(|(r, _)| r.prompt.clone())
            .filter(|prompt| prompt.starts_with("[Routine \"Morning brief\" finished]"))
            .collect()
    };
    wait_for(|| !notice_runs().is_empty(), "the agent's turn").await;
    let told = notice_runs().remove(0);
    assert!(
        told.starts_with("[Routine \"Morning brief\" finished]\n\nReport: Tell me what's stuck."),
        "{told}"
    );
    assert!(told.contains("one or two sentences"), "{told}");
    // One post and one turn per run, however many passes look at it.
    core.bots.schedule_now().await;
    core.bots.schedule_now().await;
    assert_eq!(posts(&core, &bot.chat_id).len(), 1);
    assert_eq!(notice_runs().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn run_now_waits_for_approval_and_the_pause_switch() {
    let Rig {
        core, dir: _dir, ..
    } = rig().await;
    let bot = create_bot(&core, false).await;
    // A manual run waits for a real answer and is discoverable in Needs you.
    let mut asking = routine_def("r-ask", &bot, "ASK before cleaning up", Schedule::Manual);
    asking.topic_chat_id = Some(bot.chat_id.clone());
    save_routine(&core, &asking).await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": "r-ask" }),
    )
    .await;
    let (chat, request) = waiting_approval(&core, "r-ask").await;
    assert_eq!(routine(&core, "r-ask").next_run_at, None, "manual");
    let records = core.workspace.read_bot_records();
    assert_eq!(
        records.needs_you(&bot.id, |id| id == chat),
        vec![p::NeedsYou::Asking {
            chat_id: chat.clone(),
            work_id: None,
        }]
    );
    assert!(
        posts(&core, &bot.chat_id).is_empty(),
        "no result before approval"
    );
    answer_approval(&core, &chat, request, "Run once");
    wait_for(
        || last_outcome(&core, "r-ask") == Some(RunOutcome::Done),
        "approved run finishes",
    )
    .await;
    let reason = "Approved command ran.";
    wait_for(
        || {
            posts(&core, &bot.chat_id).iter().any(|(text, from)| {
                text == reason
                    && matches!(
                        from,
                        BotPost::Routine {
                            outcome: RunOutcome::Done,
                            ..
                        }
                    )
            })
        },
        "the result posted to the workspace chat",
    )
    .await;

    // Paused: a requested run is recorded as skipped and never starts.
    mutate(
        &core,
        serde_json::json!({ "op": "setBotPaused", "botId": bot.id, "paused": true }),
    )
    .await;
    let quiet = routine_def("r-quiet", &bot, "Summarize the week", Schedule::Manual);
    save_routine(&core, &quiet).await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": "r-quiet" }),
    )
    .await;
    wait_for(
        || last_outcome(&core, "r-quiet") == Some(RunOutcome::Skipped),
        "the paused run to be skipped",
    )
    .await;
    let skipped = routine(&core, "r-quiet");
    assert_eq!(
        skipped.last_run.unwrap().summary.as_deref(),
        Some("Skipped: the workspace is paused.")
    );
    assert!(
        skipped.thread_chat_id.is_none() && skipped.manual_chat_id.is_none(),
        "no session, no run"
    );

    // Resumed, a new request runs.
    mutate(
        &core,
        serde_json::json!({ "op": "setBotPaused", "botId": bot.id, "paused": false }),
    )
    .await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": "r-quiet" }),
    )
    .await;
    wait_for(
        || last_outcome(&core, "r-quiet") == Some(RunOutcome::Done),
        "the resumed run",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_routine_runs_as_a_plain_session_in_its_own_worktree() {
    let Rig {
        core, runs, dir, ..
    } = rig().await;
    let bot = create_bot(&core, true).await;
    let saved = bot_tool(
        &core,
        &bot.chat_id,
        "save_routine",
        serde_json::json!({
            "project": "web",
            "name": "Nightly tests",
            "prompt": "Run the tests and fix anything flaky",
            "schedule": { "kind": "interval", "minutes": 60 },
            "scope": "topic",
            "worktree": true,
        }),
    )
    .await;
    assert!(saved.contains("an ordinary session in web"), "{saved}");
    let id = core.workspace.read_bot_records().routines[0].id.clone();
    assert_eq!(
        routine(&core, &id).target,
        p::RoutineTarget::Project {
            space_id: "sp-web".into(),
            worktree: true,
            model: None,
        }
    );

    // Run now: a fresh session in the project, hidden, run as a plain one.
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": id }),
    )
    .await;
    wait_for(
        || last_outcome(&core, &id) == Some(RunOutcome::Done),
        "the manual run",
    )
    .await;
    let first = routine(&core, &id);
    let run = first.last_run.clone().unwrap();
    assert!(run.manual);
    let manual = first.manual_chat_id.clone().expect("its manual session");
    assert_eq!(run.chat_id.as_deref(), Some(manual.as_str()));
    assert!(first.thread_chat_id.is_none(), "no scheduled run yet");
    let session = core.workspace.chat(&manual).unwrap().unwrap();
    assert_eq!(session.space_id.as_deref(), Some("sp-web"));
    assert_eq!(
        session.bot,
        Some(BotChat::thread(
            &bot.id,
            BotOrigin::Routine,
            BotThread::RoutineSession {
                routine_id: id.clone()
            }
        ))
    );
    let worktrees = dir.path().canonicalize().unwrap().join("worktrees");
    let cwd = session.cwd.clone().unwrap();
    assert!(Path::new(&cwd).starts_with(&worktrees), "{cwd}");
    let (request, env) = runs
        .lock()
        .unwrap()
        .iter()
        .find(|(r, _)| r.prompt.contains("Run the tests"))
        .cloned()
        .expect("the run reached the harness");
    assert!(env.is_none(), "a plain session, not a workspace thread");
    assert_eq!(request.cwd, cwd);
    assert!(
        request
            .prompt
            .starts_with("This is a background run of the routine \"Nightly tests\""),
        "the agent is told this is a background routine: {}",
        request.prompt
    );
    assert!(
        request
            .prompt
            .contains("pause this run until your owner answers in Needs you")
    );
    let shown = support::entries(&core, &manual)
        .into_iter()
        .flat_map(|e| e.parts)
        .find_map(|part| match part {
            MessagePart::Text { text, .. } => Some(text),
            _ => None,
        })
        .expect("the run's prompt in the session");
    assert!(shown.starts_with("Routine \"Nightly tests\" · "), "{shown}");
    wait_for(
        || routine(&core, &id).worktree_path.as_deref() == Some(cwd.as_str()),
        "the routine to keep its worktree",
    )
    .await;
    wait_for(
        || {
            posts(&core, &bot.chat_id).iter().any(|(_, from)| {
                matches!(from, BotPost::Routine { thread_chat_id: Some(chat), .. } if *chat == manual)
            })
        },
        "the result posted to the workspace chat",
    )
    .await;

    // Run now again: another fresh session in the same worktree; the last
    // manual one is deleted.
    tokio::time::sleep(Duration::from_millis(5)).await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": id }),
    )
    .await;
    wait_for(
        || {
            routine(&core, &id)
                .manual_chat_id
                .is_some_and(|chat| chat != manual)
                && last_outcome(&core, &id) == Some(RunOutcome::Done)
        },
        "the second manual run",
    )
    .await;
    let second = routine(&core, &id).manual_chat_id.unwrap();
    // The last manual run's session is replaced (removed as its own step).
    wait_for(
        || core.workspace.chat(&manual).unwrap().is_none(),
        "the last manual run's session to be removed",
    )
    .await;
    let again = core.workspace.chat(&second).unwrap().unwrap();
    assert_eq!(
        again.cwd.as_deref(),
        Some(cwd.as_str()),
        "the same worktree"
    );

    // Scheduled runs continue one standing session.
    let due = || {
        let fields = serde_json::json!({ "nextRunAt": p::now_ms() - 60_000 });
        core.workspace
            .update_record(
                p::KIND_BOT_ROUTINES,
                &id,
                fields.as_object().unwrap().clone(),
            )
            .unwrap();
    };
    due();
    wait_for(
        || {
            let r = routine(&core, &id);
            r.thread_chat_id.is_some()
                && r.last_run
                    .is_some_and(|run| !run.manual && run.outcome == RunOutcome::Done)
        },
        "the scheduled run",
    )
    .await;
    let standing = routine(&core, &id).thread_chat_id.unwrap();
    assert_ne!(standing, second);
    let at = routine(&core, &id).last_run.unwrap().at;
    tokio::time::sleep(Duration::from_millis(5)).await;
    due();
    wait_for(
        || {
            routine(&core, &id)
                .last_run
                .is_some_and(|run| run.at > at && run.outcome == RunOutcome::Done)
        },
        "the next scheduled run",
    )
    .await;
    let after = routine(&core, &id);
    assert_eq!(after.thread_chat_id.as_deref(), Some(standing.as_str()));
    assert_eq!(
        after.last_run.unwrap().chat_id.as_deref(),
        Some(standing.as_str())
    );
    assert_eq!(
        core.workspace
            .chat(&standing)
            .unwrap()
            .unwrap()
            .cwd
            .as_deref(),
        Some(cwd.as_str())
    );
    assert!(
        core.workspace.chat(&second).unwrap().is_some(),
        "scheduled runs leave the manual one"
    );
    let schedule = bot_tool(&core, &bot.chat_id, "list_routines", serde_json::json!({})).await;
    assert!(
        schedule.contains("a session in web on") && schedule.contains("its own worktree"),
        "{schedule}"
    );

    // Deleting the routine deletes its sessions.
    mutate(
        &core,
        serde_json::json!({ "op": "deleteBotRoutine", "routineId": id }),
    )
    .await;
    assert!(core.workspace.chat(&standing).unwrap().is_none());
    assert!(core.workspace.chat(&second).unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn project_routines_need_coordinate_and_wait_for_approval() {
    let Rig {
        core, dir: _dir, ..
    } = rig().await;
    let client = cypher_rpc::memory_client(core.rpc_service());

    // Without Coordinate, neither the agent nor the owner can make one.
    let reader = create_bot(&core, false).await;
    let refused = client
        .call(
            cypher_rpc::methods::BOT_TOOL,
            serde_json::json!({
                "chatId": reader.chat_id,
                "tool": "save_routine",
                "args": {
                    "project": "web",
                    "name": "Cleanup",
                    "prompt": "Delete the build folder",
                    "schedule": { "kind": "manual" },
                },
            }),
        )
        .await;
    let text = match refused {
        Ok(reply) => reply["text"].as_str().unwrap_or_default().to_string(),
        Err(err) => err.to_string(),
    };
    assert!(text.contains("Coordinate"), "{text}");
    let mut def = routine_def(
        "r-clean",
        &reader,
        "ASK to delete the build folder",
        Schedule::Manual,
    );
    def.target = p::RoutineTarget::Project {
        space_id: "sp-web".into(),
        worktree: false,
        model: None,
    };
    let owner = client
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({ "op": "saveBotRoutine", "routine": def }),
        )
        .await;
    assert!(
        owner.is_err_and(|err| err.to_string().contains("Coordinate")),
        "the owner op refuses it too"
    );

    // With it, a run waits in the project's checkout, retaining permission control.
    let bot = create_bot(&core, true).await;
    def.bot_id = bot.id.clone();
    save_routine(&core, &def).await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": "r-clean" }),
    )
    .await;
    let (session, request) = waiting_approval(&core, "r-clean").await;
    let web = core.workspace.space("sp-web").unwrap().unwrap();
    assert_eq!(
        core.workspace.chat(&session).unwrap().unwrap().cwd,
        Some(web.path.clone()),
        "the project's checkout"
    );
    let parts: Vec<MessagePart> = support::entries(&core, &session)
        .into_iter()
        .flat_map(|e| e.parts)
        .collect();
    assert!(
        parts.iter().any(|p| matches!(
            p,
            MessagePart::Input {
                resolved: false,
                ..
            }
        )),
        "an approval card waits in the session: {parts:?}"
    );
    answer_approval(&core, &session, request, "Deny");
    wait_for(
        || last_outcome(&core, "r-clean") == Some(RunOutcome::Done),
        "denied run finishes safely",
    )
    .await;
    assert_eq!(
        routine(&core, "r-clean")
            .last_run
            .unwrap()
            .summary
            .as_deref(),
        Some("Command denied; nothing ran.")
    );

    // Pausing the workspace skips its project routines too.
    mutate(
        &core,
        serde_json::json!({ "op": "setBotPaused", "botId": bot.id, "paused": true }),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": "r-clean" }),
    )
    .await;
    wait_for(
        || last_outcome(&core, "r-clean") == Some(RunOutcome::Skipped),
        "the paused run to be skipped",
    )
    .await;
}

/// A routine that finishes while the owner's turn is running posts after
/// that turn, never into it.
#[tokio::test(flavor = "multi_thread")]
async fn a_post_waits_for_the_bot_chats_turn() {
    let Rig {
        core,
        hold,
        dir: _dir,
        ..
    } = rig().await;
    let bot = create_bot(&core, false).await;
    let cwd = core
        .workspace
        .chat(&bot.chat_id)
        .unwrap()
        .unwrap()
        .cwd
        .unwrap();
    core.doc_host
        .queue_command(
            &bot.chat_id,
            cypher_doc::SessionCommandPayload::Run {
                request: RunRequest {
                    cwd,
                    ..support::run_request("HOLD while I think")
                },
                message_id: "owner-1".into(),
                agent_prompt: None,
            },
        )
        .unwrap();
    wait_for(
        || support::status(&core, &bot.chat_id) == Some(p::SessionStatus::Working),
        "the owner's turn",
    )
    .await;

    let mut busy = routine_def("r-busy", &bot, "Anything new?", Schedule::Manual);
    busy.topic_chat_id = Some(bot.chat_id.clone());
    save_routine(&core, &busy).await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": "r-busy" }),
    )
    .await;
    wait_for(
        || last_outcome(&core, "r-busy") == Some(RunOutcome::Done),
        "the routine run",
    )
    .await;
    // The routine host posts in its pass: one that runs now, after the run
    // settled, holds the post while the bot chat's turn goes on.
    core.bots.schedule_now().await;
    assert!(posts(&core, &bot.chat_id).is_empty(), "held for the turn");

    hold.notify_one();
    wait_for(|| posts(&core, &bot.chat_id).len() == 1, "the post").await;
    let entries = support::entries(&core, &bot.chat_id);
    let answer = entries
        .iter()
        .position(|e| {
            e.parts
                .iter()
                .any(|p| matches!(p, MessagePart::Text { text, .. } if text == "Held answer."))
        })
        .expect("the owner's answer");
    let post = entries
        .iter()
        .position(|e| {
            e.parts
                .iter()
                .any(|p| matches!(p, MessagePart::Post { .. }))
        })
        .unwrap();
    assert!(answer < post, "the post follows the turn");
}

/// A run cut off by an engine shutdown is settled by the next engine
/// instead of staying "running" forever.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_cut_off_by_a_restart_settles_on_the_next_start() {
    let Rig {
        core,
        runs,
        hold,
        dir,
    } = rig().await;
    let root = dir.path().canonicalize().unwrap();
    let bot = create_bot(&core, false).await;
    save_routine(
        &core,
        &routine_def("r-cut", &bot, "HOLD the summary", Schedule::Manual),
    )
    .await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": "r-cut" }),
    )
    .await;
    wait_for(
        || {
            routine(&core, "r-cut")
                .manual_chat_id
                .is_some_and(|t| support::status(&core, &t) == Some(p::SessionStatus::Working))
        },
        "the routine run to start",
    )
    .await;
    core.shutdown().await;
    drop(core);
    let core = engine(&root, runs.clone(), hold.clone());
    core.bots.schedule_now().await;
    assert_eq!(wait_for_settled(&core, "r-cut").await, RunOutcome::Failed);
    // The old engine may have settled it while shutting down; a crash
    // leaves the row saying "running". The new engine settles that too.
    let mut crashed = routine(&core, "r-cut").last_run.unwrap();
    crashed.outcome = RunOutcome::Running;
    crashed.ended_at = None;
    crashed.summary = None;
    let fields = serde_json::json!({ "lastRun": crashed });
    core.workspace
        .update_record(
            p::KIND_BOT_ROUTINES,
            "r-cut",
            fields.as_object().unwrap().clone(),
        )
        .unwrap();
    assert_eq!(wait_for_settled(&core, "r-cut").await, RunOutcome::Failed);
    let run = routine(&core, "r-cut").last_run.unwrap();
    assert!(run.summary.is_some_and(|s| !s.is_empty()));
    core.shutdown().await;
}

/// Scheduler passes until the routine's run has settled; its outcome.
async fn run_to_its_end(core: &EngineCore, id: &str) -> RunOutcome {
    let deadline = tokio::time::Instant::now() + support::WAIT_BUDGET;
    loop {
        core.bots.schedule_now().await;
        if let Some(outcome) = last_outcome(core, id).filter(|o| *o != RunOutcome::Running) {
            return outcome;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for the routine's run to settle"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_for_settled(core: &EngineCore, id: &str) -> RunOutcome {
    let mut outcome = None;
    wait_for(
        || {
            outcome = last_outcome(core, id).filter(|o| *o != RunOutcome::Running);
            outcome.is_some()
        },
        "the cut-off run to settle",
    )
    .await;
    outcome.unwrap()
}

/// A routine granted Work directly gets Pi's own tools and the bot's local
/// checkouts as roots, but only while the bot itself works directly.
#[tokio::test(flavor = "multi_thread")]
async fn a_routine_granted_work_directly_runs_with_pi_tools() {
    let rig = rig().await;
    let core = &rig.core;
    let bot: Bot = serde_json::from_value(
        cypher_rpc::memory_client(core.rpc_service())
            .call(
                cypher_rpc::methods::CREATE_BOT,
                serde_json::json!({
                    "targetDeviceId": core.device_id,
                    "name": "Tester",
                    "scope": BotScope {
                        projects: ProjectGrant::Selected { space_ids: vec!["sp-web".into()] },
                        ..Default::default()
                    },
                    "capabilities": { "workDirectly": true },
                }),
            )
            .await
            .expect("CreateBot"),
    )
    .unwrap();
    let mut routine = routine_def("r-tests", &bot, "Run the tests", Schedule::Manual);
    routine.work_directly = true;
    save_routine(core, &routine).await;
    let thread = cypher_proto::Chat {
        bot: Some(cypher_proto::BotChat::thread(
            bot.id.clone(),
            cypher_proto::BotOrigin::Routine,
            cypher_proto::BotThread::Routine {
                routine_id: "r-tests".into(),
            },
        )),
        ..core.workspace.chat(&bot.chat_id).unwrap().unwrap()
    };
    let env = cypher_engine::bots::profile::bot_env(&core.workspace, &thread).unwrap();
    assert!(env.tools.iter().any(|t| t == "bash"), "{:?}", env.tools);
    assert!(!env.workspace_roots.is_empty());
    assert!(env.system_prompt.contains("This routine may run commands"));
    // Not granted: read tools only.
    routine.work_directly = false;
    save_routine(core, &routine).await;
    let env = cypher_engine::bots::profile::bot_env(&core.workspace, &thread).unwrap();
    assert!(!env.tools.iter().any(|t| t == "bash"), "{:?}", env.tools);
    assert!(env.workspace_roots.is_empty());
}

/// commands.md §16 (3): a workspace routine's thread (no project) runs on
/// Pi with `ask_user`, as a project routine's session and a Claude routine
/// thread do: its questions wait for the owner in Needs you. An
/// orchestration thread, which nobody watches, gets none.
#[tokio::test(flavor = "multi_thread")]
async fn a_routine_thread_may_ask_its_owner() {
    let Rig {
        core,
        runs,
        dir: _dir,
        ..
    } = rig().await;
    let bot = create_bot(&core, false).await;
    save_routine(
        &core,
        &routine_def("r-q", &bot, "Ask me which folder.", Schedule::Manual),
    )
    .await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": "r-q" }),
    )
    .await;
    wait_for(
        || last_outcome(&core, "r-q") == Some(RunOutcome::Done),
        "the routine run to finish",
    )
    .await;
    let thread = routine(&core, "r-q").last_run.unwrap().chat_id.unwrap();
    let marker = core.workspace.chat(&thread).unwrap().unwrap().bot.unwrap();
    assert_eq!(
        marker.thread,
        BotThread::Routine {
            routine_id: "r-q".into()
        },
        "a workspace routine's own thread"
    );
    let env = runs
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(request, _)| request.prompt.contains("Ask me which folder."))
        .and_then(|(_, env)| env.clone())
        .expect("the run reached Pi as a bot thread");
    assert!(env.tools.iter().any(|t| t == "ask_user"), "{:?}", env.tools);
    assert!(cypher_engine::bots::profile::may_ask_owner(&marker));
    // An orchestration thread is unattended: no question tool.
    let work = BotChat::thread(
        &bot.id,
        BotOrigin::Owner,
        BotThread::Work {
            work_id: "w".into(),
        },
    );
    assert!(!cypher_engine::bots::profile::may_ask_owner(&work));
    assert!(
        !cypher_engine::bots::profile::tools_for(&work, Some(&bot))
            .iter()
            .any(|t| t == "ask_user")
    );
}

/// "Remind me tomorrow morning…" is a once routine: saved for that time,
/// refused for a time already past, and listed as running once.
#[tokio::test(flavor = "multi_thread")]
async fn a_reminder_is_a_routine_that_runs_once() {
    let Rig {
        core, dir: _dir, ..
    } = rig().await;
    let bot = create_bot(&core, false).await;
    let tomorrow = (chrono::Local::now() + chrono::Duration::days(1))
        .format("%Y-%m-%dT09:00")
        .to_string();
    let saved = bot_tool(
        &core,
        &bot.chat_id,
        "save_routine",
        serde_json::json!({
            "name": "Review reminder",
            "prompt": "Remind your owner to review the code in web.",
            "schedule": { "kind": "once", "at": tomorrow },
        }),
    )
    .await;
    assert!(saved.contains("Once, "), "{saved}");
    assert!(saved.contains("next run"), "{saved}");
    let past = bot_tool(
        &core,
        &bot.chat_id,
        "save_routine",
        serde_json::json!({
            "name": "Too late",
            "prompt": "x",
            "schedule": { "kind": "once", "at": "2020-01-01T09:00" },
        }),
    )
    .await;
    assert!(past.contains("already passed"), "{past}");
    core.bots.schedule_now().await;
    let routines = core.workspace.read_bot_records().routines;
    assert_eq!(routines.len(), 1);
    let at = cypher_proto::Schedule::Once { at: tomorrow }
        .once_at(&chrono::Local)
        .unwrap()
        .timestamp_millis();
    assert_eq!(routines[0].next_run_at, Some(at));
}

/// What the owner can do from a routine's or a work item's page, the agent
/// can do when asked in the workspace chat: run a routine now, delete one,
/// stop running work; and read back its own activity. Other threads can't,
/// and after another workspace's answer each waits for the owner.
#[tokio::test(flavor = "multi_thread")]
async fn the_workspace_chat_runs_deletes_and_stops_what_the_owner_could() {
    let Rig {
        core, dir: _dir, ..
    } = rig().await;
    let bot = create_bot(&core, true).await;
    let mut r1 = routine_def("r1", &bot, "Tell me what's stuck.", Schedule::Manual);
    r1.topic_chat_id = Some(bot.chat_id.clone());
    save_routine(&core, &r1).await;

    // Run now: a fresh run whose post lands in the bot chat.
    let ran = bot_tool(
        &core,
        &bot.chat_id,
        "run_routine",
        serde_json::json!({ "id": "r1" }),
    )
    .await;
    assert!(ran.starts_with("Started \"Morning brief\""), "{ran}");
    assert!(routine(&core, "r1").run_requested_at.is_some());
    core.bots.schedule_now().await;
    wait_for(
        || !posts(&core, &bot.chat_id).is_empty(),
        "the routine's post",
    )
    .await;

    // Only the workspace chat; a routine's own thread can't.
    let thread = routine(&core, "r1")
        .manual_chat_id
        .expect("its run's session");
    let refused = bot_tool(
        &core,
        &thread,
        "run_routine",
        serde_json::json!({ "id": "r1" }),
    )
    .await;
    assert!(refused.contains("in the workspace chat"), "{refused}");
    let missing = bot_tool(
        &core,
        &bot.chat_id,
        "run_routine",
        serde_json::json!({ "id": "nope" }),
    )
    .await;
    assert!(missing.contains("No routine nope"), "{missing}");

    // Activity: what the workspace did, for the owner's threads.
    let activity = bot_tool(&core, &bot.chat_id, "list_activity", serde_json::json!({})).await;
    assert!(
        activity.contains("routines · Ran \"Morning brief\""),
        "{activity}"
    );

    // Stop running work.
    let now = p::now_ms();
    let work = p::BotWork {
        steered: Vec::new(),
        id: "w1".into(),
        bot_id: bot.id.clone(),
        kind: p::WorkKind::Orchestrate,
        context_entry_id: None,
        worktree: None,
        title: "Fix the build".into(),
        instruction: "Fix it".into(),
        summary: None,
        steps: Vec::new(),
        state: p::WorkState::Running,
        chat_id: bot.chat_id.clone(),
        tool_call_id: None,
        thread_chat_id: None,
        created_at: now,
        started_at: Some(now),
        ended_at: None,
        result: None,
        decision: Some(p::PlanDecision {
            approve: true,
            at: now,
        }),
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
        last_seen_at: None,
    };
    core.workspace
        .put_record(
            p::KIND_BOT_WORK,
            "w1",
            &work,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    let stopped = bot_tool(
        &core,
        &bot.chat_id,
        "stop_work",
        serde_json::json!({ "work_id": "w1" }),
    )
    .await;
    assert!(
        stopped.starts_with("Stopping \"Fix the build\""),
        "{stopped}"
    );
    let row: p::BotWork = core.workspace.record(p::KIND_BOT_WORK, "w1").unwrap();
    assert!(row.stop_requested_at.is_some());

    // After another workspace's answer, deleting waits for the owner;
    // declined (or unanswered), nothing is deleted.
    core.bots
        .set_approval_wait(std::time::Duration::from_millis(400));
    core.bots
        .taint_thread(&bot.chat_id, "Ada's workspace answered in this chat");
    let held = bot_tool(
        &core,
        &bot.chat_id,
        "delete_routine",
        serde_json::json!({ "id": "r1" }),
    )
    .await;
    assert!(!held.starts_with("Deleted"), "{held}");
    let asked = core.workspace.read_bot_records().approvals;
    assert!(
        asked
            .iter()
            .any(|a| a.action == "Delete the routine \"Morning brief\""),
        "{asked:?}"
    );
    assert!(
        core.workspace
            .record::<BotRoutine>(p::KIND_BOT_ROUTINES, "r1")
            .is_some()
    );
}

/// Without taint the routine goes, with its sessions.
#[tokio::test(flavor = "multi_thread")]
async fn delete_routine_removes_it_and_its_sessions() {
    let Rig {
        core, dir: _dir, ..
    } = rig().await;
    let bot = create_bot(&core, false).await;
    let mut r1 = routine_def("r1", &bot, "Tell me what's stuck.", Schedule::Manual);
    r1.topic_chat_id = Some(bot.chat_id.clone());
    save_routine(&core, &r1).await;
    bot_tool(
        &core,
        &bot.chat_id,
        "run_routine",
        serde_json::json!({ "id": "r1" }),
    )
    .await;
    core.bots.schedule_now().await;
    let session = routine(&core, "r1")
        .manual_chat_id
        .expect("its run's session");
    // The run has ended; a routine deleted mid-run is the next test's.
    assert_eq!(run_to_its_end(&core, "r1").await, RunOutcome::Done);
    let deleted = bot_tool(
        &core,
        &bot.chat_id,
        "delete_routine",
        serde_json::json!({ "id": "r1" }),
    )
    .await;
    assert_eq!(deleted, "Deleted the routine \"Morning brief\".");
    assert!(
        core.workspace
            .record::<BotRoutine>(p::KIND_BOT_ROUTINES, "r1")
            .is_none()
    );
    assert!(core.workspace.chat(&session).unwrap().is_none());
}

/// A routine with a run under way, and that run's session.
async fn held_run(core: &EngineCore, bot: &Bot) -> String {
    save_routine(
        core,
        &routine_def("r1", bot, "HOLD the summary", Schedule::Manual),
    )
    .await;
    bot_tool(
        core,
        &bot.chat_id,
        "run_routine",
        serde_json::json!({ "id": "r1" }),
    )
    .await;
    core.bots.schedule_now().await;
    let session = routine(core, "r1")
        .manual_chat_id
        .expect("its run's session");
    wait_for(
        || support::status(core, &session) == Some(p::SessionStatus::Working),
        "the routine run to start",
    )
    .await;
    session
}

/// A routine its agent deletes mid-run takes the run with it: the run stops
/// before the tool answers, so nothing it writes later brings its session
/// back.
#[tokio::test(flavor = "multi_thread")]
async fn a_routine_deleted_mid_run_stops_the_run() {
    let Rig {
        core, dir: _dir, ..
    } = rig().await;
    let bot = create_bot(&core, false).await;
    let session = held_run(&core, &bot).await;
    let deleted = bot_tool(
        &core,
        &bot.chat_id,
        "delete_routine",
        serde_json::json!({ "id": "r1" }),
    )
    .await;
    assert_eq!(deleted, "Deleted the routine \"Morning brief\".");
    assert_ne!(
        support::status(&core, &session),
        Some(p::SessionStatus::Working)
    );
    assert!(core.workspace.chat(&session).unwrap().is_none());
}

/// A Run that reaches the host after its routine and session were deleted
/// (queued before the delete, synced after it, or queued while the delete
/// ran) never starts and never brings the session back: the run's start
/// claimed a missing chat row, the deleted one included (F2-6,
/// docs/development/flaky-tests.md).
#[tokio::test(flavor = "multi_thread")]
async fn a_run_for_a_deleted_routine_session_never_starts() {
    let Rig {
        core,
        runs,
        dir: _dir,
        ..
    } = rig().await;
    let bot = create_bot(&core, false).await;
    let mut r1 = routine_def("r1", &bot, "Tell me what's stuck.", Schedule::Manual);
    r1.topic_chat_id = Some(bot.chat_id.clone());
    save_routine(&core, &r1).await;
    bot_tool(
        &core,
        &bot.chat_id,
        "run_routine",
        serde_json::json!({ "id": "r1" }),
    )
    .await;
    core.bots.schedule_now().await;
    let session = routine(&core, "r1")
        .manual_chat_id
        .expect("its run's session");
    assert_eq!(run_to_its_end(&core, "r1").await, RunOutcome::Done);
    mutate(
        &core,
        serde_json::json!({ "op": "deleteBotRoutine", "routineId": "r1" }),
    )
    .await;
    assert!(core.workspace.chat(&session).unwrap().is_none());

    let id = core
        .doc_host
        .queue_command(
            &session,
            cypher_doc::SessionCommandPayload::Run {
                request: support::run_request("a run queued before the delete"),
                message_id: "msg-late".into(),
                agent_prompt: None,
            },
        )
        .unwrap();
    let (status, why) = support::wait_for_some("the late run's verdict", || {
        support::command_statuses(&core, &session)
            .into_iter()
            .find(|(c, s, _)| *c == id && *s != cypher_doc::SessionCommandStatus::Pending)
            .map(|(_, s, why)| (s, why))
    })
    .await;
    assert_eq!(
        status,
        cypher_doc::SessionCommandStatus::Rejected,
        "{why:?}"
    );
    assert!(
        core.workspace.chat(&session).unwrap().is_none(),
        "the deleted session came back"
    );
    assert!(
        !runs
            .lock()
            .unwrap()
            .iter()
            .any(|(request, _)| request.prompt.contains("a run queued before the delete")),
        "the late run ran"
    );
}

/// Another device deletes the routine while its run goes on here. That
/// device cannot stop the run (it runs on this host); what reaches this host
/// is the rows' tombstones. The run's later writes (its answer's preview)
/// claimed the missing chat row back, so the deleted session reappeared.
#[tokio::test(flavor = "multi_thread")]
async fn a_routine_deleted_on_another_device_mid_run_stays_deleted() {
    let Rig {
        core,
        hold,
        dir: _dir,
        ..
    } = rig().await;
    let bot = create_bot(&core, false).await;
    let session = held_run(&core, &bot).await;
    // The other device's delete, as it arrives here: tombstones, no interrupt.
    core.workspace
        .delete_records(p::KIND_BOT_ROUTINES, &["r1".to_string()]);
    core.workspace.delete_chat(&session).unwrap();
    hold.notify_one();
    wait_for(
        || support::status(&core, &session) != Some(p::SessionStatus::Working),
        "the run to end",
    )
    .await;
    core.bots.schedule_now().await;
    assert!(
        core.workspace.chat(&session).unwrap().is_none(),
        "the run's answer brought the deleted session back"
    );
    assert!(
        core.workspace
            .record::<serde_json::Value>(p::KIND_BOT_ROUTINES, "r1")
            .is_none(),
        "the deleted routine came back"
    );
}

/// The routine page's Delete does the same: the rows go at once, and the run
/// is stopped behind them.
#[tokio::test(flavor = "multi_thread")]
async fn the_owner_deleting_a_routine_mid_run_stops_the_run() {
    let Rig {
        core, dir: _dir, ..
    } = rig().await;
    let bot = create_bot(&core, false).await;
    let session = held_run(&core, &bot).await;
    mutate(
        &core,
        serde_json::json!({ "op": "deleteBotRoutine", "routineId": "r1" }),
    )
    .await;
    // A stopping run writes its row before its status, so once it is no
    // longer working the row it may have claimed back is the one deleted.
    wait_for(
        || {
            support::status(&core, &session) != Some(p::SessionStatus::Working)
                && core.workspace.chat(&session).unwrap().is_none()
        },
        "the run to stop and its session to go",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_routine_runs_on_its_own_choice_and_a_run_now_note_applies_once() {
    let Rig {
        core,
        runs,
        dir: _dir,
        ..
    } = rig().await;
    let bot = create_bot(&core, true).await;
    let saved = bot_tool(
        &core,
        &bot.chat_id,
        "save_routine",
        serde_json::json!({
            "name": "Brief",
            "prompt": "Summarize the day",
            "schedule": { "kind": "manual" },
            "model": "pi/brief-model",
            "thinking": "high",
            "fast": true,
        }),
    )
    .await;
    assert!(saved.starts_with("Saved routine"), "{saved}");
    let id = core.workspace.read_bot_records().routines[0].id.clone();
    let saved = routine(&core, &id);
    assert_eq!(saved.thinking, Some(p::ReasoningLevel::High));
    assert_eq!(saved.fast, Some(true));
    let bad = bot_tool(
        &core,
        &bot.chat_id,
        "save_routine",
        serde_json::json!({
            "id": id, "name": "Brief", "prompt": "Summarize the day",
            "schedule": { "kind": "manual" }, "thinking": "lots",
        }),
    )
    .await;
    assert!(bad.contains("is no thinking level"), "{bad}");

    let ran = bot_tool(
        &core,
        &bot.chat_id,
        "run_routine",
        serde_json::json!({ "id": id, "note": "Only the cypher project" }),
    )
    .await;
    assert!(ran.contains("with your note for this run only"), "{ran}");
    wait_for(
        || last_outcome(&core, &id) == Some(RunOutcome::Done),
        "the run with a note",
    )
    .await;
    let requests = || -> Vec<RunRequest> {
        runs.lock()
            .unwrap()
            .iter()
            // The routine's own runs, not the workspace chat's turns about
            // their results.
            .filter(|(r, _)| {
                r.prompt.contains("Summarize the day") && !r.prompt.starts_with("[Routine")
            })
            .map(|(r, _)| r.clone())
            .collect()
    };
    let first = requests().pop().expect("the run");
    assert!(
        first
            .prompt
            .ends_with("Summarize the day\n\nFor this run only: Only the cypher project"),
        "{}",
        first.prompt
    );
    assert_eq!(first.model.as_deref(), Some("pi/brief-model"));
    assert_eq!(first.reasoning, Some(p::ReasoningLevel::High));
    assert_eq!(
        first.model_options.get("fast"),
        Some(&serde_json::json!(true))
    );

    // The next Run now, from the app, has no note: none is repeated.
    let at = routine(&core, &id).last_run.unwrap().at;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": id }),
    )
    .await;
    wait_for(
        || {
            routine(&core, &id)
                .last_run
                .is_some_and(|r| r.at > at && r.outcome == RunOutcome::Done)
        },
        "the second run",
    )
    .await;
    let second = requests().pop().unwrap();
    assert!(
        second.prompt.ends_with("Summarize the day"),
        "{}",
        second.prompt
    );

    // A project routine without its own choice runs on the workspace's
    // choice for sessions; "" clears the routine's model again.
    let client = cypher_rpc::memory_client(core.rpc_service());
    client
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({
                "op": "updateBot", "botId": bot.id, "name": "Bob",
                "scope": bot.scope,
                "sessionChoice": { "model": "pi/ws-model", "thinking": "minimal" },
            }),
        )
        .await
        .expect("updateBot");
    let saved = bot_tool(
        &core,
        &bot.chat_id,
        "save_routine",
        serde_json::json!({
            "id": id, "name": "Brief", "prompt": "Summarize the day",
            "schedule": { "kind": "manual" }, "project": "web",
            "model": "", "thinking": "", "fast": false,
        }),
    )
    .await;
    assert!(saved.contains("an ordinary session in web"), "{saved}");
    let cleared = routine(&core, &id);
    assert_eq!((cleared.model.clone(), cleared.thinking), (None, None));
    let at = cleared.last_run.unwrap().at;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": id, "note": "Look at web" }),
    )
    .await;
    wait_for(
        || {
            routine(&core, &id)
                .last_run
                .is_some_and(|r| r.at > at && r.outcome == RunOutcome::Done)
        },
        "the project run",
    )
    .await;
    let project = requests().pop().unwrap();
    assert_eq!(project.model.as_deref(), Some("pi/ws-model"));
    assert_eq!(project.reasoning, Some(p::ReasoningLevel::Minimal));
    assert_eq!(
        project.model_options.get("fast"),
        Some(&serde_json::json!(false))
    );
    core.shutdown().await;
}

/// A routine's prompt over `PROMPT_MAX` is refused with the overshoot, by
/// the tool and by the owner's Mutate, never cut (plan-body.md §9, D8); one
/// at the cap is saved whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_routine_prompt_over_its_cap_is_refused_not_cut() {
    let Rig { core, .. } = rig().await;
    let bot = create_bot(&core, false).await;
    let save = |prompt: String| {
        serde_json::json!({
            "name": "Long brief",
            "prompt": prompt,
            "schedule": { "kind": "manual" },
        })
    };
    let refused = bot_tool(
        &core,
        &bot.chat_id,
        "save_routine",
        save("x".repeat(p::PROMPT_MAX + 120)),
    )
    .await;
    assert_eq!(
        refused,
        "The prompt has 4,120 characters, 120 over the 4,000 a routine holds. Nothing is \
         cut: shorten it and save again."
    );
    assert!(core.workspace.read_bot_records().routines.is_empty());
    let saved = bot_tool(
        &core,
        &bot.chat_id,
        "save_routine",
        save("界".repeat(p::PROMPT_MAX)),
    )
    .await;
    assert!(saved.starts_with("Saved routine \"Long brief\""), "{saved}");
    let records = core.workspace.read_bot_records();
    assert_eq!(records.routines[0].prompt, "界".repeat(p::PROMPT_MAX));

    // The owner's editor saves through Mutate: the same refusal.
    let mut def = routine_def("r-long", &bot, "", Schedule::Manual);
    def.prompt = "y".repeat(p::PROMPT_MAX + 1);
    let err = cypher_rpc::memory_client(core.rpc_service())
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({ "op": "saveBotRoutine", "routine": def }),
        )
        .await
        .expect_err("over the cap");
    assert!(
        err.to_string()
            .contains("The prompt has 4,001 characters, 1 over the 4,000 a routine holds."),
        "{err}"
    );
    assert!(
        core.workspace
            .record::<BotRoutine>(p::KIND_BOT_ROUTINES, "r-long")
            .is_none()
    );
    def.prompt = "y".repeat(p::PROMPT_MAX);
    save_routine(&core, &def).await;
    assert_eq!(routine(&core, "r-long").prompt, def.prompt);
    core.shutdown().await;
}

/// Under an Antigravity workspace topic, workspace and project routines route
/// explicit GPT overrides to Pi (both on fresh runs and when switching a
/// standing Antigravity session to GPT), while a project routine without a
/// model override inherits Antigravity.
#[tokio::test(flavor = "multi_thread")]
async fn antigravity_topic_routines_route_cross_runtime_fresh_and_standing() {
    type MultiRoutineRuns = Arc<Mutex<Vec<(HarnessId, String, RunRequest)>>>;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let data = root.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let runs: MultiRoutineRuns = Arc::default();
    let registry = cypher_engine::HarnessRegistry::new();
    for id in [HarnessId::Pi, HarnessId::ClaudeCode, HarnessId::Antigravity] {
        let seen = runs.clone();
        registry.register(Arc::new(TestHarness::new(
            id,
            "RoutineMulti",
            move |request, controls| {
                if controls.host.one_shot || request.prompt.contains("concise 3-5 word title") {
                    return support::reply(id, &request, "title", "Title");
                }
                let chat_id = controls.host.chat_id.clone().unwrap_or_default();
                seen.lock()
                    .unwrap()
                    .push((id, chat_id.clone(), request.clone()));
                support::reply(
                    id,
                    &request,
                    &format!("sess-{id:?}-{chat_id}"),
                    "Report ok.",
                )
            },
        )));
    }
    let core = support::test_engine(|| {
        EngineCore::assemble(&data, Arc::new(registry), HarnessId::Pi, None)
    });
    core.repos.set_worktrees_root(root.join("worktrees"));
    let web = root.join("web");
    support::init_repo(&web, "hello\n").await;
    core.workspace
        .create_space("sp-web", &core.device_id, web.to_str().unwrap(), None, true)
        .unwrap();

    let bot = create_bot(&core, true).await;
    mutate(
        &core,
        serde_json::json!({
            "op": "setChatConfig",
            "chatId": bot.chat_id,
            "config": p::ChatConfig {
                harness: HarnessId::Antigravity,
                model: Some("gemini-4-neon".into()),
                reasoning: Some(p::ReasoningLevel::Medium),
                model_options: Default::default(),
                sandbox: p::SandboxLevel::ReadOnly,
                computer_use: None,
            },
        }),
    )
    .await;
    core.workspace
        .set_chat_runtime(&bot.chat_id, "antigravity")
        .unwrap();

    let runs_for = |chat_id: &str| -> Vec<(HarnessId, RunRequest)> {
        runs.lock()
            .unwrap()
            .iter()
            .filter(|(_, cid, _)| cid == chat_id)
            .map(|(h, _, req)| (*h, req.clone()))
            .collect()
    };

    let trigger_scheduled = |core: &EngineCore, id: &str| {
        core.workspace
            .put_record(
                p::KIND_BOT_ROUTINES,
                id,
                &serde_json::json!({ "nextRunAt": p::now_ms() - 1 }),
                cypher_engine::RecordFields::All,
            )
            .unwrap();
    };

    // 1. Fresh workspace routine overriding model to GPT -> Pi (0 Antigravity calls on its thread).
    let mut ws_fresh = routine_def("r-ws-gpt", &bot, "Check status", Schedule::Manual);
    ws_fresh.model = Some("openai-codex/gpt-6.3-astra".into());
    save_routine(&core, &ws_fresh).await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": "r-ws-gpt" }),
    )
    .await;
    wait_for(
        || last_outcome(&core, "r-ws-gpt") == Some(RunOutcome::Done),
        "fresh workspace GPT routine finishes",
    )
    .await;
    let chat_id = routine(&core, "r-ws-gpt")
        .last_run
        .unwrap()
        .chat_id
        .unwrap();
    let seen = runs_for(&chat_id);
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, HarnessId::Pi);
    assert_eq!(
        seen[0].1.model.as_deref(),
        Some("openai-codex/gpt-6.3-astra")
    );
    assert!(!seen.iter().any(|(h, _)| *h == HarnessId::Antigravity));

    // 2. Standing workspace routine: first runs on Antigravity, then switches to GPT -> Pi.
    let mut ws_standing = routine_def(
        "r-ws-stand",
        &bot,
        "Standing workspace check",
        Schedule::Interval { minutes: 15 },
    );
    save_routine(&core, &ws_standing).await;
    wait_for(
        || routine(&core, "r-ws-stand").next_run_at.is_some(),
        "standing workspace routine planned",
    )
    .await;
    trigger_scheduled(&core, "r-ws-stand");
    core.bots.schedule_now().await;
    wait_for(
        || {
            let r = routine(&core, "r-ws-stand");
            r.last_run
                .as_ref()
                .is_some_and(|run| run.outcome == RunOutcome::Done)
                && r.thread_chat_id.as_deref().is_some_and(|cid| {
                    core.workspace
                        .chat(cid)
                        .unwrap()
                        .is_some_and(|c| c.harness_session_id.is_some())
                        && support::status(&core, cid) != Some(p::SessionStatus::Working)
                })
        },
        "standing workspace routine first Antigravity run settles",
    )
    .await;
    let first_run = routine(&core, "r-ws-stand").last_run.unwrap();
    let standing_ws_chat = routine(&core, "r-ws-stand").thread_chat_id.unwrap();
    let seen = runs_for(&standing_ws_chat);
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, HarnessId::Antigravity);
    assert_eq!(seen[0].1.model.as_deref(), Some("gemini-4-neon"));
    assert_eq!(
        core.workspace
            .chat(&standing_ws_chat)
            .unwrap()
            .unwrap()
            .runtime
            .as_deref(),
        Some("antigravity")
    );

    ws_standing.model = Some("openai-codex/gpt-6.3-astra".into());
    save_routine(&core, &ws_standing).await;
    trigger_scheduled(&core, "r-ws-stand");
    core.bots.schedule_now().await;
    wait_for(
        || {
            routine(&core, "r-ws-stand")
                .last_run
                .is_some_and(|run| run.at > first_run.at && run.outcome == RunOutcome::Done)
        },
        "standing workspace routine switches from Antigravity to GPT",
    )
    .await;
    assert_eq!(
        routine(&core, "r-ws-stand").thread_chat_id.as_deref(),
        Some(standing_ws_chat.as_str()),
        "reuses the standing routine thread"
    );
    let seen = runs_for(&standing_ws_chat);
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[1].0, HarnessId::Pi);
    assert_eq!(
        seen[1].1.model.as_deref(),
        Some("openai-codex/gpt-6.3-astra")
    );
    assert!(
        !seen[1]
            .1
            .model_options
            .contains_key(p::SWITCH_RUNTIME_OPTION)
    );
    let row = core.workspace.chat(&standing_ws_chat).unwrap().unwrap();
    assert_eq!(row.runtime.as_deref(), Some("pi"));
    assert!(
        !row.config
            .unwrap()
            .model_options
            .contains_key(p::SWITCH_RUNTIME_OPTION)
    );

    // 3. Fresh project routine overriding model to GPT -> Pi.
    let mut proj_fresh = routine_def("r-proj-gpt", &bot, "Audit web", Schedule::Manual);
    proj_fresh.target = p::RoutineTarget::Project {
        space_id: "sp-web".into(),
        worktree: false,
        model: None,
    };
    proj_fresh.model = Some("openai-codex/gpt-6.3-astra".into());
    save_routine(&core, &proj_fresh).await;
    mutate(
        &core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": "r-proj-gpt" }),
    )
    .await;
    wait_for(
        || last_outcome(&core, "r-proj-gpt") == Some(RunOutcome::Done),
        "fresh project GPT routine finishes",
    )
    .await;
    let chat_id = routine(&core, "r-proj-gpt")
        .last_run
        .unwrap()
        .chat_id
        .unwrap();
    let seen = runs_for(&chat_id);
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, HarnessId::Pi);
    assert_eq!(
        seen[0].1.model.as_deref(),
        Some("openai-codex/gpt-6.3-astra")
    );
    assert!(!seen.iter().any(|(h, _)| *h == HarnessId::Antigravity));

    // 4. Project routine without model override inherits Antigravity, then standing switch to GPT -> Pi.
    let mut proj_standing = routine_def(
        "r-proj-stand",
        &bot,
        "Standing project check",
        Schedule::Interval { minutes: 15 },
    );
    proj_standing.target = p::RoutineTarget::Project {
        space_id: "sp-web".into(),
        worktree: false,
        model: None,
    };
    save_routine(&core, &proj_standing).await;
    wait_for(
        || routine(&core, "r-proj-stand").next_run_at.is_some(),
        "standing project routine planned",
    )
    .await;
    trigger_scheduled(&core, "r-proj-stand");
    core.bots.schedule_now().await;
    wait_for(
        || {
            let r = routine(&core, "r-proj-stand");
            r.last_run
                .as_ref()
                .is_some_and(|run| run.outcome == RunOutcome::Done)
                && r.thread_chat_id.as_deref().is_some_and(|cid| {
                    core.workspace
                        .chat(cid)
                        .unwrap()
                        .is_some_and(|c| c.harness_session_id.is_some())
                        && support::status(&core, cid) != Some(p::SessionStatus::Working)
                })
        },
        "standing project routine inherits Antigravity on first run",
    )
    .await;
    let first_proj_run = routine(&core, "r-proj-stand").last_run.unwrap();
    let standing_proj_chat = routine(&core, "r-proj-stand").thread_chat_id.unwrap();
    let seen = runs_for(&standing_proj_chat);
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, HarnessId::Antigravity);
    assert_eq!(seen[0].1.model.as_deref(), Some("gemini-4-neon"));
    assert_eq!(
        core.workspace
            .chat(&standing_proj_chat)
            .unwrap()
            .unwrap()
            .runtime
            .as_deref(),
        Some("antigravity")
    );

    proj_standing.model = Some("openai-codex/gpt-6.3-astra".into());
    save_routine(&core, &proj_standing).await;
    trigger_scheduled(&core, "r-proj-stand");
    core.bots.schedule_now().await;
    wait_for(
        || {
            routine(&core, "r-proj-stand")
                .last_run
                .is_some_and(|run| run.at > first_proj_run.at && run.outcome == RunOutcome::Done)
        },
        "standing project routine switches from Antigravity to GPT",
    )
    .await;
    assert_eq!(
        routine(&core, "r-proj-stand").thread_chat_id.as_deref(),
        Some(standing_proj_chat.as_str()),
        "reuses the standing project routine session"
    );
    let seen = runs_for(&standing_proj_chat);
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[1].0, HarnessId::Pi);
    assert_eq!(
        seen[1].1.model.as_deref(),
        Some("openai-codex/gpt-6.3-astra")
    );
    assert!(
        !seen[1]
            .1
            .model_options
            .contains_key(p::SWITCH_RUNTIME_OPTION)
    );
    let row = core.workspace.chat(&standing_proj_chat).unwrap().unwrap();
    assert_eq!(row.runtime.as_deref(), Some("pi"));

    core.shutdown().await;
}
