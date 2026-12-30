//! PiHarness integration tests against the fake pi in
//! `tests/fixtures/fake-pi.sh` (no real `pi` binary involved).

use crate::common;

use std::path::PathBuf;
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::mpsc;

use common::{dones, run_to_end};
use cypher_harness::pi::PiHarness;
use cypher_harness::{
    BotRunEnv, CancellationToken, ChildRunEnv, Harness, HarnessError, RunControls, RunHostContext,
    RunProfile, SteerMessage,
};
use cypher_proto::{
    AgentEvent, AnsweredModel, BotOrigin, DoneStatus, HarnessId, NoticeLevel, ReasoningLevel,
    RunRequest, SteeringMode, ToolCall,
};

/// The session file the fake pi reports by default: it now derives its
/// session paths from the `--session-dir` the harness passes (real pi stores
/// every session under its session dir), so the expectation follows the
/// harness's managed root.
fn fixture_session_file() -> String {
    std::env::temp_dir()
        .join("cypher-pi-test-sessions")
        .join("session.jsonl")
        .to_string_lossy()
        .into_owned()
}

fn fixture_path() -> PathBuf {
    common::fixture("fake-pi.sh")
}

fn harness() -> PiHarness {
    // The fake pi ignores --session-dir; a shared scratch path is fine
    // (PiHarness::run create_dir_all's it idempotently).
    PiHarness::new(std::env::temp_dir().join("cypher-pi-test-sessions"))
        .with_executable(fixture_path())
}

