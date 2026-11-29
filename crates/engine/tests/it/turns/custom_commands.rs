//! Custom commands end to end (docs/design/commands.md §5): saved on one
//! device, synced through the registry to the device that hosts the chats,
//! listed in that host's command table under "Your commands", and run on a
//! Pi chat and a native Claude chat (recording harnesses) with arguments —
//! the user entry keeps `/name args`, the runtime gets the expanded
//! template. A project command only in its project's chats; a steer while a
//! turn runs is expanded too; names the table has are refused.

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cypher_doc::{MessageRole, SessionCommandPayload};
use cypher_engine::{EngineCore, HarnessRegistry};
use cypher_proto::{AgentEvent, HarnessId, RunRequest, SlashCommand};
use cypher_rpc::methods;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use support::run_request;

type Prompts = Arc<Mutex<Vec<(HarnessId, String)>>>;
type Held = Arc<Mutex<Vec<mpsc::UnboundedSender<AgentEvent>>>>;

/// Recording Pi and Claude harnesses: every prompt kept; a prompt starting
/// "hold" runs until the test ends it.
fn registry(prompts: &Prompts, held: &Held) -> Arc<HarnessRegistry> {
    let record = |id: HarnessId| {
        let prompts = prompts.clone();
        let held = held.clone();
        move |request: RunRequest, mut controls: cypher_harness::RunControls| {
            if controls.host.one_shot || request.prompt.contains("concise 3-5 word title") {
                return support::reply(id, &request, "title", "Title");
            }
            prompts.lock().unwrap().push((id, request.prompt.clone()));
            let session = format!("s-{}", controls.host.chat_id.clone().unwrap_or_default());
            if request.prompt.starts_with("hold") {
                let (tx, rx) = mpsc::unbounded_channel();
                tx.send(support::session_started(
                    id,
                    "m",
                    &request.cwd,
                    &session,
                    "a-1",
                ))
                .unwrap();
                tx.send(support::text("working")).unwrap();
                held.lock().unwrap().push(tx);
                // Steers into the held turn are recorded as `steer: <prompt>`.
                let prompts = prompts.clone();
                tokio::spawn(async move {
                    while let Some(steer) = controls.steering.recv().await {
                        prompts
                            .lock()
                            .unwrap()
                            .push((id, format!("steer: {}", steer.prompt)));
                    }
                });
                return Ok(support::channel_stream(rx));
            }
            support::reply(id, &request, &session, "ok")
        }
    };
    let pi_listed = vec![SlashCommand {
        name: "perm".into(),
        description: "Pi's own".into(),
        ..SlashCommand::default()
    }];
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(
        support::TestHarness::new(HarnessId::Pi, "Pi", record(HarnessId::Pi))
            .steering()
            .commands(pi_listed),
    ));
    registry.register(Arc::new(
        support::TestHarness::new(
            HarnessId::ClaudeCode,
            "Claude",
            record(HarnessId::ClaudeCode),
        )
        .steering(),
    ));
    Arc::new(registry)
}

struct Device {
    core: EngineCore,
    client: cypher_rpc::RpcClient,
}

fn device(dir: &std::path::Path, id: &str, registry: Arc<HarnessRegistry>) -> Device {
    let core = support::assemble_device(dir, id, registry);
    let client = cypher_rpc::memory_client(core.rpc_service());
    Device { core, client }
}

impl Device {
    async fn call(&self, method: &str, params: Value) -> Result<Value, cypher_rpc::RpcError> {
        self.client.call(method, params).await
    }

    async fn create_chat(&self, chat: &str, space: Option<&str>, harness: &str, model: &str) {
        let mut op = json!({ "op": "createChat", "chatId": chat, "deviceId": self.core.device_id });
        if let Some(space) = space {
            op["spaceId"] = space.into();
        }
        self.call(methods::MUTATE, op).await.expect("createChat");
        self.core.workspace.rename_chat(chat, "Titled").unwrap();
        self.call(
            methods::MUTATE,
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

    fn send(&self, chat: &str, message: &str, id: &str) {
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
                    message_id: id.into(),
                    agent_prompt: None,
                },
            )
            .expect("queue run");
    }

    fn user_text(&self, chat: &str, id: &str) -> Option<String> {
        support::entries(&self.core, chat)
            .into_iter()
            .find(|e| e.id == id && e.role == MessageRole::User)
            .map(|e| {
                e.parts
                    .iter()
                    .filter_map(|part| match part {
                        cypher_doc::MessagePart::Text { text, .. } => Some(text.clone()),
                        _ => None,
                    })
                    .collect()
            })
    }
}

