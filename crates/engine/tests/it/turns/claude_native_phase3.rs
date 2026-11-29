//! Phase 3 step 2 (docs/design/runtimes.md §6.4, §7.1, §8, §9): forks and
//! edits of a native Claude chat continue its CC session, child chats carry
//! their profile and parent's effort and close soon after they finish, a
//! model switch hands the chat off between Pi and Claude (and back), and the
//! `/` menu reads and sets a native chat's Fast mode.
//!
//! The harnesses are recorders (the Claude runtime's wire is pinned against
//! the scripted driver in crates/harness/tests/claude.rs); the CC transcript
//! store is a temp dir with transcripts written as CC writes them.

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cypher_doc::SessionCommandPayload;
use cypher_engine::EngineCore;
use cypher_harness::{NativeFork, RunProfile};
use cypher_proto::{AgentEvent, HarnessId, ReasoningLevel, RunRequest};
use tokio::sync::mpsc;

use support::run_request;

#[derive(Debug, Clone)]
pub(super) struct Run {
    pub(super) harness: HarnessId,
    pub(super) chat: String,
    pub(super) request: RunRequest,
    fork: Option<NativeFork>,
    child_tools: Option<Vec<String>>,
    one_shot: bool,
}

type Log = Arc<Mutex<Vec<Run>>>;
/// Every one-shot run (`RunHostContext::one_shot`): harness, prompt, model.
type OneShots = Arc<Mutex<Vec<(HarnessId, String, Option<String>)>>>;
/// Open streams of parked runs, by chat.
type OpenStreams = Arc<Mutex<Vec<(String, mpsc::UnboundedSender<AgentEvent>)>>>;

pub(super) struct Rig {
    pub(super) core: EngineCore,
    pub(super) client: cypher_rpc::RpcClient,
    runs: Log,
    fast: support::FastModes,
    /// Open streams of the steerable Claude recorder (a parked driver).
    open: OpenStreams,
    one_shots: OneShots,
    cc_root: PathBuf,
    pub(super) dir: tempfile::TempDir,
}

/// A Claude session id: a fork's own, else the resumed one, else the chat's.
fn claude_session(chat: &str, request: &RunRequest, fork: &Option<NativeFork>) -> String {
    if fork.is_some() {
        return format!("cc-fork-{chat}");
    }
    request
        .resume
        .clone()
        .unwrap_or_else(|| format!("cc-{chat}"))
}

fn rig_with(claude_parks: bool) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let runs: Log = Arc::default();
    let fast: support::FastModes = Arc::default();
    let open: OpenStreams = Arc::default();
    let one_shots: OneShots = Arc::default();
    let pi_dir = dir.path().join("pi-sessions");
    std::fs::create_dir_all(&pi_dir).unwrap();
    let record = |id: HarnessId| {
        let log = runs.clone();
        let pi_dir = pi_dir.clone();
        let open = open.clone();
        let one_shots = one_shots.clone();
        move |request: RunRequest, controls: cypher_harness::RunControls| {
            let chat = controls.host.chat_id.clone().unwrap_or_default();
            if controls.host.one_shot {
                one_shots
                    .lock()
                    .unwrap()
                    .push((id, request.prompt.clone(), request.model.clone()));
            }
            if request.prompt.contains("concise 3-5 word title") {
                return support::reply(id, &request, "title", "Title");
            }
            let fork = controls.host.native_fork.clone();
            let child_tools = match &controls.host.profile {
                RunProfile::Child(child) => Some(child.tools.clone()),
                _ => None,
            };
            log.lock().unwrap().push(Run {
                harness: id,
                chat: chat.clone(),
                request: request.clone(),
                fork: fork.clone(),
                child_tools,
                one_shot: controls.host.one_shot,
            });
            let session = if id == HarnessId::ClaudeCode {
                claude_session(&chat, &request, &fork)
            } else {
                let path = request.resume.clone().unwrap_or_else(|| {
                    pi_dir
                        .join(format!("pi-{chat}.jsonl"))
                        .display()
                        .to_string()
                });
                std::fs::write(&path, "{}\n").unwrap();
                path
            };
            if id == HarnessId::ClaudeCode && claude_parks {
                let (tx, rx) = mpsc::unbounded_channel();
                for event in [
                    support::session_started(id, "m", &request.cwd, &session, "a-1"),
                    support::text("ok"),
                    support::done(&session),
                ] {
                    tx.send(event).unwrap();
                }
                open.lock().unwrap().push((chat, tx));
                return Ok(support::channel_stream(rx));
            }
            support::reply(id, &request, &session, "ok")
        }
    };
    let claude = support::TestHarness::new(
        HarnessId::ClaudeCode,
        "Claude",
        record(HarnessId::ClaudeCode),
    )
    .fast_modes(fast.clone());
    let claude = if claude_parks {
        claude.steering()
    } else {
        claude
    };
    let core = support::assemble_with(
        &dir.path().join("data"),
        HarnessId::Pi,
        vec![
            Arc::new(support::TestHarness::new(
                HarnessId::Pi,
                "Pi",
                record(HarnessId::Pi),
            )) as Arc<dyn cypher_harness::Harness>,
            Arc::new(claude),
        ],
    );
    let cc_root = dir.path().join("claude");
    core.sessions
        .native_store()
        .expect("the engine wires the native store")
        .set_cc_root(cc_root.clone());
    let client = cypher_rpc::memory_client(core.rpc_service());
    Rig {
        core,
        client,
        runs,
        fast,
        open,
        one_shots,
        cc_root,
        dir,
    }
}

