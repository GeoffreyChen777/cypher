//! The command table (docs/design/commands.md §2): the engine's table and
//! its `ListCommands` replies against `protocol/vectors/commands-v1.json`,
//! and the routing of every class on both runtimes (a Pi chat and a native
//! Claude chat, recording harnesses): a class 1 engine command and a class 3
//! row never reach the harness, a class 1 shared and a class 2 command do,
//! and a command sent while a turn runs is answered beside it.

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cypher_doc::{MessageRole, SessionCommandPayload};
use cypher_engine::EngineCore;
use cypher_engine::commands::{Run, Runtime, TABLE};
use cypher_proto::{AgentEvent, HarnessId, RunRequest, SandboxLevel, SlashCommand};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use support::run_request;

fn vector() -> Value {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../protocol/vectors/commands-v1.json"
    )))
    .unwrap()
}

fn availability(run: Run, runtime: Runtime, class: u8) -> Value {
    match run {
        Run::Unavailable(reason) => json!({ "class": 3, "unavailable": reason }),
        // Left out of the `/` menu (A18).
        Run::Absent(reason) => json!({ "class": 3, "unavailable": reason, "menu": false }),
        run => json!({ "class": class, "run": run.label(runtime) }),
    }
}

/// The engine's static table is the vector's `table`.
#[test]
fn table_matches_the_vector() {
    let ours: Vec<Value> = TABLE
        .iter()
        .map(|def| {
            let wire = serde_json::to_value(def.wire(Runtime::Pi)).unwrap();
            let mut row = json!({
                "name": def.name,
                "description": def.description,
                "group": def.group,
                "icon": def.icon,
                "shownByDefault": def.shown_by_default,
                "kind": wire["kind"],
                "runtimes": {
                    "pi": availability(def.pi, Runtime::Pi, def.class_on(Runtime::Pi)),
                    "claude": availability(def.claude, Runtime::Claude, def.class_on(Runtime::Claude)),
                    "agy": availability(def.agy, Runtime::Agy, def.class_on(Runtime::Agy)),
                },
            });
            let object = row.as_object_mut().unwrap();
            if let Some(hint) = def.hint {
                object.insert("hint".into(), hint.into());
            }
            if !def.choices.is_empty() {
                object.insert("choices".into(), wire["choices"].clone());
            }
            if let Some(badge) = def.badge {
                object.insert("badge".into(), badge.into());
            }
            if let Some(note) = def.client_note {
                object.insert("clientNote".into(), note.into());
            }
            row
        })
        .collect();
    let theirs = vector()["table"].as_array().unwrap().clone();
    assert_eq!(ours.len(), theirs.len());
    for (ours, theirs) in ours.iter().zip(&theirs) {
        assert_eq!(ours, theirs, "{}", theirs["name"]);
    }
}

type Prompts = Arc<Mutex<Vec<(HarnessId, String)>>>;
type Held = Arc<Mutex<Vec<mpsc::UnboundedSender<AgentEvent>>>>;

