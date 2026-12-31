//! `/goal` in the engine (docs/design/commands.md §3) on both runtimes: a Pi
//! chat and a native Claude chat, each on a scripted recording harness whose
//! goal turns call the goal tools as the Runtime's tools would (the engine's
//! `GoalTool`). Covers a goal continued to `goal_complete`, `goal_blocked`,
//! `goal_wait` (quiet, then a deadline and a resume), pause and resume, the
//! automatic-work limit, and an engine restart in the middle of a goal.

use crate::support;

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use cypher_doc::{MessagePart, MessageRole, SessionCommandPayload};
use cypher_engine::EngineCore;
use cypher_engine::SessionsEngine;
use cypher_proto::{AgentEvent, ChatGoal, HarnessId, MessageUsage, RunRequest};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use support::run_request;

/// What a goal turn does, by the number of goal turns before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    /// Say something and end the turn (the goal continues).
    Work,
    /// Call goal_complete with the prompt's goal id.
    Complete,
    /// Call goal_blocked after "three turns".
    Block,
    /// Call goal_wait (no deadline, or one in ms).
    Wait(Option<u64>),
    /// Run until the test (or a shutdown) ends it.
    Hold,
}

type Prompts = Arc<Mutex<Vec<(HarnessId, String)>>>;
type Plan = Arc<Mutex<Vec<Act>>>;

/// Observe dispatch at the harness boundary, not after a potentially slow turn.
#[derive(Default)]
struct GoalTiming {
    sent_at: Vec<i64>,
    timed_wait: Option<ChatGoal>,
}

struct Rig {
    core: EngineCore,
    client: cypher_rpc::RpcClient,
    prompts: Prompts,
    timing: Arc<Mutex<GoalTiming>>,
    held: Arc<Mutex<Vec<mpsc::UnboundedSender<AgentEvent>>>>,
}

fn goal_id_of(prompt: &str) -> Option<String> {
    let start = prompt.find("<goal_id>\n")? + "<goal_id>\n".len();
    let end = prompt[start..].find("\n</goal_id>")? + start;
    Some(prompt[start..end].to_owned())
}

fn is_goal_prompt(prompt: &str) -> bool {
    prompt.contains("<goal_id>")
        && (prompt.starts_with("Goal mode is active")
            || prompt.starts_with("Continue the active /goal")
            || prompt.starts_with("The user explicitly resumed")
            || prompt.starts_with("The active /goal"))
}

fn rig_at(dir: &Path, plan: Plan) -> Rig {
    let prompts: Prompts = Arc::default();
    let timing = Arc::new(Mutex::new(GoalTiming::default()));
    let held: Arc<Mutex<Vec<mpsc::UnboundedSender<AgentEvent>>>> = Arc::default();
    let sessions: Arc<OnceLock<SessionsEngine>> = Arc::default();
    let record = |id: HarnessId| {
        let prompts = prompts.clone();
        let timing = timing.clone();
        let plan = plan.clone();
        let held = held.clone();
        let sessions = sessions.clone();
        move |request: RunRequest, controls: cypher_harness::RunControls| {
            if controls.host.one_shot || request.prompt.contains("concise 3-5 word title") {
                return support::reply(id, &request, "title", "Title");
            }
            if is_goal_prompt(&request.prompt) {
                let sent = chrono::Utc::now().timestamp_millis();
                timing.lock().unwrap().sent_at.push(sent);
            }
            prompts.lock().unwrap().push((id, request.prompt.clone()));
            let chat = controls.host.chat_id.clone().unwrap_or_default();
            // A chat named `carry…` has a Pi session file (Pi names its
            // sessions by their path) the carry-over test writes.
            let session = if chat.starts_with("carry") {
                carry_file(&chat).display().to_string()
            } else {
                format!("s-{chat}")
            };
            let (tx, rx) = mpsc::unbounded_channel();
            tx.send(support::session_started(
                id,
                "m",
                &request.cwd,
                &session,
                "a-1",
            ))
            .unwrap();
            let act = if is_goal_prompt(&request.prompt) {
                let mut plan = plan.lock().unwrap();
                if plan.is_empty() {
                    Act::Work
                } else {
                    plan.remove(0)
                }
            } else {
                Act::Work
            };
            if act == Act::Hold {
                tx.send(support::text("working")).unwrap();
                held.lock().unwrap().push(tx);
                return Ok(support::channel_stream(rx));
            }
            let goal_id = goal_id_of(&request.prompt).unwrap_or_default();
            let tool = match act {
                Act::Complete => Some((
                    "goal_complete",
                    json!({"goal_id": goal_id, "summary": "Built and verified"}),
                )),
                Act::Block => Some((
                    "goal_blocked",
                    json!({"goal_id": goal_id, "reason": "Needs an API key", "evidence": "401 on every call", "repeated_turns": 3}),
                )),
                Act::Wait(ms) => Some((
                    "goal_wait",
                    match ms {
                        Some(ms) => {
                            json!({"goal_id": goal_id, "reason": "Waiting for CI", "resume_after_ms": ms})
                        }
                        None => json!({"goal_id": goal_id, "reason": "Waiting for CI"}),
                    },
                )),
                Act::Work | Act::Hold => None,
            };
            if let Some((name, args)) = tool {
                tx.send(AgentEvent::ToolCall {
                    id: format!("t-{name}"),
                    call: cypher_proto::ToolCall::Unknown {
                        name: name.into(),
                        input: Some(args.clone()),
                    },
                })
                .unwrap();
                let sessions = sessions.get().expect("engine wired");
                let reply = sessions.goal_tool(&chat, name, &args).expect("GoalTool");
                if matches!(act, Act::Wait(Some(_))) {
                    // Capture the tool's write before Done can update the clock
                    // or the timer can clear the waiting state between polls.
                    timing.lock().unwrap().timed_wait = sessions.chat_goal(&chat);
                }
                tx.send(AgentEvent::ToolResult {
                    id: format!("t-{name}"),
                    is_error: false,
                    output: Some(reply.text),
                    diff: None,
                    permission: None,
                })
                .unwrap();
            }
            tx.send(support::text("step done")).unwrap();
            tx.send(AgentEvent::AssistantMessageCompleted {
                assistant_message_id: "a-1".into(),
                model: None,
                usage: Some(MessageUsage {
                    total_tokens: 1_000,
                }),
                harness_message_id: None,
            })
            .unwrap();
            tx.send(support::done(&session)).unwrap();
            drop(tx);
            Ok(support::channel_stream(rx))
        }
    };
    let pi = support::TestHarness::new(HarnessId::Pi, "Pi", record(HarnessId::Pi));
    let claude = support::TestHarness::new(
        HarnessId::ClaudeCode,
        "Claude",
        record(HarnessId::ClaudeCode),
    );
    let core = support::assemble_with(
        dir,
        HarnessId::Pi,
        vec![
            Arc::new(pi) as Arc<dyn cypher_harness::Harness>,
            Arc::new(claude),
        ],
    );
    core.sessions.set_goal_poll(Duration::from_millis(50));
    let _ = sessions.set(core.sessions.clone());
    let client = cypher_rpc::memory_client(core.rpc_service());
    Rig {
        core,
        client,
        prompts,
        timing,
        held,
    }
}

