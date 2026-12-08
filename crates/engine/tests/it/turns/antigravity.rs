//! Antigravity routing on the host (docs/design/antigravity.md §Q1): a
//! shipped client's send (desktop 0.4.11 `crates/ui/src/composer/send.rs`
//! at `f0bfcebe`: its picker's default, no `switchRuntime`) never moves an
//! Antigravity chat; a new client's `switchRuntime` does; a chat's first
//! run picked on Antigravity becomes an Antigravity chat.

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cypher_doc::SessionCommandPayload;
use cypher_engine::EngineCore;
use cypher_proto::{HarnessId, RunRequest, SWITCH_RUNTIME_OPTION};

use support::run_request;

type Log = Arc<Mutex<Vec<(HarnessId, RunRequest)>>>;

struct Rig {
    core: EngineCore,
    client: cypher_rpc::RpcClient,
    runs: Log,
    _dir: tempfile::TempDir,
}

/// Three recording harnesses: Pi, Claude and Antigravity.
fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let runs: Log = Arc::default();
    let recorder = |id: HarnessId| {
        let log = runs.clone();
        Arc::new(support::TestHarness::new(
            id,
            "Recorder",
            move |request, _| {
                if !request.prompt.contains("concise 3-5 word title") {
                    log.lock().unwrap().push((id, request.clone()));
                }
                support::reply(id, &request, &format!("sess-{id:?}"), "ok")
            },
        )) as Arc<dyn cypher_harness::Harness>
    };
    let core = support::assemble_with(
        &dir.path().join("data"),
        HarnessId::Pi,
        vec![
            recorder(HarnessId::Pi),
            recorder(HarnessId::ClaudeCode),
            recorder(HarnessId::Antigravity),
        ],
    );
    let client = cypher_rpc::memory_client(core.rpc_service());
    Rig {
        core,
        client,
        runs,
        _dir: dir,
    }
}

impl Rig {
    async fn create_chat(&self, chat: &str, harness: &str, model: &str) {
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
                    "config": { "harness": harness, "model": model, "reasoning": "high", "sandbox": "workspace-write" },
                }),
            )
            .await
            .expect("setChatConfig");
    }

    fn send(&self, chat: &str, message: &str, request: RunRequest) {
        self.core
            .doc_host
            .queue_command(
                chat,
                SessionCommandPayload::Run {
                    request,
                    message_id: message.into(),
                    agent_prompt: None,
                },
            )
            .expect("queue run");
    }

    async fn nth_run(&self, n: usize) -> (HarnessId, RunRequest) {
        support::wait_for_within(
            || self.runs.lock().unwrap().len() > n,
            "the run",
            Duration::from_secs(20),
        )
        .await;
        self.runs.lock().unwrap()[n].clone()
    }

    fn chat(&self, chat: &str) -> cypher_proto::Chat {
        self.core.workspace.chat(chat).unwrap().unwrap()
    }

    async fn ran_once(&self, chat: &str) {
        support::wait_for_within(
            || self.chat(chat).harness_session_id.is_some(),
            "the session id",
            Duration::from_secs(20),
        )
        .await;
    }
}

/// What a desktop 0.4.11 sends for a chat whose config it can't decode.
fn old_client_send(prompt: &str) -> RunRequest {
    serde_json::from_value(serde_json::json!({
        "prompt": prompt,
        "harness": "pi",
        "model": "anthropic/claude-opus-5-5",
        "reasoning": "medium",
        "modelOptions": {},
        "cwd": "/tmp",
        "sandbox": "workspace-write",
        "autoApprove": false,
        "resume": null
    }))
    .unwrap()
}