struct Rig {
    core: EngineCore,
    client: cypher_rpc::RpcClient,
    prompts: Prompts,
    held: Held,
    _dir: tempfile::TempDir,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let prompts: Prompts = Arc::default();
    let held: Held = Arc::default();
    let record = |id: HarnessId| {
        let prompts = prompts.clone();
        let held = held.clone();
        move |request: RunRequest, controls: cypher_harness::RunControls| {
            if controls.host.one_shot || request.prompt.contains("concise 3-5 word title") {
                return support::reply(id, &request, "title", "Title");
            }
            prompts.lock().unwrap().push((id, request.prompt.clone()));
            let session = format!("s-{}", controls.host.chat_id.clone().unwrap_or_default());
            if request.prompt.starts_with("hold") {
                // A turn that runs until the test ends it.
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
                return Ok(support::channel_stream(rx));
            }
            support::reply(id, &request, &session, "ok")
        }
    };
    let pi_listed: Vec<SlashCommand> =
        serde_json::from_value(vector()["piListed"].clone()).unwrap();
    let native: Vec<SlashCommand> = cypher_harness::claude::NATIVE_COMMANDS
        .iter()
        .map(|(name, description, hint)| SlashCommand {
            name: (*name).into(),
            description: (*description).into(),
            input_hint: hint.map(str::to_owned),
            ..SlashCommand::default()
        })
        .collect();
    let pi = support::TestHarness::new(HarnessId::Pi, "Pi", record(HarnessId::Pi))
        .steering()
        .commands(pi_listed);
    let claude = support::TestHarness::new(
        HarnessId::ClaudeCode,
        "Claude",
        record(HarnessId::ClaudeCode),
    )
    .steering()
    .commands(native);
    // Antigravity lists agy's own `/compact` (docs/design/antigravity.md §Q6).
    let agy_native: Vec<SlashCommand> = cypher_harness::agy::NATIVE_COMMANDS
        .iter()
        .map(|(name, description, hint)| SlashCommand {
            name: (*name).into(),
            description: (*description).into(),
            input_hint: hint.map(str::to_owned),
            ..SlashCommand::default()
        })
        .collect();
    let agy = support::TestHarness::new(
        HarnessId::Antigravity,
        "Antigravity",
        record(HarnessId::Antigravity),
    )
    .steering()
    .commands(agy_native);
    let core = support::assemble_with(
        &dir.path().join("data"),
        HarnessId::Pi,
        vec![
            Arc::new(pi) as Arc<dyn cypher_harness::Harness>,
            Arc::new(claude),
            Arc::new(agy),
        ],
    );
    let client = cypher_rpc::memory_client(core.rpc_service());
    Rig {
        core,
        client,
        prompts,
        held,
        _dir: dir,
    }
}

impl Rig {
    async fn create_chat(&self, chat: &str, harness: &str, model: &str) {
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

    fn harness_of(&self, chat: &str) -> (HarnessId, String) {
        let config = self
            .core
            .workspace
            .chat(chat)
            .unwrap()
            .unwrap()
            .config
            .unwrap();
        (config.harness, config.model.unwrap_or_default())
    }

    fn send(&self, chat: &str, message: &str, id: &str) {
        let (harness, model) = self.harness_of(chat);
        self.core
            .doc_host
            .queue_command(
                chat,
                SessionCommandPayload::Run {
                    request: RunRequest {
                        harness: Some(harness),
                        model: Some(model),
                        ..run_request(message)
                    },
                    message_id: id.into(),
                    agent_prompt: None,
                },
            )
            .expect("queue run");
    }

    fn steer(&self, chat: &str, message: &str, id: &str) {
        self.core
            .doc_host
            .queue_command(
                chat,
                SessionCommandPayload::Steer {
                    prompt: message.into(),
                    message_id: Some(id.into()),
                    agent_prompt: None,
                },
            )
            .expect("queue steer");
    }

    fn prompts(&self) -> Vec<(HarnessId, String)> {
        self.prompts.lock().unwrap().clone()
    }

    /// The assistant text answering the user entry `id`.
    async fn reply_to(&self, chat: &str, id: &str) -> String {
        let core = &self.core;
        let found = || {
            let entries = support::entries(core, chat);
            let at = entries.iter().position(|e| e.id == id)?;
            entries[at + 1..]
                .iter()
                .find(|e| e.role == MessageRole::Assistant && e.status.is_some())
                .map(|e| {
                    e.parts
                        .iter()
                        .filter_map(|part| match part {
                            cypher_doc::MessagePart::Text { text, .. } => Some(text.clone()),
                            _ => None,
                        })
                        .collect::<String>()
                })
        };
        support::wait_for_within(|| found().is_some(), "the reply", Duration::from_secs(20)).await;
        found().unwrap()
    }

    fn sandbox(&self, chat: &str) -> SandboxLevel {
        self.core
            .workspace
            .chat(chat)
            .unwrap()
            .unwrap()
            .config
            .unwrap()
            .sandbox
    }
}

/// `ListCommands` without `table` is the harness's own list, unchanged (what
/// every shipped client reads); with `table: 1` it is the vector's reply,
/// and every row decodes in the shipped three-field shape.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listings_match_the_vector() {
    let rig = rig();
    for case in vector()["listings"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        // The owner's custom commands (§5) for this listing (the vector's
        // last cases), saved as the editor saves them.
        for space in case["spaces"].as_array().into_iter().flatten() {
            let path = rig._dir.path().join(space.as_str().unwrap());
            std::fs::create_dir_all(&path).unwrap();
            rig.client
                .call(
                    cypher_rpc::methods::MUTATE,
                    json!({ "op": "createSpace", "spaceId": space, "deviceId": rig.core.device_id, "path": path }),
                )
                .await
                .expect("createSpace");
        }
        for command in case["customs"].as_array().into_iter().flatten() {
            rig.client
                .call(
                    cypher_rpc::methods::SAVE_CUSTOM_COMMAND,
                    json!({ "command": command }),
                )
                .await
                .unwrap_or_else(|e| panic!("{name}: save {command}: {e}"));
        }
        let reply = rig
            .client
            .call(cypher_rpc::methods::LIST_COMMANDS, case["params"].clone())
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        if let Some(names) = case.get("expectNames") {
            let got: Vec<&str> = reply
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["name"].as_str().unwrap())
                .collect();
            let want: Vec<&str> = names
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_str().unwrap())
                .collect();
            assert_eq!(got, want, "{name}");
            for row in reply.as_array().unwrap() {
                assert!(
                    row.get("kind").is_none(),
                    "{name}: a legacy row is as before"
                );
            }
        } else {
            assert_eq!(reply, case["reply"], "{name}");
        }
    }
}