fn rig(plan: &[Act]) -> (Rig, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig_at(
        &dir.path().join("data"),
        Arc::new(Mutex::new(plan.to_vec())),
    );
    (rig, dir)
}

impl Rig {
    async fn create_chat(&self, chat: &str, harness: &str) {
        let model = if harness == "claude-code" {
            "claude-haiku-5-5"
        } else {
            "openai/gpt-5"
        };
        self.client
            .call(
                cypher_rpc::methods::MUTATE,
                json!({ "op": "createChat", "chatId": chat, "deviceId": self.core.device_id }),
            )
            .await
            .expect("createChat");
        self.core.workspace.rename_chat(chat, "Titled").unwrap();
        self.client
            .call(
                cypher_rpc::methods::MUTATE,
                json!({
                    "op": "setChatConfig",
                    "chatId": chat,
                    "config": { "harness": harness, "model": model, "sandbox": "workspace-write" },
                }),
            )
            .await
            .expect("setChatConfig");
        if harness == "claude-code" {
            self.core
                .workspace
                .set_chat_runtime(chat, cypher_proto::CLAUDE_SDK_RUNTIME)
                .unwrap();
        }
    }

    fn send(&self, chat: &str, message: &str) {
        let config = self
            .core
            .workspace
            .chat(chat)
            .unwrap()
            .unwrap()
            .config
            .unwrap();
        self.core
            .doc_host
            .queue_command(
                chat,
                SessionCommandPayload::Run {
                    request: RunRequest {
                        harness: Some(config.harness),
                        model: config.model,
                        ..run_request(message)
                    },
                    message_id: format!("m-{}", uuid_ish()),
                    agent_prompt: None,
                },
            )
            .expect("queue run");
    }

    fn goal(&self, chat: &str) -> Option<ChatGoal> {
        self.core.sessions.chat_goal(chat)
    }

    async fn wait_goal(
        &self,
        chat: &str,
        what: &str,
        mut done: impl FnMut(&ChatGoal) -> bool,
    ) -> ChatGoal {
        support::wait_for_some(what, || self.goal(chat).filter(&mut done)).await
    }

    /// The goal prompts the harness got, in order (kickoff, continuations, resumes).
    fn goal_prompts(&self) -> Vec<String> {
        self.prompts
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, prompt)| is_goal_prompt(prompt))
            .map(|(_, prompt)| prompt.clone())
            .collect()
    }

    /// The transcript's user lines.
    fn user_lines(&self, chat: &str) -> Vec<String> {
        support::entries(&self.core, chat)
            .iter()
            .filter(|e| e.role == MessageRole::User)
            .filter_map(|e| {
                e.parts.iter().find_map(|p| match p {
                    MessagePart::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
            })
            .collect()
    }

    async fn settle(&self, chat: &str) {
        // A tool can set the goal's final status before the turn has
        // finished. Wait for the turn and any queued goal intent to drain.
        support::wait_for(
            || {
                support::status(&self.core, chat) != Some(cypher_proto::SessionStatus::Working)
                    && self.goal(chat).is_none_or(|g| g.pending.is_none())
            },
            "the goal turn to settle",
        )
        .await;
    }
}

const RUNTIMES: [&str; 2] = ["pi", "claude-code"];

fn carry_file(chat: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "cypher-goal-carry-{}-{chat}.jsonl",
        std::process::id()
    ))
}