#[tokio::test]
async fn mcp_login_forwards_remote_callback_to_the_original_dialog() {
    let (requests, mut incoming) = mpsc::channel(4);
    let (responses, rx) = mpsc::channel(4);
    let work = tokio::spawn(async move {
        harness()
            .run_slash_interactive(
                "scenario:mcp-login",
                cypher_harness::SlashUi {
                    requests,
                    responses: rx,
                    cancel: CancellationToken::new(),
                },
            )
            .await
    });
    let (_, link) = tokio::time::timeout(Duration::from_secs(5), incoming.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(link["method"], "notify");
    assert!(
        link["message"]
            .as_str()
            .unwrap()
            .contains("https://auth.example/authorize")
    );
    let (id, payload) = tokio::time::timeout(Duration::from_secs(5), incoming.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(id, "oauth-dialog");
    assert_eq!(payload["method"], "input");
    assert!(
        !work.is_finished(),
        "must wait for the browser callback, not cancel input"
    );
    responses.send((id, serde_json::json!({"value":"http://localhost:8976/callback?state=attempt&code=fixture"}))).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .unwrap()
        .unwrap();
    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test]
async fn mcp_login_cancellation_reaps_the_waiting_command() {
    let (requests, mut incoming) = mpsc::channel(4);
    let (_responses, rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let child_cancel = cancel.clone();
    let work = tokio::spawn(async move {
        harness()
            .run_slash_interactive(
                "scenario:mcp-login",
                cypher_harness::SlashUi {
                    requests,
                    responses: rx,
                    cancel: child_cancel,
                },
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), incoming.recv())
        .await
        .unwrap()
        .unwrap();
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .unwrap()
        .unwrap();
    assert!(result.unwrap_err().to_string().contains("cancelled"));
}

fn request(prompt: &str) -> RunRequest {
    RunRequest {
        reasoning: Some(ReasoningLevel::Medium),
        // provider/id convention — the harness splits on the first `/`.
        ..common::request(prompt, Some("anthropic/claude-sonnet-4-20250514"))
    }
}

fn controls() -> (RunControls, mpsc::Sender<SteerMessage>, CancellationToken) {
    common::controls_answering("tokio")
}

/// The engine bridge (`CYPHER_ENGINE_SOCKET`) must be injected into every pi
/// child when `with_engine_bridge` is set — and absent otherwise. The spawn
/// seam builds the exact command a run would spawn, so no child is needed.
#[test]
fn engine_bridge_url_is_injected_into_children() {
    let url = std::ffi::OsStr::new("/tmp/cypher-ipc-fixture/agent.sock");
    let key = std::ffi::OsStr::new("CYPHER_ENGINE_SOCKET");

    let bridged = PiHarness::new(std::env::temp_dir().join("cypher-pi-bridge-sessions"))
        .with_executable(fixture_path())
        .with_engine_bridge(Some("/tmp/cypher-ipc-fixture/agent.sock".into()));
    let cmd = bridged
        .spawn_command(None, &RunHostContext::default(), None)
        .expect("command builds");
    let envs: std::collections::HashMap<_, _> = cmd.as_std().get_envs().collect();
    assert_eq!(
        envs.get(key),
        Some(&Some(url)),
        "bridged children receive CYPHER_ENGINE_SOCKET"
    );
    // The runtime's subagents patch only hosts child chats against a bridge
    // version it knows; the version rides with the socket.
    assert_eq!(
        envs.get(std::ffi::OsStr::new("CYPHER_SUBAGENT_BRIDGE")),
        Some(&Some(std::ffi::OsStr::new("2"))),
        "bridged children learn the bridge protocol version"
    );

    let plain = PiHarness::new(std::env::temp_dir().join("cypher-pi-bridge-sessions"))
        .with_executable(fixture_path());
    let cmd = plain
        .spawn_command(None, &RunHostContext::default(), None)
        .expect("command builds");
    assert!(
        cmd.as_std()
            .get_envs()
            .any(|(k, value)| k == key && value.is_none()),
        "unbridged children must clear any inherited engine socket"
    );
    assert!(
        cmd.as_std()
            .get_envs()
            .any(|(k, value)| k == "CYPHER_SUBAGENT_BRIDGE" && value.is_none()),
        "unbridged children must clear any inherited bridge version"
    );
}

fn args_of(cmd: &tokio::process::Command) -> Vec<String> {
    cmd.as_std()
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// The value `cmd` sets for `key`: `Some(None)` when it clears it, `None`
/// when it leaves it alone.
fn env_of(cmd: &tokio::process::Command, key: &str) -> Option<Option<String>> {
    cmd.as_std()
        .get_envs()
        .find(|(k, _)| *k == key)
        .map(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
}

/// Each run profile becomes exactly its own flags and env: a root run adds
/// nothing beyond the extensions every run loads, a child run its allowlist plus the messaging tools, its prompt
/// and its launch model, and a bot thread of every origin its allowlist, the
/// embedded bot tools extension, its prompt and `CYPHER_BOT_ID`, without MCP
/// unless the allowlist names codemode or tool_search. Every run
/// clears the env of the profiles it is not, so none inherits another's.
#[test]
fn run_profiles_spawn_exact_args() {
    let harness = harness();
    let prompt = std::env::temp_dir().join("cypher-profile-prompt-fixture.md");
    let prompt_arg = prompt.to_string_lossy().into_owned();
    let base = vec![
        "--mode".to_string(),
        "rpc".into(),
        "--session-dir".into(),
        std::env::temp_dir()
            .join("cypher-pi-test-sessions")
            .display()
            .to_string(),
    ];
    let profile_env = [
        "PI_SUBAGENT_ROLE",
        "PI_SUBAGENT_CHANNEL_ROOT",
        "PI_SUBAGENT_RUN_ID",
        "PI_SUBAGENT_AGENT",
        "PI_SUBAGENT_CHILD_INDEX",
        "CYPHER_BOT_ID",
        "CYPHER_BOT_NAME",
        "CYPHER_BOT_WORKSPACE_ROOTS",
        "CYPHER_MEMORY",
        "CYPHER_DESKTOP_CONTROL",
    ];

    let root = harness
        .spawn_command(None, &RunHostContext::default(), Some(&prompt))
        .expect("command builds");
    // Every run loads the app's own extensions after the base flags.
    let mut base = base;
    let loaded = args_of(&root)[base.len()..].to_vec();
    assert_eq!(loaded.len(), 6, "{loaded:?}");
    assert_eq!(
        (loaded[0].as_str(), loaded[2].as_str(), loaded[4].as_str()),
        ("--extension", "--extension", "--extension")
    );
    assert!(
        loaded[1].ends_with("cypher-chat-rendering.ts"),
        "{loaded:?}"
    );
    assert!(loaded[3].ends_with("cypher-explain.ts"), "{loaded:?}");
    assert!(loaded[5].ends_with("cypher-memory.ts"), "{loaded:?}");
    base.extend(loaded);
    assert_eq!(args_of(&root), base);
    for key in profile_env {
        assert_eq!(env_of(&root, key), Some(None), "root clears {key}");
    }

    // A session with memory appends its memory section and turns the
    // memory tools on; a child with an allowlist gets them added.
    let remembering = RunHostContext {
        chat_id: Some("session".into()),
        memory_prompt: Some("<memory>…</memory>".into()),
        owner_words: None,
        task_id: None,
        ..Default::default()
    };
    assert_eq!(
        remembering.appended_prompt(),
        Some(("memory".to_string(), "<memory>…</memory>".to_string()))
    );
    let cmd = harness
        .spawn_command(None, &remembering, Some(&prompt))
        .expect("command builds");
    let mut expected = base.clone();
    expected.extend(["--append-system-prompt", &prompt_arg].map(String::from));
    assert_eq!(args_of(&cmd), expected);
    assert_eq!(env_of(&cmd, "CYPHER_MEMORY"), Some(Some("1".into())));
    let remembering_child = RunHostContext {
        chat_id: Some("child-chat".into()),
        memory_prompt: Some("<memory>…</memory>".into()),
        desktop_prompt: None,
        desktop_mode: cypher_harness::DesktopControlMode::Off,
        desktop_grant: None,
        owner_words: None,
        task_id: None,
        native_fork: None,
        one_shot: false,
        profile: RunProfile::Child(ChildRunEnv {
            read_only: false,
            system_prompt: "You review code.".into(),
            tools: vec!["read".into()],
            model: None,
            thinking: None,
            channel_root: None,
            run_id: "run-1".into(),
            agent: "reviewer".into(),
            child_index: 0,
        }),
        message_id: None,
        permission_seed: None,
    };
    let (_, both) = remembering_child.appended_prompt().unwrap();
    assert_eq!(both, "You review code.\n\n<memory>…</memory>");
    // Settings → Agents → System prompt: appending anything makes Pi skip
    // APPEND_SYSTEM.md, so the owner's prompt rides in the same file, beside
    // the memory section; only a profile's own prompt replaces it.
    let owner = Some("Answer in haiku.");
    assert_eq!(
        remembering.appended_prompt_with_owner(owner),
        Some((
            "memory".to_string(),
            "Answer in haiku.\n\n<memory>…</memory>".to_string()
        ))
    );
    assert_eq!(
        remembering_child
            .appended_prompt_with_owner(owner)
            .unwrap()
            .1,
        "You review code.\n\n<memory>…</memory>"
    );
    let plain = RunHostContext::default();
    assert_eq!(
        plain.appended_prompt_with_owner(owner),
        Some(("memory".to_string(), "Answer in haiku.".to_string()))
    );
    assert_eq!(plain.appended_prompt_with_owner(Some("  \n")), None);
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(cypher_harness::owner_system_prompt(dir.path()), None);
    std::fs::write(dir.path().join("APPEND_SYSTEM.md"), "Answer in haiku.\n").unwrap();
    assert_eq!(
        cypher_harness::owner_system_prompt(dir.path()).as_deref(),
        owner
    );
    let cmd = harness
        .spawn_command(None, &remembering_child, Some(&prompt))
        .expect("command builds");
    let tools = args_of(&cmd)
        .iter()
        .skip_while(|a| *a != "--tools")
        .nth(1)
        .cloned()
        .unwrap();
    assert_eq!(
        tools,
        "read,send_message,read_inbox,reply_message,memory,search_history,read_history,request_permission"
    );
    // A writer profile: no access cap (and none inherited).
    assert_eq!(env_of(&cmd, "CYPHER_SUBAGENT_ACCESS"), Some(None));

    let child = RunHostContext {
        chat_id: Some("child-chat".into()),
        memory_prompt: None,
        desktop_prompt: None,
        desktop_mode: cypher_harness::DesktopControlMode::Off,
        desktop_grant: None,
        owner_words: None,
        task_id: None,
        native_fork: None,
        one_shot: false,
        profile: RunProfile::Child(ChildRunEnv {
            read_only: true,
            system_prompt: "You review code.".into(),
            tools: vec!["read".into(), "send_message".into()],
            model: Some("anthropic/claude-sonnet-4-20250514".into()),
            thinking: Some("high".into()),
            channel_root: Some("/tmp/channel".into()),
            run_id: "run-1".into(),
            agent: "reviewer".into(),
            child_index: 2,
        }),
        message_id: None,
        permission_seed: None,
    };
    let cmd = harness
        .spawn_command(None, &child, Some(&prompt))
        .expect("command builds");
    let mut expected = base.clone();
    expected.extend(
        [
            "--tools",
            "read,send_message,read_inbox,reply_message,request_permission",
            "--append-system-prompt",
            &prompt_arg,
            "--model",
            "anthropic/claude-sonnet-4-20250514",
            "--thinking",
            "high",
        ]
        .map(String::from),
    );
    assert_eq!(args_of(&cmd), expected);
    for (key, value) in [
        ("PI_SUBAGENT_ROLE", Some("child")),
        ("PI_SUBAGENT_CHANNEL_ROOT", Some("/tmp/channel")),
        ("PI_SUBAGENT_RUN_ID", Some("run-1")),
        ("PI_SUBAGENT_AGENT", Some("reviewer")),
        ("PI_SUBAGENT_CHILD_INDEX", Some("2")),
        // A read-only profile: its policy holds bash to a read-only sandbox.
        ("CYPHER_SUBAGENT_ACCESS", Some("read-only")),
        ("CYPHER_BOT_ID", None),
        ("CYPHER_BOT_NAME", None),
        ("CYPHER_BOT_WORKSPACE_ROOTS", None),
    ] {
        assert_eq!(env_of(&cmd, key), Some(value.map(String::from)), "{key}");
    }

    for origin in [BotOrigin::Owner, BotOrigin::Routine, BotOrigin::Peer] {
        let bot = RunHostContext {
            chat_id: Some("bot-chat".into()),
            memory_prompt: None,
            desktop_prompt: None,
            desktop_mode: cypher_harness::DesktopControlMode::Off,
            desktop_grant: None,
            owner_words: None,
            task_id: None,
            native_fork: None,
            one_shot: false,
            profile: RunProfile::Bot(BotRunEnv {
                bot_id: "bot-1".into(),
                bot_name: Some("  cypher  ".into()),
                origin,
                tools: cypher_proto::BOT_TOOLS.map(String::from).to_vec(),
                system_prompt: "You are a bot.".into(),
                workspace_roots: Vec::new(),
            }),
            message_id: None,
            permission_seed: None,
        };
        let cmd = harness
            .spawn_command(None, &bot, Some(&prompt))
            .expect("command builds");
        let args = args_of(&cmd);
        let extension = args
            .windows(2)
            .find(|pair| pair[0] == "-e")
            .map(|pair| pair[1].clone())
            .expect("the bot tools extension is loaded");
        assert!(extension.ends_with("cypher-bot-tools.ts"), "{extension}");
        let mut expected = base.clone();
        expected.extend([
            "--tools".to_string(),
            cypher_proto::BOT_TOOLS.join(","),
            "--no-mcp".into(),
            "-e".into(),
            extension.clone(),
            "--append-system-prompt".into(),
            prompt_arg.clone(),
        ]);
        assert_eq!(args, expected, "{origin:?}");
        let source = std::fs::read_to_string(&extension).expect("the extension is written");
        for tool in cypher_proto::BOT_TOOLS {
            assert!(
                source.contains(&format!("name: \"{tool}\"")),
                "the extension registers {tool}"
            );
        }
        for key in profile_env {
            let value = match key {
                "CYPHER_BOT_ID" => Some("bot-1".to_string()),
                "CYPHER_BOT_NAME" => Some("cypher".to_string()),
                // Always set for a bot, so stale roots are dropped.
                "CYPHER_BOT_WORKSPACE_ROOTS" => Some("[]".to_string()),
                _ => None,
            };
            assert_eq!(env_of(&cmd, key), Some(value), "{origin:?} {key}");
        }
    }

    // The coordination tools are registered too (the allowlist decides
    // which a thread is offered).
    let extension = args_of(
        &harness
            .spawn_command(
                None,
                &RunHostContext {
                    chat_id: Some("bot-chat".into()),
                    memory_prompt: None,
                    desktop_prompt: None,
                    desktop_mode: cypher_harness::DesktopControlMode::Off,
                    desktop_grant: None,
                    owner_words: None,
                    task_id: None,
                    native_fork: None,
                    one_shot: false,
                    profile: RunProfile::Bot(BotRunEnv {
                        bot_id: "bot-1".into(),
                        bot_name: Some("   ".into()),
                        origin: BotOrigin::Owner,
                        tools: Vec::new(),
                        system_prompt: String::new(),
                        workspace_roots: Vec::new(),
                    }),
                    message_id: None,
                    permission_seed: None,
                },
                None,
            )
            .expect("command builds"),
    );
    let extension = extension
        .windows(2)
        .find(|pair| pair[0] == "-e")
        .map(|pair| pair[1].clone())
        .unwrap();
    let source = std::fs::read_to_string(&extension).unwrap();
    assert!(cypher_proto::BOT_WORK_TOOLS.contains(&"delegate_work"));
    for tool in cypher_proto::BOT_WORK_TOOLS {
        assert!(
            source.contains(&format!("name: \"{tool}\"")),
            "the extension registers {tool}"
        );
    }
    let delegate_idx = source
        .find("name: \"delegate_work\"")
        .expect("delegate_work in bot-tools.ts");
    let delegate_slice = &source[delegate_idx..source.len().min(delegate_idx + 400)];
    assert!(
        delegate_slice.contains("exposure: \"model-only\""),
        "delegate_work must be model-only so it draws an inline card"
    );

    // A thread offered codemode or tool_search keeps Pi's MCP support: its
    // MCP tools are reached through them.
    for discovery in ["codemode", "tool_search"] {
        let args = args_of(
            &harness
                .spawn_command(
                    None,
                    &RunHostContext {
                        chat_id: Some("bot-chat".into()),
                        memory_prompt: None,
                        desktop_prompt: None,
                        desktop_mode: cypher_harness::DesktopControlMode::Off,
                        desktop_grant: None,
                        owner_words: None,
                        task_id: None,
                        native_fork: None,
                        one_shot: false,
                        profile: RunProfile::Bot(BotRunEnv {
                            bot_id: "bot-1".into(),
                            bot_name: None,
                            origin: BotOrigin::Owner,
                            tools: vec!["list_projects".into(), discovery.into()],
                            system_prompt: String::new(),
                            workspace_roots: Vec::new(),
                        }),
                        message_id: None,
                        permission_seed: None,
                    },
                    None,
                )
                .expect("command builds"),
        );
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--tools", &format!("list_projects,{discovery}")]),
            "{args:?}"
        );
        assert!(!args.iter().any(|arg| arg == "--no-mcp"), "{args:?}");
    }

    // A bot thread with no tools still passes `--tools`: without it Pi
    // would hand the run every tool.
    let empty = RunHostContext {
        chat_id: Some("bot-chat".into()),
        memory_prompt: None,
        desktop_prompt: None,
        desktop_mode: cypher_harness::DesktopControlMode::Off,
        desktop_grant: None,
        owner_words: None,
        task_id: None,
        native_fork: None,
        one_shot: false,
        profile: RunProfile::Bot(BotRunEnv {
            bot_id: "bot-1".into(),
            bot_name: None,
            origin: BotOrigin::Peer,
            tools: Vec::new(),
            system_prompt: String::new(),
            workspace_roots: Vec::new(),
        }),
        message_id: None,
        permission_seed: None,
    };
    let cmd = harness
        .spawn_command(None, &empty, Some(&prompt))
        .expect("command builds");
    assert_eq!(
        env_of(&cmd, "CYPHER_BOT_NAME"),
        Some(None),
        "unnamed bot clears CYPHER_BOT_NAME"
    );
    let args = args_of(&cmd);
    assert!(
        args.windows(2).any(|pair| pair == ["--tools", ""]),
        "{args:?}"
    );
    assert!(args.iter().any(|arg| arg == "--no-mcp"), "{args:?}");
    assert!(!args.iter().any(|arg| arg == "--append-system-prompt"));
}

#[test]
fn requested_model_and_thinking_are_applied_at_process_launch() {
    let harness = harness();
    let request = request("scenario:happy");
    let cmd = harness
        .spawn_run_command(
            Some(&request.cwd),
            &RunHostContext::default(),
            None,
            &request,
        )
        .expect("run command builds");
    let args: Vec<String> = cmd
        .as_std()
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    assert!(
        args.windows(2).any(|pair| {
            pair == [
                "--model".to_string(),
                "anthropic/claude-sonnet-4-20250514".to_string(),
            ]
        }),
        "requested model must be selected before Pi initializes: {args:?}"
    );
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--thinking".to_string(), "medium".to_string()]),
        "requested thinking level must be selected before Pi initializes: {args:?}"
    );
}

#[test]
fn the_chat_sandbox_level_reaches_the_permission_extension() {
    let harness = harness();
    let level = |cmd: &tokio::process::Command| {
        cmd.as_std()
            .get_envs()
            .find(|(key, _)| *key == "CYPHER_PERMISSION_LEVEL")
            .map(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
    };
    for (sandbox, expected) in [
        (cypher_proto::SandboxLevel::ReadOnly, "read-only"),
        (
            cypher_proto::SandboxLevel::WorkspaceWrite,
            "workspace-write",
        ),
        (
            cypher_proto::SandboxLevel::DangerFullAccess,
            "danger-full-access",
        ),
    ] {
        let mut request = request("scenario:happy");
        request.sandbox = sandbox;
        let cmd = harness
            .spawn_run_command(
                Some(&request.cwd),
                &RunHostContext::default(),
                None,
                &request,
            )
            .expect("run command builds");
        assert_eq!(level(&cmd), Some(Some(expected.to_string())));
    }
    // Discovery processes carry no chat, so no level: an inherited one is cleared.
    let probe = harness
        .spawn_command(None, &RunHostContext::default(), None)
        .expect("command builds");
    assert_eq!(level(&probe), Some(None));
}

/// A run's GPT Fast mode (`modelOptions.fast`, set when a workspace chose
/// it) reaches cypher-fast-mode.ts as `CYPHER_FAST_MODE`; a run that asks
/// nothing clears any the engine itself inherited.
#[test]
fn a_requested_fast_mode_reaches_the_runtime() {
    let harness = harness();
    let fast = |options: serde_json::Value| {
        let mut request = request("scenario:happy");
        request.model_options = options.as_object().cloned().unwrap_or_default();
        let cmd = harness
            .spawn_run_command(
                Some(&request.cwd),
                &RunHostContext::default(),
                None,
                &request,
            )
            .expect("run command builds");
        env_of(&cmd, "CYPHER_FAST_MODE")
    };
    assert_eq!(
        fast(serde_json::json!({ "fast": true })),
        Some(Some("on".into()))
    );
    assert_eq!(
        fast(serde_json::json!({ "fast": false })),
        Some(Some("off".into()))
    );
    assert_eq!(
        fast(serde_json::json!({})),
        Some(None),
        "cleared, never inherited"
    );
}

/// The owner's own words reach the permission extension through the run's
/// environment, which the agent can't change; a run without them clears any
/// the engine itself inherited.
#[test]
fn the_owner_words_reach_the_permission_extension() {
    let harness = harness();
    let words = |cmd: &tokio::process::Command| {
        cmd.as_std()
            .get_envs()
            .find(|(key, _)| *key == "CYPHER_OWNER_WORDS")
            .map(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
    };
    let json =
        r#"{"messages":[{"text":"pr 给main 没问题合并","source":"plan"}],"agentWritten":true}"#;
    let request = request("scenario:happy");
    let host = RunHostContext {
        chat_id: Some("session".into()),
        owner_words: Some(json.into()),
        ..Default::default()
    };
    let cmd = harness
        .spawn_run_command(Some(&request.cwd), &host, None, &request)
        .expect("run command builds");
    assert_eq!(words(&cmd), Some(Some(json.to_string())));
    for host in [
        RunHostContext::default(),
        RunHostContext {
            owner_words: Some(String::new()),
            ..Default::default()
        },
    ] {
        let cmd = harness
            .spawn_run_command(Some(&request.cwd), &host, None, &request)
            .expect("run command builds");
        assert_eq!(words(&cmd), Some(None), "cleared, never inherited");
    }
}

/// The run's task id reaches the permission extension as `CYPHER_TASK_ID`,
/// and a run without one never inherits the engine's or another chat's.
#[test]
fn the_task_id_reaches_the_permission_extension() {
    let harness = harness();
    let task = |cmd: &tokio::process::Command| {
        cmd.as_std()
            .get_envs()
            .find(|(key, _)| *key == "CYPHER_TASK_ID")
            .map(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
    };
    let request = request("scenario:happy");
    for id in ["workspace:atlas/plan:p1", "workspace:atlas", "chat:c1"] {
        let host = RunHostContext {
            chat_id: Some("session".into()),
            task_id: Some(id.into()),
            ..Default::default()
        };
        let cmd = harness
            .spawn_run_command(Some(&request.cwd), &host, None, &request)
            .expect("run command builds");
        assert_eq!(task(&cmd), Some(Some(id.to_string())));
        let cmd = harness
            .spawn_command(None, &host, None)
            .expect("command builds");
        assert_eq!(task(&cmd), Some(Some(id.to_string())), "every spawn path");
    }
    for host in [
        RunHostContext::default(),
        RunHostContext {
            chat_id: Some("session".into()),
            task_id: Some(String::new()),
            ..Default::default()
        },
    ] {
        let cmd = harness
            .spawn_run_command(Some(&request.cwd), &host, None, &request)
            .expect("run command builds");
        assert_eq!(task(&cmd), Some(None), "cleared, never inherited");
    }
}

/// A subagent's file-tool denials tell it to call `request_permission`, and
/// Pi registers no tool its `--tools` allowlist leaves out.
#[test]
fn subagents_with_file_tools_can_request_permission() {
    let harness = harness();
    let tools_arg = |tools: &[&str]| -> Option<String> {
        let host = RunHostContext {
            chat_id: Some("child-chat".into()),
            memory_prompt: None,
            desktop_prompt: None,
            desktop_mode: cypher_harness::DesktopControlMode::Off,
            desktop_grant: None,
            owner_words: None,
            task_id: None,
            native_fork: None,
            one_shot: false,
            profile: cypher_harness::RunProfile::Child(cypher_harness::ChildRunEnv {
                read_only: false,
                system_prompt: String::new(),
                tools: tools.iter().map(|tool| tool.to_string()).collect(),
                model: None,
                thinking: None,
                channel_root: None,
                run_id: "run".into(),
                agent: "actor".into(),
                child_index: 0,
            }),
            message_id: None,
            permission_seed: None,
        };
        let cmd = harness
            .spawn_command(None, &host, None)
            .expect("command builds");
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let at = args.iter().position(|arg| arg == "--tools")?;
        Some(args[at + 1].clone())
    };
    assert_eq!(
        tools_arg(&["read", "grep", "find", "ls", "bash"]).as_deref(),
        Some("read,grep,find,ls,bash,send_message,read_inbox,reply_message,request_permission")
    );
    assert_eq!(
        tools_arg(&["bash", "request_permission"]).as_deref(),
        Some("bash,request_permission,send_message,read_inbox,reply_message"),
        "named once"
    );
    assert_eq!(
        tools_arg(&["bash"]).as_deref(),
        Some("bash,send_message,read_inbox,reply_message"),
        "bash escalates instead"
    );
    // A profile that names no tools runs the whole set, as on Claude and
    // Antigravity (their start config's `tools` is null): no allowlist that
    // would leave the child only its messaging tools.
    assert_eq!(tools_arg(&[]), None, "the whole set");
}

/// Every Pi, chat or discovery, loads the app's extensions: the one that
/// tells the model what the chat renders, and `/explain`.
#[test]
fn every_pi_loads_the_app_extensions() {
    let harness = harness();
    let request = request("scenario:happy");
    for cmd in [
        harness
            .spawn_run_command(
                Some(&request.cwd),
                &RunHostContext::default(),
                None,
                &request,
            )
            .expect("run command builds"),
        harness
            .spawn_command(None, &RunHostContext::default(), None)
            .expect("command builds"),
    ] {
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let extensions: Vec<&std::path::Path> = args
            .iter()
            .enumerate()
            .filter(|(_, arg)| *arg == "--extension")
            .map(|(at, _)| std::path::Path::new(&args[at + 1]))
            .collect();
        let [rendering, explain, memory] = extensions[..] else {
            panic!("three --extension: {args:?}");
        };
        assert!(memory.ends_with("cypher-memory.ts"), "{args:?}");
        let source = std::fs::read_to_string(memory).expect("extension written");
        assert!(source.contains("CYPHER_MEMORY") && source.contains("MemoryTool"));
        assert!(rendering.ends_with("cypher-chat-rendering.ts"), "{args:?}");
        let source = std::fs::read_to_string(rendering).expect("extension written");
        assert!(source.contains("before_agent_start"));
        assert!(source.contains("mermaid fenced block"));
        assert!(source.contains("![caption](path-or-url)"));
        assert!(explain.ends_with("cypher-explain.ts"), "{args:?}");
        let source = std::fs::read_to_string(explain).expect("extension written");
        assert!(source.contains(r#"registerCommand("explain""#));
    }
}

/// The owner's 2026-11-30 failure: macOS emptied the folder of support
/// files under a live engine, and every later Pi died with "Failed to load
/// extension …: Extension path does not exist" (the fake pi checks the same
/// way). Each launch checks the folder first, so the next run still starts.
#[tokio::test]
async fn a_run_starts_after_its_support_files_were_deleted() {
    let root = tempfile::tempdir().unwrap();
    let support = root.path().join("pi-runtime").join("support");
    let harness = PiHarness::new(root.path().join("sessions"))
        .with_executable(fixture_path())
        .with_support_dir(&support);
    let run = || async {
        let (controls, _steer, _token) = controls();
        common::dones(&run_to_end(&harness, request("scenario:happy"), controls).await)
    };
    let completed = vec![(DoneStatus::Completed, None)];
    assert_eq!(run().await, completed);
    let mut staged: Vec<_> = std::fs::read_dir(&support)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    staged.sort();
    assert_eq!(staged.len(), 6, "{staged:?}");
    // Emptied as dirhelper does: the folder stays, the files go.
    for file in &staged {
        std::fs::remove_file(file).unwrap();
    }
    assert_eq!(run().await, completed);
    // And the folder itself gone.
    std::fs::remove_dir_all(&support).unwrap();
    assert_eq!(run().await, completed);
    for file in &staged {
        assert!(file.is_file(), "{} restored", file.display());
    }
}

#[test]
fn empty_catalog_placeholder_is_not_passed_to_pi() {
    let harness = harness();
    let mut request = request("/newapi-provider-add");
    request.model = Some("unknown/unknown".into());
    let cmd = harness
        .spawn_run_command(
            Some(&request.cwd),
            &RunHostContext::default(),
            None,
            &request,
        )
        .expect("run command builds");
    let args: Vec<String> = cmd
        .as_std()
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    assert!(
        !args.iter().any(|arg| arg == "--model"),
        "the empty-catalog sentinel would make Pi exit at startup: {args:?}"
    );
    assert!(
        !args.iter().any(|arg| arg == "--thinking"),
        "thinking selection also requires a concrete model: {args:?}"
    );
}

#[tokio::test]
async fn models_and_commands_are_discovered_from_the_probe() {
    let harness = harness();
    let models = harness.models().await.expect("model discovery");
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["anthropic/claude-sonnet-4-20250514", "openai/gpt-4o-mini"],
        "{models:?}"
    );
    assert_eq!(models[0].label, "Claude Sonnet 4");
    assert_eq!(
        models[0].description.as_deref(),
        Some("anthropic · 200k context")
    );
    // The ladder is the model's own `thinkingLevelMap`: `minimal` disabled,
    // `xhigh` opted in, `max` never named.
    assert_eq!(
        models[0].reasoning_levels,
        vec![
            ReasoningLevel::Low,
            ReasoningLevel::Medium,
            ReasoningLevel::High,
            ReasoningLevel::XHigh,
        ]
    );
    // Non-reasoning models get no ladder.
    assert!(models[1].reasoning_levels.is_empty());
    // Cached: a second call returns the same list without respawning.
    let again = harness.models().await.expect("cached models");
    assert_eq!(again, models);

    let commands = harness.commands().await.expect("command discovery");
    // The probe's extension `compact` wins (dedup — no synthesized twin); the
    // synthesized built-ins land at the tail, so only `export-html` is added.
    assert_eq!(commands.len(), 3, "{commands:?}");
    assert_eq!(commands[0].name, "compact");
    assert_eq!(commands[1].name, "skill:brave-search");
    assert_eq!(commands[2].name, "export-html");
    assert_eq!(
        commands[2].description,
        "Export the session to an HTML file (pi built-in)"
    );
    assert_eq!(commands[2].input_hint.as_deref(), Some("output path"));
    let again = harness.commands().await.expect("cached commands");
    assert_eq!(again, commands);
    harness.invalidate_discovery();
    let refreshed = harness.commands().await.expect("rediscovered commands");
    assert_eq!(refreshed, commands);
}

#[tokio::test]
async fn model_mismatch_is_a_loud_error_instead_of_silent_fallback() {
    let dir = tempfile::tempdir().expect("session dir");
    std::fs::write(dir.path().join(".ignore-startup-model"), b"").expect("startup marker");
    std::fs::write(dir.path().join(".reject-model-switch"), b"").expect("switch marker");
    let harness = PiHarness::new(dir.path().to_path_buf())
        .with_executable(fixture_path())
        .with_model_catalog_wait(Duration::from_millis(20));
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness, request("scenario:happy"), controls).await;

    let dones = dones(&events);
    assert_eq!(dones.len(), 1, "{events:?}");
    assert_eq!(dones[0].0, DoneStatus::Errored);
    let error = dones[0].1.as_deref().expect("model mismatch error");
    assert!(error.contains("set_model"), "{error}");
    assert!(error.contains("model switch rejected"), "{error}");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AgentEvent::SessionStarted { .. })),
        "the prompt must not run on a fallback model: {events:?}"
    );
}

#[tokio::test]
async fn models_keep_polling_after_an_extension_only_snapshot() {
    let dir = tempfile::tempdir().expect("session dir");
    std::fs::write(dir.path().join(".partial-models-once"), b"").expect("marker");
    let harness = PiHarness::new(dir.path().to_path_buf())
        .with_executable(fixture_path())
        .with_model_catalog_wait(Duration::from_millis(400));
    let models = harness
        .models()
        .await
        .expect("model discovery after partial snapshot");
    let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
    assert!(
        ids.contains(&"devin/swe-1")
            && ids.contains(&"mvp-lab/kimi")
            && ids.contains(&"openai/gpt-4o-mini"),
        "{ids:?}"
    );
}

#[tokio::test]
async fn models_listed_before_pi_stops_answering_are_kept() {
    // The probe's outer bound passes while a request is unanswered. The
    // catalog read until then is returned (and cached), not thrown away for
    // an error every later listing would wait out again.
    let dir = tempfile::tempdir().expect("session dir");
    std::fs::write(dir.path().join(".models-then-silence"), b"").expect("marker");
    let harness = PiHarness::new(dir.path().to_path_buf())
        .with_executable(fixture_path())
        .with_model_catalog_wait(Duration::from_millis(400));
    let models = harness
        .models()
        .await
        .expect("the models pi listed before it stopped answering");
    let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["devin/swe-1"]);
    // Cached: no second probe, which would wait out the bound again.
    let started = std::time::Instant::now();
    assert_eq!(harness.models().await.expect("cached models"), models);
    assert!(started.elapsed() < Duration::from_millis(500));
}

#[tokio::test]
async fn models_retry_when_first_catalog_snapshot_is_empty() {
    let dir = tempfile::tempdir().expect("session dir");
    std::fs::write(dir.path().join(".empty-models-once"), b"").expect("marker");
    let harness = PiHarness::new(dir.path().to_path_buf()).with_executable(fixture_path());
    let models = harness
        .models()
        .await
        .expect("model discovery after empty snapshot");
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["anthropic/claude-sonnet-4-20250514", "openai/gpt-4o-mini"],
        "{models:?}"
    );
}

#[tokio::test]
async fn compact_builtin_is_intercepted_and_dones_immediately() {
    // The harness synthesizes /compact (pi's built-in TUI command has an RPC
    // equivalent) and dispatches it; the run ends right after the response —
    // no agent stream, so even the default 2s no-activity grace never applies.
    let harness = harness();
    let (controls, _steer, _token) = controls();
    let started = std::time::Instant::now();
    let events = run_to_end(&harness, request("/compact focus on api"), controls).await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "intercepted built-in must not wait out the no-activity grace"
    );

    // The fixture refused unless customInstructions reached it, so its
    // success response proves the relay; the delta + Done carry the compact
    // summary text with the token fields from the response data.
    assert!(events.contains(&AgentEvent::TextDelta {
        text: "Context compacted: 150000 → 32000 tokens".into()
    }));
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
    let done = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Done {
                result, session_id, ..
            } => Some((result.clone(), session_id.clone())),
            _ => None,
        })
        .expect("done present");
    assert_eq!(
        done,
        (
            Some("Context compacted: 150000 → 32000 tokens".into()),
            Some(fixture_session_file()),
        )
    );
}