pub(super) fn rig() -> Rig {
    rig_with(false)
}

impl Rig {
    /// A turn on Pi with `model` that bypasses the host's routing: what a
    /// host before phase 4a (0.4.10, no native runtime) ran a Claude chat on.
    pub(super) async fn pi_turn(&self, chat: &str, message: &str, model: &str) {
        self.core
            .sessions
            .dispatch(
                chat,
                HarnessId::Pi,
                RunRequest {
                    harness: Some(HarnessId::Pi),
                    model: Some(model.into()),
                    ..run_request(message)
                },
                Some(message.into()),
            )
            .await
            .expect("a Pi turn");
    }

    pub(super) async fn create_chat(
        &self,
        chat: &str,
        harness: &str,
        model: &str,
        reasoning: Option<&str>,
    ) {
        self.client
            .call(
                cypher_rpc::methods::MUTATE,
                serde_json::json!({ "op": "createChat", "chatId": chat, "deviceId": self.core.device_id }),
            )
            .await
            .expect("createChat");
        self.core.workspace.rename_chat(chat, "Titled").unwrap();
        self.client
            .call(
                cypher_rpc::methods::MUTATE,
                serde_json::json!({
                    "op": "setChatConfig",
                    "chatId": chat,
                    "config": { "harness": harness, "model": model, "reasoning": reasoning, "sandbox": "workspace-write" },
                }),
            )
            .await
            .expect("setChatConfig");
    }

    pub(super) fn send(&self, chat: &str, message: &str, harness: HarnessId, model: &str) {
        self.core
            .doc_host
            .queue_command(
                chat,
                SessionCommandPayload::Run {
                    request: RunRequest {
                        harness: Some(harness),
                        model: Some(model.into()),
                        ..run_request(message)
                    },
                    message_id: message.into(),
                    agent_prompt: None,
                },
            )
            .expect("queue run");
    }

    pub(super) async fn nth_run(&self, n: usize) -> Run {
        support::wait_for_within(
            || self.runs.lock().unwrap().len() > n,
            "the run",
            Duration::from_secs(20),
        )
        .await;
        self.runs.lock().unwrap()[n].clone()
    }

    /// The one-shot runs so far: harness, prompt, model.
    pub(super) fn one_shot_runs(&self) -> Vec<(HarnessId, String, Option<String>)> {
        self.one_shots.lock().unwrap().clone()
    }

    pub(super) fn chat(&self, chat: &str) -> cypher_proto::Chat {
        self.core.workspace.chat(chat).unwrap().unwrap()
    }

    pub(super) async fn settled_with_session(&self, chat: &str, session: &str) {
        support::wait_for_within(
            || {
                self.chat(chat).harness_session_id.as_deref() == Some(session)
                    && !self.core.sessions.has_run(chat)
            },
            "the session id on the row",
            Duration::from_secs(20),
        )
        .await;
    }