fn uuid_ish() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst).to_string()
}

/// A goal runs to `goal_complete` on both runtimes: the kickoff, one
/// automatic continuation, then the model completes it and nothing more is
/// sent. The transcript shows short lines; the agent gets pi-goal's prompts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_goal_continues_until_goal_complete_on_both_runtimes() {
    for harness in ["pi", "claude-code"] {
        let (rig, _dir) = rig(&[Act::Work, Act::Complete]);
        let chat = format!("goal-{harness}");
        rig.create_chat(&chat, harness).await;
        rig.send(&chat, "/goal --tokens 100k Ship the importer");
        let goal = rig
            .wait_goal(&chat, "goal complete", |g| g.status == "complete")
            .await;
        rig.settle(&chat).await;
        assert_eq!(goal.summary.as_deref(), Some("Built and verified"));
        assert_eq!(goal.iteration, 1, "{harness}: one continuation");
        // The kickoff's response; the completing turn ends the goal before
        // its end is counted (the goal is no longer active then).
        assert_eq!(goal.automatic_responses, 1);
        assert_eq!(goal.tokens_used, 1_000);
        let prompts = rig.goal_prompts();
        assert_eq!(prompts.len(), 2, "{harness}: {prompts:#?}");
        assert!(prompts[0].starts_with("Goal mode is active. Complete this goal fully:"));
        assert!(prompts[0].contains("<goal_objective>\nShip the importer\n</goal_objective>"));
        assert!(prompts[0].contains("Token budget: 100k."));
        assert!(prompts[1].starts_with("Continue the active /goal until it is complete:"));
        assert!(prompts[1].contains("This is automatic continuation #1."));
        assert!(prompts[1].contains("<!-- cypher-goal-continuation:"));
        // Every prompt went to this chat's runtime.
        let want = if harness == "pi" {
            HarnessId::Pi
        } else {
            HarnessId::ClaudeCode
        };
        assert!(
            rig.prompts
                .lock()
                .unwrap()
                .iter()
                .all(|(id, _)| *id == want)
        );
        assert_eq!(
            rig.user_lines(&chat),
            vec![
                "/goal --tokens 100k Ship the importer".to_owned(),
                "Goal: start".to_owned(),
                "Goal: continue (#1)".to_owned(),
            ],
            "{harness}"
        );
    }
}

/// `goal_blocked` stops the goal at once: no continuation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goal_blocked_stops_the_goal() {
    for harness in RUNTIMES {
        let (rig, _dir) = rig(&[Act::Block]);
        rig.create_chat("blocked", harness).await;
        rig.send("blocked", "/goal Call the API");
        let goal = rig
            .wait_goal("blocked", "blocked", |g| g.status == "blocked")
            .await;
        rig.settle("blocked").await;
        assert_eq!(
            goal.stopped_reason.as_deref(),
            Some("Needs an API key"),
            "{harness}"
        );
        assert_eq!(rig.goal_prompts().len(), 1, "{harness}");
    }
}