#[tokio::test]
async fn a_compact_with_nothing_to_compact_is_a_notice_not_a_failed_run() {
    // Pi refuses `compact` on a session too small to compact (it throws):
    // the owner gets the quiet notice both runtimes use, the run completes,
    // and no error or reply text is written (docs/design/commands.md §14.2).
    let harness = harness();
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness, request("/compact too small"), controls).await;
    assert!(
        events.contains(&AgentEvent::Notice {
            level: cypher_proto::NoticeLevel::Info,
            text: cypher_proto::NOTHING_TO_COMPACT.into(),
        }),
        "{events:?}"
    );
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::Error { .. } | AgentEvent::TextDelta { .. })),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_parked_compact_with_nothing_to_compact_is_a_notice_and_stays_parked() {
    let (controls, steer, _token) = controls();
    let harness = harness();
    let stream = harness
        .run(request("scenario:parked-compact-refused"), controls)
        .await
        .expect("run starts");
    let notice = AgentEvent::Notice {
        level: cypher_proto::NoticeLevel::Info,
        text: cypher_proto::NOTHING_TO_COMPACT.into(),
    };
    let events = tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut steer = Some(steer);
        let mut stream = stream;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            let first_done = matches!(ev, AgentEvent::Done { .. }) && dones_so_far(&events) == 0;
            events.push(ev);
            if first_done && let Some(steer) = &steer {
                steer
                    .send(SteerMessage {
                        prompt: "/compact".into(),
                        message_id: None,
                        attachments: Vec::new(),
                    })
                    .await
                    .expect("compact mailbox send");
            }
            if dones_so_far(&events) == 2 {
                steer = None;
            }
        }
        events
    })
    .await
    .expect("run finished in time");
    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None), (DoneStatus::Completed, None)],
        "{events:?}"
    );
    assert!(events.contains(&notice), "{events:?}");
    assert!(
        !events.iter().any(|e| matches!(e, AgentEvent::Error { .. })),
        "{events:?}"
    );
}

#[tokio::test]
async fn export_html_builtin_is_intercepted_and_dones_completed() {
    // /export-html is synthesized and dispatched over RPC; the fixture refused
    // unless outputPath reached it, so the success response proves the relay.
    let harness = harness();
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness, request("/export-html /tmp/x.html"), controls).await;

    assert!(events.contains(&AgentEvent::TextDelta {
        text: "Exported to /tmp/x.html".into()
    }));
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
    let done = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Done { result, .. } => Some(result.clone()),
            _ => None,
        })
        .expect("done present");
    assert_eq!(done, Some("Exported to /tmp/x.html".into()));
}