    /// A CC transcript as CC writes it: `(type, uuid)` rows.
    fn write_transcript(&self, cwd: &str, session: &str, rows: &[(&str, &str)]) -> PathBuf {
        let path = cypher_harness::claude::transcript::transcript_file(&self.cc_root, cwd, session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = rows
            .iter()
            .map(|(kind, uuid)| {
                let content = if *kind == "user" {
                    serde_json::json!("words")
                } else {
                    serde_json::json!([{ "type": "text", "text": "answer" }])
                };
                format!(
                    "{}\n",
                    serde_json::json!({ "type": kind, "uuid": uuid, "message": { "content": content } })
                )
            })
            .collect();
        std::fs::write(&path, text).unwrap();
        path
    }

    pub(super) fn notice(&self, chat: &str) -> Option<String> {
        self.core
            .sessions
            .session_status(chat)
            .and_then(|s| s.notice)
            .map(|n| n.text)
    }
}

/// A native chat with two settled turns (`<chat>-m1`, `<chat>-m2`) on CC
/// session `cc-<chat>`, whose transcript holds both.
async fn native_chat_with_two_turns(rig: &Rig, chat: &str, first_run: usize) -> String {
    rig.create_chat(chat, "pi", "claude-bridge/claude-opus-5-5", None)
        .await;
    rig.send(
        chat,
        &format!("{chat}-m1"),
        HarnessId::Pi,
        "claude-bridge/claude-opus-5-5",
    );
    let run = rig.nth_run(first_run).await;
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    let session = format!("cc-{chat}");
    rig.settled_with_session(chat, &session).await;
    rig.send(
        chat,
        &format!("{chat}-m2"),
        HarnessId::ClaudeCode,
        "claude-opus-5-5",
    );
    let run = rig.nth_run(first_run + 1).await;
    assert_eq!(run.request.resume.as_deref(), Some(session.as_str()));
    rig.settled_with_session(chat, &session).await;
    let cwd = rig.chat(chat).harness_session_cwd.unwrap();
    rig.write_transcript(
        &cwd,
        &session,
        &[
            ("user", &format!("{chat}-m1")),
            ("assistant", "a1-text"),
            ("assistant", "a1-last"),
            ("user", &format!("{chat}-m2")),
            ("assistant", "a2-last"),
        ],
    );
    session
}

/// §9: a fork before a user message resumes the source's CC session with
/// `forkSession`, cut at the turn before's last assistant uuid; the fork is
/// marked native, then runs on its own session. A fork after the newest
/// answer resumes at the transcript's end. An in-place edit (Rewind) forks
/// the chat's own session the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forks_and_edits_of_a_native_chat_continue_its_cc_session() {
    let rig = rig();
    let parent = native_chat_with_two_turns(&rig, "src", 0).await;

    // Edit turn 2 in a new chat: fork before `src-m2`.
    let reply = rig
        .client
        .call(
            cypher_rpc::methods::FORK_SESSION,
            serde_json::json!({ "requestId": "fork-a", "sourceChatId": "src", "anchorMessageId": "src-m2" }),
        )
        .await
        .expect("ForkSession");
    assert_eq!(reply["kind"], "created", "{reply}");
    assert_eq!(reply["mode"], "editUser");
    let fork = rig.chat("fork-a");
    assert!(fork.is_claude_native(), "the fork is a native chat too");
    assert_eq!(fork.harness_session_id, None);
    rig.send(
        "fork-a",
        "fork-a-m1",
        HarnessId::ClaudeCode,
        "claude-opus-5-5",
    );
    let run = rig.nth_run(2).await;
    assert_eq!(
        (run.harness, run.chat.as_str()),
        (HarnessId::ClaudeCode, "fork-a")
    );
    assert_eq!(run.request.resume.as_deref(), Some(parent.as_str()));
    assert_eq!(
        run.fork,
        Some(NativeFork {
            resume_session_at: Some("a1-last".into())
        })
    );
    // Its own session from then on; the parent keeps its own.
    rig.settled_with_session("fork-a", "cc-fork-fork-a").await;
    rig.send(
        "fork-a",
        "fork-a-m2",
        HarnessId::ClaudeCode,
        "claude-opus-5-5",
    );
    let run = rig.nth_run(3).await;
    assert_eq!(run.request.resume.as_deref(), Some("cc-fork-fork-a"));
    assert_eq!(run.fork, None);
    assert_eq!(
        rig.chat("src").harness_session_id.as_deref(),
        Some(parent.as_str())
    );