/// §14.5: a blocked goal waits on the owner like a question. The chat's
/// session row names it as its `asking` (what Needs you, the Worker's push
/// and the phone read), the owner's answer (`SetChatGoal answer`) resumes
/// it as their own message carrying the goal's contract — no pi-goal resume
/// prompt — and the goal goes on; once it runs again the row asks nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocked_goal_asks_the_owner_and_an_answer_resumes_it() {
    for harness in RUNTIMES {
        let (rig, _dir) = rig(&[Act::Block, Act::Complete]);
        rig.create_chat("asks", harness).await;
        rig.send("asks", "/goal Call the API");
        let blocked = rig
            .wait_goal("asks", "blocked", |g| g.status == "blocked")
            .await;
        let asking = || {
            rig.core
                .workspace
                .read_sessions()
                .unwrap()
                .into_iter()
                .find(|s| s.chat_id == "asks")
                .and_then(|s| s.asking)
        };
        support::wait_for_within(
            || asking().is_some(),
            "the row asks",
            Duration::from_secs(20),
        )
        .await;
        rig.settle("asks").await;
        let ask = asking().expect("the blocked goal asks");
        assert_eq!(ask.request_id, format!("goal:{}", blocked.id), "{harness}");
        let goal = ask.goal.expect("a goal ask");
        assert_eq!(goal.objective, "Call the API");
        assert_eq!(goal.reason.as_deref(), Some("Needs an API key"));

        let reply = rig
            .client
            .call(
                cypher_rpc::methods::SET_CHAT_GOAL,
                json!({"chatId": "asks", "action": "answer", "answer": " The key is in ~/.env "}),
            )
            .await
            .unwrap();
        assert!(
            reply["reply"]
                .as_str()
                .unwrap()
                .starts_with("Goal resumed from blocked:"),
            "{reply}"
        );
        let done = rig
            .wait_goal("asks", "complete after the answer", |g| {
                g.status == "complete"
            })
            .await;
        assert_ne!(done.id, blocked.id, "{harness}: resumed under a new id");
        rig.settle("asks").await;
        assert_eq!(asking(), None, "{harness}: nothing asks any more");
        // The answer reached the agent as the owner's message, with the
        // resumed goal's contract; no resume prompt was sent.
        let answered: Vec<String> = rig
            .prompts
            .lock()
            .unwrap()
            .iter()
            .map(|(_, prompt)| prompt.clone())
            .filter(|prompt| prompt.contains("The key is in ~/.env"))
            .collect();
        assert_eq!(answered.len(), 1, "{harness}: {answered:#?}");
        assert!(
            answered[0].starts_with("<goal_contract>"),
            "{}",
            answered[0]
        );
        let prompts = rig.goal_prompts();
        assert!(
            !prompts
                .iter()
                .any(|p| p.starts_with("The user explicitly resumed")),
            "{harness}: {prompts:#?}"
        );
        assert_eq!(
            rig.user_lines("asks"),
            vec![
                "/goal Call the API".to_owned(),
                "Goal: start".to_owned(),
                "The key is in ~/.env".to_owned(),
                "Goal: continue (#1)".to_owned(),
            ],
            "{harness}"
        );
    }
}

impl Rig {
    /// Make `chat` a project routine's session (`BotThread::RoutineSession`)
    /// of routine `r1` in workspace `b1`, whose last run (in it) ended.
    fn make_routine_session(&self, chat: &str) {
        let mut row = self.core.workspace.chat(chat).unwrap().unwrap();
        row.bot = Some(cypher_proto::BotChat::thread(
            "b1",
            cypher_proto::BotOrigin::Routine,
            cypher_proto::BotThread::RoutineSession {
                routine_id: "r1".into(),
            },
        ));
        self.core.workspace.import_chat_row(&row).unwrap();
        self.core
            .workspace
            .put_record(
                cypher_proto::KIND_BOT_ROUTINES,
                "r1",
                &json!({
                    "id": "r1", "botId": "b1", "name": "Inbox", "prompt": "Tidy the inbox",
                    "createdAt": 1, "updatedAt": 1, "threadChatId": chat,
                    "lastRun": {"at": 1, "endedAt": 2, "outcome": "done", "chatId": chat},
                }),
                cypher_engine::RecordFields::All,
            )
            .unwrap();
    }

    /// What workspace `b1`'s Needs you lists, by the rule the clients use (a
    /// chat waits on its owner while its row asks).
    fn needs_you(&self) -> Vec<cypher_proto::NeedsYou> {
        let sessions = self.core.workspace.read_sessions().unwrap();
        self.core
            .workspace
            .read_bot_records()
            .needs_you("b1", |id| {
                sessions
                    .iter()
                    .any(|s| s.chat_id == id && s.asking.is_some())
            })
    }
}

/// commands.md §16 (1, 2): `/goal` sent with `QueueCommand` to a project
/// routine's session whose run has ended starts the goal there (it was
/// refused as a slash command in a workspace thread, silently). When the
/// goal blocks, the session is a Needs you item although no run is live,
/// until the owner answers it (Pi) or clears it (Claude).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routine_sessions_blocked_goal_stays_in_needs_you_until_settled() {
    for (harness, settle) in [("pi", "answer"), ("claude-code", "clear")] {
        let (rig, _dir) = rig(&[Act::Block, Act::Complete]);
        rig.create_chat("rs", harness).await;
        rig.make_routine_session("rs");
        assert!(rig.needs_you().is_empty(), "{harness}: nothing asks yet");
        let config = rig
            .core
            .workspace
            .chat("rs")
            .unwrap()
            .unwrap()
            .config
            .unwrap();
        rig.client
            .call(
                cypher_rpc::methods::QUEUE_COMMAND,
                json!({
                    "chatId": "rs",
                    "command": SessionCommandPayload::Run {
                        request: RunRequest {
                            harness: Some(config.harness),
                            model: config.model,
                            ..run_request("/goal Call the API")
                        },
                        message_id: "m-goal".into(),
                        agent_prompt: None,
                    },
                }),
            )
            .await
            .expect("QueueCommand");
        let blocked = rig
            .wait_goal("rs", "blocked in the routine session", |g| {
                g.status == "blocked"
            })
            .await;
        support::wait_for_within(
            || !rig.needs_you().is_empty(),
            "the blocked goal in Needs you",
            Duration::from_secs(20),
        )
        .await;
        rig.settle("rs").await;
        // The run is over (the goal stopped it); the item stays.
        assert_eq!(
            rig.needs_you(),
            vec![cypher_proto::NeedsYou::Asking {
                chat_id: "rs".into(),
                work_id: None,
            }],
            "{harness}"
        );
        assert_eq!(
            rig.user_lines("rs")[..2],
            ["/goal Call the API".to_owned(), "Goal: start".to_owned()],
            "{harness}"
        );
        let params = if settle == "answer" {
            json!({"chatId": "rs", "action": "answer", "answer": "The key is in ~/.env"})
        } else {
            json!({"chatId": "rs", "action": "clear"})
        };
        rig.client
            .call(cypher_rpc::methods::SET_CHAT_GOAL, params)
            .await
            .unwrap();
        support::wait_for_within(
            || rig.needs_you().is_empty(),
            "settled: gone from Needs you",
            Duration::from_secs(20),
        )
        .await;
        if settle == "answer" {
            let done = rig
                .wait_goal("rs", "complete after the answer", |g| {
                    g.status == "complete"
                })
                .await;
            assert_ne!(done.id, blocked.id);
        } else {
            assert_eq!(rig.goal("rs"), None, "{harness}: cleared");
        }
        rig.settle("rs").await;
        assert!(rig.needs_you().is_empty(), "{harness}");
    }
}

