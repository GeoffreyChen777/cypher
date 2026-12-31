//! ClaudeHarness against the scripted driver in
//! `tests/fixtures/fake-claude-driver.sh` (no Node, no SDK): the wire of
//! protocol/vectors/agent-events-v1.json, the run lifecycle, and the §6.3
//! process-group sweep.

use crate::common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use common::{controls_answering, dones, request};
use cypher_harness::claude::ClaudeHarness;
use cypher_harness::{
    BotRunEnv, CancellationToken, Harness, HarnessError, RunControls, RunHostContext, RunProfile,
    SteerMessage,
};
use cypher_proto::{
    AgentEvent, BotOrigin, DoneStatus, HarnessId, SandboxLevel, ToolCall, UserInputAnswer,
};

type Events = BoxStream<'static, Result<AgentEvent, HarnessError>>;

struct Rig {
    dir: tempfile::TempDir,
    harness: ClaudeHarness,
}

impl Rig {
    fn new() -> Self {
        Self::with_major("1")
    }

    fn with_major(major: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("driver.log");
        let harness = ClaudeHarness::new(dir.path().join("state"))
            .with_command(
                common::fixture("fake-claude-driver.sh"),
                vec![log.display().to_string(), major.into()],
            )
            .with_agent_dir(dir.path().join("agent"))
            .with_graces(
                Duration::from_millis(300),
                Duration::from_millis(300),
                Duration::from_millis(500),
            );
        Self { dir, harness }
    }

    fn log_path(&self) -> PathBuf {
        self.dir.path().join("driver.log")
    }

    /// Every frame the driver read, in order.
    fn frames(&self) -> Vec<Value> {
        std::fs::read_to_string(self.log_path())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn frames_of(&self, kind: &str) -> Vec<Value> {
        self.frames()
            .into_iter()
            .filter(|f| f["type"] == kind)
            .collect()
    }
}

fn host(chat: &str) -> RunHostContext {
    RunHostContext {
        chat_id: Some(chat.into()),
        task_id: Some(format!("chat:{chat}")),
        owner_words: Some(r#"["push it"]"#.into()),
        message_id: Some("5d0c6a52-2a3e-4d36-9b8e-0e9f4a8f4c11".into()),
        ..Default::default()
    }
}

fn with_host(
    (mut controls, steer, token): (RunControls, mpsc::Sender<SteerMessage>, CancellationToken),
    chat: &str,
) -> (RunControls, mpsc::Sender<SteerMessage>, CancellationToken) {
    controls.host = host(chat);
    (controls, steer, token)
}

async fn next(stream: &mut Events) -> Option<AgentEvent> {
    tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("an event in time")
        .map(|event| event.expect("stream event"))
}

/// Events up to and including the next Done.
async fn until_done(stream: &mut Events) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    while let Some(event) = next(stream).await {
        let done = matches!(event, AgentEvent::Done { .. });
        events.push(event);
        if done {
            break;
        }
    }
    events
}

async fn rest(stream: &mut Events) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    while let Some(event) = next(stream).await {
        events.push(event);
    }
    events
}

#[tokio::test]
async fn streams_text_and_thinking_and_closes_when_the_mailbox_closes() {
    let rig = Rig::new();
    let (controls, steer, _token) = with_host(controls_answering("x"), "chat-1");
    drop(steer);
    let mut stream = rig
        .harness
        .run(
            request("scenario:stream", Some("claude-bridge/claude-haiku-5-5")),
            controls,
        )
        .await
        .unwrap();
    let events = rest(&mut stream).await;
    let kinds: Vec<&str> = events
        .iter()
        .map(|e| match e {
            AgentEvent::SessionStarted { .. } => "started",
            AgentEvent::AvailableCommands { .. } => "commands",
            AgentEvent::ReasoningDelta { .. } => "reasoning",
            AgentEvent::TextDelta { .. } => "text",
            AgentEvent::Error { .. } => "error",
            AgentEvent::AssistantMessageCompleted { .. } => "completed",
            AgentEvent::Usage { .. } => "usage",
            AgentEvent::Done { .. } => "done",
            _ => "other",
        })
        .collect();
    // The unknown frame is ignored; the line that is no JSON is a protocol
    // error, and the run goes on.
    assert_eq!(
        kinds,
        [
            "started",
            "commands",
            "reasoning",
            "text",
            "error",
            "text",
            "completed",
            "usage",
            "done"
        ]
    );
    let AgentEvent::SessionStarted { harness, .. } = &events[0] else {
        panic!()
    };
    assert_eq!(*harness, HarnessId::ClaudeCode);
    assert!(
        matches!(&events[4], AgentEvent::Error { message } if message.contains("protocol error"))
    );
    assert!(matches!(
        events.last(),
        Some(AgentEvent::Done { status: DoneStatus::Completed, result: Some(r), session_id: Some(_), .. }) if r == "Hello world"
    ));
    // start, then the first send under the Cypher message id, then close.
    let frames = rig.frames();
    let types: Vec<&str> = frames.iter().map(|f| f["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["start", "send", "close"]);
    let config = &frames[0]["config"];
    assert_eq!(config["model"], "claude-haiku-5-5");
    assert_eq!(config["sandbox"], "workspace-write");
    assert_eq!(config["resume"], Value::Null);
    assert_eq!(config["configDir"], Value::Null);
    assert_eq!(frames[1]["uuid"], "5d0c6a52-2a3e-4d36-9b8e-0e9f4a8f4c11");
    assert_eq!(frames[1]["text"], "scenario:stream");
}

#[tokio::test]
async fn a_turn_the_driver_answers_itself_needs_no_session_start() {
    let mut rig = Rig::new();
    rig.harness = rig
        .harness
        .with_handshake_timeout(Duration::from_millis(400));
    let (controls, steer, _token) = with_host(controls_answering("x"), "chat-cmd");
    let mut stream = rig
        .harness
        .run(
            request("scenario:command", Some("claude-bridge/claude-opus-5-5")),
            controls,
        )
        .await
        .unwrap();
    let first = until_done(&mut stream).await;
    assert!(matches!(&first[0], AgentEvent::TextDelta { text } if text == "Fast mode disabled."));
    assert!(matches!(
        first.last(),
        Some(AgentEvent::Done {
            status: DoneStatus::Completed,
            ..
        })
    ));
    // Parked past the handshake timeout: the answered turn counts as started.
    tokio::time::sleep(Duration::from_millis(800)).await;
    drop(steer);
    let after = rest(&mut stream).await;
    assert!(
        !after.iter().any(|e| matches!(e, AgentEvent::Error { .. })),
        "{after:?}"
    );
}

#[tokio::test]
async fn translation_side_band_events_pass_through() {
    let rig = Rig::new();
    let (controls, steer, _token) = with_host(controls_answering("x"), "chat-tr");
    drop(steer);
    let mut stream = rig
        .harness
        .run(
            request("scenario:translate", Some("claude-bridge/claude-opus-5-5")),
            controls,
        )
        .await
        .unwrap();
    let events = rest(&mut stream).await;
    let side: Vec<&AgentEvent> = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                AgentEvent::Translation { .. } | AgentEvent::InputTranslation { .. }
            )
        })
        .collect();
    assert_eq!(
        side,
        [
            &AgentEvent::InputTranslation {
                source: "请解释".into(),
                text: "Please explain".into()
            },
            &AgentEvent::Translation {
                text: "All done.\n\n---\n\n全部完成。".into(),
                source: None
            },
            &AgentEvent::Translation {
                text: "Let me look.\n\n---\n\n我看看。".into(),
                source: Some("Let me look.".into())
            },
        ]
    );
    assert!(matches!(events.last(), Some(AgentEvent::Done { .. })));
}