    // Continue after the newest answer: the whole session.
    let entries = rig
        .core
        .doc_host
        .open("src")
        .unwrap()
        .doc()
        .read_entries()
        .unwrap();
    let last_answer = entries
        .iter()
        .rev()
        .find(|e| e.role == cypher_doc::MessageRole::Assistant)
        .unwrap();
    let reply = rig
        .client
        .call(
            cypher_rpc::methods::FORK_SESSION,
            serde_json::json!({ "requestId": "fork-b", "sourceChatId": "src", "anchorMessageId": last_answer.id }),
        )
        .await
        .expect("ForkSession");
    assert_eq!(reply["mode"], "continueAfterAssistant", "{reply}");
    rig.send(
        "fork-b",
        "fork-b-m1",
        HarnessId::ClaudeCode,
        "claude-opus-5-5",
    );
    let run = rig.nth_run(4).await;
    assert_eq!(run.request.resume.as_deref(), Some(parent.as_str()));
    assert_eq!(
        run.fork.unwrap().resume_session_at.as_deref(),
        Some("a2-last")
    );

    // Edit in place (Restart from here): the chat forks its own session.
    let reply = rig
        .client
        .call(
            cypher_rpc::methods::REWIND_SESSION,
            serde_json::json!({ "chatId": "src", "anchorMessageId": "src-m2" }),
        )
        .await
        .expect("RewindSession");
    assert_eq!(reply["kind"], "rewound", "{reply}");
    assert_eq!(reply["composerText"], "src-m2");
    rig.send("src", "src-m2b", HarnessId::ClaudeCode, "claude-opus-5-5");
    let run = rig.nth_run(5).await;
    assert_eq!(run.chat, "src");
    assert_eq!(run.request.resume.as_deref(), Some(parent.as_str()));
    assert_eq!(
        run.fork.unwrap().resume_session_at.as_deref(),
        Some("a1-last")
    );

    // A message the session never saw cannot be a fork point.
    let reply = rig
        .client
        .call(
            cypher_rpc::methods::FORK_SESSION,
            serde_json::json!({ "requestId": "fork-c", "sourceChatId": "fork-a", "anchorMessageId": "fork-a-m2" }),
        )
        .await
        .expect("ForkSession");
    assert_eq!(reply["kind"], "unavailable", "{reply}");
}

/// §6.4: a child of a native parent starts at the parent's effort, carries
/// its profile into the run, and a finished native child closes after its
/// idle grace instead of staying parked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_child_runs_its_profile_at_its_parents_effort_and_closes_when_idle() {
    let rig = rig_with(true);
    rig.core
        .sessions
        .set_native_child_idle(Duration::from_millis(400));
    rig.create_chat("parent", "claude-code", "claude-opus-5-5", Some("low"))
        .await;
    rig.core
        .workspace
        .set_chat_runtime("parent", cypher_proto::CLAUDE_SDK_RUNTIME)
        .unwrap();
    let reply = rig
        .client
        .call(
            cypher_rpc::methods::START_SUBAGENT,
            serde_json::json!({
                "parentChatId": "parent",
                "runId": "run-1",
                "agent": "reviewer",
                "task": "Review the diff",
                "mode": "async",
                "systemPrompt": "You review code.",
                "tools": ["read", "grep"],
                "model": "claude-bridge/claude-haiku-5-5",
                "messageRoot": "/tmp/pi-subagents-messages/x",
                "childIndex": 0,
            }),
        )
        .await
        .expect("StartSubagent");
    let child = reply["childChatId"].as_str().unwrap().to_owned();
    let run = rig.nth_run(0).await;
    assert_eq!(run.chat, child);
    assert_eq!(
        run.harness,
        HarnessId::ClaudeCode,
        "a Claude-subscription child runs natively"
    );
    assert_eq!(
        run.request.reasoning,
        Some(ReasoningLevel::Low),
        "the parent's effort"
    );
    assert_eq!(
        run.child_tools,
        Some(vec!["read".to_owned(), "grep".to_owned()])
    );
    let row = rig.chat(&child);
    assert!(row.is_claude_native());
    assert_eq!(
        row.config.unwrap().reasoning,
        Some(ReasoningLevel::Low),
        "the chip shows it"
    );

    // Parked after its turn, then closed after the (shortened) grace.
    let stream = rig.open.lock().unwrap()[0].1.clone();
    support::wait_for_within(
        || stream.is_closed(),
        "the idle child's driver to close",
        Duration::from_secs(10),
    )
    .await;
    assert!(!rig.core.sessions.has_run(&child));
}