async fn wait_prompts(prompts: &Prompts, count: usize) -> Vec<(HarnessId, String)> {
    support::wait_for_within(
        || prompts.lock().unwrap().len() >= count,
        "the prompts",
        Duration::from_secs(20),
    )
    .await;
    prompts.lock().unwrap().clone()
}

fn custom_rows(reply: &Value) -> Vec<Value> {
    reply
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "custom")
        .cloned()
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_custom_command_syncs_lists_and_runs_on_pi_and_claude() {
    let prompts: Prompts = Arc::default();
    let held: Held = Arc::default();
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    // A edits (the owner's laptop), B hosts the chats.
    let a = device(
        dir_a.path(),
        "dev-a",
        registry(&Arc::default(), &Arc::default()),
    );
    let b = device(dir_b.path(), "dev-b", registry(&prompts, &held));
    let server = cypher_sync::registry::mock_server::MockRegistryServer::start().await;
    a.core.workspace.connect_registry_url(&server.url());
    b.core.workspace.connect_registry_url(&server.url());

    let project = tempfile::tempdir().unwrap();
    b.call(
        methods::MUTATE,
        json!({ "op": "createSpace", "spaceId": "space-1", "deviceId": "dev-b", "path": project.path() }),
    )
    .await
    .expect("create space");
    support::wait_for(
        || a.core.workspace.space("space-1").ok().flatten().is_some(),
        "the space on A",
    )
    .await;

    // Saved on A.
    let review = a
        .call(
            methods::SAVE_CUSTOM_COMMAND,
            json!({ "command": {
                "name": "review", "description": "Review a file", "argumentHint": "file [focus]",
                "body": "Review $1 for ${2:-bugs}.", "scope": "you",
            }}),
        )
        .await
        .expect("save review");
    assert_eq!(review["id"], "you:review");
    a.call(
        methods::SAVE_CUSTOM_COMMAND,
        json!({ "command": {
            "name": "ship", "description": "Ship it", "body": "Ship $@ from this project.",
            "scope": { "project": "space-1" },
        }}),
    )
    .await
    .expect("save ship");
    // A name the table has, and a bad one, are refused.
    let refused = a
        .call(
            methods::SAVE_CUSTOM_COMMAND,
            json!({ "command": { "name": "goal", "body": "x", "scope": "you" } }),
        )
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("/goal is a Cypher command"),
        "{refused}"
    );
    let refused = a
        .call(
            methods::SAVE_CUSTOM_COMMAND,
            json!({ "command": { "name": "Bad Name", "body": "x", "scope": "you" } }),
        )
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("can't be a command name"),
        "{refused}"
    );

    // Synced to B.
    support::wait_for_within(
        || {
            b.core
                .workspace
                .records::<cypher_proto::CustomCommand>(cypher_proto::KIND_CUSTOM_COMMANDS)
                .len()
                == 2
        },
        "both commands on B",
        Duration::from_secs(20),
    )
    .await;
    let listed = b
        .call(methods::LIST_CUSTOM_COMMANDS, json!({}))
        .await
        .unwrap();
    assert_eq!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].clone())
            .collect::<Vec<_>>(),
        [json!("you:review"), json!("project:space-1:ship")]
    );

    // B's table lists them under "Your commands", both runtimes.
    for harness in ["pi", "claude-code"] {
        let table = b
            .call(
                methods::LIST_COMMANDS,
                json!({ "harness": harness, "table": 1 }),
            )
            .await
            .unwrap();
        assert_eq!(
            custom_rows(&table),
            [
                json!({ "name": "review", "description": "Review a file", "inputHint": "file [focus]",
                        "kind": "custom", "group": "yours", "icon": "command", "shownByDefault": true,
                        "run": "engine" }),
                json!({ "name": "ship", "description": "Ship it", "kind": "custom", "group": "yours",
                        "icon": "command", "shownByDefault": true, "run": "engine", "spaceId": "space-1" }),
            ],
            "{harness}"
        );
    }
    // A chat outside the project is offered only the owner's command.
    b.create_chat("loose", None, "pi", "openai/gpt-5").await;
    let table = b
        .call(
            methods::LIST_COMMANDS,
            json!({ "harness": "pi", "table": 1, "chatId": "loose" }),
        )
        .await
        .unwrap();
    assert_eq!(
        custom_rows(&table)
            .iter()
            .map(|r| r["name"].clone())
            .collect::<Vec<_>>(),
        [json!("review")]
    );

    // Run on Pi and on Claude, with arguments.
    b.create_chat("pi", Some("space-1"), "pi", "openai/gpt-5")
        .await;
    b.create_chat("cc", Some("space-1"), "claude-code", "claude-opus-5-5")
        .await;
    b.send("pi", "/review src/a.ts \"style issues\"", "pi-1");
    b.send("cc", "/review src/b.ts", "cc-1");
    b.send("cc", "/ship v2 today", "cc-2");
    // Outside the project `/ship` is no command of this chat: Pi gets the text.
    b.send("loose", "/ship v2", "loose-1");
    let got = wait_prompts(&prompts, 4).await;
    let mut got_sorted = got.clone();
    got_sorted.sort_by_key(|(id, text)| (format!("{id:?}"), text.clone()));
    let mut want = vec![
        (
            HarnessId::Pi,
            "Review src/a.ts for style issues.".to_owned(),
        ),
        (
            HarnessId::ClaudeCode,
            "Review src/b.ts for bugs.".to_owned(),
        ),
        (
            HarnessId::ClaudeCode,
            "Ship v2 today from this project.".to_owned(),
        ),
        (HarnessId::Pi, "/ship v2".to_owned()),
    ];
    want.sort_by_key(|(id, text)| (format!("{id:?}"), text.clone()));
    assert_eq!(got_sorted, want);
    // The transcript shows what the owner typed.
    for (chat, id, text) in [
        ("pi", "pi-1", "/review src/a.ts \"style issues\""),
        ("cc", "cc-1", "/review src/b.ts"),
        ("cc", "cc-2", "/ship v2 today"),
    ] {
        support::wait_for(|| b.user_text(chat, id).is_some(), "the user entry").await;
        assert_eq!(b.user_text(chat, id).as_deref(), Some(text));
    }

    // Edited on B (a rename moves the row); the old name is gone on A too.
    b.call(
        methods::SAVE_CUSTOM_COMMAND,
        json!({ "previousId": "you:review", "command": {
            "name": "check", "description": "Check a file", "body": "Check $1.", "scope": "you",
        }}),
    )
    .await
    .expect("rename");
    support::wait_for_within(
        || {
            let ids: Vec<String> = a
                .core
                .workspace
                .records::<cypher_proto::CustomCommand>(cypher_proto::KIND_CUSTOM_COMMANDS)
                .into_iter()
                .map(|c| c.id)
                .collect();
            ids.contains(&"you:check".to_owned()) && !ids.contains(&"you:review".to_owned())
        },
        "the rename on A",
        Duration::from_secs(20),
    )
    .await;
    let deleted = a
        .call(methods::DELETE_CUSTOM_COMMAND, json!({ "id": "you:check" }))
        .await
        .unwrap();
    assert_eq!(deleted, json!({ "deleted": true }));
    drop(server);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_custom_command_sent_during_a_turn_steers_in_expanded() {
    let prompts: Prompts = Arc::default();
    let held: Held = Arc::default();
    let dir = tempfile::tempdir().unwrap();
    let b = device(dir.path(), "dev-b", registry(&prompts, &held));
    b.call(
        methods::SAVE_CUSTOM_COMMAND,
        json!({ "command": { "name": "nudge", "body": "Also look at $1.", "scope": "you" } }),
    )
    .await
    .unwrap();
    b.create_chat("busy", None, "claude-code", "claude-opus-5-5")
        .await;
    b.send("busy", "hold on", "busy-1");
    support::wait_for_within(
        || support::status(&b.core, "busy") == Some(cypher_proto::SessionStatus::Working),
        "the turn to run",
        Duration::from_secs(20),
    )
    .await;
    let steered = b
        .core
        .sessions
        .steer("busy", "/nudge README.md", Some("busy-2".into()))
        .await
        .unwrap();
    assert!(
        matches!(steered, cypher_engine::SteerOutcome::Accepted),
        "{steered:?}"
    );
    // The running harness received the expansion as its steer; the entry shows the command.
    support::wait_for(
        || b.user_text("busy", "busy-2").is_some(),
        "the steer entry",
    )
    .await;
    assert_eq!(
        b.user_text("busy", "busy-2").as_deref(),
        Some("/nudge README.md")
    );
    let got = wait_prompts(&prompts, 2).await;
    assert_eq!(
        got,
        [
            (HarnessId::ClaudeCode, "hold on".to_owned()),
            (
                HarnessId::ClaudeCode,
                "steer: Also look at README.md.".to_owned()
            ),
        ]
    );
    let tx = held.lock().unwrap()[0].clone();
    tx.send(support::done("s-busy")).unwrap();
}
