//! A workspace thread runs with the same tools on both runtimes
//! (docs/design/commands.md §18.2): each thread kind's run, started by a
//! real engine, reaches Pi's `--tools` and the Claude driver's `start`
//! frame (the scripted driver of crates/harness/tests) with one set, the
//! engine's `bots::profile::tools_for` through `claude_tool_names`. A
//! project routine's session is a plain session on both: every tool.

use crate::support;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cypher_doc::SessionCommandPayload;
use cypher_engine::EngineCore;
use cypher_harness::claude::ClaudeHarness;
use cypher_harness::claude::wire::claude_tool_names;
use cypher_harness::pi::PiHarness;
use cypher_harness::{Harness, RunHostContext};
use cypher_proto::{Bot, BotChat, BotOrigin, BotThread, ChatConfig, HarnessId, RunRequest};
use serde_json::Value;

use support::{complete_assistant_count, run_request, wait_for_within};

const CLAUDE_MODEL: &str = "claude-bridge/claude-haiku-5-5";
const PI_MODEL: &str = "openai/gpt-5.5";

type Hosts = Arc<Mutex<Vec<(String, RunHostContext)>>>;

struct Rig {
    core: EngineCore,
    /// The host context of every Pi run, by chat.
    pi_hosts: Hosts,
    /// Every frame the scripted Claude driver read.
    driver_log: PathBuf,
    dir: tempfile::TempDir,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let pi_hosts: Hosts = Arc::default();
    let seen = pi_hosts.clone();
    let pi = support::TestHarness::new(HarnessId::Pi, "Pi", move |request, controls| {
        let chat = controls.host.chat_id.clone().unwrap_or_default();
        seen.lock().unwrap().push((chat, controls.host.clone()));
        support::reply(HarnessId::Pi, &request, "pi-session", "ok")
    });
    // The owner has an MCP server: a thread whose list reaches no MCP
    // (Pi's `--no-mcp`) must not connect it on Claude either.
    let agent = dir.path().join("agent");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::write(
        agent.join("mcp.json"),
        r#"{"mcpServers":{"github":{"command":"github-mcp"}}}"#,
    )
    .unwrap();
    let driver_log = dir.path().join("driver.log");
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../harness/tests/fixtures/fake-claude-driver.sh");
    let claude = ClaudeHarness::new(dir.path().join("claude-state"))
        .with_command(
            "/bin/sh",
            vec![
                script.display().to_string(),
                driver_log.display().to_string(),
                "1".into(),
            ],
        )
        .with_agent_dir(agent);
    let core = support::assemble_with(
        &dir.path().join("data"),
        HarnessId::Pi,
        vec![
            Arc::new(pi) as Arc<dyn Harness>,
            Arc::new(claude) as Arc<dyn Harness>,
        ],
    );
    Rig {
        core,
        pi_hosts,
        driver_log,
        dir,
    }
}

impl Rig {
    async fn create_bot(&self) -> Bot {
        let client = cypher_rpc::memory_client(self.core.rpc_service());
        let value = client
            .call(
                cypher_rpc::methods::CREATE_BOT,
                serde_json::json!({
                    "targetDeviceId": self.core.device_id,
                    "name": "Desk",
                }),
            )
            .await
            .expect("CreateBot");
        serde_json::from_value(value).expect("a Bot")
    }

    /// A thread of `marker`'s kind, titled (no title run), on `model`.
    fn thread(&self, bot: &Bot, id: &str, marker: BotChat, model: &str) {
        let mut chat = self.core.workspace.chat(&bot.chat_id).unwrap().unwrap();
        chat.id = id.into();
        chat.title = Some(format!("{id} thread"));
        chat.bot = Some(marker);
        chat.harness_session_id = None;
        chat.harness_session_cwd = None;
        chat.runtime = None;
        chat.config = Some(ChatConfig {
            harness: HarnessId::Pi,
            model: Some(model.into()),
            reasoning: None,
            model_options: Default::default(),
            sandbox: cypher_proto::SandboxLevel::ReadOnly,
            computer_use: None,
        });
        self.core.workspace.import_chat_row(&chat).unwrap();
    }