#[tokio::test]
async fn happy_path_maps_deltas_tools_errors_and_settles_completed() {
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness(), request("scenario:happy"), controls).await;

    // SessionStarted from get_state's sessionFile, with the current model name.
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::SessionStarted { harness, session_id, cwd, model, .. }
                if *harness == HarnessId::Pi
                    && session_id == fixture_session_file().as_str()
                    && cwd == "/tmp"
                    && model == "Claude Sonnet 4"
        )),
        "{events:?}"
    );

    // Thinking + text deltas (each delta its own event).
    assert!(events.contains(&AgentEvent::ReasoningDelta {
        text: "thinking".into()
    }));
    assert!(events.contains(&AgentEvent::TextDelta {
        text: "Hello".into()
    }));
    assert!(events.contains(&AgentEvent::TextDelta {
        text: " world".into()
    }));
    assert!(events.contains(&AgentEvent::TextDelta {
        text: "Done.".into()
    }));

    // Tool call + capped result.
    assert!(events.contains(&AgentEvent::ToolCall {
        id: "t1".into(),
        call: ToolCall::Exec {
            command: "cargo test -p cypher-harness".into()
        },
    }));
    let output = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolResult {
                id,
                is_error: false,
                output: Some(output),
                ..
            } if id == "t1" => Some(output.clone()),
            _ => None,
        })
        .expect("tool output present");
    assert!(
        output.starts_with("   Compiling cypher-harness"),
        "{output:?}"
    );

    // Throughput: the first delta publishes an estimate at once; each
    // assistant message_end publishes the turn's count without a rate — m1's
    // reported 7, then m2's estimate on top ("Done." ≈ 1 token).
    let readings: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Throughput {
                throughput: Some(t),
            } => Some((t.tokens_per_second, t.output_tokens)),
            _ => None,
        })
        .collect();
    assert_eq!(readings.first(), Some(&(None, 2)), "{readings:?}");
    let ends: Vec<_> = readings.iter().filter(|(rate, _)| rate.is_none()).collect();
    assert_eq!(ends.last(), Some(&&(None, 8)), "{readings:?}");
    assert!(readings.contains(&(None, 7)), "{readings:?}");

    // Two assistant messages → two journal boundaries; the toolResult
    // messages must NOT emit one.
    // Each carries the model that answered it: the provider's
    // `responseModel` (with the requested one beside it), else `model`.
    let completed: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::AssistantMessageCompleted { model, .. } => Some(model.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        completed,
        vec![
            Some(AnsweredModel {
                label: None,
                model: "gpt-5.4".into(),
                requested: Some("gpt-6-astra".into()),
            }),
            Some(AnsweredModel {
                label: None,
                model: "gpt-6-astra".into(),
                requested: None,
            }),
        ],
        "{events:?}"
    );

    // Extension error surfaces; the fire-and-forget notify never reaches the
    // input bridge, and mid-turn it is a Notice, not reply text.
    assert!(events.contains(&AgentEvent::Error {
        message: "boom".into()
    }));
    assert!(events.contains(&AgentEvent::Notice {
        level: NoticeLevel::Info,
        text: "hi".into()
    }));
    assert!(!events.contains(&AgentEvent::TextDelta { text: "hi".into() }));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::InputRequested { .. })),
        "{events:?}"
    );
    // No steer → no boundary.
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::Steered { .. }))
    );

    // Exactly one Completed Done with the last assistant text and the same
    // session id.
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
    let done = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Done {
                result, session_id, ..
            } => Some((result.clone(), session_id.clone())),
            _ => None,
        })
        .expect("done present");
    assert_eq!(done, (Some("Done.".into()), Some(fixture_session_file())));
}

#[tokio::test]
async fn tool_progress_is_throttled_and_stops_after_end() {
    // Three tool_execution_update events: the first two 100ms apart (< the
    // 500ms throttle), the third 600ms after the first (>= throttle). Only
    // TWO ToolProgress forward (first + the post-throttle one); a late update
    // after tool_execution_end never forwards.
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness(), request("scenario:progress"), controls).await;

    let progress: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolProgress { id, output } if id == "t1" => Some(output.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        progress,
        vec!["step one", "step three"],
        "first always forwards; the <500ms tick is throttled; the post-throttle one lands"
    );
    // The tool resolved, and no ToolProgress rides after its ToolResult.
    let end_ix = events
        .iter()
        .position(|e| matches!(e, AgentEvent::ToolResult { id, .. } if id == "t1"))
        .expect("tool result present");
    assert!(
        events[end_ix + 1..]
            .iter()
            .all(|e| !matches!(e, AgentEvent::ToolProgress { .. })),
        "no ToolProgress after tool_execution_end: {events:?}"
    );
    // The subagent call folds as a typed Unknown (ToolCall), and the turn
    // still completes cleanly.
    assert!(events.contains(&AgentEvent::ToolCall {
        id: "t1".into(),
        call: ToolCall::Unknown {
            name: "subagent".into(),
            input: Some(serde_json::json!({ "agent": "planner", "task": "plan the live card" })),
        },
    }));
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
}

#[tokio::test]
async fn codemode_scripts_keep_their_calls_and_drop_the_status_header() {
    // The agent dir names the MCP server the way Settings shows it; Pi's
    // tool name only carries the sanitized form.
    let agent = tempfile::tempdir().unwrap();
    std::fs::write(
        agent.path().join("mcp.json"),
        r#"{"mcpServers":{"mvp-lab-discord":{"url":"https://example.com/mcp"}}}"#,
    )
    .unwrap();
    let harness = harness().with_runtime_environment(agent.path(), agent.path());
    let (controls, steer, _token) = controls();
    drop(steer);
    let events = run_to_end(&harness, request("scenario:codemode"), controls).await;

    let calls: Vec<(&str, &ToolCall)> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolCall { id, call } => Some((id.as_str(), call)),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls,
        vec![
            (
                "s1",
                &ToolCall::Unknown {
                    name: "codemode".into(),
                    input: Some(serde_json::json!({
                        "code": "const v = await tools.read({ path: \"release.json\" });\nreturn await tools.mcp__mvp_lab_discord__search({ query: v });"
                    })),
                }
            ),
            // The script's calls keep Pi's `{script}/{n}` ids: that is what
            // the transcript nests them by.
            (
                "s1/1",
                &ToolCall::ReadFile {
                    path: "release.json".into()
                }
            ),
            (
                "s1/2",
                &ToolCall::Mcp {
                    server: "mvp-lab-discord".into(),
                    tool: "search".into(),
                    input: Some(serde_json::json!({ "query": "1.0.0.2" })),
                }
            ),
        ]
    );
    // Script updates carry no text, so they are not progress.
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolProgress { id, .. } if id == "s1")),
        "{events:?}"
    );
    // The script's result is its own output, without the status header.
    assert!(events.contains(&AgentEvent::ToolResult {
        id: "s1".into(),
        is_error: false,
        output: Some("3 messages".into()),
        diff: None,
        permission: None,
    }));
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
}

#[tokio::test]
async fn no_agent_activity_settles_with_done_completed_carrying_notify_text() {
    // An extension command whose handler only notifies: pi relays the notify
    // requests, accepts the prompt, then goes silent forever. The harness
    // must settle the turn itself (Done Completed, result = notify text)
    // instead of sitting "Working" indefinitely. With no remaining mailbox
    // sender, the parked child is then reaped.
    let harness = harness().with_no_activity_grace(Duration::from_millis(200));
    let (controls, steer, _token) = controls();
    drop(steer);
    let events = run_to_end(&harness, request("scenario:noagent"), controls).await;

    // info notify → TextDelta (escaped multi-line text passes through as-is),
    // error notify → Error event.
    assert!(events.contains(&AgentEvent::TextDelta {
        text: "Available subagents:\n- actor: does things\n- coder: writes code".into()
    }));
    assert!(events.contains(&AgentEvent::Error {
        message: "command failed: no token".into()
    }));
    // The turn settles itself: Done Completed whose result is the notify
    // text, and the stream closes cleanly once the mailbox is gone.
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
    let done = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Done {
                result, session_id, ..
            } => Some((result.clone(), session_id.clone())),
            _ => None,
        })
        .expect("done present");
    assert_eq!(
        done,
        (
            Some("Available subagents:\n- actor: does things\n- coder: writes code".into()),
            Some(fixture_session_file()),
        )
    );
}

#[tokio::test]
async fn notify_during_a_model_turn_is_a_notice_not_reply_text() {
    // A command's own notify (before the agent starts) is its output; once
    // the model runs, an extension's notify is a Notice: no TextDelta, not
    // in Done's result. Error notifies stay Error events.
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness(), request("/goal scenario:turn-notice"), controls).await;
    assert!(
        events.contains(&AgentEvent::TextDelta {
            text: "Goal set.".into()
        }),
        "{events:?}"
    );
    let notices: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Notice { level, text } => Some((*level, text.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        notices,
        vec![
            (
                NoticeLevel::Warning,
                "Claude rate limit warning: 58% used (seven_day)"
            ),
            (NoticeLevel::Info, "bridge info"),
        ]
    );
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Goal set.Answer.");
    assert!(events.contains(&AgentEvent::Error {
        message: "bridge failed".into()
    }));
    let result = events.iter().find_map(|e| match e {
        AgentEvent::Done { result, .. } => Some(result.clone()),
        _ => None,
    });
    assert_eq!(result, Some(Some("Answer.".into())));
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
}

#[tokio::test]
async fn notify_only_extension_state_survives_in_the_parked_process() {
    // `/fast` keeps its enabled flag in the extension process. A notify-only
    // first turn must park that process rather than reap it, or every command
    // starts from the global default and toggles in the same direction.
    let harness = harness().with_no_activity_grace(Duration::from_millis(100));
    let (controls, steer, _token) = controls();
    let stream = harness
        .run(request("scenario:stateful-notify"), controls)
        .await
        .expect("run starts");
    let events = tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut steer = Some(steer);
        let mut stream = stream;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            if matches!(
                &ev,
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    ..
                }
            ) && let Some(steer) = steer.take()
            {
                steer
                    .send(SteerMessage {
                        prompt: "/fast".into(),
                        message_id: None,
                        attachments: Vec::new(),
                    })
                    .await
                    .expect("second toggle routed");
                // Close the mailbox after the queued turn so the harness
                // exits once its second notify-only Done has been emitted.
                drop(steer);
            }
            events.push(ev);
        }
        events
    })
    .await
    .expect("run finished in time");

    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None), (DoneStatus::Completed, None)],
        "{events:?}"
    );
    assert!(
        events.contains(&AgentEvent::TextDelta {
            text: "GPT Fast mode disabled.".into(),
        }),
        "{events:?}"
    );
    assert!(
        events.contains(&AgentEvent::TextDelta {
            text: "GPT Fast mode enabled (service_tier: priority).".into(),
        }),
        "{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::SessionStarted { .. }))
            .count(),
        1,
        "both toggles must use one Pi process: {events:?}"
    );
}

#[tokio::test]
async fn resume_switches_to_the_injected_session_path() {
    let mut req = request("scenario:resumed");
    let resume_path = "/tmp/pi-test/resumed-session.jsonl";
    req.resume = Some(resume_path.into());

    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness(), req, controls).await;

    // The fixture adopts the switched-to path as its sessionFile, so the
    // resumed session id must BE the resume path — proving switch_session
    // carried it and the session stayed on it for the whole run.
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::SessionStarted { session_id, .. }
            if session_id == "/tmp/pi-test/resumed-session.jsonl"
    )));
    assert!(events.contains(&AgentEvent::TextDelta {
        text: "back again".into()
    }));
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
    // Done keeps the resumed session id.
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Done { session_id, .. }
            if session_id.as_deref() == Some("/tmp/pi-test/resumed-session.jsonl")
    )));
}

#[tokio::test]
async fn resume_reapplies_the_requested_model_and_thinking_before_prompting() {
    let mut req = request("scenario:resumed");
    req.resume = Some("/tmp/pi-test/other-model-session.jsonl".into());

    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness(), req, controls).await;

    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::SessionStarted { model, .. } if model == "Claude Sonnet 4"
    )));
    assert!(events.contains(&AgentEvent::TextDelta {
        text: "back again".into()
    }));
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
}

#[tokio::test]
async fn failed_resume_is_a_loud_errored_done_naming_the_path() {
    let mut req = request("scenario:resumed");
    req.resume = Some("/tmp/pi-test/missing-session.jsonl".into());
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness(), req, controls).await;

    // Never a silent fresh session: Done Errored whose message names the
    // failure AND the path.
    let dones = dones(&events);
    assert_eq!(dones.len(), 1, "{events:?}");
    assert_eq!(dones[0].0, DoneStatus::Errored);
    let error = dones[0].1.as_deref().expect("resume error message");
    assert!(error.contains("resume failed"), "{error}");
    assert!(
        error.contains("/tmp/pi-test/missing-session.jsonl"),
        "resume error must name the path: {error}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::SessionStarted { .. })),
        "a failed resume must never start a session: {events:?}"
    );
}

#[tokio::test]
async fn steering_sends_a_steer_command_and_emits_the_boundary_before_content() {
    let (controls, steer, _token) = controls();
    let harness = harness();
    let stream = harness
        .run(request("scenario:steer"), controls)
        .await
        .expect("run starts");
    let events = tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut stream = stream;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            if matches!(ev, AgentEvent::TextDelta { ref text } if text == "first") {
                steer
                    .send(SteerMessage {
                        prompt: "redirect please".into(),
                        message_id: None,
                        attachments: Vec::new(),
                    })
                    .await
                    .expect("steer sent");
            }
            events.push(ev);
        }
        events
    })
    .await
    .expect("run finished in time");

    // The fixture refuses (and exits non-zero) unless a `steer` command with
    // the text arrived — its response gates everything here. The Steered
    // boundary lands BEFORE the steered content.
    assert!(events.contains(&AgentEvent::TextDelta {
        text: "steered".into()
    }));
    let steered = events
        .iter()
        .position(|e| matches!(e, AgentEvent::Steered { .. }))
        .expect("steer boundary must exist: {events:?}");
    let steered_text = events
        .iter()
        .position(|e| matches!(e, AgentEvent::TextDelta { text } if text == "steered"))
        .expect("steered content exists");
    assert!(steered < steered_text, "{events:?}");
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
}

/// Number of `Done` events already observed at the time a `Done` arrives.
fn dones_so_far(events: &[AgentEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, AgentEvent::Done { .. }))
        .count()
}

#[tokio::test]
async fn parked_compact_runs_the_builtin_and_reports_context_usage() {
    // `/compact` routed to a PARKED child (the composer's context ring sends
    // exactly this after a turn settles) must run pi's `compact` RPC — the
    // fixture rejects it arriving as a prompt — stream the summary, settle
    // Completed, and keep the child parked. The gauge rides alongside: the
    // settled turn reads 150k/200k, and the post-compaction read (pi reports
    // no tokens yet) falls back to the compaction's 32k estimate.
    let (controls, steer, _token) = controls();
    let harness = harness();
    let stream = harness
        .run(request("scenario:parked-compact"), controls)
        .await
        .expect("run starts");
    let compacted_gauge = AgentEvent::ContextUsage {
        used: 32_000,
        size: 200_000,
    };
    let gauge = compacted_gauge.clone();
    let events = tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut steer = Some(steer);
        let mut stream = stream;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            let first_done = matches!(ev, AgentEvent::Done { .. }) && dones_so_far(&events) == 0;
            events.push(ev);
            if first_done && let Some(steer) = &steer {
                steer
                    .send(SteerMessage {
                        prompt: "/compact".into(),
                        message_id: None,
                        attachments: Vec::new(),
                    })
                    .await
                    .expect("compact mailbox send");
            }
            // Both turns settled and the post-compaction gauge landed: close
            // the mailbox so the parked run ends.
            if dones_so_far(&events) == 2 && events.contains(&gauge) {
                steer = None;
            }
        }
        events
    })
    .await
    .expect("run finished in time");

    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None), (DoneStatus::Completed, None)],
        "{events:?}"
    );
    assert!(
        events.contains(&AgentEvent::TextDelta {
            text: "Context compacted: 150000 → 32000 tokens".into()
        }),
        "{events:?}"
    );
    assert!(
        events.contains(&AgentEvent::ContextUsage {
            used: 150_000,
            size: 200_000,
        }),
        "{events:?}"
    );
    assert!(events.contains(&compacted_gauge), "{events:?}");
}