/// §8: a model switch hands a native chat off to Pi (a fresh Pi session, the
/// brief ahead of the prompt, the notice on the chat), and switching back
/// resumes the earlier CC session with a brief of only what happened since.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_switch_hands_off_to_pi_and_back() {
    let rig = rig();
    let claude = native_chat_with_two_turns(&rig, "h", 0).await;

    rig.send("h", "h-m3 on pi", HarnessId::Pi, "openai/gpt-5");
    let run = rig.nth_run(2).await;
    assert_eq!(run.harness, HarnessId::Pi);
    assert_eq!(run.request.model.as_deref(), Some("openai/gpt-5"));
    assert_eq!(run.request.resume, None, "a fresh Pi session");
    let prompt = &run.request.prompt;
    assert!(
        prompt.starts_with("<cypher-handoff>\nThis conversation started on Claude Code"),
        "{prompt}"
    );
    assert!(
        prompt.contains("User:\nh-m1") && prompt.contains("User:\nh-m2"),
        "{prompt}"
    );
    assert!(
        prompt.ends_with("</cypher-handoff>\n\nh-m3 on pi"),
        "{prompt}"
    );
    assert_eq!(
        rig.notice("h").as_deref(),
        Some("Continued on Pi from the earlier conversation")
    );
    let row = rig.chat("h");
    assert!(!row.is_claude_native());
    assert_eq!(row.config.as_ref().unwrap().harness, HarnessId::Pi);
    // The transcript shows the prompt as typed.
    let entries = rig
        .core
        .doc_host
        .open("h")
        .unwrap()
        .doc()
        .read_entries()
        .unwrap();
    let user = entries.iter().find(|e| e.id == "h-m3 on pi").unwrap();
    assert!(
        matches!(&user.parts[0], cypher_doc::MessagePart::Text { text, .. } if text == "h-m3 on pi")
    );
    let pi_session = rig
        .dir
        .path()
        .join("pi-sessions/pi-h.jsonl")
        .display()
        .to_string();
    rig.settled_with_session("h", &pi_session).await;

    // A second Pi turn: no brief again.
    rig.send("h", "h-m4", HarnessId::Pi, "openai/gpt-5");
    let run = rig.nth_run(3).await;
    assert_eq!(run.request.prompt, "h-m4");
    assert_eq!(run.request.resume.as_deref(), Some(pi_session.as_str()));
    rig.settled_with_session("h", &pi_session).await;

    // Back to Claude: the earlier CC session, briefed with the Pi turns only.
    rig.send("h", "h-m5", HarnessId::Pi, "claude-bridge/claude-opus-5-5");
    let run = rig.nth_run(4).await;
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert_eq!(run.request.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(
        run.request.resume.as_deref(),
        Some(claude.as_str()),
        "the earlier session resumes"
    );
    let prompt = &run.request.prompt;
    assert!(
        prompt.contains("User:\nh-m3 on pi") && prompt.contains("User:\nh-m4"),
        "{prompt}"
    );
    assert!(
        !prompt.contains("User:\nh-m1"),
        "only what happened since: {prompt}"
    );
    assert!(prompt.ends_with("h-m5"));
    assert_eq!(
        rig.notice("h").as_deref(),
        Some("Continued on Claude Code from the earlier conversation")
    );
    assert!(rig.chat("h").is_claude_native());
    rig.settled_with_session("h", &claude).await;

    // And to Pi again: its session resumes, briefed with the Claude turn.
    rig.send("h", "h-m6", HarnessId::Pi, "openai/gpt-5");
    let run = rig.nth_run(5).await;
    assert_eq!(run.harness, HarnessId::Pi);
    assert_eq!(run.request.resume.as_deref(), Some(pi_session.as_str()));
    assert!(run.request.prompt.contains("User:\nh-m5"));
    assert!(!run.request.prompt.contains("User:\nh-m4"));
}