/// commands.md §16 (2): where a goal can't run, `/goal` sent with
/// `QueueCommand` is answered with why, visibly in the transcript, never
/// dropped: a workspace routine's own thread refuses slash commands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goal_in_a_routine_thread_is_refused_visibly() {
    let (rig, _dir) = rig(&[]);
    rig.create_chat("rt", "pi").await;
    let mut row = rig.core.workspace.chat("rt").unwrap().unwrap();
    row.bot = Some(cypher_proto::BotChat::thread(
        "b1",
        cypher_proto::BotOrigin::Routine,
        cypher_proto::BotThread::Routine {
            routine_id: "r1".into(),
        },
    ));
    rig.core.workspace.import_chat_row(&row).unwrap();
    rig.send("rt", "/goal Call the API");
    let texts = || -> Vec<String> {
        support::entries(&rig.core, "rt")
            .iter()
            .flat_map(|e| e.parts.clone())
            .filter_map(|p| match p {
                MessagePart::Text { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    };
    support::wait_for_within(
        || texts().len() >= 2,
        "the command and its answer",
        Duration::from_secs(20),
    )
    .await;
    assert_eq!(
        texts(),
        vec![
            "/goal Call the API".to_owned(),
            "Slash commands aren't available in this workspace thread.".to_owned(),
        ]
    );
    assert_eq!(rig.goal("rt"), None);
    assert!(rig.prompts.lock().unwrap().is_empty(), "no turn ran");
}

/// A goal still blocked after an engine restart still asks (boot recovery
/// rebuilds the row's `asking` from the doc's goal, §14.5).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocked_goal_still_asks_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let asking = |rig: &Rig| {
        rig.core
            .workspace
            .read_sessions()
            .unwrap()
            .into_iter()
            .find(|s| s.chat_id == "kept")
            .and_then(|s| s.asking)
    };
    let id = {
        let rig = rig_at(&data, Arc::new(Mutex::new(vec![Act::Block])));
        rig.create_chat("kept", "pi").await;
        rig.send("kept", "/goal Call the API");
        let goal = rig
            .wait_goal("kept", "blocked", |g| g.status == "blocked")
            .await;
        support::wait_for_within(
            || asking(&rig).is_some(),
            "the row asks",
            Duration::from_secs(20),
        )
        .await;
        rig.settle("kept").await;
        rig.core.shutdown().await;
        goal.id
    };
    let rig = rig_at(&data, Arc::new(Mutex::new(Vec::new())));
    support::wait_for_within(
        || asking(&rig).is_some_and(|a| a.goal.is_some()),
        "the row asks after the restart",
        Duration::from_secs(20),
    )
    .await;
    rig.settle("kept").await;
    let ask = asking(&rig).expect("still asks");
    assert_eq!(ask.request_id, format!("goal:{id}"));
    // Clearing it from the strip (or the card) ends the ask.
    rig.client
        .call(
            cypher_rpc::methods::SET_CHAT_GOAL,
            json!({"chatId": "kept", "action": "clear"}),
        )
        .await
        .unwrap();
    support::wait_for_within(
        || asking(&rig).is_none(),
        "cleared: nothing asks",
        Duration::from_secs(20),
    )
    .await;
}