#[tokio::test]
async fn parked_mailbox_restarts_via_prompt_not_idle_steer() {
    // The first turn settles and the child PERSISTS (a real pi keeps the
    // session open across turns). The second mailbox send must restart the
    // session via `prompt` carrying `streamingBehavior:"steer"` — the
    // fixture rejects an idle `steer` (a parked pi only queues steers, so
    // the harness would strand the message forever) AND a plain prompt
    // without streamingBehavior (pi rejects one while streaming — the
    // confirmed parked-session wedge; the routed prompt is atomic across
    // pi's real idle/active state). One SessionStarted, two Completed Dones,
    // and the Steered boundary precedes the second turn's output — including
    // a notify that lands BEFORE the prompt response and must fold into the
    // second segment.
    let (controls, steer, _token) = controls();
    let harness = harness();
    let stream = harness
        .run(request("scenario:parked"), controls)
        .await
        .expect("run starts");
    let events = tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut stream = stream;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            // Send the second mailbox message once the FIRST turn is Done
            // (the harness is parked — a live-turn steer would be wrong).
            if let AgentEvent::Done {
                status: DoneStatus::Completed,
                ..
            } = ev
                && dones_so_far(&events) == 0
            {
                steer
                    .send(SteerMessage {
                        prompt: "second message".into(),
                        message_id: None,
                        attachments: Vec::new(),
                    })
                    .await
                    .expect("second mailbox send");
            }
            events.push(ev);
        }
        events
    })
    .await
    .expect("run finished in time");

    // One persistent session across both turns.
    let sessions = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::SessionStarted { .. }))
        .count();
    assert_eq!(sessions, 1, "{events:?}");
    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None), (DoneStatus::Completed, None),],
        "{events:?}"
    );
    // The boundary precedes the second turn's output AND the pre-response
    // notify that landed before the prompt response.
    let boundary = events
        .iter()
        .position(|e| matches!(e, AgentEvent::Steered { .. }))
        .expect("second-turn boundary must exist");
    let note = events
        .iter()
        .position(|e| matches!(e, AgentEvent::TextDelta { text } if text == "pre-response note"))
        .expect("pre-response notify must stream");
    let second = events
        .iter()
        .position(|e| matches!(e, AgentEvent::TextDelta { text } if text == "second"))
        .expect("second turn text");
    assert!(boundary < note, "{events:?}");
    assert!(boundary < second, "{events:?}");
}

#[tokio::test]
async fn parked_notify_only_turn_rearms_no_activity_and_resets_result() {
    // A second (parked) turn whose prompt produces ZERO agent-lifecycle
    // events — only a notify, delayed past the prompt response. The harness
    // must re-arm the no-activity grace AFTER the response (a stale turn-1
    // timer would fire immediately with empty/old text) and Done Completed
    // with the SECOND turn's notify text (per-turn result reset). The parked
    // prompt must carry `streamingBehavior:"steer"` (the fixture rejects a
    // plain parked prompt).
    let harness = harness().with_no_activity_grace(Duration::from_millis(200));
    let (controls, steer, _token) = controls();
    let stream = harness
        .run(request("scenario:parked-noagent"), controls)
        .await
        .expect("run starts");
    let events = tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut steer = Some(steer);
        let mut stream = stream;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            if let AgentEvent::Done {
                status: DoneStatus::Completed,
                ..
            } = ev
                && dones_so_far(&events) == 0
            {
                let steer = steer.take().expect("first Done only");
                steer
                    .send(SteerMessage {
                        prompt: "notify only".into(),
                        message_id: None,
                        attachments: Vec::new(),
                    })
                    .await
                    .expect("second mailbox send");
                drop(steer);
            }
            events.push(ev);
        }
        events
    })
    .await
    .expect("run finished in time");

    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None), (DoneStatus::Completed, None),],
        "{events:?}"
    );
    // Second Done's result is the SECOND turn's notify text — never turn 1's
    // "first turn", never empty (proving the grace was re-armed, not stale).
    let results: Vec<Option<String>> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Done { result, .. } => Some(result.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 2, "{events:?}");
    assert_eq!(results[0].as_deref(), Some("first turn"), "{events:?}");
    assert_eq!(
        results[1].as_deref(),
        Some("second turn note"),
        "{events:?}"
    );
}

#[tokio::test]
async fn rapid_double_mailbox_queues_two_parked_turns() {
    // Two mailbox messages sent back-to-back while parked: both are honored
    // as sequential parked prompts (turn 2 then turn 3) — never dropped,
    // never sent as idle steers, never concurrent with each other.
    let (controls, steer, _token) = controls();
    let harness = harness();
    let stream = harness
        .run(request("scenario:parked-double"), controls)
        .await
        .expect("run starts");
    let events = tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut stream = stream;
        let mut sent = false;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            if let AgentEvent::Done {
                status: DoneStatus::Completed,
                ..
            } = ev
                && !sent
            {
                // Fire both rapidly while the harness is parked.
                for prompt in ["second turn", "third turn"] {
                    steer
                        .send(SteerMessage {
                            prompt: prompt.into(),
                            message_id: None,
                            attachments: Vec::new(),
                        })
                        .await
                        .expect("mailbox send");
                }
                sent = true;
            }
            events.push(ev);
        }
        events
    })
    .await
    .expect("run finished in time");

    assert_eq!(
        dones(&events),
        vec![
            (DoneStatus::Completed, None),
            (DoneStatus::Completed, None),
            (DoneStatus::Completed, None),
        ],
        "{events:?}"
    );
    // Two parked boundaries, one per extra turn, each before its output.
    let boundaries: Vec<usize> = events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| matches!(e, AgentEvent::Steered { .. }).then_some(i))
        .collect();
    assert_eq!(boundaries.len(), 2, "{events:?}");
    for text in ["second", "third"] {
        let pos = events
            .iter()
            .position(|e| matches!(e, AgentEvent::TextDelta { text: t } if t == text))
            .expect(text);
        assert!(
            boundaries.iter().any(|&b| b < pos),
            "{text} must follow a boundary: {events:?}"
        );
    }
}

/// Run `prompt` to the end, sending `message` into the mailbox once, as soon
/// as an event matching `trigger` streams.
async fn run_with_mailbox(
    harness: &PiHarness,
    prompt: &str,
    message: &str,
    trigger: impl Fn(&AgentEvent) -> bool,
) -> Vec<AgentEvent> {
    let (controls, steer, _token) = controls();
    let stream = harness
        .run(request(prompt), controls)
        .await
        .expect("run starts");
    tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut steer = Some(steer);
        let mut stream = stream;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            if trigger(&ev)
                && let Some(steer) = steer.take()
            {
                steer
                    .send(SteerMessage {
                        prompt: message.into(),
                        message_id: None,
                        attachments: Vec::new(),
                    })
                    .await
                    .expect("mailbox send");
            }
            events.push(ev);
        }
        events
    })
    .await
    .expect("run finished in time")
}

fn position(events: &[AgentEvent], what: impl Fn(&AgentEvent) -> bool) -> usize {
    events
        .iter()
        .position(what)
        .unwrap_or_else(|| panic!("event missing: {events:?}"))
}

fn boundaries(events: &[AgentEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, AgentEvent::Steered { .. }))
        .count()
}

fn is_text(text: &'static str) -> impl Fn(&AgentEvent) -> bool {
    move |e| matches!(e, AgentEvent::TextDelta { text: t } if t == text)
}

#[tokio::test]
async fn routed_steer_rides_an_atomic_prompt_and_splits_at_delivery() {
    // pi reported a disposition on the first prompt, so the mid-turn message
    // goes out as `prompt` + `streamingBehavior:"steer"` (the fixture fails a
    // raw `steer`). pi QUEUES it: one boundary, right before the reply.
    let events = run_with_mailbox(
        &harness(),
        "scenario:routed-queued",
        "redirect please",
        is_text("first"),
    )
    .await;

    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None)],
        "{events:?}"
    );
    assert_eq!(boundaries(&events), 1, "{events:?}");
    let boundary = position(&events, |e| matches!(e, AgentEvent::Steered { .. }));
    assert!(
        boundary < position(&events, is_text("steered")),
        "{events:?}"
    );
}

#[tokio::test]
async fn mailbox_messages_inline_their_own_images() {
    // Each mailbox message carries its own attachments: the routed mid-turn
    // prompt and the parked restart both inline the image as `images` — the
    // fixture refuses either without one.
    let dir = tempfile::tempdir().expect("tempdir");
    let shot = dir.path().join("shot.png");
    std::fs::write(&shot, b"\x89PNG\r\n\x1a\nfake").expect("write image");
    let shot = shot.display().to_string();
    let (controls, steer, _token) = controls();
    let stream = harness()
        .run(request("scenario:mailbox-images"), controls)
        .await
        .expect("run starts");
    let events = tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut stream = stream;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            let prompt = if is_text("first")(&ev) {
                Some("live shot")
            } else if matches!(ev, AgentEvent::Done { .. }) && dones_so_far(&events) == 0 {
                Some("parked shot")
            } else {
                None
            };
            events.push(ev);
            if let Some(prompt) = prompt {
                steer
                    .send(SteerMessage {
                        prompt: prompt.into(),
                        message_id: None,
                        attachments: vec![shot.clone()],
                    })
                    .await
                    .expect("mailbox send");
            }
        }
        events
    })
    .await
    .expect("run finished in time");

    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None), (DoneStatus::Completed, None)],
        "{events:?}"
    );
    assert!(events.contains(&AgentEvent::TextDelta {
        text: "parked reply".into()
    }));
}

#[tokio::test]
async fn routed_steer_that_starts_a_fresh_run_opens_the_next_turn_without_a_retry() {
    // pi settled before it read the routed message, so the message STARTED a
    // fresh run — its response lands right behind the settle. The first turn
    // Dones, the next opens with exactly one boundary, and nothing is retried
    // (a retry would add a boundary and an errored Done: the fixture exits).
    let events = run_with_mailbox(
        &harness(),
        "scenario:routed-settled",
        "redirect",
        |e| matches!(e, AgentEvent::ToolResult { id, .. } if id == "t1"),
    )
    .await;

    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None), (DoneStatus::Completed, None)],
        "{events:?}"
    );
    assert_eq!(boundaries(&events), 1, "{events:?}");
    let first_done = position(&events, |e| matches!(e, AgentEvent::Done { .. }));
    let boundary = position(&events, |e| matches!(e, AgentEvent::Steered { .. }));
    assert!(first_done < boundary, "{events:?}");
    assert!(
        boundary < position(&events, is_text("redirected")),
        "{events:?}"
    );
}

#[tokio::test]
async fn routed_command_handled_mid_turn_confirms_once_and_never_retries() {
    // A mid-turn slash command: pi runs it at once and reports `handled`.
    // Nothing streams for it, yet it still confirms with one boundary (the
    // engine's ledger retires one per routed message) — at the next assistant
    // message, never mid-message — and it is not retried after the settle.
    let events = run_with_mailbox(
        &harness(),
        "scenario:routed-handled",
        "/fast",
        |e| matches!(e, AgentEvent::ToolResult { id, .. } if id == "t1"),
    )
    .await;

    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None)],
        "{events:?}"
    );
    assert_eq!(boundaries(&events), 1, "{events:?}");
    let note = position(&events, is_text("GPT Fast mode enabled."));
    let boundary = position(&events, |e| matches!(e, AgentEvent::Steered { .. }));
    assert!(note < boundary, "{events:?}");
    assert!(
        boundary < position(&events, is_text("carried on")),
        "{events:?}"
    );
}

#[tokio::test]
async fn routed_message_during_an_inert_turn_closes_it_before_the_fresh_run() {
    // A notify-only command turn is waiting out its no-activity grace when
    // the next message arrives; pi is idle, so the routed message STARTS a
    // fresh run. The command's turn closes at once with its notify (no wait
    // for the long grace), then the new turn opens behind its boundary.
    let harness = harness().with_no_activity_grace(Duration::from_secs(5));
    let started = std::time::Instant::now();
    let events = run_with_mailbox(
        &harness,
        "/goal scenario:routed-inert",
        "next message",
        is_text("No goal set."),
    )
    .await;

    assert!(
        started.elapsed() < Duration::from_secs(4),
        "waited out the grace"
    );
    let results: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Done { status, result, .. } => Some((*status, result.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        vec![
            (DoneStatus::Completed, Some("No goal set.".into())),
            (DoneStatus::Completed, Some("fresh run".into())),
        ],
        "{events:?}"
    );
    assert_eq!(boundaries(&events), 1, "{events:?}");
    let first_done = position(&events, |e| matches!(e, AgentEvent::Done { .. }));
    let boundary = position(&events, |e| matches!(e, AgentEvent::Steered { .. }));
    assert!(first_done < boundary, "{events:?}");
    assert!(
        boundary < position(&events, is_text("fresh run")),
        "{events:?}"
    );
}

#[tokio::test]
async fn legacy_steer_stranded_in_an_inert_turn_is_cleared_and_retried() {
    // Without dispositions, a steer routed during a notify-only command's
    // grace only queues inside the idle pi. The grace's Done must clear pi's
    // queue and retry it as a parked prompt (the fixture requires both, in
    // that order) — it used to strand, blocking every later parked restart.
    let harness = harness().with_no_activity_grace(Duration::from_millis(300));
    let events = run_with_mailbox(
        &harness,
        "scenario:inert-stranded",
        "later message",
        is_text("No goal set."),
    )
    .await;

    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None), (DoneStatus::Completed, None)],
        "{events:?}"
    );
    assert_eq!(boundaries(&events), 1, "{events:?}");
    let boundary = position(&events, |e| matches!(e, AgentEvent::Steered { .. }));
    assert!(
        boundary < position(&events, is_text("later reply")),
        "{events:?}"
    );
}