fn agy_send(prompt: &str) -> RunRequest {
    RunRequest {
        harness: Some(HarnessId::Antigravity),
        model: Some("gemini-4-hydrogen".into()),
        ..run_request(prompt)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_clients_send_runs_an_antigravity_chat_on_antigravity() {
    let rig = rig();
    rig.create_chat("c-agy", "antigravity", "gemini-4-hydrogen")
        .await;
    rig.send("c-agy", "m-1", agy_send("m-1"));
    assert_eq!(rig.nth_run(0).await.0, HarnessId::Antigravity);
    rig.ran_once("c-agy").await;
    rig.send("c-agy", "m-2", old_client_send("m-2"));
    let (harness, request) = rig.nth_run(1).await;
    assert_eq!(harness, HarnessId::Antigravity);
    // The chat's own model and effort, not the old picker's default.
    assert_eq!(request.model.as_deref(), Some("gemini-4-hydrogen"));
    assert_eq!(request.reasoning, Some(cypher_proto::ReasoningLevel::High));
    // It resumes the chat's agy session.
    assert_eq!(request.resume.as_deref(), Some("sess-Antigravity"));
    let chat = rig.chat("c-agy");
    assert_eq!(chat.config.unwrap().harness, HarnessId::Antigravity);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_clients_switch_moves_an_antigravity_chat_to_pi() {
    let rig = rig();
    rig.create_chat("c-move", "antigravity", "gemini-4-hydrogen")
        .await;
    rig.send("c-move", "m-1", agy_send("m-1"));
    assert_eq!(rig.nth_run(0).await.0, HarnessId::Antigravity);
    rig.ran_once("c-move").await;
    let mut switch = old_client_send("m-2");
    switch.model = Some("openai/gpt-6".into());
    switch
        .model_options
        .insert(SWITCH_RUNTIME_OPTION.into(), true.into());
    rig.send("c-move", "m-2", switch);
    let (harness, request) = rig.nth_run(1).await;
    assert_eq!(harness, HarnessId::Pi);
    assert_eq!(request.model.as_deref(), Some("openai/gpt-6"));
    // The flag never reaches a harness or the chat's options.
    assert!(!request.model_options.contains_key(SWITCH_RUNTIME_OPTION));
    let config = rig.chat("c-move").config.unwrap();
    assert_eq!(config.harness, HarnessId::Pi);
    assert!(!config.model_options.contains_key(SWITCH_RUNTIME_OPTION));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_run_picked_on_antigravity_makes_an_antigravity_chat() {
    let rig = rig();
    rig.create_chat("c-new", "pi", "openai/gpt-6").await;
    rig.send(
        "c-new",
        "m-1",
        RunRequest {
            model: Some("antigravity/gemini-4-hydrogen".into()),
            ..agy_send("m-1")
        },
    );
    let (harness, _) = rig.nth_run(0).await;
    assert_eq!(harness, HarnessId::Antigravity);
    let chat = rig.chat("c-new");
    let config = chat.config.unwrap();
    assert_eq!(config.harness, HarnessId::Antigravity);
    assert_eq!(config.model.as_deref(), Some("gemini-4-hydrogen"));
    assert_eq!(chat.runtime.as_deref(), Some("antigravity"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pi_chat_with_history_hands_off_to_antigravity() {
    let rig = rig();
    rig.create_chat("c-hand", "pi", "openai/gpt-6").await;
    rig.send(
        "c-hand",
        "m-1",
        RunRequest {
            harness: Some(HarnessId::Pi),
            model: Some("openai/gpt-6".into()),
            ..run_request("m-1")
        },
    );
    assert_eq!(rig.nth_run(0).await.0, HarnessId::Pi);
    rig.ran_once("c-hand").await;
    rig.send("c-hand", "m-2", agy_send("m-2"));
    let (harness, request) = rig.nth_run(1).await;
    assert_eq!(harness, HarnessId::Antigravity);
    assert_eq!(request.model.as_deref(), Some("gemini-4-hydrogen"));
    // A fresh agy session, not Pi's.
    assert_eq!(request.resume, None);
    assert_eq!(
        rig.chat("c-hand").config.unwrap().harness,
        HarnessId::Antigravity
    );
}

/// §Q8: a peer's question into a workspace whose agent runs on Antigravity
/// runs on Pi, on the owner's default Pi model; agy never sees it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_question_to_an_antigravity_workspace_runs_on_pi() {
    let rig = rig();
    rig.create_chat("c-peer", "antigravity", "gemini-4-hydrogen")
        .await;
    let mut row = rig.chat("c-peer");
    row.bot = Some(cypher_proto::BotChat::new(
        "bot-1",
        cypher_proto::BotOrigin::Peer,
    ));
    rig.core.workspace.import_chat_row(&row).unwrap();
    rig.send("c-peer", "m-1", agy_send("m-1"));
    let (harness, request) = rig.nth_run(0).await;
    assert_eq!(harness, HarnessId::Pi);
    assert_eq!(request.model, None);
    assert!(
        rig.runs
            .lock()
            .unwrap()
            .iter()
            .all(|(id, _)| *id != HarnessId::Antigravity)
    );
    // The workspace's own config is untouched.
    assert_eq!(
        rig.chat("c-peer").config.unwrap().harness,
        HarnessId::Antigravity
    );
}