/// `goal_wait` without a deadline keeps the goal quiet; a person's message
/// wakes it and the turn after it continues. With a deadline, one
/// continuation comes when it passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goal_wait_is_quiet_until_woken_or_due() {
    for harness in RUNTIMES {
        let (rig, _dir) = rig(&[Act::Wait(None), Act::Wait(Some(10)), Act::Complete]);
        // Production's 10 s clamp is pinned by unit tests in `goal::tests`;
        // use 1 s here so both runtimes prove clamping and timer wake-up end to end.
        rig.core
            .sessions
            .set_goal_min_wait_delay(Duration::from_millis(1_000));
        rig.create_chat("waits", harness).await;
        rig.send("waits", "/goal Deploy after CI");
        let goal = rig
            .wait_goal("waits", "waiting", |g| g.waiting.is_some())
            .await;
        assert_eq!(goal.waiting.as_ref().unwrap().reason, "Waiting for CI");
        rig.settle("waits").await;
        assert_eq!(rig.goal_prompts().len(), 1, "quiet: no continuation");
        // The owner's message wakes it; after that turn the goal continues.
        rig.send("waits", "CI is green now");
        let goal = rig
            .wait_goal("waits", "complete after the deadline", |g| {
                g.status == "complete"
            })
            .await;
        assert_eq!(goal.iteration, 2);
        let timing = rig.timing.lock().unwrap();
        let wait = timing.timed_wait.as_ref().expect("timed goal_wait");
        let deadline = wait.waiting.as_ref().unwrap().resume_at.unwrap();
        assert_eq!(deadline - wait.updated_at, 1_000, "10 ms clamped to 1 s");
        assert_eq!(timing.sent_at.len(), 3);
        assert!(
            timing.sent_at[2] >= deadline,
            "continued before the deadline"
        );
    }
}

/// `/goal pause` interrupts the goal's turn and pauses it; `/goal resume`
/// sends pi-goal's resume prompt with a new goal id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_interrupts_and_resume_continues() {
    for harness in RUNTIMES {
        let (rig, _dir) = rig(&[Act::Hold, Act::Complete]);
        rig.create_chat("pausing", harness).await;
        rig.send("pausing", "/goal Refactor the parser");
        support::wait_for_within(
            || !rig.held.lock().unwrap().is_empty(),
            "the kickoff turn",
            Duration::from_secs(20),
        )
        .await;
        let first = rig.goal("pausing").unwrap().id;
        rig.send("pausing", "/goal pause");
        let goal = rig
            .wait_goal("pausing", "paused", |g| g.status == "paused")
            .await;
        assert_eq!(goal.stopped_reason.as_deref(), Some("Paused by you"));
        rig.settle("pausing").await;
        assert_eq!(rig.goal_prompts().len(), 1);
        rig.send("pausing", "/goal resume");
        let goal = rig
            .wait_goal("pausing", "complete after resume", |g| {
                g.status == "complete"
            })
            .await;
        assert_ne!(goal.id, first, "a resume rotates the goal id");
        let prompts = rig.goal_prompts();
        assert_eq!(prompts.len(), 2);
        assert!(prompts[1].starts_with("The user explicitly resumed the paused /goal."));
    }
}

/// The automatic-work limit pauses the goal for safety.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_automatic_work_limit_pauses_the_goal() {
    for harness in RUNTIMES {
        let (rig, _dir) = rig(&[]);
        rig.client
            .call(
                cypher_rpc::methods::SET_GOAL_SETTINGS,
                json!({"automaticTurns": 3, "noProgressTurns": null, "retryUsageLimits": false}),
            )
            .await
            .expect("SetGoalSettings");
        rig.create_chat("limited", harness).await;
        rig.send("limited", "/goal Keep going");
        let goal = rig
            .wait_goal("limited", "safety pause", |g| g.status == "paused")
            .await;
        rig.settle("limited").await;
        assert_eq!(goal.safety_pause.as_deref(), Some("continuation_limit"));
        assert_eq!(goal.automatic_responses, 3);
        assert_eq!(rig.goal_prompts().len(), 3, "kickoff + 2 continuations");
        // The status line a client shows.
        let frame = rig
            .client
            .call(
                cypher_rpc::methods::SET_CHAT_GOAL,
                json!({"chatId": "limited", "action": "status"}),
            )
            .await
            .unwrap();
        assert!(
            frame["reply"]
                .as_str()
                .unwrap()
                .contains("Safety pause: automatic-work limit reached (3 of 3 responses)")
        );
    }
}

/// An engine restart in the middle of a goal: the turn the shutdown cut off
/// is not a stop (the goal stays active), and the next engine continues it
/// once by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_goal_survives_an_engine_restart() {
    for harness in RUNTIMES {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        {
            let rig = rig_at(&data, Arc::new(Mutex::new(vec![Act::Hold])));
            rig.create_chat("restart", harness).await;
            rig.send("restart", "/goal Migrate the database");
            support::wait_for_within(
                || !rig.held.lock().unwrap().is_empty(),
                "the kickoff turn",
                Duration::from_secs(20),
            )
            .await;
            rig.core.shutdown().await;
        }
        let rig = rig_at(&data, Arc::new(Mutex::new(vec![Act::Complete])));
        // The cut-off turn was not a stop: the goal is active with its
        // continuation pending, or (the new engine's boot recovery runs at
        // once, and this harness completes the turn it gets) already
        // complete — never paused or stopped. Which of the two this read
        // sees is a race the product does not order, and the asserts below
        // prove the continuation ran.
        let goal = rig.goal("restart").unwrap();
        match goal.status.as_str() {
            "active" => assert!(
                goal.pending
                    .as_deref()
                    .is_some_and(|p| p.starts_with("continue:")),
                "an active goal after a shutdown has its continuation pending: {goal:?}"
            ),
            "complete" => {}
            other => panic!("a shutdown is not a stop: the goal is {other}"),
        }
        let goal = rig
            .wait_goal("restart", "complete after the restart", |g| {
                g.status == "complete"
            })
            .await;
        assert_eq!(goal.iteration, 1, "one continuation after the restart");
        let prompts = rig.goal_prompts();
        assert_eq!(prompts.len(), 1, "{prompts:#?}");
        assert!(prompts[0].starts_with("Continue the active /goal"));
    }
}