/// `chatId` names the chat whose refusals grey rows (a workspace thread's,
/// `bots::refuse_widening_command`); an ordinary chat's table is the plain one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ordinary_chats_table_is_the_plain_one() {
    let rig = rig();
    rig.create_chat("plain", "pi", "openai/gpt-5").await;
    let reply = rig
        .client
        .call(
            cypher_rpc::methods::LIST_COMMANDS,
            json!({ "harness": "pi", "table": 1, "chatId": "plain" }),
        )
        .await
        .unwrap();
    assert_eq!(
        reply,
        vector()["listings"][2]["reply"],
        "an ordinary chat: the plain table"
    );
}

/// §2.6 on both runtimes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn routes_each_class() {
    let rig = rig();
    rig.create_chat("pi", "pi", "openai/gpt-5").await;
    rig.create_chat("cc", "claude-code", "claude-opus-5-5")
        .await;

    // Class 1, engine-run: answered, applied, never sent.
    for chat in ["pi", "cc"] {
        rig.send(chat, "/permissions full", &format!("{chat}-perm"));
        assert_eq!(
            rig.reply_to(chat, &format!("{chat}-perm")).await,
            "Permissions set to Full access."
        );
        assert_eq!(rig.sandbox(chat), SandboxLevel::DangerFullAccess);
        rig.send(chat, "/permissions", &format!("{chat}-ask"));
        assert_eq!(
            rig.reply_to(chat, &format!("{chat}-ask")).await,
            "Permissions: Full access."
        );
        rig.send(chat, "/permissions everything", &format!("{chat}-bad"));
        assert_eq!(
            rig.reply_to(chat, &format!("{chat}-bad")).await,
            "\"everything\" isn't a permission level. Choose ask, project or full."
        );
    }
    // Class 3 on Claude: the reason, nothing sent.
    rig.send("cc", "/export-html out.html", "cc-export");
    assert_eq!(
        rig.reply_to("cc", "cc-export").await,
        "/export-html: Export runs in Pi chats only"
    );
    rig.send("cc", "/memory", "cc-memory");
    assert_eq!(
        rig.reply_to("cc", "cc-memory").await,
        "/memory: Opens on the desktop"
    );
    assert!(rig.prompts().is_empty(), "{:?}", rig.prompts());

    // Class 2 and class 1 shared reach the runtime unchanged; so does a
    // private command and a path.
    rig.send("cc", "/compact keep the API notes", "cc-compact");
    rig.reply_to("cc", "cc-compact").await;
    rig.send("cc", "/fast on", "cc-fast");
    rig.reply_to("cc", "cc-fast").await;
    // `/explain` and `/scripts` run on the Claude driver (commands.md §1.2).
    rig.send("cc", "/explain on", "cc-explain");
    rig.reply_to("cc", "cc-explain").await;
    rig.send("cc", "/scripts off", "cc-scripts");
    rig.reply_to("cc", "cc-scripts").await;
    rig.send("pi", "/explain on", "pi-explain");
    rig.reply_to("pi", "pi-explain").await;
    rig.send("pi", "/perm", "pi-private");
    rig.reply_to("pi", "pi-private").await;
    rig.send("pi", "/tmp/x.png what is this", "pi-path");
    rig.reply_to("pi", "pi-path").await;
    assert_eq!(
        rig.prompts(),
        vec![
            (
                HarnessId::ClaudeCode,
                "/compact keep the API notes".to_owned()
            ),
            (HarnessId::ClaudeCode, "/fast on".to_owned()),
            (HarnessId::ClaudeCode, "/explain on".to_owned()),
            (HarnessId::ClaudeCode, "/scripts off".to_owned()),
            (HarnessId::Pi, "/explain on".to_owned()),
            (HarnessId::Pi, "/perm".to_owned()),
            (HarnessId::Pi, "/tmp/x.png what is this".to_owned()),
        ]
    );
}