#[tokio::test]
async fn steer_accepted_around_settle_is_retried_as_an_idle_prompt() {
    // The settle race: a steer ACCEPTED mid-turn whose reply never streams
    // (the turn settles first). The accepted steer must NOT strand forever —
    // the harness clears it from pi's queue (whose next run would otherwise
    // deliver it a second time) and retries it as an idle prompt after the
    // park.
    let (controls, steer, _token) = controls();
    let harness = harness();
    let stream = harness
        .run(request("scenario:parked-stranded"), controls)
        .await
        .expect("run starts");
    let events = tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut stream = stream;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            // Send mid-turn (right after the tool call) so the harness routes
            // it as an ACTIVE steer — the fixture accepts it but settles
            // without ever delivering the reply.
            if matches!(&ev, AgentEvent::ToolResult { id, .. } if id == "t1") {
                steer
                    .send(SteerMessage {
                        prompt: "redirect".into(),
                        message_id: None,
                        attachments: Vec::new(),
                    })
                    .await
                    .expect("steer sent");
            }
            events.push(ev);
        }
        events
    })
    .await
    .expect("run finished in time");

    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None), (DoneStatus::Completed, None),],
        "{events:?}"
    );
    assert!(events.contains(&AgentEvent::TextDelta {
        text: "redirected".into()
    }));
    // The retried idle prompt emits its Steered boundary before the output.
    let boundary = events
        .iter()
        .position(|e| matches!(e, AgentEvent::Steered { .. }))
        .expect("boundary must exist");
    let redirected = events
        .iter()
        .position(|e| matches!(e, AgentEvent::TextDelta { text } if text == "redirected"))
        .expect("retried output");
    assert!(boundary < redirected, "{events:?}");
}

#[tokio::test]
async fn interrupt_sends_abort_and_settles_interrupted() {
    let (controls, _steer, token) = controls();
    let harness = harness();
    let stream = harness
        .run(request("scenario:interrupt"), controls)
        .await
        .expect("run starts");
    let events = tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut stream = stream;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            if matches!(ev, AgentEvent::TextDelta { ref text } if text == "working") {
                token.cancel();
            }
            events.push(ev);
        }
        events
    })
    .await
    .expect("run finished in time");
    assert_eq!(dones(&events), vec![(DoneStatus::Interrupted, None)]);
}

#[tokio::test]
async fn wedged_pi_escalates_to_signals_and_still_ends_interrupted() {
    // The fixture never answers the abort (it blocks on read forever); the
    // SIGTERM/SIGKILL escalation must reap the child and still end Interrupted.
    let script = fixture_path().parent().unwrap().join("wedged-pi.sh");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755));
    }
    let harness = PiHarness::new(std::env::temp_dir().join("cypher-pi-wedge-sessions"))
        .with_executable(&script)
        .with_graces(Duration::from_millis(100), Duration::from_millis(200));
    let (controls, _steer, token) = controls();
    let stream = harness
        .run(request("scenario:wedge"), controls)
        .await
        .expect("run starts");
    let events = tokio::time::timeout(Duration::from_secs(10), async move {
        let mut events = Vec::new();
        let mut stream = stream;
        while let Some(ev) = stream.next().await {
            let ev = ev.expect("stream event");
            if matches!(ev, AgentEvent::TextDelta { ref text } if text == "working") {
                token.cancel();
            }
            events.push(ev);
        }
        events
    })
    .await
    .expect("escalation reaped the child in time");
    let dones = dones(&events);
    assert_eq!(dones.len(), 1, "{events:?}");
    assert_eq!(dones[0].0, DoneStatus::Interrupted);
}

#[tokio::test]
async fn extension_select_round_trips_through_the_input_bridge() {
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness(), request("scenario:ui-select"), controls).await;
    // The fixture refuses unless the harness relayed the user's "tokio" pick
    // as an extension_ui_response — the answer it streams proves the round
    // trip.
    assert!(events.contains(&AgentEvent::TextDelta {
        text: "answered".into()
    }));
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
}

#[tokio::test]
async fn extension_select_before_prompt_ack_does_not_deadlock() {
    let (controls, _steer, _token) = controls();
    let events = run_to_end(
        &harness(),
        request("scenario:ui-select-before-ack"),
        controls,
    )
    .await;
    assert!(events.contains(&AgentEvent::TextDelta {
        text: "answered".into()
    }));
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
}

#[tokio::test]
async fn status_furniture_before_ack_does_not_end_the_turn_early() {
    // Regression guard: the goal/MCP/subagents extensions push
    // `setStatus` before the prompt is acknowledged, and the translation
    // extension delays the ACK. Counting that furniture as "UI happened"
    // collapsed the no-activity grace to zero, so the harness emitted Done
    // at the ACK — before the agent's first event — and the engine parked
    // the session, then re-admitted the whole turn as self-continued output.
    // The only Done must be the real settle, after the assistant text.
    let harness = harness().with_no_activity_grace(Duration::from_millis(200));
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness, request("scenario:status-before-ack"), controls).await;
    assert_eq!(
        dones(&events),
        vec![(DoneStatus::Completed, None)],
        "{events:?}"
    );
    let text_at = events
        .iter()
        .position(|e| matches!(e, AgentEvent::TextDelta { text } if text == "real turn"))
        .expect("assistant text streamed");
    let done_at = events
        .iter()
        .position(|e| matches!(e, AgentEvent::Done { .. }))
        .expect("done present");
    assert!(
        done_at > text_at,
        "Done must follow the agent's output, not the prompt ACK: {events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::Steered { .. }))
            .count(),
        0,
        "no segment boundary should be synthesized: {events:?}"
    );
}

#[tokio::test]
async fn missing_binary_surfaces_not_installed() {
    let harness = PiHarness::new(std::env::temp_dir().join("cypher-pi-missing-sessions"))
        .with_executable("/nonexistent/definitely-not-pi");
    let err = harness
        .run(request("x"), controls().0)
        .await
        .err()
        .expect("missing binary must fail");
    assert!(matches!(
        err,
        HarnessError::NotInstalled(_) | HarnessError::Io(_)
    ));
}

#[tokio::test]
async fn hung_handshake_errors_instead_of_spinning_forever() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("hung-pi.sh");
    std::fs::write(&script, "#!/bin/sh\nexec sleep 1000\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let harness = PiHarness::new(std::env::temp_dir().join("cypher-pi-hung-sessions"))
        .with_executable(&script)
        .with_handshake_timeout(Duration::from_millis(300));
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness, request("hi"), controls).await;
    let dones = dones(&events);
    assert_eq!(dones.len(), 1, "{events:?}");
    let (status, error) = &dones[0];
    assert_eq!(*status, DoneStatus::Errored);
    let error = error.as_deref().unwrap_or_default();
    assert!(error.contains("handshake"), "{error}");
}

#[test]
fn descriptor_surface_matches_registry_expectations() {
    let harness = harness();
    assert_eq!(harness.id(), HarnessId::Pi);
    assert_eq!(harness.display_name(), "Pi");
    assert!(harness.supports_steering());
    // Native mid-run steer: step boundary, not turn boundary.
    assert_eq!(harness.steering_mode(), SteeringMode::StepBoundary);
    // Ladders are per model; there is no harness-wide fallback.
    assert!(harness.reasoning_levels().is_empty());
}

// ── Session Fork (v1) ──────────────────────────────────────────────────────

/// A fork-ready harness with a REAL managed session root. Returns the
/// harness, the session root path, and the kept-alive temp dir.
fn fork_harness() -> (PiHarness, std::path::PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let session_root = dir.path().join("agent-sessions");
    std::fs::create_dir_all(&session_root).unwrap();
    let harness = PiHarness::new(session_root.clone()).with_executable(fixture_path());
    (harness, session_root, dir)
}

/// Write a real source session file under the managed root; returns its path.
fn write_source(session_root: &std::path::Path, name: &str, bytes: &[u8]) -> String {
    let path = session_root.join(name);
    std::fs::write(&path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

/// Any leftover `.fork-*.jsonl` scratch snapshots in the managed root — the
/// controller must remove them on every path.
fn scratch_leftovers(session_root: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(session_root)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".fork-"))
        .collect()
}

/// The fixture's fork session path for an entry id, in the managed root's
/// CANONICAL form (the controller canonicalizes the returned path).
fn expected_fork_path(session_root: &std::path::Path, name: &str) -> std::path::PathBuf {
    std::fs::canonicalize(session_root).unwrap().join(name)
}

/// A fork of the SECOND visible user prompt: the fake pi's active branch
/// holds `["first prompt", "second prompt"]` (an abandoned `u2x` branch is
/// ignored). The fixture refuses any fork id other than the ACTIVE `u2`
/// entry, so a successful result proves the harness mapped the Cypher prompt
/// to the right pi user entry and that the new session path came from
/// `get_state` after the fork moved the session.
#[tokio::test]
async fn fork_before_user_returns_new_session_and_targets_the_active_entry() {
    let (harness, root, _dir) = fork_harness();
    let source = write_source(&root, "source.jsonl", b"{\"seed\":1}\n");
    let result = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: source,
            visible_user_prompts: vec!["first prompt".into(), "second prompt".into()],
            boundary: cypher_proto::PiForkBoundary::BeforeUser(1),
        })
        .await
        .expect("fork succeeds");
    // The per-entry session path proves the harness targeted the ACTIVE u2
    // entry (the abandoned u2x branch was ignored by the leaf walk).
    assert_eq!(
        std::path::PathBuf::from(result.session_path.as_deref().unwrap()),
        expected_fork_path(&root, "forked-u2.jsonl")
    );
}

/// CloneLeaf duplicates the active branch at its leaf; the fixture moves
/// SESSION_FILE to the clone path, so `get_state` reports it.
#[tokio::test]
async fn clone_leaf_returns_the_cloned_session_path() {
    let (harness, root, _dir) = fork_harness();
    let source = write_source(&root, "source.jsonl", b"{\"seed\":1}\n");
    let result = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: source,
            visible_user_prompts: vec!["first prompt".into(), "second prompt".into()],
            boundary: cypher_proto::PiForkBoundary::CloneLeaf,
        })
        .await
        .expect("clone succeeds");
    assert_eq!(
        std::path::PathBuf::from(result.session_path.as_deref().unwrap()),
        expected_fork_path(&root, "cloned.jsonl")
    );
}

/// A prompt that no pi active user entry matches is a LOUD mapping failure
/// when the counts disagree, never a positional guess (the fixture would
/// happily fork u1 for a guessed index — the refusal is the harness's).
#[tokio::test]
async fn fork_refuses_mismatched_prompts() {
    let (harness, root, _dir) = fork_harness();
    let source = write_source(&root, "source.jsonl", b"{\"seed\":1}\n");
    let err = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: source,
            visible_user_prompts: vec![
                "first prompt".into(),
                "totally different".into(),
                "third".into(),
            ],
            boundary: cypher_proto::PiForkBoundary::BeforeUser(1),
        })
        .await
        .expect_err("mismatch must fail");
    assert!(
        err.to_string().contains("user message #2") && err.to_string().contains("no matching"),
        "{err}"
    );
    // The failed mapping still cleaned up its scratch snapshot.
    assert!(
        scratch_leftovers(&root).is_empty(),
        "scratch must be cleaned"
    );
}

/// The fake pi's fork handler keys its session path on the entry id, so the
/// returned path proves the FIRST Cypher prompt mapped onto the ACTIVE u1
/// entry (not the abandoned u2x or a guessed position). The fixture
/// MATERIALIZES the file by default, so the harness reports it as `Some`
/// ("if pi did persist a first-user path, it may be returned").
#[tokio::test]
async fn fork_of_the_first_prompt_targets_the_active_entry() {
    let (harness, root, _dir) = fork_harness();
    let source = write_source(&root, "source.jsonl", b"{\"seed\":1}\n");
    let result = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: source,
            visible_user_prompts: vec!["first prompt".into(), "second prompt".into()],
            boundary: cypher_proto::PiForkBoundary::BeforeUser(0),
        })
        .await
        .expect("first-prompt fork succeeds");
    assert_eq!(
        std::path::PathBuf::from(result.session_path.as_deref().unwrap()),
        expected_fork_path(&root, "forked-u1.jsonl")
    );
}

/// Equal prompt and user-entry counts with differing text (a prompt the
/// translation extension rewrote before it recorded originals) map by
/// position: the fixture only forks the ACTIVE u2 for the second prompt.
#[tokio::test]
async fn fork_maps_rewritten_prompts_by_position_when_counts_agree() {
    let (harness, root, _dir) = fork_harness();
    let source = write_source(&root, "source.jsonl", b"{\"seed\":1}\n");
    let result = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: source,
            visible_user_prompts: vec!["first prompt".into(), "第二条".into()],
            boundary: cypher_proto::PiForkBoundary::BeforeUser(1),
        })
        .await
        .expect("positional fallback forks u2");
    assert_eq!(
        std::path::PathBuf::from(result.session_path.as_deref().unwrap()),
        expected_fork_path(&root, "forked-u2.jsonl")
    );
}