/// The 0.4.11 boot burst: recovering goals opened every hosted chat's doc
/// to read its goal, and every open joined that chat's room — one socket
/// per chat, all at once (233 chats ran a GUI app out of its 256 files).
/// Boot reads the goals from the stored docs and opens only the chats that
/// have one; the goal-less hundreds stay closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boot_opens_only_the_chats_that_have_a_goal() {
    const IDLE_CHATS: usize = 300;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    {
        let rig = rig_at(&data, Arc::default());
        for i in 0..IDLE_CHATS {
            rig.client
                .call(
                    cypher_rpc::methods::MUTATE,
                    json!({ "op": "createChat", "chatId": format!("idle-{i:03}"), "deviceId": rig.core.device_id }),
                )
                .await
                .expect("createChat");
        }
        rig.create_chat("with-goal", "pi").await;
        let goal: ChatGoal = serde_json::from_value(json!({
            "id": "g-1",
            "objective": "Migrate the database",
            "status": "paused",
            "startedAt": 1,
            "updatedAt": 1,
        }))
        .unwrap();
        let handle = rig.core.doc_host.open("with-goal").unwrap();
        handle.doc().set_goal(Some(&goal)).unwrap();
        drop(handle);
        // Some of the idle chats have a stored doc, as real ones do.
        for i in (0..IDLE_CHATS).step_by(10) {
            drop(rig.core.doc_host.open(&format!("idle-{i:03}")).unwrap());
        }
        rig.core.shutdown().await;
    }
    let rig = rig_at(&data, Arc::default());
    let open: Vec<String> = rig
        .core
        .doc_host
        .sync_statuses()
        .into_iter()
        .map(|(chat, _)| chat)
        .collect();
    let idle_open: Vec<&String> = open.iter().filter(|c| c.starts_with("idle-")).collect();
    assert!(
        idle_open.is_empty(),
        "boot opened {} goal-less chats (each one a room join): {:?}…",
        idle_open.len(),
        idle_open.iter().take(5).collect::<Vec<_>>()
    );
    assert!(
        open.contains(&"with-goal".to_string()),
        "the chat with a goal is recovered: {open:?}"
    );
    // §3.9's carry-over scans every hosted chat the same way: peeked,
    // opened only to carry a goal in (none of these has a Pi session).
    let sessions = rig.core.sessions.clone();
    let carried = tokio::task::spawn_blocking(move || sessions.carry_over_pi_goals())
        .await
        .unwrap();
    assert_eq!(carried, 0);
    let idle_open = rig
        .core
        .doc_host
        .sync_statuses()
        .into_iter()
        .filter(|(chat, _)| chat.starts_with("idle-"))
        .count();
    assert_eq!(idle_open, 0, "the carry-over scan opened goal-less chats");
    let goal = rig
        .goal("with-goal")
        .expect("the goal survives the restart");
    assert_eq!(goal.status, "paused");
}

/// `SetChatGoal` (the strip's buttons, plans) and the shipped badge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_chat_goal_and_the_badge() {
    let (rig, _dir) = rig(&[Act::Hold]);
    rig.create_chat("rpc", "pi").await;
    let reply = rig
        .client
        .call(
            cypher_rpc::methods::SET_CHAT_GOAL,
            json!({"chatId": "rpc", "action": "start", "objective": "Write docs", "tokens": "50k"}),
        )
        .await
        .unwrap();
    assert!(
        reply["reply"]
            .as_str()
            .unwrap()
            .starts_with("Goal started: Write docs.")
    );
    assert_eq!(reply["goal"]["tokenBudget"], 50_000);
    let refused = rig
        .client
        .call(
            cypher_rpc::methods::SET_CHAT_GOAL,
            json!({"chatId": "rpc", "action": "start", "objective": "Other"}),
        )
        .await
        .unwrap();
    assert!(
        refused["reply"]
            .as_str()
            .unwrap()
            .starts_with("A goal is unfinished: Write docs.")
    );
    let replaced = rig
        .client
        .call(
            cypher_rpc::methods::SET_CHAT_GOAL,
            json!({"chatId": "rpc", "action": "start", "objective": "Other", "replace": true}),
        )
        .await
        .unwrap();
    assert!(
        replaced["reply"]
            .as_str()
            .unwrap()
            .starts_with("Goal replaced: Other.")
    );
    // Shipped clients read the goal from PiSessionModes (a host whose Runtime
    // has the goal tools; the test engine has no Runtime, so it runs goals).
    let modes: Value = rig
        .client
        .call(
            cypher_rpc::methods::PI_SESSION_MODES,
            json!({"chatId": "rpc"}),
        )
        .await
        .unwrap_or(Value::Null);
    if !modes.is_null() {
        assert_eq!(modes["goal"]["text"], "Other");
    }
    let cleared = rig
        .client
        .call(
            cypher_rpc::methods::SET_CHAT_GOAL,
            json!({"chatId": "rpc", "action": "clear"}),
        )
        .await
        .unwrap();
    assert_eq!(cleared["goal"], Value::Null);
    assert_eq!(rig.goal("rpc"), None);
}