    async fn turn(&self, chat: &str, model: &str) {
        let cwd = self
            .core
            .workspace
            .chat(chat)
            .unwrap()
            .unwrap()
            .cwd
            .unwrap_or_else(|| self.dir.path().display().to_string());
        std::fs::create_dir_all(&cwd).unwrap();
        self.core
            .doc_host
            .queue_command(
                chat,
                SessionCommandPayload::Run {
                    request: RunRequest {
                        harness: Some(HarnessId::Pi),
                        model: Some(model.into()),
                        cwd,
                        // The scripted driver's turn with text.
                        ..run_request(&format!("{chat}: scenario:stream"))
                    },
                    message_id: format!("{chat}-m1"),
                    agent_prompt: None,
                },
            )
            .expect("queue the run");
        wait_for_within(
            || complete_assistant_count(&self.core, chat) == 1,
            &format!("{chat}'s turn"),
            Duration::from_secs(20),
        )
        .await;
    }

    /// The chat's Pi run's `--tools` (and whether it has `--no-mcp`) as the
    /// real Pi harness builds them from the run's host context.
    fn pi_launch(&self, chat: &str) -> (Option<Vec<String>>, bool) {
        let host = self
            .pi_hosts
            .lock()
            .unwrap()
            .iter()
            .find(|(id, _)| id == chat)
            .map(|(_, host)| host.clone())
            .unwrap_or_else(|| panic!("{chat} ran on Pi"));
        let pi = PiHarness::new(self.dir.path().join("pi-sessions"))
            .with_executable(PathBuf::from("/bin/sh"));
        let cmd = pi.spawn_command(None, &host, None).unwrap();
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let tools = args.iter().position(|a| a == "--tools").map(|at| {
            args[at + 1]
                .split(',')
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect()
        });
        (tools, args.iter().any(|a| a == "--no-mcp"))
    }

    /// The chats' `start` configs, in the order they ran (one-shot runs
    /// left out).
    fn claude_starts(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.driver_log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|frame| frame["type"] == "start")
            .map(|frame| frame["config"].clone())
            .filter(|config| config["persistSession"] != false)
            .collect()
    }
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|t| t.to_string()).collect()
}