#[tokio::test]
async fn tool_call_progress_and_capped_result() {
    let rig = Rig::new();
    let (controls, steer, _token) = with_host(controls_answering("x"), "chat-2");
    drop(steer);
    let mut stream = rig
        .harness
        .run(request("scenario:tool", None), controls)
        .await
        .unwrap();
    let events = rest(&mut stream).await;
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolCall { id, call: ToolCall::Exec { command } } if id == "toolu_1" && command == "cargo test"
    )));
    // The second update came within the throttle; the late one after the
    // result is dropped.
    let progress: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolProgress { output, .. } => Some(output.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(progress, ["running 1"]);
    let output = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolResult {
                output,
                is_error: false,
                ..
            } => output.clone(),
            _ => None,
        })
        .unwrap();
    assert!(output.len() < 20_000, "{}", output.len());
    assert!(output.ends_with("[truncated]"));
    assert_eq!(dones(&events), [(DoneStatus::Completed, None)]);
}

#[tokio::test]
async fn policy_ask_goes_to_request_input_and_the_answer_back() {
    let rig = Rig::new();
    let (controls, steer, _token) = with_host(controls_answering("Allow once"), "chat-3");
    drop(steer);
    let mut stream = rig
        .harness
        .run(request("scenario:ask", None), controls)
        .await
        .unwrap();
    let events = rest(&mut stream).await;
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolResult { id, output: Some(o), permission: Some(_), .. } if id == "toolu_push" && o == "pushed"
    )));
    let answers = rig.frames_of("answer");
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["requestId"], "ask-3");
    let decoded: Vec<UserInputAnswer> =
        serde_json::from_value(answers[0]["answers"].clone()).unwrap();
    assert_eq!(decoded[0].question_id, "ask-3");
    assert_eq!(decoded[0].labels, ["Allow once"]);
}

#[tokio::test]
async fn a_withdrawn_ask_drops_the_receiver_and_sends_no_answer() {
    let rig = Rig::new();
    let (mut controls, steer, _token) = with_host(controls_answering("x"), "chat-4");
    drop(steer);
    let held: Arc<Mutex<Vec<oneshot::Sender<Vec<UserInputAnswer>>>>> = Arc::default();
    let slot = held.clone();
    controls.request_input = Box::new(move |_questions| {
        let (tx, rx) = oneshot::channel();
        slot.lock().unwrap().push(tx);
        rx
    });
    let mut stream = rig
        .harness
        .run(request("scenario:withdraw", None), controls)
        .await
        .unwrap();
    let events = until_done(&mut stream).await;
    assert_eq!(dones(&events), [(DoneStatus::Completed, None)]);
    {
        let senders = held.lock().unwrap();
        assert_eq!(senders.len(), 1);
        assert!(
            senders[0].is_closed(),
            "the engine sees the dialog resolved"
        );
    }
    rest(&mut stream).await;
    assert!(rig.frames_of("answer").is_empty());
}