/// A prompt whose turn ended before pi recorded it (the dispatch failed or
/// was interrupted) stays in the transcript with no pi user entry. It no
/// longer blocks every fork of the chat: forks around it still map, and a
/// fork at it lands where the next prompt pi did receive would — the leaf,
/// when none did.
#[tokio::test]
async fn fork_sets_aside_a_prompt_that_never_reached_pi() {
    let cases = [
        // (prompts, boundary, the fixture's session file)
        (
            vec!["first prompt", "second prompt", "never sent"],
            1,
            "forked-u2.jsonl",
        ),
        (
            vec!["first prompt", "second prompt", "never sent"],
            2,
            "cloned.jsonl",
        ),
        (
            vec!["first prompt", "never sent", "second prompt"],
            1,
            "forked-u2.jsonl",
        ),
    ];
    for (prompts, index, expected) in cases {
        let (harness, root, _dir) = fork_harness();
        let source = write_source(&root, "source.jsonl", b"{\"seed\":1}\n");
        let result = harness
            .fork_session(cypher_proto::PiSessionForkRequest {
                source_session_path: source,
                visible_user_prompts: prompts.iter().map(|p| p.to_string()).collect(),
                boundary: cypher_proto::PiForkBoundary::BeforeUser(index),
            })
            .await
            .unwrap_or_else(|err| panic!("{prompts:?} at {index}: {err}"));
        assert_eq!(
            std::path::PathBuf::from(result.session_path.as_deref().unwrap()),
            expected_fork_path(&root, expected),
            "{prompts:?} at {index}"
        );
        assert!(scratch_leftovers(&root).is_empty());
    }
}

/// CloneLeaf accepts pi user entries past the last Cypher prompt: extensions
/// append user messages of their own (`/goal` continuations). The race of a
/// prompt sent while the helper runs is the engine's transcript recheck.
#[tokio::test]
async fn clone_leaf_accepts_extension_entries_past_the_last_prompt() {
    let (harness, root, _dir) = fork_harness();
    let source = write_source(&root, "source.jsonl", b"{}");
    let result = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: source,
            // The fixture's active branch has TWO user entries (u1, u2); the
            // transcript shows only the first.
            visible_user_prompts: vec!["first prompt".into()],
            boundary: cypher_proto::PiForkBoundary::CloneLeaf,
        })
        .await
        .expect("clone succeeds");
    assert_eq!(
        std::path::PathBuf::from(result.session_path.as_deref().unwrap()),
        expected_fork_path(&root, "cloned.jsonl")
    );
    assert!(scratch_leftovers(&root).is_empty());
}

/// Forking AT a slash command is refused with a message that says so: the
/// command has no user entry of its own to fork before.
#[tokio::test]
async fn fork_at_a_slash_command_is_refused_clearly() {
    let (harness, root, _dir) = fork_harness();
    let source = write_source(&root, "source.jsonl", b"{}");
    let err = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: source,
            visible_user_prompts: vec![
                "first prompt".into(),
                "/subagents".into(),
                "second prompt".into(),
            ],
            boundary: cypher_proto::PiForkBoundary::BeforeUser(1),
        })
        .await
        .expect_err("a command boundary must fail");
    assert!(err.to_string().contains("slash command"), "{err}");
    assert!(scratch_leftovers(&root).is_empty());
}

/// A source session OUTSIDE the managed session root is rejected before any
/// helper spawns — the controller must never hand pi an unmanaged path.
#[tokio::test]
async fn fork_rejects_source_outside_managed_root() {
    let (harness, root, dir) = fork_harness();
    // A regular file OUTSIDE the managed root (a sibling temp dir).
    let outside = dir.path().join("outside.jsonl");
    std::fs::write(&outside, b"{}").unwrap();
    let err = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: outside.to_string_lossy().into_owned(),
            visible_user_prompts: vec!["first prompt".into()],
            boundary: cypher_proto::PiForkBoundary::BeforeUser(0),
        })
        .await
        .expect_err("outside-root source must fail");
    assert!(
        err.to_string().contains("outside managed session root"),
        "{err}"
    );
    assert!(scratch_leftovers(&root).is_empty());
}

/// A MISSING source session is rejected loudly (never silently forked from
/// nothing).
#[tokio::test]
async fn fork_rejects_missing_source() {
    let (harness, root, _dir) = fork_harness();
    let err = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: root.join("ghost.jsonl").to_string_lossy().into_owned(),
            visible_user_prompts: vec!["first prompt".into()],
            boundary: cypher_proto::PiForkBoundary::BeforeUser(0),
        })
        .await
        .expect_err("missing source must fail");
    assert!(
        err.to_string().contains("source session unavailable"),
        "{err}"
    );
}

/// The source file's bytes are never touched: the controller snapshots it
/// into a scratch copy the helper loads, and the source stays byte-identical
/// after a successful fork. The scratch is also gone afterwards.
#[tokio::test]
async fn fork_preserves_source_bytes_and_cleans_scratch() {
    let (harness, root, _dir) = fork_harness();
    let source_bytes = b"{\"session\":\"seed\",\"lines\":[1,2,3]}\n".to_vec();
    let source = write_source(&root, "source.jsonl", &source_bytes);
    let result = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: source.clone(),
            visible_user_prompts: vec!["first prompt".into(), "second prompt".into()],
            boundary: cypher_proto::PiForkBoundary::BeforeUser(1),
        })
        .await
        .expect("fork succeeds");
    assert_eq!(std::fs::read(&source).unwrap(), source_bytes);
    assert!(result.session_path.is_some());
    // The returned fork path differs from the source and no scratch remains.
    assert_ne!(
        std::path::PathBuf::from(result.session_path.as_deref().unwrap()),
        std::path::PathBuf::from(source)
    );
    assert!(
        scratch_leftovers(&root).is_empty(),
        "scratch must be cleaned"
    );
}

/// A fork BEFORE THE FIRST USER is EMPTY-CONTEXT: real pi (0.84.1) reports
/// a `sessionFile` that is NOT persisted until the target's first user
/// message lands. The harness must represent that as `session_path: None` —
/// never a bogus missing path a later `switch_session` would choke on. The
/// `.unmaterialized` marker makes the fixture skip creating the file.
#[tokio::test]
async fn fork_before_first_user_returns_no_session_when_not_materialized() {
    let (harness, root, _dir) = fork_harness();
    let source = write_source(&root, "source.jsonl", b"{\"seed\":1}\n");
    std::fs::write(root.join(".unmaterialized"), b"").unwrap();
    let result = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: source,
            visible_user_prompts: vec!["first prompt".into(), "second prompt".into()],
            boundary: cypher_proto::PiForkBoundary::BeforeUser(0),
        })
        .await
        .expect("empty-context first-user fork succeeds");
    assert_eq!(result.session_path, None);
    // The managed root holds ONLY the source + no scratch leftovers.
    assert!(scratch_leftovers(&root).is_empty());
}

/// A fork BEFORE a LATER user copies a real prefix: pi MUST have persisted
/// the new session file. A missing file there is a LOUD error, never a
/// `None` (the target's first send would `switch_session` to a dead path).
#[tokio::test]
async fn fork_before_later_user_requires_a_materialized_session() {
    let (harness, root, _dir) = fork_harness();
    let source = write_source(&root, "source.jsonl", b"{\"seed\":1}\n");
    std::fs::write(root.join(".unmaterialized"), b"").unwrap();
    let err = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: source,
            visible_user_prompts: vec!["first prompt".into(), "second prompt".into()],
            boundary: cypher_proto::PiForkBoundary::BeforeUser(1),
        })
        .await
        .expect_err("non-first fork with a missing new file must fail");
    assert!(err.to_string().contains("not materialized"), "{err}");
    assert!(scratch_leftovers(&root).is_empty());
}

/// CloneLeaf is a non-empty boundary too: the cloned session file must be a
/// REGULAR materialized file, never a missing path.
#[tokio::test]
async fn clone_leaf_requires_a_materialized_session() {
    let (harness, root, _dir) = fork_harness();
    let source = write_source(&root, "source.jsonl", b"{\"seed\":1}\n");
    std::fs::write(root.join(".unmaterialized"), b"").unwrap();
    let err = harness
        .fork_session(cypher_proto::PiSessionForkRequest {
            source_session_path: source,
            visible_user_prompts: vec!["first prompt".into(), "second prompt".into()],
            boundary: cypher_proto::PiForkBoundary::CloneLeaf,
        })
        .await
        .expect_err("clone with a missing new file must fail");
    assert!(err.to_string().contains("not materialized"), "{err}");
    assert!(scratch_leftovers(&root).is_empty());
}

/// The liveness probe's heartbeats: empty reasoning deltas.
fn heartbeats(events: &[AgentEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, AgentEvent::ReasoningDelta { text } if text.is_empty()))
        .count()
}

/// The Done results, in order.
fn done_results(events: &[AgentEvent]) -> Vec<Option<String>> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Done { result, .. } => Some(result.clone()),
            _ => None,
        })
        .collect()
}

/// A long silent reasoning step (the 511s xhigh step of the quiesce report):
/// every probe that finds pi still streaming heartbeats the engine, so its
/// turn-quiesce watchdog never mistakes the wait for a lost Done.
#[tokio::test]
async fn liveness_probe_heartbeats_a_silent_turn() {
    let harness = harness().with_liveness_probe_interval(Duration::from_millis(150));
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness, request("scenario:silent-thinking"), controls).await;
    assert_eq!(heartbeats(&events), 2, "one heartbeat per streaming probe");
    assert_eq!(dones(&events), [(DoneStatus::Completed, None)]);
    assert_eq!(done_results(&events), [Some("thought it through".into())]);
}

/// A lost `agent_settled`: pi is idle but never said so. The probe finds it
/// idle and the harness settles the turn with its real outcome — no waiting
/// on the engine's silence heuristic.
#[tokio::test]
async fn liveness_probe_settles_a_lost_agent_settled() {
    let harness = harness().with_liveness_probe_interval(Duration::from_millis(150));
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness, request("scenario:lost-settle"), controls).await;
    assert_eq!(heartbeats(&events), 0);
    assert_eq!(dones(&events), [(DoneStatus::Completed, None)]);
    assert_eq!(done_results(&events), [Some("all done".into())]);
}

/// A run pi starts on its own (a background task's wake) gets probed like a
/// prompt turn and closes with a Done of its own when it settles.
#[tokio::test]
async fn self_started_run_is_probed_and_settles_with_a_done() {
    let harness = harness().with_liveness_probe_interval(Duration::from_millis(150));
    let (controls, _steer, _token) = controls();
    let events = run_to_end(&harness, request("scenario:self-run"), controls).await;
    assert_eq!(heartbeats(&events), 1, "the self-run's silence is probed");
    assert_eq!(
        dones(&events),
        [(DoneStatus::Completed, None), (DoneStatus::Completed, None)]
    );
    assert_eq!(
        done_results(&events),
        [
            Some("started the build".into()),
            Some("build is green".into())
        ]
    );
}

