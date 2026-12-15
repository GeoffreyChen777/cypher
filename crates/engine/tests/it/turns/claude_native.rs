//! The native-Claude routing (docs/design/runtimes.md §13, D1, §15.14): a new
//! chat whose pick is a Claude-subscription model (`claude-bridge/<model>`)
//! runs on `claude-code` with the CC model id and gets the native marker;
//! since phase 4b there is no switch (and no Pi bridge) to say otherwise; a
//! legacy (unmarked) `claude-code` chat is not dispatched as is (it hands
//! off, §8).

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cypher_doc::SessionCommandPayload;
use cypher_engine::EngineCore;
use cypher_proto::{HarnessId, ReasoningLevel, RunRequest};

use support::run_request;

type Log = Arc<Mutex<Vec<(HarnessId, RunRequest)>>>;

struct Rig {
    core: EngineCore,
    client: cypher_rpc::RpcClient,
    runs: Log,
    _dir: tempfile::TempDir,
}

/// Two recording harnesses: Pi and the `claude-code` slot.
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
        vec![recorder(HarnessId::Pi), recorder(HarnessId::ClaudeCode)],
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
                    "config": { "harness": harness, "model": model, "reasoning": null, "sandbox": "workspace-write" },
                }),
            )
            .await
            .expect("setChatConfig");
    }

    fn send(&self, chat: &str, message: &str, harness: HarnessId, model: &str) {
        self.send_at(chat, message, harness, model, None);
    }

    /// A send at the reasoning level the composer's effort chip shows.
    fn send_at(
        &self,
        chat: &str,
        message: &str,
        harness: HarnessId,
        model: &str,
        reasoning: Option<ReasoningLevel>,
    ) {
        self.core
            .doc_host
            .queue_command(
                chat,
                SessionCommandPayload::Run {
                    request: RunRequest {
                        harness: Some(harness),
                        model: Some(model.into()),
                        reasoning,
                        ..run_request(message)
                    },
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
}

/// Phase 4b removed Settings → Agents → "Run Claude models natively":
/// its RPCs are gone (a 4a desktop that asks a 4b host gets an error and
/// hides the row).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_native_switch_is_gone() {
    let rig = rig();
    for method in ["GetClaudeNative", "SetClaudeNative"] {
        assert!(
            rig.client
                .call(method, serde_json::json!({ "enabled": false }))
                .await
                .is_err(),
            "{method}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_claude_chat_runs_natively_and_is_marked() {
    let rig = rig();
    // A Pi model's chat is untouched.
    rig.create_chat("c-pi", "pi", "openai/gpt-5").await;
    rig.send("c-pi", "m-pi-1", HarnessId::Pi, "openai/gpt-5");
    let (harness, request) = rig.nth_run(0).await;
    assert_eq!(harness, HarnessId::Pi);
    assert_eq!(request.model.as_deref(), Some("openai/gpt-5"));
    assert_eq!(rig.chat("c-pi").runtime, None);

    rig.create_chat("c-on", "pi", "claude-bridge/claude-opus-5-5")
        .await;
    rig.send(
        "c-on",
        "m-on-1",
        HarnessId::Pi,
        "claude-bridge/claude-opus-5-5",
    );
    let (harness, request) = rig.nth_run(1).await;
    assert_eq!(harness, HarnessId::ClaudeCode);
    assert_eq!(request.model.as_deref(), Some("claude-opus-5-5"));
    let chat = rig.chat("c-on");
    assert!(chat.is_claude_native());
    let config = chat.config.unwrap();
    assert_eq!(config.harness, HarnessId::ClaudeCode);
    assert_eq!(config.model.as_deref(), Some("claude-opus-5-5"));

    // The next send, as a client that kept the old pick sends it, stays
    // native; so does one with the row's own values.
    support::wait_for_within(
        || rig.chat("c-on").harness_session_id.is_some(),
        "the session id",
        Duration::from_secs(20),
    )
    .await;
    rig.send(
        "c-on",
        "m-on-2",
        HarnessId::Pi,
        "claude-bridge/claude-opus-5-5",
    );
    let (harness, request) = rig.nth_run(2).await;
    assert_eq!(harness, HarnessId::ClaudeCode);
    assert_eq!(request.model.as_deref(), Some("claude-opus-5-5"));
}

/// Phase 3 (§8): a chat that ran on Pi's bridge (a host before phase 4a; the
/// turn here bypasses routing as that host did) hands off to the native
/// runtime on its next send.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_that_already_ran_on_pi_hands_off_on_its_next_send() {
    let rig = rig();
    rig.create_chat("c-old", "pi", "claude-bridge/claude-opus-5-5")
        .await;
    rig.core
        .sessions
        .dispatch(
            "c-old",
            HarnessId::Pi,
            RunRequest {
                harness: Some(HarnessId::Pi),
                model: Some("claude-bridge/claude-opus-5-5".into()),
                ..run_request("m-old-1")
            },
            Some("m-old-1".into()),
        )
        .await
        .expect("a Pi turn");
    assert_eq!(rig.nth_run(0).await.0, HarnessId::Pi);
    support::wait_for_within(
        || rig.chat("c-old").harness_session_id.is_some(),
        "the session id",
        Duration::from_secs(20),
    )
    .await;
    rig.send(
        "c-old",
        "m-old-2",
        HarnessId::Pi,
        "claude-bridge/claude-opus-5-5",
    );
    let (harness, request) = rig.nth_run(1).await;
    assert_eq!(harness, HarnessId::ClaudeCode);
    assert_eq!(request.model.as_deref(), Some("claude-opus-5-5"));
    assert!(rig.chat("c-old").is_claude_native());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_claude_code_chat_is_not_dispatched() {
    let rig = rig();
    rig.create_chat("c-legacy", "claude-code", "claude-opus-4-6")
        .await;
    let err = rig
        .core
        .sessions
        .dispatch(
            "c-legacy",
            HarnessId::ClaudeCode,
            run_request("hello"),
            Some("m-legacy-1".into()),
        )
        .await
        .expect_err("a legacy chat must not run");
    assert_eq!(
        err.to_string(),
        "Claude Code chats are no longer supported; start a new Pi chat"
    );
    // Refused while resolving the harness, before any run exists.
    assert!(rig.runs.lock().unwrap().is_empty());
}

/// Phase 2b step 3: the effort a native chat's chip shows reaches its run,
/// on its first send (a Pi pick) and after a pick in the chat (the row
/// rewritten as the desktop picker writes it: `claude-code`, the CC id).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_chat_runs_at_the_effort_its_chip_shows() {
    let rig = rig();
    rig.create_chat("c-effort", "pi", "claude-bridge/claude-opus-5-5")
        .await;
    rig.send_at(
        "c-effort",
        "m-effort-1",
        HarnessId::Pi,
        "claude-bridge/claude-opus-5-5",
        Some(ReasoningLevel::XHigh),
    );
    let (harness, request) = rig.nth_run(0).await;
    assert_eq!(harness, HarnessId::ClaudeCode);
    assert_eq!(request.reasoning, Some(ReasoningLevel::XHigh));
    support::wait_for_within(
        || rig.chat("c-effort").harness_session_id.is_some(),
        "the session id",
        Duration::from_secs(20),
    )
    .await;
    rig.client
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({
                "op": "setChatConfig",
                "chatId": "c-effort",
                "config": { "harness": "claude-code", "model": "claude-fable-5-2", "reasoning": "max", "sandbox": "workspace-write" },
            }),
        )
        .await
        .expect("setChatConfig");
    rig.send_at(
        "c-effort",
        "m-effort-2",
        HarnessId::ClaudeCode,
        "claude-fable-5-2",
        Some(ReasoningLevel::Max),
    );
    let (harness, request) = rig.nth_run(1).await;
    assert_eq!(harness, HarnessId::ClaudeCode);
    assert_eq!(request.model.as_deref(), Some("claude-fable-5-2"));
    assert_eq!(request.reasoning, Some(ReasoningLevel::Max));
    let chat = rig.chat("c-effort");
    assert!(chat.is_claude_native());
    let config = chat.config.unwrap();
    assert_eq!(config.harness, HarnessId::ClaudeCode);
    assert_eq!(config.reasoning, Some(ReasoningLevel::Max));
}