/// §3.9: a Pi chat whose session holds an unfinished pi-goal goal gets it
/// carried over as paused, once per host; nothing resumes on its own, the
/// next message tells the agent goal mode is off, and `/goal resume`
/// continues it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pi_goal_goal_is_carried_over_paused() {
    let (rig, _dir) = rig(&[Act::Complete]);
    rig.create_chat("carry-1", "pi").await;
    let file = carry_file("carry-1");
    let entry = json!({"type": "custom", "customType": "goal-state", "id": "e1", "data": {"goal": {
        "id": "pi-goal-1", "text": "Finish the port", "status": "active", "startedAt": 1, "updatedAt": 2,
        "iteration": 7, "tokenBudget": 80000, "tokensUsed": 5000, "timeUsedSeconds": 60, "baselineTokens": 0,
        "automaticModelTurns": 4, "toolFreeRepeatCount": 0}}});
    std::fs::write(&file, format!("{entry}\n")).unwrap();
    rig.send("carry-1", "hello");
    support::wait_for_within(
        || rig.core.sessions.pi_session_file("carry-1").is_some(),
        "the chat's Pi session",
        Duration::from_secs(20),
    )
    .await;
    rig.settle("carry-1").await;
    let sessions = rig.core.sessions.clone();
    let carried = tokio::task::spawn_blocking(move || sessions.carry_over_pi_goals())
        .await
        .unwrap();
    assert_eq!(carried, 1);
    let goal = rig.goal("carry-1").unwrap();
    assert_eq!(goal.status, "paused");
    assert_eq!(goal.objective, "Finish the port");
    assert_eq!(goal.token_budget, Some(80_000));
    assert_eq!((goal.iteration, goal.tokens_used), (0, 0));
    // Once per host.
    let sessions = rig.core.sessions.clone();
    assert_eq!(
        tokio::task::spawn_blocking(move || sessions.carry_over_pi_goals())
            .await
            .unwrap(),
        0
    );
    rig.settle("carry-1").await;
    assert!(rig.goal_prompts().is_empty(), "nothing resumes on its own");
    // The next message carries the inactive contract (pi-goal's active one
    // is still in the Pi session).
    rig.send("carry-1", "what next?");
    support::wait_for_within(
        || {
            rig.prompts
                .lock()
                .unwrap()
                .iter()
                .any(|(_, p)| p.ends_with("what next?"))
        },
        "the second message",
        Duration::from_secs(20),
    )
    .await;
    let second = rig
        .prompts
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(_, p)| p.ends_with("what next?"))
        .unwrap()
        .1
        .clone();
    assert!(
        second.starts_with("<goal_contract>\nGoal mode is inactive."),
        "{second}"
    );
    rig.send("carry-1", "/goal resume");
    let goal = rig
        .wait_goal("carry-1", "complete", |g| g.status == "complete")
        .await;
    assert_eq!(goal.objective, "Finish the port");
    assert!(rig.goal_prompts()[0].starts_with("The user explicitly resumed the paused /goal."));
    let _ = std::fs::remove_file(file);
}

/// The typing hold (§3.5): while the owner's composer lease is fresh, the
/// goal's next message waits; it goes once the lease runs out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_goal_waits_while_the_owner_types() {
    let (rig, _dir) = rig(&[Act::Complete]);
    const LEASE_MS: i64 = 600;
    rig.core
        .sessions
        .set_goal_typing_lease(Duration::from_millis(LEASE_MS as u64));
    rig.create_chat("typing", "pi").await;
    // The engine starts the lease inside the RPC. Use its wall-clock units
    // and a lower bound from before the call, never the RPC return time.
    let typed_at = chrono::Utc::now().timestamp_millis();
    rig.client
        .call(
            cypher_rpc::methods::NOTE_COMPOSING,
            json!({"chatId": "typing"}),
        )
        .await
        .expect("NoteComposing");
    rig.send("typing", "/goal Tidy the README");
    rig.wait_goal("typing", "complete", |g| g.status == "complete")
        .await;
    let timing = rig.timing.lock().unwrap();
    assert_eq!(timing.sent_at.len(), 1);
    let elapsed = timing.sent_at[0] - typed_at;
    assert!(
        elapsed >= LEASE_MS,
        "first goal dispatch after {elapsed} ms"
    );
}