/// §8: a legacy `claude-bridge` chat (Pi on a Claude-subscription model)
/// moves to the native runtime on its next send, and a legacy (unmarked)
/// `claude-code` chat hands off on its next send (D1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_chats_hand_off_on_their_next_send() {
    let rig = rig();
    // The bridge chat's first turn ran on a host that had only Pi's bridge.
    rig.create_chat("bridge", "pi", "claude-bridge/claude-opus-5-5", None)
        .await;
    rig.pi_turn("bridge", "bridge-m1", "claude-bridge/claude-opus-5-5")
        .await;
    assert_eq!(rig.nth_run(0).await.harness, HarnessId::Pi);
    let pi_session = rig
        .dir
        .path()
        .join("pi-sessions/pi-bridge.jsonl")
        .display()
        .to_string();
    rig.settled_with_session("bridge", &pi_session).await;
    rig.send(
        "bridge",
        "bridge-m2",
        HarnessId::Pi,
        "claude-bridge/claude-opus-5-5",
    );
    let run = rig.nth_run(1).await;
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert_eq!(run.request.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(run.request.resume, None);
    assert!(run.request.prompt.contains("User:\nbridge-m1"));
    assert!(rig.chat("bridge").is_claude_native());

    // Legacy claude-code: no session either runtime resumes; a brief of the doc.
    rig.create_chat("legacy", "claude-code", "claude-opus-4-6", None)
        .await;
    let handle = rig.core.doc_host.open("legacy").unwrap();
    handle
        .write_user_prompt("legacy-m0", "what the old CLI chat said", &[], 1)
        .unwrap();
    rig.send(
        "legacy",
        "legacy-m1",
        HarnessId::ClaudeCode,
        "claude-opus-4-6",
    );
    let run = rig.nth_run(2).await;
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert_eq!(run.request.resume, None);
    assert!(
        run.request
            .prompt
            .contains("User:\nwhat the old CLI chat said"),
        "{}",
        run.request.prompt
    );
    assert!(rig.chat("legacy").is_claude_native());
}

/// §8 host change: a native chat whose CC session was recorded under
/// another cwd has its transcript copied to the new cwd's key and resumed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_session_under_another_cwd_is_copied_and_resumed() {
    let rig = rig();
    let session = native_chat_with_two_turns(&rig, "mv", 0).await;
    let old_cwd = rig.chat("mv").harness_session_cwd.unwrap();
    let new_cwd = rig.dir.path().join("moved-checkout");
    std::fs::create_dir_all(&new_cwd).unwrap();
    let new_cwd = new_cwd.display().to_string();
    rig.core
        .doc_host
        .queue_command(
            "mv",
            SessionCommandPayload::Run {
                request: RunRequest {
                    harness: Some(HarnessId::ClaudeCode),
                    model: Some("claude-opus-5-5".into()),
                    cwd: new_cwd.clone(),
                    ..run_request("mv-m3")
                },
                message_id: "mv-m3".into(),
                agent_prompt: None,
            },
        )
        .unwrap();
    let run = rig.nth_run(2).await;
    assert_eq!(run.request.cwd, new_cwd);
    assert_eq!(run.request.resume.as_deref(), Some(session.as_str()));
    let copied =
        cypher_harness::claude::transcript::transcript_file(&rig.cc_root, &new_cwd, &session);
    assert!(copied.is_file(), "copied to {}", copied.display());
    assert!(
        cypher_harness::claude::transcript::transcript_file(&rig.cc_root, &old_cwd, &session)
            .is_file()
    );
    assert!(!run.request.prompt.contains("<cypher-handoff>"));
}

/// §7.1: the `/` menu reads a native chat's Fast mode from its sidecar and
/// sets it through the engine (`level {fastMode}` in the driver); a Pi chat
/// keeps `/fast`. §15.16: its `/orchestrate` state too (the driver records
/// the entry Pi's command writes), so the menu's on/off badge shows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_slash_menu_reads_and_sets_a_native_chats_fast_mode() {
    let rig = rig();
    let session = native_chat_with_two_turns(&rig, "fast", 0).await;
    let cwd = rig.chat("fast").harness_session_cwd.unwrap();
    assert_eq!(modes(&rig).await["fast"], false);
    assert_eq!(modes(&rig).await["orchestrate"], false);
    let sidecar = cypher_harness::claude::transcript::sidecar_file(&rig.cc_root, &cwd, &session);
    write(
        &sidecar,
        "{\"type\":\"gpt-fast-pi.state\",\"data\":{\"version\":1,\"enabled\":true},\"time\":\"t\"}\n\
         {\"type\":\"orchestrator-mode\",\"data\":{\"enabled\":true},\"time\":\"t\"}\n",
    );
    assert_eq!(modes(&rig).await["fast"], true, "the sidecar's state");
    assert_eq!(modes(&rig).await["orchestrate"], true, "/orchestrate on");

    let reply = rig
        .client
        .call(
            cypher_rpc::methods::SET_CHAT_FAST_MODE,
            serde_json::json!({ "chatId": "fast", "enabled": false }),
        )
        .await
        .expect("SetChatFastMode");
    assert_eq!(reply["applied"], true);
    assert_eq!(
        rig.fast.lock().unwrap().clone(),
        vec![("fast".to_owned(), false)]
    );
    assert_eq!(
        modes(&rig).await["fast"],
        false,
        "a toggle waiting for the next start wins over the sidecar's old state"
    );

    rig.create_chat("pi-chat", "pi", "openai/gpt-5", None).await;
    assert!(
        rig.client
            .call(
                cypher_rpc::methods::SET_CHAT_FAST_MODE,
                serde_json::json!({ "chatId": "pi-chat", "enabled": true }),
            )
            .await
            .is_err(),
        "a Pi chat keeps /fast"
    );
}