#[tokio::test]
async fn a_steer_rides_send_and_comes_back_as_steered() {
    let rig = Rig::new();
    let (controls, steer, _token) = with_host(controls_answering("x"), "chat-5");
    let mut stream = rig
        .harness
        .run(request("scenario:steer", None), controls)
        .await
        .unwrap();
    loop {
        if let Some(AgentEvent::TextDelta { text }) = next(&mut stream).await
            && text == "before"
        {
            break;
        }
    }
    steer
        .send(SteerMessage {
            prompt: "Also end with BANANA".into(),
            message_id: Some("steer-1".into()),
            attachments: vec!["/tmp/a.png".into()],
        })
        .await
        .unwrap();
    let events = until_done(&mut stream).await;
    assert!(matches!(
        &events[0],
        AgentEvent::Steered { assistant_message_id, next_assistant_message_id } if assistant_message_id.as_deref() == Some("m-1") && next_assistant_message_id.as_deref() == Some("m-2")
    ));
    assert!(matches!(&events[1], AgentEvent::TextDelta { text } if text == "after"));
    // Parked: the next mailbox message opens another turn.
    steer
        .send(SteerMessage {
            prompt: "again".into(),
            message_id: Some("m-next".into()),
            attachments: Vec::new(),
        })
        .await
        .unwrap();
    let events = until_done(&mut stream).await;
    assert!(matches!(&events[0], AgentEvent::Steered { .. }));
    assert_eq!(dones(&events), [(DoneStatus::Completed, None)]);
    // A live level change reaches the parked driver.
    assert!(rig.harness.apply_level("chat-5", SandboxLevel::ReadOnly));
    drop(steer);
    assert!(rest(&mut stream).await.is_empty());
    let sends = rig.frames_of("send");
    assert_eq!(sends.len(), 3);
    assert_eq!(sends[1]["uuid"], "steer-1");
    assert_eq!(sends[1]["text"], "Also end with BANANA");
    assert_eq!(sends[1]["attachments"][0], "/tmp/a.png");
    assert_eq!(sends[2]["uuid"], "m-next");
    let levels = rig.frames_of("level");
    assert_eq!(levels.len(), 1);
    assert_eq!(levels[0]["sandbox"], "read-only");
    assert_eq!(rig.frames().last().unwrap()["type"], "close");
    // The policy's level file follows too.
    let level: Value = serde_json::from_slice(
        &std::fs::read(
            rig.dir
                .path()
                .join("agent/cypher-permissions/levels/chat-5.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(level["level"], "read-only");
}

#[tokio::test]
async fn interrupt_writes_interrupt_and_ends_with_done_interrupted() {
    let rig = Rig::new();
    let (controls, _steer, token) = with_host(controls_answering("x"), "chat-6");
    let mut stream = rig
        .harness
        .run(request("scenario:interrupt", None), controls)
        .await
        .unwrap();
    loop {
        if let Some(AgentEvent::TextDelta { .. }) = next(&mut stream).await {
            break;
        }
    }
    token.cancel();
    let events = rest(&mut stream).await;
    assert_eq!(dones(&events), [(DoneStatus::Interrupted, None)]);
    assert_eq!(rig.frames_of("interrupt").len(), 1);
}

#[tokio::test]
async fn a_driver_deaf_to_interrupt_is_killed_with_its_group() {
    let rig = Rig::new();
    let (controls, _steer, token) = with_host(controls_answering("x"), "chat-7");
    let mut stream = rig
        .harness
        .run(request("scenario:deaf", None), controls)
        .await
        .unwrap();
    assert!(matches!(
        next(&mut stream).await,
        Some(AgentEvent::SessionStarted { .. })
    ));
    token.cancel();
    let started = std::time::Instant::now();
    let events = rest(&mut stream).await;
    assert_eq!(dones(&events), [(DoneStatus::Interrupted, None)]);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_crash_is_error_and_done_errored_and_the_next_run_resumes() {
    let rig = Rig::new();
    let (controls, _steer, _token) = with_host(controls_answering("x"), "chat-8");
    let mut stream = rig
        .harness
        .run(request("scenario:crash", None), controls)
        .await
        .unwrap();
    let events = rest(&mut stream).await;
    let error = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Error { message } => Some(message.clone()),
            _ => None,
        })
        .unwrap();
    assert!(error.contains("something broke"), "{error}");
    assert!(error.contains("exit code 3"), "{error}");
    let Some(AgentEvent::Done {
        status: DoneStatus::Errored,
        session_id: Some(session),
        error: Some(_),
        ..
    }) = events.last()
    else {
        panic!("{events:?}")
    };
    assert_eq!(session, "crashed-session");

    // The engine stores Done's session id and hands it back as `resume`.
    let rig2 = Rig::new();
    let (controls, steer, _token) = with_host(controls_answering("x"), "chat-8");
    drop(steer);
    let mut resumed = request("scenario:resume", None);
    resumed.resume = Some(session.clone());
    let mut stream = rig2.harness.run(resumed, controls).await.unwrap();
    let events = rest(&mut stream).await;
    assert_eq!(dones(&events), [(DoneStatus::Completed, None)]);
    assert_eq!(
        rig2.frames_of("start")[0]["config"]["resume"],
        "crashed-session"
    );
}

#[tokio::test]
async fn another_wire_major_is_refused() {
    let rig = Rig::with_major("2");
    let (controls, _steer, _token) = with_host(controls_answering("x"), "chat-9");
    let mut stream = rig
        .harness
        .run(request("scenario:stream", None), controls)
        .await
        .unwrap();
    let events = rest(&mut stream).await;
    let [
        AgentEvent::Error { message },
        AgentEvent::Done {
            status: DoneStatus::Errored,
            ..
        },
    ] = events.as_slice()
    else {
        panic!("{events:?}")
    };
    assert!(message.contains("wire version 2"), "{message}");
    assert!(message.contains("version 1"), "{message}");
    assert!(rig.frames_of("start").is_empty());
}

#[cfg(unix)]
fn alive(pid: i32) -> bool {
    // A zombie no longer counts: it has nothing left to run.
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout);
    !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

#[cfg(unix)]
#[tokio::test]
async fn the_pid_file_sweep_kills_a_stray_group_when_the_driver_exits() {
    let rig = Rig::new();
    let (controls, steer, _token) = with_host(controls_answering("x"), "chat-stray");
    drop(steer);
    let mut stream = rig
        .harness
        .run(request("scenario:stray", None), controls)
        .await
        .unwrap();
    let events = rest(&mut stream).await;
    assert_eq!(dones(&events), [(DoneStatus::Completed, None)]);
    let stray: i32 = std::fs::read_to_string(rig.dir.path().join("driver.log.stray"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while alive(stray) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let ps = std::process::Command::new("ps")
        .args(["-o", "pid,ppid,pgid,stat,command", "-p", &stray.to_string()])
        .output()
        .unwrap();
    assert!(
        !alive(stray),
        "the recorded bash group was not reaped: {}",
        String::from_utf8_lossy(&ps.stdout)
    );
    let pid_file =
        cypher_harness::claude::pid_file(&rig.dir.path().join("state"), Some("chat-stray"));
    assert_eq!(std::fs::read_to_string(pid_file).unwrap(), "");
}

#[cfg(unix)]
#[tokio::test]
async fn the_boot_sweep_spares_a_reused_pid() {
    // A live process the file names with another start time: not ours.
    let dir = tempfile::tempdir().unwrap();
    let mut other = std::process::Command::new("perl")
        .args(["-e", "setpgrp(0, 0); exec @ARGV", "sleep", "30"])
        .spawn()
        .unwrap();
    let pid = other.id();
    let state = dir.path().join("state");
    let file = cypher_harness::claude::pid_file(&state, Some("c"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        format!("{{\"op\":\"spawn\",\"pgid\":{pid},\"pid\":{pid},\"startMs\":1000,\"toolUseId\":\"t\"}}\n"),
    )
    .unwrap();
    let harness = ClaudeHarness::new(state.clone());
    let reaped = tokio::task::spawn_blocking(move || harness.sweep_stale_groups())
        .await
        .unwrap();
    assert!(reaped.is_empty());
    assert!(alive(pid as i32));
    let _ = other.kill();
    let _ = other.wait();
}

fn env_of(cmd: &tokio::process::Command, key: &str) -> Option<Option<String>> {
    cmd.as_std()
        .get_envs()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
}

#[test]
fn per_chat_env_and_start_config() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let agent = dir.path().join("agent");
    let runtime = dir.path().join("runtime");
    std::fs::create_dir_all(runtime.join("bin")).unwrap();
    std::fs::create_dir_all(runtime.join("claude-driver")).unwrap();
    std::fs::write(runtime.join("bin/node"), "").unwrap();
    std::fs::write(runtime.join("claude-driver/main.mjs"), "").unwrap();
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::write(
        agent.join("mcp.json"),
        r#"{"mcpServers":{"github":{"command":"github-mcp"},"cypher":{"command":"x"}}}"#,
    )
    .unwrap();
    let harness = ClaudeHarness::new(state.clone())
        .with_runtime(runtime.clone(), agent.clone())
        .with_engine_bridge(Some("/tmp/engine.sock".into()));
    assert!(harness.installed());
    let mut req = request("hi", Some("claude-bridge/claude-opus-5-5"));
    req.model_options
        .insert(cypher_proto::FAST_MODEL_OPTION.into(), Value::Bool(true));
    req.resume = Some("sess-1".into());
    let mut host = host("chat/1");
    host.memory_prompt = Some("## Memory".into());
    let cmd = harness.spawn_command(&req, &host).unwrap();
    // `node <runtime>/claude-driver/main.mjs`, nothing else on argv.
    assert_eq!(cmd.as_std().get_program(), runtime.join("bin/node"));
    let args: Vec<String> = cmd
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        [runtime.join("claude-driver/main.mjs").display().to_string()]
    );
    let path = env_of(&cmd, "PATH").flatten().unwrap();
    assert!(
        path.starts_with(&runtime.join("bin").display().to_string()),
        "{path}"
    );
    assert_eq!(env_of(&cmd, "CYPHER_CHAT_ID"), Some(Some("chat/1".into())));
    assert_eq!(
        env_of(&cmd, "CYPHER_TASK_ID"),
        Some(Some("chat:chat/1".into()))
    );
    assert_eq!(
        env_of(&cmd, "CYPHER_OWNER_WORDS"),
        Some(Some(r#"["push it"]"#.into()))
    );
    assert_eq!(
        env_of(&cmd, "CYPHER_PERMISSION_LEVEL"),
        Some(Some("workspace-write".into()))
    );
    assert_eq!(
        env_of(&cmd, "CYPHER_ENGINE_SOCKET"),
        Some(Some("/tmp/engine.sock".into()))
    );
    assert_eq!(env_of(&cmd, "CYPHER_MEMORY"), Some(Some("1".into())));
    assert_eq!(env_of(&cmd, "CYPHER_BOT_ID"), Some(None), "cleared");
    assert_eq!(env_of(&cmd, "CYPHER_BOT_NAME"), Some(None), "cleared");
    assert_eq!(env_of(&cmd, "CLAUDE_CONFIG_DIR"), Some(None), "cleared");
    assert_eq!(
        env_of(&cmd, "CYPHER_CLAUDE_PID_FILE"),
        Some(Some(
            state
                .join("claude-runtime/chat_1/pids.jsonl")
                .display()
                .to_string()
        ))
    );
    assert_eq!(
        env_of(&cmd, "CYPHER_PERMISSION_LEVEL_FILE"),
        Some(Some(
            agent
                .join("cypher-permissions/levels/chat_1.json")
                .display()
                .to_string()
        ))
    );
    assert!(
        env_of(&cmd, "CYPHER_ENGINE_CLIENT_MODULE")
            .flatten()
            .is_some()
    );

    let start = harness.start_frame(&req, &host).unwrap();
    let config = &start["config"];
    assert_eq!(config["model"], "claude-opus-5-5");
    assert_eq!(config["fastMode"], true);
    assert_eq!(config["resume"], "sess-1");
    assert_eq!(config["appendSystemPrompt"], "## Memory");
    assert_eq!(config["botToolsModule"], Value::Null);
    let memory = config["memoryToolsModule"].as_str().unwrap();
    assert!(Path::new(memory).is_file(), "{memory}");
    // The app's prompt files every Pi loads with `-e`, for the driver's
    // prompt blocks and `/explain` (docs/design/commands.md §1.2).
    let rendering = config["chatRenderingModule"].as_str().unwrap();
    assert!(
        std::fs::read_to_string(rendering)
            .unwrap()
            .contains("export const CHAT_RENDERING"),
        "{rendering}"
    );
    let explain = config["explainModule"].as_str().unwrap();
    assert!(
        std::fs::read_to_string(explain)
            .unwrap()
            .contains("export function statusText"),
        "{explain}"
    );
    assert_eq!(
        config["mcpServers"],
        serde_json::json!({"github": {"command": "github-mcp"}})
    );

    // A bot thread gets the bot tools file and the bot env.
    host.profile = RunProfile::Bot(BotRunEnv {
        bot_id: "bot-1".into(),
        bot_name: Some("cypher".into()),
        origin: BotOrigin::Owner,
        tools: vec!["bash".into()],
        system_prompt: "You are a bot.".into(),
        workspace_roots: Vec::new(),
    });
    let start = harness.start_frame(&req, &host).unwrap();
    let bot = start["config"]["botToolsModule"].as_str().unwrap();
    assert!(Path::new(bot).is_file(), "{bot}");
    let prompt = start["config"]["appendSystemPrompt"].as_str().unwrap();
    assert!(prompt.starts_with("You are a bot."), "{prompt}");
    // Exactly its allowlist, as Pi's `--tools` (commands.md §18.2); with
    // neither codemode nor tool_search none of the owner's MCP servers.
    assert_eq!(
        start["config"]["tools"],
        serde_json::json!(["mcp__cypher__bash"])
    );
    assert_eq!(start["config"]["mcpServers"], serde_json::json!({}));
    let cmd = harness.spawn_command(&req, &host).unwrap();
    assert_eq!(env_of(&cmd, "CYPHER_BOT_ID"), Some(Some("bot-1".into())));
    assert_eq!(env_of(&cmd, "CYPHER_BOT_NAME"), Some(Some("cypher".into())));

    // Settings → Agents → System prompt (APPEND_SYSTEM.md) reaches every
    // ordinary chat, beside its memory section (step 5 found the memory
    // section replacing it, on Pi too); a profile's prompt replaces it.
    std::fs::write(agent.join("APPEND_SYSTEM.md"), "Answer in haiku.\n").unwrap();
    let start = harness.start_frame(&req, &host).unwrap();
    let prompt = start["config"]["appendSystemPrompt"].as_str().unwrap();
    assert!(prompt.starts_with("You are a bot."), "{prompt}");
    assert!(!prompt.contains("haiku"), "{prompt}");
    let mut remembering = host.clone();
    remembering.profile = RunProfile::Root;
    let start = harness.start_frame(&req, &remembering).unwrap();
    assert_eq!(
        start["config"]["appendSystemPrompt"],
        "Answer in haiku.\n\n## Memory"
    );
    let mut plain = host.clone();
    plain.profile = RunProfile::Root;
    plain.memory_prompt = None;
    let start = harness.start_frame(&req, &plain).unwrap();
    assert_eq!(start["config"]["appendSystemPrompt"], "Answer in haiku.");
    std::fs::write(agent.join("APPEND_SYSTEM.md"), "  \n").unwrap();
    let start = harness.start_frame(&req, &plain).unwrap();
    assert_eq!(start["config"]["appendSystemPrompt"], Value::Null);

    // No driver in the Runtime (1.5.2.6 and older): not installed, and a
    // run says the Runtime needs its update, which comes by itself.
    let bare = ClaudeHarness::new(state).with_runtime(dir.path().join("nowhere"), agent);
    assert!(!bare.installed());
    match bare.spawn_command(&req, &host) {
        Err(HarnessError::Unsupported(message)) => {
            assert_eq!(message, cypher_harness::claude::NEEDS_RUNTIME_UPDATE)
        }
        other => panic!("{other:?}"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_boot_sweep_kills_a_recorded_live_group() {
    let dir = tempfile::tempdir().unwrap();
    let start_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let mut stray = std::process::Command::new("perl")
        .args(["-e", "setpgrp(0, 0); exec @ARGV", "sleep", "30"])
        .spawn()
        .unwrap();
    let pid = stray.id();
    let state = dir.path().join("state");
    let file = cypher_harness::claude::pid_file(&state, Some("c"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        format!("{{\"op\":\"spawn\",\"pgid\":{pid},\"pid\":{pid},\"startMs\":{start_ms},\"toolUseId\":\"t\"}}\n"),
    )
    .unwrap();
    // setpgrp has run once perl is exec'd into sleep.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let harness = ClaudeHarness::new(state.clone());
    let reaped = tokio::task::spawn_blocking(move || harness.sweep_stale_groups())
        .await
        .unwrap();
    assert_eq!(reaped.len(), 1, "{reaped:?}");
    assert_eq!(reaped[0].pgid, pid as i32);
    assert_eq!(reaped[0].tool_use_id.as_deref(), Some("t"));
    let status = stray.wait().unwrap();
    assert!(!status.success());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "");
}

// ---- Phase 3 step 2: forks, child profiles, Fast mode (runtimes.md §6.4, §7.1, §9) ----

/// A fork of a native chat (§9): the run resumes the parent's CC session
/// with `forkSession: true`, cut at the assistant uuid the engine read from
/// the transcript, so the new session id is the fork's own.
#[tokio::test]
async fn a_fork_resumes_the_parent_session_with_fork_session_and_resume_session_at() {
    let rig = Rig::new();
    let (mut controls, steer, _token) = with_host(controls_answering("x"), "fork-chat");
    controls.host.native_fork = Some(cypher_harness::NativeFork {
        resume_session_at: Some("a-turn-1-last".into()),
    });
    drop(steer);
    let mut req = request("scenario:stream", Some("claude-bridge/claude-haiku-5-5"));
    req.resume = Some("parent-sess".into());
    let mut stream = rig.harness.run(req, controls).await.unwrap();
    rest(&mut stream).await;
    let config = &rig.frames_of("start")[0]["config"];
    assert_eq!(config["resume"], "parent-sess");
    assert_eq!(config["forkSession"], true);
    assert_eq!(config["resumeSessionAt"], "a-turn-1-last");

    // A fork with no parent session (empty-context fork) is a fresh start.
    let empty_fork = RunHostContext {
        native_fork: Some(cypher_harness::NativeFork {
            resume_session_at: Some("x".into()),
        }),
        ..host("fork-2")
    };
    let frame = rig
        .harness
        .start_frame(&request("hi", Some("claude-haiku-5-5")), &empty_fork)
        .unwrap();
    assert_eq!(frame["config"]["forkSession"], false);
    assert_eq!(frame["config"]["resumeSessionAt"], Value::Null);
    // An ordinary resume is no fork.
    let mut resumed = request("hi", Some("claude-haiku-5-5"));
    resumed.resume = Some("own".into());
    let frame = rig.harness.start_frame(&resumed, &host("plain")).unwrap();
    assert_eq!(frame["config"]["resume"], "own");
    assert_eq!(frame["config"]["forkSession"], false);
}

/// A child chat (§6.4): its profile's prompt is appended and its tools go
/// to the driver through §4's table, with the messaging tools (§15.16) and
/// `request_permission` beside file tools, as Pi's `--tools`; the driver runs
/// with the child-mode env Pi's extension keys on (its messaging channel).
#[tokio::test]
async fn a_child_run_carries_its_profile_prompt_and_tools() {
    let rig = Rig::new();
    let (mut controls, steer, _token) = with_host(controls_answering("x"), "child-chat");
    controls.host.profile = RunProfile::Child(cypher_harness::ChildRunEnv {
        read_only: true,
        system_prompt: "You review code. Never edit.".into(),
        tools: vec!["read".into(), "grep".into(), "find".into(), "bash".into()],
        model: None,
        thinking: None,
        channel_root: Some("/tmp/cypher-subagents-1/parent".into()),
        run_id: "run-1".into(),
        agent: "reviewer#run1".into(),
        child_index: 0,
    });
    let cmd = rig
        .harness
        .spawn_command(&request("hi", None), &controls.host)
        .unwrap();
    for (key, value) in [
        ("PI_SUBAGENT_ROLE", "child"),
        ("PI_SUBAGENT_CHANNEL_ROOT", "/tmp/cypher-subagents-1/parent"),
        ("PI_SUBAGENT_RUN_ID", "run-1"),
        ("PI_SUBAGENT_AGENT", "reviewer#run1"),
        ("PI_SUBAGENT_CHILD_INDEX", "0"),
        // A read-only profile: the driver's policy holds bash to a read-only sandbox.
        ("CYPHER_SUBAGENT_ACCESS", "read-only"),
    ] {
        assert_eq!(env_of(&cmd, key), Some(Some(value.into())), "{key}");
    }
    drop(steer);
    let mut stream = rig
        .harness
        .run(
            request("scenario:stream", Some("claude-bridge/claude-haiku-5-5")),
            controls,
        )
        .await
        .unwrap();
    rest(&mut stream).await;
    let config = &rig.frames_of("start")[0]["config"];
    assert_eq!(config["appendSystemPrompt"], "You review code. Never edit.");
    let tools: Vec<&str> = config["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap())
        .collect();
    assert_eq!(
        tools,
        [
            "Read",
            "mcp__cypher__grep",
            "Glob",
            "mcp__cypher__bash",
            "mcp__cypher__send_message",
            "mcp__cypher__read_inbox",
            "mcp__cypher__reply_message",
            "mcp__cypher__request_permission"
        ]
    );
    // A root chat names no tools: the chat's whole set.
    let frame = rig
        .harness
        .start_frame(&request("hi", None), &host("root"))
        .unwrap();
    assert_eq!(frame["config"]["tools"], Value::Null);
}

/// A bot thread's and a pass's allowlist is the run's whole set on Claude as
/// on Pi (commands.md §18.2): the driver's `start` names exactly Pi's
/// `--tools` in Claude's names (`read` is `Read`, `find` `Glob`, the web
/// tools CC's, `request_permission` beside file tools), an empty list
/// included, and the owner's MCP servers only when the list reaches MCP
/// (codemode or tool_search; Pi's `--no-mcp` otherwise).
#[tokio::test]
async fn a_bot_threads_allowlist_is_its_whole_set_on_the_driver_as_on_pi() {
    let rig = Rig::new();
    std::fs::create_dir_all(rig.dir.path().join("agent")).unwrap();
    std::fs::write(
        rig.dir.path().join("agent/mcp.json"),
        r#"{"mcpServers":{"github":{"command":"github-mcp"}}}"#,
    )
    .unwrap();
    let pi = cypher_harness::pi::PiHarness::new(rig.dir.path().join("pi"))
        .with_executable(common::fixture("fake-pi.sh"));
    let bot = |tools: &[&str]| {
        RunProfile::Bot(BotRunEnv {
            bot_id: "bot-1".into(),
            bot_name: Some("cypher".into()),
            origin: BotOrigin::Owner,
            tools: tools.iter().map(|t| t.to_string()).collect(),
            system_prompt: "You are a bot.".into(),
            workspace_roots: Vec::new(),
        })
    };
    let pass = RunProfile::Memory(cypher_harness::MemoryRunEnv {
        tools: cypher_proto::MEMORY_TOOLS.map(String::from).to_vec(),
        system_prompt: "Consolidate.".into(),
    });
    let cases = [
        (
            bot(&[
                "list_projects",
                "read",
                "find",
                "bash",
                "ask_user",
                "codemode",
                "web_search",
                "url_context",
            ]),
            vec![
                "mcp__cypher__list_projects",
                "Read",
                "Glob",
                "mcp__cypher__bash",
                "mcp__cypher__ask_user",
                "mcp__cypher__codemode",
                "WebSearch",
                "WebFetch",
                "mcp__cypher__request_permission",
            ],
            true,
        ),
        (
            bot(&["list_projects", "memory"]),
            vec!["mcp__cypher__list_projects", "mcp__cypher__memory"],
            false,
        ),
        (bot(&[]), vec![], false),
        (
            pass,
            vec![
                "mcp__cypher__memory",
                "mcp__cypher__search_history",
                "mcp__cypher__read_history",
            ],
            false,
        ),
    ];
    for (n, (profile, claude, mcp)) in cases.into_iter().enumerate() {
        let mut host = host(&format!("bot-chat-{n}"));
        host.profile = profile;
        // Pi's launch, as `crates/harness/tests/it/pi.rs` pins it.
        let args: Vec<String> = pi
            .spawn_command(None, &host, None)
            .unwrap()
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let at = args.iter().position(|a| a == "--tools").expect("--tools");
        let pi_tools: Vec<String> = args[at + 1]
            .split(',')
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect();
        assert_eq!(
            cypher_harness::claude::wire::claude_tool_names(&pi_tools),
            claude,
            "case {n}: {pi_tools:?}"
        );
        assert_eq!(!args.iter().any(|a| a == "--no-mcp"), mcp, "case {n}");
        // The driver's start, on the wire.
        let (mut controls, steer, _token) = controls_answering("x");
        controls.host = host;
        drop(steer);
        let mut stream = rig
            .harness
            .run(
                request("scenario:stream", Some("claude-bridge/claude-haiku-5-5")),
                controls,
            )
            .await
            .unwrap();
        rest(&mut stream).await;
        let config = rig.frames_of("start")[n]["config"].clone();
        assert_eq!(config["tools"], serde_json::json!(claude), "case {n}");
        let servers = config["mcpServers"].as_object().unwrap();
        assert_eq!(servers.contains_key("github"), mcp, "case {n}: {servers:?}");
    }
}

/// The `/` menu's Fast mode toggle (§7.1): `level {fastMode}` to a live
/// driver; with none, the next start's `fastMode` (taken once).
#[tokio::test]
async fn fast_mode_goes_to_a_live_driver_as_a_level_frame_else_to_the_next_start() {
    let rig = Rig::new();
    let (controls, steer, _token) = with_host(controls_answering("x"), "fast-chat");
    let mut stream = rig
        .harness
        .run(
            request("scenario:stream", Some("claude-bridge/claude-opus-5-5")),
            controls,
        )
        .await
        .unwrap();
    until_done(&mut stream).await;
    assert!(rig.harness.set_fast_mode("fast-chat", true));
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(steer);
    rest(&mut stream).await;
    let levels = rig.frames_of("level");
    assert_eq!(levels.len(), 1, "{levels:?}");
    assert_eq!(levels[0]["fastMode"], true);
    assert!(levels[0].get("sandbox").is_none());

    // No live driver: the toggle waits for the chat's next start.
    assert!(rig.harness.set_fast_mode("parked-chat", false));
    assert_eq!(rig.harness.pending_fast_mode("parked-chat"), Some(false));
    assert_eq!(
        rig.harness.pending_fast_mode("fast-chat"),
        None,
        "taken live"
    );
    let first = rig
        .harness
        .start_frame(&request("hi", None), &host("parked-chat"))
        .unwrap();
    assert_eq!(first["config"]["fastMode"], false);
    let second = rig
        .harness
        .start_frame(&request("hi", None), &host("parked-chat"))
        .unwrap();
    assert_eq!(second["config"]["fastMode"], Value::Null, "taken once");
    assert_eq!(rig.harness.pending_fast_mode("parked-chat"), None);
}

// ---- Refactor step 1: one-shot runs keep nothing (runtimes.md §15.12) ----

/// A one-shot run (a title, a progress reading, a summary: the engine's
/// `collect_text`) starts the driver with `persistSession: false`, so it is
/// never saved as a CC transcript in `~/.claude/projects`; a chat's run
/// persists (D2).
#[test]
fn a_one_shot_run_starts_without_persisting_its_session() {
    let rig = Rig::new();
    let one_shot = RunHostContext {
        one_shot: true,
        ..Default::default()
    };
    let frame = rig
        .harness
        .start_frame(&request("Reply with ONLY a title", None), &one_shot)
        .unwrap();
    assert_eq!(frame["config"]["persistSession"], false);
    let frame = rig
        .harness
        .start_frame(&request("hi", None), &host("a-chat"))
        .unwrap();
    assert_eq!(frame["config"]["persistSession"], true);
}

/// Computer Use v1 (Milestone M2b): `ClaudeHarness` injects `desktopToolsModule`,
/// `CYPHER_DESKTOP_CONTROL`, and `<computer_use>` prompt guidance ONLY for normal
/// local interactive Root runs with `desktop_prompt` set.
#[test]
fn desktop_control_injection_gating_on_claude_harness() {
    use cypher_harness::{
        BotRunEnv, ChildRunEnv, DESKTOP_CONTROL_PROMPT, MemoryRunEnv, RunProfile,
    };
    use cypher_proto::BotOrigin;

    let rig = Rig::new();
    let req = request("hi", None);
    let env_of = |cmd: &tokio::process::Command, key: &str| {
        cmd.as_std()
            .get_envs()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.map(|s| s.to_string_lossy().into_owned()))
    };

    // Enabled local interactive root run.
    let enabled = RunHostContext {
        desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
        ..host("chat-local")
    };
    let frame = rig.harness.start_frame(&req, &enabled).unwrap();
    let module = frame["config"]["desktopToolsModule"]
        .as_str()
        .expect("desktopToolsModule string");
    assert!(module.ends_with("cypher-desktop-tools.ts"), "{module}");
    assert!(std::path::Path::new(module).is_file(), "{module} staged");
    assert!(
        frame["config"]["appendSystemPrompt"]
            .as_str()
            .is_some_and(|s| s.contains("<computer_use>")),
        "{frame}"
    );
    let cmd = rig.harness.spawn_command(&req, &enabled).unwrap();
    assert_eq!(
        env_of(&cmd, "CYPHER_DESKTOP_CONTROL"),
        Some(Some("1".into()))
    );

    // Every ineligible run keeps `desktopToolsModule: null`, omits `<computer_use>`,
    // and clears `CYPHER_DESKTOP_CONTROL`.
    let blocked: Vec<(&str, RunHostContext)> = vec![
        ("disabled", host("chat-off")),
        (
            "one_shot",
            RunHostContext {
                one_shot: true,
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                ..host("chat-oneshot")
            },
        ),
        (
            "no chat_id",
            RunHostContext {
                chat_id: None,
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                ..Default::default()
            },
        ),
        (
            "bot",
            RunHostContext {
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                profile: RunProfile::Bot(BotRunEnv {
                    bot_id: "b1".into(),
                    bot_name: None,
                    origin: BotOrigin::Routine,
                    tools: vec!["list_projects".into()],
                    system_prompt: "Routine.".into(),
                    workspace_roots: Vec::new(),
                }),
                ..host("chat-bot")
            },
        ),
        (
            "child",
            RunHostContext {
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                profile: RunProfile::Child(ChildRunEnv {
                    system_prompt: "Child.".into(),
                    tools: vec!["read".into()],
                    model: None,
                    thinking: None,
                    channel_root: None,
                    run_id: "r1".into(),
                    agent: "reviewer".into(),
                    child_index: 0,
                    read_only: true,
                }),
                ..host("chat-child")
            },
        ),
        (
            "memory pass",
            RunHostContext {
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                profile: RunProfile::Memory(MemoryRunEnv {
                    tools: vec!["memory".into()],
                    system_prompt: "Consolidate.".into(),
                }),
                ..host("chat-mem")
            },
        ),
    ];

    for (label, ctx) in &blocked {
        let frame = rig.harness.start_frame(&req, ctx).unwrap();
        assert_eq!(
            frame["config"]["desktopToolsModule"],
            Value::Null,
            "{label}: desktopToolsModule must be null"
        );
        assert!(
            !frame["config"]["appendSystemPrompt"]
                .as_str()
                .unwrap_or_default()
                .contains("<computer_use>"),
            "{label}: appendSystemPrompt must not include <computer_use>"
        );
        let cmd = rig.harness.spawn_command(&req, ctx).unwrap();
        assert_eq!(
            env_of(&cmd, "CYPHER_DESKTOP_CONTROL"),
            Some(None),
            "{label}: must clear CYPHER_DESKTOP_CONTROL"
        );
    }

    // Mode B (DelegatedRun) passes desktopMode: "run" and CYPHER_DESKTOP_CONTROL=run.
    let delegated = RunHostContext {
        desktop_prompt: Some(cypher_harness::DESKTOP_RUN_PROMPT.into()),
        desktop_mode: cypher_harness::DesktopControlMode::DelegatedRun,
        ..host("chat-delegated")
    };
    let delegated_frame = rig.harness.start_frame(&req, &delegated).unwrap();
    assert_eq!(delegated_frame["config"]["desktopMode"], "run");
    assert!(
        delegated_frame["config"]
            .get("desktopImageWindow")
            .is_none()
    );
    let delegated_cmd = rig.harness.spawn_command(&req, &delegated).unwrap();
    assert_eq!(
        env_of(&delegated_cmd, "CYPHER_DESKTOP_CONTROL"),
        Some(Some("run".into()))
    );

    // DesktopSubRunner: locked to the 4 mcp__cypher__desktop_* tools (zero built-ins, zero owner MCP),
    // persistSession: false, desktopMode: "direct", desktopImageWindow: 2, no chatRendering/explain modules.
    let sub = RunHostContext {
        profile: RunProfile::DesktopSubRunner(cypher_harness::DesktopSubRunnerEnv {
            sub_run_id: "sub-claude-1".into(),
            system_prompt: "Execute desktop task.".into(),
            image_window: 2,
        }),
        ..host("chat-parent")
    };
    let sub_frame = rig.harness.start_frame(&req, &sub).unwrap();
    assert_eq!(sub_frame["config"]["persistSession"], false);
    assert_eq!(sub_frame["config"]["desktopMode"], "direct");
    assert_eq!(sub_frame["config"]["desktopImageWindow"], 2);
    assert_eq!(sub_frame["config"]["chatRenderingModule"], Value::Null);
    assert_eq!(sub_frame["config"]["explainModule"], Value::Null);
    assert_eq!(sub_frame["config"]["mcpServers"], serde_json::json!({}));
    assert_eq!(
        sub_frame["config"]["tools"],
        serde_json::json!([
            "mcp__cypher__desktop_windows",
            "mcp__cypher__desktop_inspect_ui",
            "mcp__cypher__desktop_screenshot",
            "mcp__cypher__desktop_act"
        ])
    );
    let sub_cmd = rig.harness.spawn_command(&req, &sub).unwrap();
    assert_eq!(
        env_of(&sub_cmd, "CYPHER_CHAT_ID"),
        Some(Some("chat-parent".into()))
    );
    assert_eq!(
        env_of(&sub_cmd, "CYPHER_DESKTOP_IMAGE_WINDOW"),
        Some(Some("2".into()))
    );
    assert_eq!(
        env_of(&sub_cmd, cypher_harness::claude::ENV_LEVEL_FILE),
        Some(None)
    );
}