/// A command sent while a turn runs is answered as a notice beside it, and
/// the running turn never gets it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_command_during_a_turn_is_answered_beside_it() {
    let rig = rig();
    rig.create_chat("busy", "claude-code", "claude-opus-5-5")
        .await;
    rig.send("busy", "hold on", "busy-1");
    support::wait_for_within(
        || support::status(&rig.core, "busy") == Some(cypher_proto::SessionStatus::Working),
        "the turn to run",
        Duration::from_secs(20),
    )
    .await;
    rig.steer("busy", "/permissions ask", "busy-perm");
    support::wait_for_within(
        || {
            rig.core
                .sessions
                .session_status("busy")
                .and_then(|session| session.notice)
                .is_some_and(|notice| notice.text == "Permissions set to Ask before edits.")
        },
        "the notice",
        Duration::from_secs(20),
    )
    .await;
    support::wait_eq(
        "the new level stored",
        || rig.sandbox("busy"),
        SandboxLevel::ReadOnly,
    )
    .await;
    let entries = support::entries(&rig.core, "busy");
    assert!(
        entries
            .iter()
            .any(|e| e.id == "busy-perm" && e.role == MessageRole::User),
        "the command shows as typed"
    );
    assert_eq!(
        rig.prompts(),
        vec![(HarnessId::ClaudeCode, "hold on".to_owned())]
    );
    let tx = rig.held.lock().unwrap()[0].clone();
    tx.send(support::done("s-busy")).unwrap();
}

/// Words the engine's own agents wrote (a plan's prompt here) never run an
/// engine command: the level stays, the command is rejected with why.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_persons_message_runs_an_engine_command() {
    let rig = rig();
    rig.create_chat("planned", "pi", "openai/gpt-5").await;
    let (harness, model) = rig.harness_of("planned");
    rig.core
        .doc_host
        .queue_agent_command(
            "planned",
            SessionCommandPayload::Run {
                request: RunRequest {
                    harness: Some(harness),
                    model: Some(model),
                    ..run_request("/permissions full")
                },
                message_id: "plan-perm".into(),
                agent_prompt: None,
            },
            cypher_doc::command_author::PLAN,
        )
        .expect("queue agent command");
    support::wait_for_within(
        || {
            support::command_statuses(&rig.core, "planned")
                .iter()
                .any(|(_, status, _)| *status == cypher_doc::SessionCommandStatus::Rejected)
        },
        "the rejection",
        Duration::from_secs(20),
    )
    .await;
    let statuses = support::command_statuses(&rig.core, "planned");
    assert_eq!(
        statuses[0].2.as_deref(),
        Some("/permissions runs only when a person sends it")
    );
    assert_eq!(rig.sandbox("planned"), SandboxLevel::WorkspaceWrite);
    assert!(rig.prompts().is_empty());
}