/// commands.md §11.1: a `/scripts off` sent before a native chat's first
/// prompt has no session sidecar to land in; the driver stages it in the
/// chat's own file and the `/` menu reads that one until CC names a session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_slash_menu_reads_a_switch_set_before_the_first_prompt() {
    let rig = rig();
    rig.create_chat("fresh", "claude-code", "claude-haiku-5-5", None)
        .await;
    rig.core
        .workspace
        .set_chat_runtime("fresh", cypher_proto::CLAUDE_SDK_RUNTIME)
        .unwrap();
    let call = || {
        rig.client.call(
            cypher_rpc::methods::PI_SESSION_MODES,
            serde_json::json!({ "chatId": "fresh" }),
        )
    };
    assert_eq!(call().await.expect("PiSessionModes")["codemode"], true);
    // The chat's cwd as the driver gets it (`~` expanded).
    let cwd = rig.chat("fresh").cwd.unwrap_or_default();
    let cwd = match cwd.strip_prefix('~') {
        Some(rest) => format!("{}{rest}", std::env::var("HOME").unwrap()),
        None => cwd,
    };
    let staged =
        cypher_harness::claude::transcript::staged_sidecar_file(&rig.cc_root, &cwd, "fresh")
            .unwrap();
    assert_eq!(
        rig.core.sessions.claude_sidecar_file("fresh"),
        Some(staged.clone()),
        "no session yet: the staged sidecar"
    );
    write(
        &staged,
        "{\"type\":\"cypher-codemode.state\",\"data\":{\"version\":1,\"enabled\":false},\"time\":\"t\"}\n",
    );
    assert_eq!(
        call().await.expect("PiSessionModes")["codemode"],
        false,
        "the staged sidecar's switch"
    );
}

async fn modes(rig: &Rig) -> serde_json::Value {
    rig.client
        .call(
            cypher_rpc::methods::PI_SESSION_MODES,
            serde_json::json!({ "chatId": "fast" }),
        )
        .await
        .expect("PiSessionModes")
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// §15.12: a native chat's one-shot runs (its title here; progress readings,
/// handoff and context-recovery summaries go through the same
/// `titles::collect_text`) reach the Claude runtime marked one-shot, which it
/// starts with `persistSession: false` (crates/harness/tests/claude.rs), so
/// none of them is saved as a CC transcript; the chat's own runs persist
/// (D2).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_chats_one_shot_runs_are_marked_so_nothing_of_them_is_kept() {
    let rig = rig();
    rig.create_chat("titled-later", "pi", "claude-bridge/claude-haiku-5-5", None)
        .await;
    // Untitled, so the first exchange asks the chat's runtime for a title.
    rig.core.workspace.rename_chat("titled-later", "").unwrap();
    rig.send(
        "titled-later",
        "titled-later-m1",
        HarnessId::Pi,
        "claude-bridge/claude-haiku-5-5",
    );
    let run = rig.nth_run(0).await;
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert!(!run.one_shot, "the chat's own run persists");
    support::wait_for_within(
        || !rig.one_shots.lock().unwrap().is_empty(),
        "the title run",
        Duration::from_secs(20),
    )
    .await;
    // The titler runs at dispatch and again at Done when the first title
    // has not landed yet (`titles::maybe_generate`, the retry), so a loaded
    // machine sees two: each is marked.
    support::wait_for_within(
        || !rig.core.sessions.has_run("titled-later"),
        "the turn to settle",
        Duration::from_secs(20),
    )
    .await;
    let one_shots = rig.one_shots.lock().unwrap().clone();
    assert!((1..=2).contains(&one_shots.len()), "{one_shots:?}");
    for (harness, prompt, _) in &one_shots {
        assert_eq!(*harness, HarnessId::ClaudeCode);
        assert!(prompt.contains("concise 3-5 word title"), "{prompt}");
    }
}