/// Every thread kind of a workspace starts on Claude with exactly the tool
/// set its Pi twin starts with, and connects the owner's MCP servers only
/// when that set reaches MCP; a project routine's session keeps every tool
/// on both. Without the allowlist on Claude (§16.5) every Claude thread
/// started with `tools: null`, every built-in and Cypher tool.
#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_thread_starts_with_the_same_tools_on_claude_as_on_pi() {
    let rig = rig();
    let bot = rig.create_bot().await;
    let routine = BotThread::Routine {
        routine_id: "r1".into(),
    };
    let work = BotThread::Work {
        work_id: "w1".into(),
    };
    let peer = BotThread::Peer {
        connection_id: "cn1".into(),
    };
    let session = BotThread::RoutineSession {
        routine_id: "r2".into(),
    };
    // (kind, marker, the Pi set the engine's table gives it).
    let memory = cypher_proto::MEMORY_TOOLS;
    let read = cypher_proto::BOT_TOOLS;
    let kinds: Vec<(&str, BotChat, Option<Vec<String>>)> = vec![
        (
            // The workspace's own chat; a topic is a new chat row with
            // this marker (docs/design/workspace-segments.md).
            "main",
            BotChat::owner(&bot.id),
            Some(
                [
                    &read[..],
                    &memory[..],
                    // A new workspace works directly and coordinates.
                    &cypher_proto::BOT_DIRECT_TOOLS[..],
                    &[
                        "propose_plan",
                        "delegate_work",
                        "list_work",
                        "get_work",
                        "stop_work",
                    ],
                    &cypher_proto::BOT_SCHEDULE_TOOLS[..],
                    &cypher_proto::BOT_SHORTCUT_TOOLS[..],
                    &cypher_proto::BOT_ACTIVITY_TOOLS[..],
                    &cypher_proto::BOT_NETWORK_TOOLS[..],
                    &["codemode", "tool_search", "web_search", "url_context"],
                    &["ask_user"],
                    &cypher_proto::BOT_DECISION_TOOLS[..],
                ]
                .concat()
                .iter()
                .map(|t| t.to_string())
                .collect(),
            ),
        ),
        (
            "routine",
            BotChat::thread(&bot.id, BotOrigin::Routine, routine),
            Some(
                [
                    &read[..],
                    &memory[..],
                    &["list_routines", "list_activity", "ask_user"],
                ]
                .concat(),
            )
            .map(|list| names(&list)),
        ),
        (
            // A plan's orchestration thread (Coordinate): unattended, no
            // question tool.
            "work",
            BotChat::thread(&bot.id, BotOrigin::Owner, work),
            Some(
                [
                    &read[..],
                    &memory[..],
                    &cypher_proto::BOT_DIRECT_TOOLS[..],
                    &[
                        "list_work",
                        "get_work",
                        "create_worktree",
                        "start_session",
                        "wait_for_session",
                        "answer_session",
                        "steer_session",
                        "stop_session",
                        "update_step",
                        "finish_work",
                        "list_routines",
                        "list_activity",
                    ],
                    &cypher_proto::BOT_NETWORK_TOOLS[..],
                ]
                .concat(),
            )
            .map(|list| names(&list)),
        ),
        (
            // Another person's workspace asking this one: the read tools.
            "peer",
            BotChat::thread(&bot.id, BotOrigin::Peer, peer),
            Some(names(&read)),
        ),
        (
            // A project routine's session: a plain session, every tool.
            "session",
            BotChat::thread(&bot.id, BotOrigin::Routine, session),
            None,
        ),
    ];
    for (kind, marker, _) in &kinds {
        rig.thread(&bot, &format!("{kind}-pi"), marker.clone(), PI_MODEL);
        rig.thread(
            &bot,
            &format!("{kind}-claude"),
            marker.clone(),
            CLAUDE_MODEL,
        );
    }
    for (kind, _, _) in &kinds {
        rig.turn(&format!("{kind}-pi"), PI_MODEL).await;
        // One Claude run at a time: the driver's frames come in run order.
        rig.turn(&format!("{kind}-claude"), CLAUDE_MODEL).await;
    }
    let starts = rig.claude_starts();
    assert_eq!(starts.len(), kinds.len(), "{starts:#?}");
    for ((kind, _, expected), start) in kinds.iter().zip(&starts) {
        let (pi_tools, no_mcp) = rig.pi_launch(&format!("{kind}-pi"));
        assert_eq!(&pi_tools, expected, "{kind}: Pi's --tools");
        let claude: Option<Vec<String>> = serde_json::from_value(start["tools"].clone()).unwrap();
        assert_eq!(
            claude,
            pi_tools.as_deref().map(claude_tool_names),
            "{kind}: the Claude driver's tools are Pi's"
        );
        let servers = start["mcpServers"].as_object().unwrap();
        assert_eq!(
            servers.is_empty(),
            no_mcp,
            "{kind}: MCP on Claude iff Pi connects it ({servers:?})"
        );
        // Each thread's run is the thread's: its bot tools when it is one.
        assert_eq!(
            start["botToolsModule"].is_string(),
            expected.is_some(),
            "{kind}"
        );
    }
    // The workspace's own chat names its web, scripts and question tools by
    // their Claude names; the other threads have no web and no scripts, and
    // only a routine's thread asks its owner.
    let tools =
        |start: &Value| -> Vec<String> { serde_json::from_value(start["tools"].clone()).unwrap() };
    let main = tools(&starts[0]);
    for tool in [
        "WebSearch",
        "WebFetch",
        "mcp__cypher__ask_user",
        "mcp__cypher__codemode",
    ] {
        assert!(main.iter().any(|t| t == tool), "{tool} in {main:?}");
    }
    for (n, asks) in [(1, true), (2, false), (3, false)] {
        let thread = tools(&starts[n]);
        for tool in ["WebSearch", "WebFetch", "mcp__cypher__codemode"] {
            assert!(!thread.contains(&tool.to_string()), "{tool} in {thread:?}");
        }
        assert_eq!(thread.contains(&"mcp__cypher__ask_user".to_string()), asks);
    }
}