/// A bot thread with *Work directly* spawns with Pi's own tools in its
/// allowlist, its checkouts as `CYPHER_BOT_WORKSPACE_ROOTS` and the level
/// the engine decided as `CYPHER_PERMISSION_LEVEL`; its cwd stays the bot's
/// folder.
#[test]
fn a_bot_working_directly_gets_its_roots_and_level() {
    let harness = harness();
    let mut tools: Vec<String> = cypher_proto::BOT_TOOLS.map(String::from).to_vec();
    tools.extend(cypher_proto::BOT_DIRECT_TOOLS.map(String::from));
    let host = RunHostContext {
        chat_id: Some("bot-chat".into()),
        memory_prompt: None,
        desktop_prompt: None,
        desktop_mode: cypher_harness::DesktopControlMode::Off,
        desktop_grant: None,
        owner_words: None,
        task_id: None,
        native_fork: None,
        one_shot: false,
        profile: RunProfile::Bot(BotRunEnv {
            bot_id: "bot-1".into(),
            bot_name: Some("Billing".into()),
            origin: BotOrigin::Owner,
            tools: tools.clone(),
            system_prompt: "You are a bot.".into(),
            workspace_roots: vec!["/work/billing".into(), "/work/web app".into()],
        }),
        message_id: None,
        permission_seed: None,
    };
    let folder = std::env::temp_dir();
    let request = cypher_proto::RunRequest {
        prompt: "hi".into(),
        harness: None,
        model: None,
        reasoning: None,
        model_options: Default::default(),
        cwd: folder.display().to_string(),
        sandbox: cypher_proto::SandboxLevel::WorkspaceWrite,
        auto_approve: false,
        attachments: Vec::new(),
        pending_attachments: Vec::new(),
        resume: None,
        worktree: None,
    };
    let cmd = harness
        .spawn_run_command(Some(&request.cwd), &host, None, &request)
        .expect("command builds");
    let args = args_of(&cmd);
    assert!(
        args.windows(2)
            .any(|pair| pair[0] == "--tools" && pair[1] == tools.join(",")),
        "{args:?}"
    );
    assert_eq!(
        env_of(&cmd, "CYPHER_BOT_WORKSPACE_ROOTS"),
        Some(Some(r#"["/work/billing","/work/web app"]"#.to_string()))
    );
    assert_eq!(
        env_of(&cmd, "CYPHER_PERMISSION_LEVEL"),
        Some(Some("workspace-write".to_string()))
    );
    assert_eq!(cmd.as_std().get_current_dir(), Some(folder.as_path()));
}

// ── docs/design/relay-links-2.md: a Pi with no provider of its own ─────────
// A host whose only models are the Claude runtime's (listed by the engine as
// `claude-bridge/<id>`): Pi's catalog stays empty and no provider is
// expected. Discovery used to wait out its whole wait for a catalog that
// never came, on every call (an empty catalog was never cached), and failed
// outright when Pi's first answer came later than the outer bound's two
// seconds of slack. An empty catalog Pi holds steady is its answer.

#[tokio::test]
async fn providerless_pi_settles_on_its_empty_catalog_and_caches_it() {
    let dir = tempfile::tempdir().expect("session dir");
    std::fs::write(dir.path().join(".no-models"), b"").expect("marker");
    std::fs::write(dir.path().join(".count-starts"), b"").expect("marker");
    // Longer than the 2 s steadiness window, so settling is what ends it.
    let wait = Duration::from_secs(5);
    let harness = PiHarness::new(dir.path().to_path_buf())
        .with_executable(fixture_path())
        .with_model_catalog_wait(wait);
    let started = std::time::Instant::now();
    let models = harness.models().await.expect("Pi's empty catalog");
    let first = started.elapsed();
    // No `get_state` stand-in: Pi confirmed it has no models.
    assert!(models.is_empty(), "{models:?}");
    assert!(first < wait, "settled after {first:?}, not at the wait");
    // Cached like any answer: no second Pi.
    let started = std::time::Instant::now();
    assert!(harness.models().await.expect("cached").is_empty());
    assert!(started.elapsed() < Duration::from_millis(100));
    assert_eq!(starts(dir.path()), 1);
    // Until the invalidation hooks drop it.
    harness.invalidate_discovery();
    assert!(harness.models().await.expect("rediscovered").is_empty());
    assert_eq!(starts(dir.path()), 2);
}

#[tokio::test]
async fn providerless_pi_with_a_slow_start_still_lists() {
    let dir = tempfile::tempdir().expect("session dir");
    std::fs::write(dir.path().join(".no-models"), b"").expect("marker");
    // Pi's first answer 2.5 s after spawn, past the wait: both limits count
    // from the spawn, so the outer bound (wait + 2 s) still leaves room for
    // that answer instead of firing before the inner deadline.
    std::fs::write(dir.path().join(".slow-start"), b"2.5").expect("marker");
    let harness = PiHarness::new(dir.path().to_path_buf())
        .with_executable(fixture_path())
        .with_model_catalog_wait(Duration::from_millis(1500));
    let started = std::time::Instant::now();
    let models = harness
        .models()
        .await
        .expect("a Pi that answered is never a timeout");
    // Cut short before it held steady: only `get_state`'s concrete model,
    // as before, and nothing past the bound.
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["anthropic/claude-sonnet-4-20250514"]
    );
    assert!(started.elapsed() < Duration::from_millis(3500));
}

#[tokio::test]
async fn pis_placeholder_model_is_never_listed() {
    // Pi's agent starts on `unknown/unknown` when nothing is configured; a
    // catalog cut short falls back to `get_state`'s model only when it is a
    // real one.
    let dir = tempfile::tempdir().expect("session dir");
    std::fs::write(dir.path().join(".no-models"), b"").expect("marker");
    std::fs::write(dir.path().join(".placeholder-model"), b"").expect("marker");
    std::fs::write(dir.path().join(".slow-start"), b"0.5").expect("marker");
    let harness = PiHarness::new(dir.path().to_path_buf())
        .with_executable(fixture_path())
        .with_model_catalog_wait(Duration::from_millis(300));
    let models = harness.models().await.expect("listing");
    assert!(models.is_empty(), "{models:?}");
}

#[tokio::test]
async fn concurrent_listings_share_one_discovery() {
    let dir = tempfile::tempdir().expect("session dir");
    std::fs::write(dir.path().join(".no-models"), b"").expect("marker");
    std::fs::write(dir.path().join(".count-starts"), b"").expect("marker");
    // Cut short (start past the wait), so nothing is cached: only sharing
    // keeps the callers to one Pi.
    std::fs::write(dir.path().join(".slow-start"), b"0.6").expect("marker");
    let harness = PiHarness::new(dir.path().to_path_buf())
        .with_executable(fixture_path())
        .with_model_catalog_wait(Duration::from_millis(400));
    let listings = futures::future::join_all((0..4).map(|_| harness.models())).await;
    for listing in &listings {
        assert_eq!(listing.as_ref().expect("listing").len(), 1, "{listing:?}");
    }
    assert_eq!(starts(dir.path()), 1, "one Pi for four callers");
    // A later caller runs its own: the shared result wasn't a settled one.
    harness.models().await.expect("listing");
    assert_eq!(starts(dir.path()), 2);
}

#[tokio::test]
async fn a_probe_begun_before_an_invalidation_caches_nothing() {
    let dir = tempfile::tempdir().expect("session dir");
    std::fs::write(dir.path().join(".no-models"), b"").expect("marker");
    std::fs::write(dir.path().join(".count-starts"), b"").expect("marker");
    let harness = std::sync::Arc::new(
        PiHarness::new(dir.path().to_path_buf())
            .with_executable(fixture_path())
            .with_model_catalog_wait(Duration::from_secs(3)),
    );
    let probe = tokio::spawn({
        let harness = harness.clone();
        async move { harness.models().await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // A provider or package changed while the probe ran.
    harness.invalidate_discovery();
    assert!(probe.await.expect("probe").expect("listing").is_empty());
    harness.models().await.expect("listing");
    assert_eq!(starts(dir.path()), 2, "the stale answer wasn't cached");
}

fn starts(dir: &std::path::Path) -> usize {
    std::fs::read_to_string(dir.join("starts"))
        .unwrap_or_default()
        .lines()
        .count()
}

/// Computer Use v1 (Milestone M2b): `cypher-desktop-tools.ts`, `CYPHER_DESKTOP_CONTROL`,
/// and `<computer_use>` system prompt guidance are injected ONLY for normal interactive
/// local Root runs with a chat_id and `desktop_prompt` — NEVER for disabled, one-shot,
/// chat-less, bot, child subagent, or memory-pass runs.
#[test]
fn desktop_control_injection_gating_on_pi_harness() {
    use cypher_harness::{
        BotRunEnv, ChildRunEnv, DESKTOP_CONTROL_PROMPT, MemoryRunEnv, RunProfile,
    };
    use cypher_proto::BotOrigin;

    let harness = harness();
    let prompt = std::env::temp_dir().join("cypher-cu-prompt.md");

    let has_desktop_ext = |cmd: &tokio::process::Command| {
        args_of(cmd)
            .windows(2)
            .any(|pair| pair[0] == "-e" && pair[1].ends_with("cypher-desktop-tools.ts"))
    };

    // 1. Normal local interactive root run with desktop_prompt enabled -> injects extension, env, prompt.
    let local_desktop = RunHostContext {
        chat_id: Some("chat-local".into()),
        desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
        ..Default::default()
    };
    assert!(local_desktop.desktop_control_enabled());
    assert_eq!(
        local_desktop.appended_prompt(),
        Some(("computer-use".into(), DESKTOP_CONTROL_PROMPT.into()))
    );
    let with_mem_and_owner = RunHostContext {
        chat_id: Some("chat-local".into()),
        memory_prompt: Some("<memory>…</memory>".into()),
        desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
        ..Default::default()
    };
    let (name, combined) = with_mem_and_owner
        .appended_prompt_with_owner(Some("Be concise."))
        .expect("combined prompt");
    assert_eq!(name, "memory");
    assert_eq!(
        combined,
        format!("Be concise.\n\n<memory>…</memory>\n\n{DESKTOP_CONTROL_PROMPT}")
    );

    let cmd = harness
        .spawn_command(None, &local_desktop, Some(&prompt))
        .expect("command builds");
    assert!(has_desktop_ext(&cmd), "{:?}", args_of(&cmd));
    assert_eq!(
        env_of(&cmd, "CYPHER_DESKTOP_CONTROL"),
        Some(Some("1".into()))
    );
    assert!(args_of(&cmd).iter().any(|a| a == "--append-system-prompt"));
    let ext_path = args_of(&cmd)
        .windows(2)
        .find(|pair| pair[0] == "-e" && pair[1].ends_with("cypher-desktop-tools.ts"))
        .map(|pair| pair[1].clone())
        .unwrap();
    let source = std::fs::read_to_string(&ext_path).expect("desktop-tools staged");
    for tool in [
        "desktop_windows",
        "desktop_inspect_ui",
        "desktop_screenshot",
        "desktop_act",
    ] {
        assert!(
            source.contains(&format!("name: \"{tool}\"")),
            "staged cypher-desktop-tools.ts registers {tool}"
        );
    }

    // 2. Every ineligible context must omit the extension, clear the env var, and omit `<computer_use>`.
    let blocked_cases: Vec<(&str, RunHostContext)> = vec![
        (
            "setting off",
            RunHostContext {
                chat_id: Some("chat-off".into()),
                desktop_prompt: None,
                ..Default::default()
            },
        ),
        (
            "one_shot",
            RunHostContext {
                chat_id: Some("chat-oneshot".into()),
                one_shot: true,
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                ..Default::default()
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
            "empty chat_id",
            RunHostContext {
                chat_id: Some("  ".into()),
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                ..Default::default()
            },
        ),
        (
            "bot routine",
            RunHostContext {
                chat_id: Some("chat-bot".into()),
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                profile: RunProfile::Bot(BotRunEnv {
                    bot_id: "bot-1".into(),
                    bot_name: None,
                    origin: BotOrigin::Routine,
                    tools: vec!["list_projects".into()],
                    system_prompt: "Routine.".into(),
                    workspace_roots: Vec::new(),
                }),
                ..Default::default()
            },
        ),
        (
            "child subagent",
            RunHostContext {
                chat_id: Some("chat-child".into()),
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                profile: RunProfile::Child(ChildRunEnv {
                    system_prompt: "Subagent.".into(),
                    tools: vec!["read".into()],
                    model: None,
                    thinking: None,
                    channel_root: None,
                    run_id: "run-1".into(),
                    agent: "reviewer".into(),
                    child_index: 0,
                    read_only: false,
                }),
                ..Default::default()
            },
        ),
        (
            "memory pass",
            RunHostContext {
                chat_id: Some("chat-mem".into()),
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                profile: RunProfile::Memory(MemoryRunEnv {
                    tools: vec!["memory".into()],
                    system_prompt: "Consolidate.".into(),
                }),
                ..Default::default()
            },
        ),
    ];

    for (label, ctx) in &blocked_cases {
        assert!(
            !ctx.desktop_control_enabled(),
            "{label}: desktop_control_enabled must be false"
        );
        if let Some((_, text)) = ctx.appended_prompt() {
            assert!(
                !text.contains("<computer_use>"),
                "{label}: appended_prompt must not leak <computer_use>"
            );
        }
        let cmd = harness
            .spawn_command(None, ctx, Some(&prompt))
            .expect("command builds");
        assert!(
            !has_desktop_ext(&cmd),
            "{label}: must not load cypher-desktop-tools.ts"
        );
        assert_eq!(
            env_of(&cmd, "CYPHER_DESKTOP_CONTROL"),
            Some(None),
            "{label}: must clear CYPHER_DESKTOP_CONTROL"
        );
    }

    // 3. Mode B (DelegatedRun): exposes CYPHER_DESKTOP_CONTROL=run + DESKTOP_RUN_PROMPT.
    let delegated = RunHostContext {
        chat_id: Some("chat-delegated".into()),
        desktop_prompt: Some(cypher_harness::DESKTOP_RUN_PROMPT.into()),
        desktop_mode: cypher_harness::DesktopControlMode::DelegatedRun,
        ..Default::default()
    };
    assert_eq!(
        delegated.effective_desktop_mode(),
        cypher_harness::DesktopControlMode::DelegatedRun
    );
    let delegated_cmd = harness
        .spawn_command(None, &delegated, Some(&prompt))
        .expect("delegated command builds");
    assert!(
        has_desktop_ext(&delegated_cmd),
        "{:?}",
        args_of(&delegated_cmd)
    );
    assert_eq!(
        env_of(&delegated_cmd, "CYPHER_DESKTOP_CONTROL"),
        Some(Some("run".into()))
    );
    assert_eq!(
        env_of(&delegated_cmd, "CYPHER_DESKTOP_IMAGE_WINDOW"),
        Some(None)
    );

    // 4. DesktopSubRunner: locked strictly to the 4 desktop tools, --no-mcp, --no-session,
    //    omits CHAT_RENDERING/EXPLAIN/MEMORY extensions, and sets CYPHER_DESKTOP_IMAGE_WINDOW.
    let subrunner = RunHostContext {
        chat_id: Some("chat-parent".into()),
        profile: RunProfile::DesktopSubRunner(cypher_harness::DesktopSubRunnerEnv {
            sub_run_id: "sub-run-1".into(),
            system_prompt: "Run desktop goal.".into(),
            image_window: 2,
        }),
        ..Default::default()
    };
    assert_eq!(
        subrunner.effective_desktop_mode(),
        cypher_harness::DesktopControlMode::SubRunner
    );
    assert_eq!(subrunner.live_registry_chat_id(), None);
    assert_eq!(subrunner.pid_file_chat_id(), Some("sub-run-1"));
    let sub_cmd = harness
        .spawn_command(None, &subrunner, Some(&prompt))
        .expect("subrunner command builds");
    let sub_args = args_of(&sub_cmd);
    assert!(has_desktop_ext(&sub_cmd), "{sub_args:?}");
    assert!(sub_args.iter().any(|a| a == "--no-mcp"), "{sub_args:?}");
    assert!(sub_args.iter().any(|a| a == "--no-session"), "{sub_args:?}");
    assert!(
        !sub_args.iter().any(|a| a == "--session-dir"),
        "ephemeral sub-runner must not persist sessions: {sub_args:?}"
    );
    assert!(
        !sub_args.iter().any(|a| {
            a.ends_with("cypher-chat-rendering.ts")
                || a.ends_with("cypher-explain.ts")
                || a.ends_with("memory.ts")
        }),
        "sub-runner omits chat/explain/memory extensions: {sub_args:?}"
    );
    let tools_arg = sub_args
        .windows(2)
        .find(|pair| pair[0] == "--tools")
        .map(|pair| pair[1].clone())
        .expect("sub-runner passes --tools allowlist");
    assert_eq!(
        tools_arg,
        "desktop_windows,desktop_inspect_ui,desktop_screenshot,desktop_act"
    );
    assert_eq!(
        env_of(&sub_cmd, "CYPHER_CHAT_ID"),
        Some(Some("chat-parent".into()))
    );
    assert_eq!(
        env_of(&sub_cmd, "CYPHER_DESKTOP_CONTROL"),
        Some(Some("1".into()))
    );
    assert_eq!(
        env_of(&sub_cmd, "CYPHER_DESKTOP_IMAGE_WINDOW"),
        Some(Some("2".into()))
    );
}