/// §15.12 (phase 3 live item 2): a Fork of a native chat left the source's
/// parked driver gone. The fork quiesced every parked source, a Pi need (its
/// fork helper works on the source's session file); a native fork never
/// touches the source's session (the fork point comes from the CC
/// transcript, the target's own first run resumes it with `forkSession`), and
/// ending the driver also ends its `cmd &` jobs (D10) and background
/// subagent watches. The source stays parked through the fork and the fork's
/// first run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fork_of_a_native_chat_leaves_the_sources_parked_driver_running() {
    let rig = rig_with(true);
    rig.create_chat("parked", "pi", "claude-bridge/claude-opus-5-5", None)
        .await;
    rig.send(
        "parked",
        "parked-m1",
        HarnessId::Pi,
        "claude-bridge/claude-opus-5-5",
    );
    let run = rig.nth_run(0).await;
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    support::wait_for_within(
        || {
            rig.chat("parked").harness_session_id.as_deref() == Some("cc-parked")
                && rig.core.sessions.session_status("parked").map(|s| s.status)
                    == Some(cypher_proto::SessionStatus::Idle)
        },
        "the source parked after its turn",
        Duration::from_secs(20),
    )
    .await;
    assert!(rig.core.sessions.has_run("parked"), "parked, not ended");
    let source = rig.open.lock().unwrap()[0].1.clone();
    let cwd = rig.chat("parked").harness_session_cwd.unwrap();
    rig.write_transcript(
        &cwd,
        "cc-parked",
        &[("user", "parked-m1"), ("assistant", "a1-last")],
    );
    let entries = rig
        .core
        .doc_host
        .open("parked")
        .unwrap()
        .doc()
        .read_entries()
        .unwrap();
    let answer = entries
        .iter()
        .rev()
        .find(|e| e.role == cypher_doc::MessageRole::Assistant)
        .unwrap();
    let reply = rig
        .client
        .call(
            cypher_rpc::methods::FORK_SESSION,
            serde_json::json!({ "requestId": "fork-p", "sourceChatId": "parked", "anchorMessageId": answer.id }),
        )
        .await
        .expect("ForkSession");
    assert_eq!(reply["kind"], "created", "{reply}");
    assert!(
        rig.core.sessions.has_run("parked") && !source.is_closed(),
        "the fork left the source's driver parked"
    );

    // The fork's own first run resumes the source's session as a fork; the
    // source is still parked afterwards.
    rig.send(
        "fork-p",
        "fork-p-m1",
        HarnessId::ClaudeCode,
        "claude-opus-5-5",
    );
    let run = rig.nth_run(1).await;
    assert_eq!(run.chat, "fork-p");
    assert_eq!(run.request.resume.as_deref(), Some("cc-parked"));
    assert!(run.fork.is_some());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rig.core.sessions.has_run("parked") && !source.is_closed());
}

/// §15.12 (phase 3 live): a child with no model (neither the call nor its
/// profile names one) got `model: null` and ran on Pi's default model. A
/// native parent's child is a native chat on the parent's CC model, at the
/// parent's effort.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_with_no_model_runs_on_its_native_parents_model_and_runtime() {
    let rig = rig();
    rig.create_chat("parent", "claude-code", "claude-opus-5-5", Some("low"))
        .await;
    rig.core
        .workspace
        .set_chat_runtime("parent", cypher_proto::CLAUDE_SDK_RUNTIME)
        .unwrap();
    let reply = rig
        .client
        .call(
            cypher_rpc::methods::START_SUBAGENT,
            serde_json::json!({
                "parentChatId": "parent",
                "runId": "run-unnamed",
                "agent": "actor",
                "task": "Do it",
                "mode": "async",
                "systemPrompt": "You act.",
                "tools": [],
                "messageRoot": "/tmp/pi-subagents-messages/y",
                "childIndex": 0,
            }),
        )
        .await
        .expect("StartSubagent");
    let child = reply["childChatId"].as_str().unwrap().to_owned();
    let run = rig.nth_run(0).await;
    assert_eq!(run.chat, child);
    assert_eq!(run.harness, HarnessId::ClaudeCode, "the parent's runtime");
    assert_eq!(
        run.request.model.as_deref(),
        Some("claude-opus-5-5"),
        "the parent's model"
    );
    assert_eq!(run.request.reasoning, Some(ReasoningLevel::Low));
    let row = rig.chat(&child);
    assert!(row.is_claude_native());
    let config = row.config.unwrap();
    assert_eq!(
        (config.harness, config.model.as_deref()),
        (HarnessId::ClaudeCode, Some("claude-opus-5-5"))
    );
}
