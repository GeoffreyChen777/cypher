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
    /// Per agy run: whether the host asked for a fork (`native_fork`).
    agy_forks: Arc<Mutex<Vec<bool>>>,
    _dir: tempfile::TempDir,
}

/// Three recording harnesses: Pi, Claude and Antigravity.
fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let runs: Log = Arc::default();
    let agy_forks: Arc<Mutex<Vec<bool>>> = Arc::default();
    let recorder = |id: HarnessId| {
        let log = runs.clone();
        let forks = agy_forks.clone();
        Arc::new(support::TestHarness::new(
            id,
            "Recorder",
            move |request, controls| {
                if !request.prompt.contains("concise 3-5 word title") {
                    log.lock().unwrap().push((id, request.clone()));
                    if id == HarnessId::Antigravity {
                        forks
                            .lock()
                            .unwrap()
                            .push(controls.host.native_fork.is_some());
                    }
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
        agy_forks,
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
        self.set_config(chat, harness, model).await;
    }

    /// A client's `setChatConfig`, as a picker that writes its pick to the
    /// row straight away sends it.
    async fn set_config(&self, chat: &str, harness: &str, model: &str) {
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
    // A chat created as an Antigravity chat carries the marker too.
    assert_eq!(chat.runtime.as_deref(), Some("antigravity"));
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

/// The entry ids of `chat`'s transcript, user and assistant in order.
fn entry_ids(rig: &Rig, chat: &str) -> Vec<(cypher_doc::MessageRole, String)> {
    support::entries(&rig.core, chat)
        .into_iter()
        .map(|entry| (entry.role, entry.id))
        .collect()
}

/// Two settled turns on agy, the session id `sess-Antigravity` stored.
async fn two_turns(rig: &Rig, chat: &str) {
    rig.create_chat(chat, "antigravity", "gemini-4-hydrogen")
        .await;
    rig.send(chat, "u-1", agy_send("first"));
    rig.nth_run(0).await;
    rig.ran_once(chat).await;
    support::wait_for_within(
        || support::complete_assistant_count(&rig.core, chat) == 1,
        "turn 1 settled",
        Duration::from_secs(20),
    )
    .await;
    rig.send(chat, "u-2", agy_send("second"));
    rig.nth_run(1).await;
    support::wait_for_within(
        || {
            support::complete_assistant_count(&rig.core, chat) == 2
                && support::status(&rig.core, chat) != Some(cypher_proto::SessionStatus::Working)
        },
        "turn 2 settled",
        Duration::from_secs(20),
    )
    .await;
}

fn fork_request(id: &str, source: &str, anchor: &str) -> cypher_proto::SessionForkRequest {
    cypher_proto::SessionForkRequest {
        request_id: id.into(),
        source_chat_id: source.into(),
        anchor_message_id: anchor.into(),
    }
}

/// A fork after the newest answer is agy's own `session/fork` of the
/// source's session (the harness's `forkFrom`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fork_after_the_newest_answer_forks_the_agy_session() {
    let rig = rig();
    two_turns(&rig, "c-src").await;
    let last = entry_ids(&rig, "c-src").last().unwrap().1.clone();
    let response = rig
        .core
        .session_forks
        .fork(fork_request("c-fork", "c-src", &last))
        .await
        .unwrap();
    let cypher_proto::SessionForkResponse::Created(created) = response else {
        panic!("not forked: {response:?}");
    };
    assert_eq!(
        created.chat.config.as_ref().unwrap().harness,
        HarnessId::Antigravity
    );
    assert_eq!(created.chat.runtime.as_deref(), Some("antigravity"));
    rig.send("c-fork", "f-1", agy_send("go on"));
    let (harness, request) = rig.nth_run(2).await;
    assert_eq!(harness, HarnessId::Antigravity);
    assert_eq!(request.resume.as_deref(), Some("sess-Antigravity"));
    assert!(!request.prompt.contains("<cypher-handoff>"));
    assert_eq!(
        rig.agy_forks.lock().unwrap().clone(),
        vec![false, false, true]
    );
}

/// agy's `session/fork` has no cut point: a fork from an earlier message
/// starts a fresh agy session briefed with the kept transcript.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fork_from_an_earlier_message_starts_fresh_with_a_brief() {
    let rig = rig();
    two_turns(&rig, "c-src2").await;
    let ids = entry_ids(&rig, "c-src2");
    // The first answer: the second turn is cut.
    let first_answer = ids
        .iter()
        .find(|(role, _)| *role == cypher_doc::MessageRole::Assistant)
        .unwrap()
        .1
        .clone();
    let response = rig
        .core
        .session_forks
        .fork(fork_request("c-fork2", "c-src2", &first_answer))
        .await
        .unwrap();
    assert!(
        matches!(response, cypher_proto::SessionForkResponse::Created(_)),
        "{response:?}"
    );
    rig.send("c-fork2", "f-1", agy_send("go on"));
    let (harness, request) = rig.nth_run(2).await;
    assert_eq!(harness, HarnessId::Antigravity);
    assert_eq!(request.resume, None);
    assert!(
        request.prompt.contains("<cypher-handoff>"),
        "{}",
        request.prompt
    );
    assert!(request.prompt.contains("first"));
    assert!(!request.prompt.contains("second"));
    assert_eq!(
        rig.agy_forks.lock().unwrap().clone(),
        vec![false, false, false]
    );
}

/// A rewind cuts in place: the next run is a fresh agy session briefed
/// with what the chat kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rewind_restarts_agy_fresh_with_the_kept_transcript() {
    let rig = rig();
    two_turns(&rig, "c-rw").await;
    let ids = entry_ids(&rig, "c-rw");
    let second_user = ids
        .iter()
        .filter(|(role, _)| *role == cypher_doc::MessageRole::User)
        .nth(1)
        .unwrap()
        .1
        .clone();
    let response = rig
        .core
        .session_forks
        .rewind(cypher_proto::SessionRewindRequest {
            chat_id: "c-rw".into(),
            anchor_message_id: second_user,
        })
        .await
        .unwrap();
    assert!(
        matches!(response, cypher_proto::SessionRewindResponse::Rewound(_)),
        "{response:?}"
    );
    // Unbound (the row keeps an empty id, as every rewind to fresh does).
    assert!(
        rig.chat("c-rw")
            .harness_session_id
            .unwrap_or_default()
            .is_empty()
    );
    rig.send("c-rw", "r-1", agy_send("again"));
    let (harness, request) = rig.nth_run(2).await;
    assert_eq!(harness, HarnessId::Antigravity);
    assert_eq!(request.resume, None);
    assert!(
        request.prompt.contains("<cypher-handoff>"),
        "{}",
        request.prompt
    );
    assert!(request.prompt.contains("first"));
    assert!(!request.prompt.contains("second"));
}

/// A client that writes its pick to the row before the send (an older
/// picker, or a third client) can't hide a hand-off: the host decides on
/// the chat's runtime marker, not on its editable config.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pick_written_to_the_row_first_still_hands_a_pi_chat_to_antigravity() {
    let rig = rig();
    rig.create_chat("c-row", "pi", "openai/gpt-6").await;
    rig.send(
        "c-row",
        "m-1",
        RunRequest {
            harness: Some(HarnessId::Pi),
            model: Some("openai/gpt-6".into()),
            ..run_request("remember the word teal")
        },
    );
    assert_eq!(rig.nth_run(0).await.0, HarnessId::Pi);
    rig.ran_once("c-row").await;
    support::wait_for_within(
        || support::complete_assistant_count(&rig.core, "c-row") == 1,
        "turn 1 settled",
        Duration::from_secs(20),
    )
    .await;
    rig.set_config("c-row", "antigravity", "gemini-4-hydrogen")
        .await;
    rig.send("c-row", "m-2", agy_send("m-2"));
    let (harness, request) = rig.nth_run(1).await;
    assert_eq!(harness, HarnessId::Antigravity);
    // Not Pi's session id: a fresh agy session, briefed.
    assert_eq!(request.resume, None);
    assert!(
        request.prompt.contains("<cypher-handoff>") && request.prompt.contains("teal"),
        "{}",
        request.prompt
    );
    assert_eq!(rig.chat("c-row").runtime.as_deref(), Some("antigravity"));
}

/// The same the other way: an Antigravity chat whose row a client already
/// set to Pi moves on `switchRuntime`, and the agy session it leaves is
/// kept under agy's key (a later pick of agy resumes it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pick_written_to_the_row_first_still_hands_an_antigravity_chat_to_pi() {
    let rig = rig();
    two_turns(&rig, "c-back").await;
    rig.set_config("c-back", "pi", "openai/gpt-6").await;
    let mut switch = old_client_send("m-3");
    switch.model = Some("openai/gpt-6".into());
    switch
        .model_options
        .insert(SWITCH_RUNTIME_OPTION.into(), true.into());
    rig.send("c-back", "m-3", switch);
    let (harness, request) = rig.nth_run(2).await;
    assert_eq!(harness, HarnessId::Pi);
    assert_eq!(request.resume, None, "never agy's session id on Pi");
    assert!(
        request.prompt.contains("<cypher-handoff>"),
        "{}",
        request.prompt
    );
    assert_eq!(rig.chat("c-back").runtime.as_deref(), Some("pi"));
    rig.ran_once("c-back").await;
    support::wait_for_within(
        || {
            support::complete_assistant_count(&rig.core, "c-back") == 3
                && support::status(&rig.core, "c-back")
                    != Some(cypher_proto::SessionStatus::Working)
        },
        "turn 3 settled",
        Duration::from_secs(20),
    )
    .await;
    // Back to agy: its earlier session resumes, briefed with the Pi turn.
    rig.send("c-back", "m-4", agy_send("m-4"));
    let (harness, request) = rig.nth_run(3).await;
    assert_eq!(harness, HarnessId::Antigravity);
    assert_eq!(request.resume.as_deref(), Some("sess-Antigravity"));
    assert!(request.prompt.contains("m-3"), "{}", request.prompt);
}

/// A row rewritten to Pi without `switchRuntime` (a client that writes its
/// pick first and sends no flag) leaves the chat on agy, and the host puts
/// the row back so every client reads where the chat really runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_rewritten_without_the_switch_keeps_the_chat_on_antigravity() {
    let rig = rig();
    two_turns(&rig, "c-stay").await;
    rig.set_config("c-stay", "pi", "openai/gpt-6").await;
    rig.send("c-stay", "m-3", old_client_send("m-3"));
    let (harness, request) = rig.nth_run(2).await;
    assert_eq!(harness, HarnessId::Antigravity);
    assert_eq!(request.resume.as_deref(), Some("sess-Antigravity"));
    // agy's default model, never the Pi model the row was given.
    assert_eq!(request.model, None);
    let chat = rig.chat("c-stay");
    let config = chat.config.unwrap();
    assert_eq!(config.harness, HarnessId::Antigravity);
    assert_eq!(config.model, None);
    assert_eq!(chat.runtime.as_deref(), Some("antigravity"));
}

/// §Q8 again, from the other side: a peer chat sent with an explicit agy
/// pick (any client's) still runs on Pi and never becomes an Antigravity
/// chat.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_question_picked_on_antigravity_runs_on_pi() {
    let rig = rig();
    rig.create_chat("c-peer2", "pi", "openai/gpt-6").await;
    let mut row = rig.chat("c-peer2");
    row.bot = Some(cypher_proto::BotChat::new(
        "bot-2",
        cypher_proto::BotOrigin::Peer,
    ));
    rig.core.workspace.import_chat_row(&row).unwrap();
    rig.send("c-peer2", "m-1", agy_send("m-1"));
    let (harness, _) = rig.nth_run(0).await;
    assert_eq!(harness, HarnessId::Pi);
    let chat = rig.chat("c-peer2");
    assert_eq!(chat.config.unwrap().harness, HarnessId::Pi);
    assert_ne!(chat.runtime.as_deref(), Some("antigravity"));
}

/// §Q8 on peer threads that already have history (on Pi or Claude Code): a
/// later Antigravity pick must never stamp `runtime = "antigravity"` or run on
/// Antigravity; a Claude Code peer thread hands off cleanly to Pi's default
/// model instead of feeding Claude's session id to Pi.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_existing_peer_thread_never_hands_off_to_antigravity() {
    let rig = rig();

    // Existing peer thread on Pi.
    rig.create_chat("c-peer-pi", "pi", "openai/gpt-6").await;
    let mut row = rig.chat("c-peer-pi");
    row.bot = Some(cypher_proto::BotChat::new(
        "bot-1",
        cypher_proto::BotOrigin::Peer,
    ));
    rig.core.workspace.import_chat_row(&row).unwrap();
    rig.send(
        "c-peer-pi",
        "m-1",
        RunRequest {
            harness: Some(HarnessId::Pi),
            model: Some("openai/gpt-6".into()),
            ..run_request("m-1")
        },
    );
    assert_eq!(rig.nth_run(0).await.0, HarnessId::Pi);
    rig.ran_once("c-peer-pi").await;
    support::wait_for_within(
        || {
            support::complete_assistant_count(&rig.core, "c-peer-pi") == 1
                && support::status(&rig.core, "c-peer-pi")
                    != Some(cypher_proto::SessionStatus::Working)
        },
        "Pi peer turn 1 settled",
        Duration::from_secs(20),
    )
    .await;

    rig.set_config("c-peer-pi", "antigravity", "gemini-4-hydrogen")
        .await;
    rig.send("c-peer-pi", "m-2", agy_send("m-2"));
    let (harness, request) = rig.nth_run(1).await;
    assert_eq!(harness, HarnessId::Pi);
    assert_eq!(request.model, None);
    assert_ne!(
        rig.chat("c-peer-pi").runtime.as_deref(),
        Some("antigravity")
    );

    // Existing peer thread on Claude Code.
    rig.create_chat("c-peer-cc", "claude-code", "claude-opus-5-5")
        .await;
    let mut cc_row = rig.chat("c-peer-cc");
    cc_row.bot = Some(cypher_proto::BotChat::new(
        "bot-1",
        cypher_proto::BotOrigin::Peer,
    ));
    rig.core.workspace.import_chat_row(&cc_row).unwrap();
    rig.send(
        "c-peer-cc",
        "m-1",
        RunRequest {
            harness: Some(HarnessId::ClaudeCode),
            model: Some("claude-opus-5-5".into()),
            ..run_request("m-1")
        },
    );
    assert_eq!(rig.nth_run(2).await.0, HarnessId::ClaudeCode);
    rig.ran_once("c-peer-cc").await;
    support::wait_for_within(
        || {
            support::complete_assistant_count(&rig.core, "c-peer-cc") == 1
                && support::status(&rig.core, "c-peer-cc")
                    != Some(cypher_proto::SessionStatus::Working)
        },
        "Claude peer turn 1 settled",
        Duration::from_secs(20),
    )
    .await;
    assert_eq!(
        rig.chat("c-peer-cc").runtime.as_deref(),
        Some(cypher_proto::CLAUDE_SDK_RUNTIME)
    );

    rig.set_config("c-peer-cc", "antigravity", "gemini-4-hydrogen")
        .await;
    rig.send("c-peer-cc", "m-2", agy_send("m-2"));
    let (harness, request) = rig.nth_run(3).await;
    assert_eq!(harness, HarnessId::Pi);
    assert_eq!(request.model, None);
    assert_eq!(request.resume, None, "must not resume Claude session on Pi");
    assert_eq!(rig.chat("c-peer-cc").runtime.as_deref(), Some("pi"));
    assert!(
        rig.runs
            .lock()
            .unwrap()
            .iter()
            .all(|(id, _)| *id != HarnessId::Antigravity),
        "Antigravity never runs for peer threads"
    );
}

/// agy-fixes-3 (§6.4): a child whose call and profile name no model runs
/// where its parent's conversation lives: an Antigravity parent's child is
/// an Antigravity chat on the parent's agy model (it ran on Pi with Pi's
/// default before), marked `antigravity` from its first run. The driver
/// holds it to its profile's tools (agy-driver/profiles.test.mjs).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_with_no_model_runs_on_its_antigravity_parents_runtime_and_model() {
    let rig = rig();
    rig.create_chat("parent", "antigravity", "gemini-4-hydrogen")
        .await;
    rig.send("parent", "m-1", agy_send("m-1"));
    rig.ran_once("parent").await;
    assert_eq!(rig.chat("parent").runtime.as_deref(), Some("antigravity"));
    let reply = rig
        .client
        .call(
            cypher_rpc::methods::START_SUBAGENT,
            serde_json::json!({
                "parentChatId": "parent",
                "runId": "run-agy",
                "agent": "planner",
                "task": "Plan it",
                "mode": "async",
                "systemPrompt": "You plan.",
                "tools": ["read", "bash"],
                "thinking": "xhigh",
                "messageRoot": "/tmp/pi-subagents-messages/agy",
                "childIndex": 0,
            }),
        )
        .await
        .expect("StartSubagent");
    let child = reply["childChatId"].as_str().unwrap().to_owned();
    let (harness, request) = rig.nth_run(1).await;
    assert_eq!(harness, HarnessId::Antigravity, "the parent's runtime");
    assert_eq!(request.model.as_deref(), Some("gemini-4-hydrogen"));
    assert_eq!(
        request.reasoning,
        Some(cypher_proto::ReasoningLevel::XHigh),
        "the profile's level"
    );
    let row = rig.chat(&child);
    assert_eq!(row.runtime.as_deref(), Some("antigravity"));
    let config = row.config.unwrap();
    assert_eq!(
        (config.harness, config.model.as_deref()),
        (HarnessId::Antigravity, Some("gemini-4-hydrogen"))
    );
}

/// The same rule's Pi case: a Pi parent's child runs on Pi with the
/// parent's model, and a model the profile names still runs on Pi.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pi_parents_child_and_a_named_model_stay_on_pi() {
    let rig = rig();
    rig.create_chat("pi-parent", "pi", "openai/gpt-6").await;
    for (n, (run, model)) in [("run-a", None), ("run-b", Some("anthropic/claude-x"))]
        .into_iter()
        .enumerate()
    {
        let mut params = serde_json::json!({
            "parentChatId": "pi-parent",
            "runId": run,
            "agent": "actor",
            "task": "Do it",
            "mode": "async",
            "systemPrompt": "You act.",
            "tools": [],
            "messageRoot": "/tmp/pi-subagents-messages/pi",
            "childIndex": n,
        });
        if let Some(model) = model {
            params["model"] = serde_json::json!(model);
        }
        let reply = rig
            .client
            .call(cypher_rpc::methods::START_SUBAGENT, params)
            .await
            .expect("StartSubagent");
        let child = reply["childChatId"].as_str().unwrap().to_owned();
        let (harness, request) = rig.nth_run(n).await;
        assert_eq!(harness, HarnessId::Pi);
        assert_eq!(
            request.model.as_deref(),
            Some(model.unwrap_or("openai/gpt-6"))
        );
        assert_eq!(rig.chat(&child).runtime, None);
    }
}

/// `PiSessionModes` reads Antigravity's per-chat sidecar (`agy-runtime/<chat>/sidecar.jsonl`)
/// so `/` menu badges reflect `/orchestrate`, `/explain`, and `/scripts` across restarts, and
/// forking an Antigravity chat copies its sidecar to the fork.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pi_session_modes_reads_antigravity_sidecar_and_fork_copies_it() {
    let rig = rig();
    two_turns(&rig, "c-modes").await;
    rig.core
        .registry
        .register_agy(Arc::new(cypher_harness::agy::AgyHarness::new(
            rig._dir.path().join("data"),
        )));

    let sidecar = rig
        .core
        .sessions
        .agy_sidecar_file("c-modes")
        .expect("agy sidecar path");
    std::fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
    std::fs::write(
        &sidecar,
        concat!(
            "{\"type\":\"orchestrator-mode\",\"data\":{\"enabled\":true},\"time\":\"t\"}\n",
            "{\"type\":\"cypher-explain.state\",\"data\":{\"version\":1,\"enabled\":true,\"focus\":\"auth\"},\"time\":\"t\"}\n",
            "{\"type\":\"cypher-codemode.state\",\"data\":{\"version\":1,\"enabled\":false},\"time\":\"t\"}\n",
        ),
    )
    .unwrap();

    let modes = rig
        .client
        .call(
            cypher_rpc::methods::PI_SESSION_MODES,
            serde_json::json!({ "chatId": "c-modes" }),
        )
        .await
        .expect("PiSessionModes");
    assert_eq!(modes["orchestrate"], true);
    assert_eq!(modes["explain"], true);
    assert_eq!(modes["codemode"], false);
    assert_eq!(modes["fast"], false);

    // Forking copies the sidecar so the fork inherits its modes immediately.
    let last = entry_ids(&rig, "c-modes").last().unwrap().1.clone();
    let response = rig
        .core
        .session_forks
        .fork(fork_request("c-modes-fork", "c-modes", &last))
        .await
        .unwrap();
    assert!(
        matches!(response, cypher_proto::SessionForkResponse::Created(_)),
        "{response:?}"
    );
    let fork_modes = rig
        .client
        .call(
            cypher_rpc::methods::PI_SESSION_MODES,
            serde_json::json!({ "chatId": "c-modes-fork" }),
        )
        .await
        .expect("PiSessionModes on fork");
    assert_eq!(fork_modes["orchestrate"], true);
    assert_eq!(fork_modes["explain"], true);
    assert_eq!(fork_modes["codemode"], false);
    assert_eq!(fork_modes["fast"], false);
}

/// Interactive `InputRequested` / `InputResolved` events flush `SessionDoc`
/// immediately instead of waiting behind `STREAM_COMMIT_MS`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_requested_commits_immediately_to_session_doc() {
    use cypher_proto::{AgentEvent, DoneStatus, UserInputQuestion};
    use futures::StreamExt;
    use tokio::sync::mpsc;

    let dir = tempfile::tempdir().unwrap();
    let (ev_tx, ev_rx) =
        mpsc::unbounded_channel::<Result<AgentEvent, cypher_harness::HarnessError>>();
    let ev_rx = Arc::new(Mutex::new(Some(ev_rx)));

    let harness = Arc::new(support::TestHarness::new(
        HarnessId::Antigravity,
        "AskFlush",
        move |_req, controls| {
            let rx = ev_rx.lock().unwrap().take().unwrap();
            let ask = controls.request_input;
            tokio::spawn(async move {
                let rx_ans = ask(vec![UserInputQuestion {
                    id: "q1".into(),
                    header: "Approve?".into(),
                    question: "Run outside sandbox?".into(),
                    options: vec!["Allow once".into(), "Deny".into()],
                    multi_select: false,
                    permission: None,
                    asked_by: None,
                }]);
                let _ = rx_ans.await;
            });
            Ok(futures::stream::unfold(
                rx,
                |mut rx| async move { rx.recv().await.map(|ev| (ev, rx)) },
            )
            .boxed())
        },
    ));
    let core = support::assemble_with(
        &dir.path().join("data"),
        HarnessId::Antigravity,
        vec![harness as Arc<dyn cypher_harness::Harness>],
    );
    let client = cypher_rpc::memory_client(core.rpc_service());
    client
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({ "op": "createChat", "chatId": "c-ask", "deviceId": core.device_id }),
        )
        .await
        .expect("createChat");
    core.workspace.rename_chat("c-ask", "Titled").unwrap();

    // Send prompt; wait until the pending input appears on the run handle.
    let mut cmd = run_request("do work");
    cmd.model = Some("gemini-4-hydrogen".into());
    core.doc_host
        .queue_command(
            "c-ask",
            SessionCommandPayload::Run {
                request: cmd,
                message_id: "m-1".into(),
                agent_prompt: None,
            },
        )
        .expect("queue run");

    // As soon as `InputRequested` is handled, the folded Input part must be
    // committed into SessionDoc immediately (not stuck behind a flush timer).
    support::wait_for_within(
        || {
            support::entries(&core, "c-ask").iter().any(|entry| {
                entry.parts.iter().any(|part| {
                    matches!(
                        part,
                        cypher_doc::MessagePart::Input {
                            resolved: false,
                            ..
                        }
                    )
                })
            })
        },
        "unresolved Input part committed immediately",
        Duration::from_secs(5),
    )
    .await;

    // Answer the input and verify InputResolved updates the doc immediately too.
    let req_id = support::entries(&core, "c-ask")
        .into_iter()
        .find_map(|entry| {
            entry.parts.into_iter().find_map(|part| match part {
                cypher_doc::MessagePart::Input {
                    request_id,
                    resolved: false,
                    ..
                } => Some(request_id),
                _ => None,
            })
        })
        .expect("unresolved request_id");
    core.sessions
        .respond_input(
            "c-ask",
            &req_id,
            vec![cypher_proto::UserInputAnswer {
                question_id: "q1".into(),
                labels: vec!["Allow once".into()],
            }],
        )
        .expect("respond_input");

    support::wait_for_within(
        || {
            support::entries(&core, "c-ask").iter().any(|entry| {
                entry.parts.iter().any(|part| {
                    matches!(part, cypher_doc::MessagePart::Input { resolved: true, .. })
                })
            })
        },
        "resolved Input part committed immediately",
        Duration::from_secs(5),
    )
    .await;

    let _ = ev_tx.send(Ok(AgentEvent::Done {
        status: DoneStatus::Completed,
        result: Some("done".into()),
        error: None,
        session_id: None,
    }));
}

/// agy 1.5.28+ per-turn native fork & rewind: when `AssistantMessageCompleted`
/// carries agy's ACP `messageId` (e.g. `"step-3"`), forking or rewinding from
/// an earlier turn uses native `session/fork` (`NativeFork { resume_session_at: Some("step-3") }`)
/// instead of falling back to `<cypher-handoff>`. And if agy later rejects that
/// `messageId` (`AGY_FORK_FALLBACK_PREFIX`), the engine transparently retries
/// once with `<cypher-handoff>` (excluding the retried user prompt from the brief)
/// without publishing any error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_1_5_28_per_turn_native_fork_rewind_and_fallback() {
    use cypher_proto::{AgentEvent, DoneStatus};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    type ForkRuns = Arc<Mutex<Vec<(RunRequest, Option<cypher_harness::NativeFork>)>>>;
    let dir = tempfile::tempdir().unwrap();
    let runs: ForkRuns = Arc::default();
    let turn_seq = Arc::new(AtomicUsize::new(0));
    let fail_fork_once = Arc::new(AtomicBool::new(false));

    let runs_c = runs.clone();
    let turn_seq_c = turn_seq.clone();
    let fail_fork_once_c = fail_fork_once.clone();
    let agy = Arc::new(support::TestHarness::new(
        HarnessId::Antigravity,
        "Agy167",
        move |request, controls| {
            if request.prompt.contains("concise 3-5 word title") {
                return support::reply(HarnessId::Antigravity, &request, "title", "Title");
            }
            runs_c
                .lock()
                .unwrap()
                .push((request.clone(), controls.host.native_fork.clone()));
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            if controls
                .host
                .native_fork
                .as_ref()
                .and_then(|f| f.resume_session_at.as_deref())
                .is_some()
                && fail_fork_once_c.swap(false, Ordering::SeqCst)
            {
                let _ = tx.send(AgentEvent::Done {
                    status: DoneStatus::Errored,
                    result: None,
                    error: Some(format!(
                        "{}unknown messageId",
                        cypher_harness::agy::AGY_FORK_FALLBACK_PREFIX
                    )),
                    session_id: None,
                });
                return Ok(support::channel_stream(rx));
            }
            let n = turn_seq_c.fetch_add(1, Ordering::SeqCst) + 1;
            let session_id = if controls.host.native_fork.is_some() {
                format!("sess-fork-{n}")
            } else {
                request
                    .resume
                    .clone()
                    .unwrap_or_else(|| format!("sess-agy-{n}"))
            };
            let _ = tx.send(support::session_started(
                HarnessId::Antigravity,
                "gemini-4-hydrogen",
                &request.cwd,
                &session_id,
                &format!("a-{n}"),
            ));
            let _ = tx.send(support::text(&format!("reply-{n}")));
            let _ = tx.send(AgentEvent::AssistantMessageCompleted {
                assistant_message_id: format!("a-{n}"),
                model: None,
                usage: None,
                harness_message_id: Some(format!("step-{}", n * 2)),
            });
            let _ = tx.send(support::done(&session_id));
            Ok(support::channel_stream(rx))
        },
    )) as Arc<dyn cypher_harness::Harness>;

    let pi = Arc::new(support::TestHarness::new(
        HarnessId::Pi,
        "Pi",
        |request, _| support::reply(HarnessId::Pi, &request, "sess-pi", "ok"),
    )) as Arc<dyn cypher_harness::Harness>;
    let core = support::assemble_with(&dir.path().join("data"), HarnessId::Pi, vec![pi, agy]);
    let client = cypher_rpc::memory_client(core.rpc_service());

    client
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({ "op": "createChat", "chatId": "c-v167", "deviceId": core.device_id }),
        )
        .await
        .unwrap();
    core.workspace.rename_chat("c-v167", "Titled").unwrap();
    client
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({
                "op": "setChatConfig",
                "chatId": "c-v167",
                "config": { "harness": "antigravity", "model": "gemini-4-hydrogen", "reasoning": "high", "sandbox": "workspace-write" },
            }),
        )
        .await
        .unwrap();

    // Two settled turns recording agy messageIds step-2 and step-4.
    for (mid, text, want_done) in [("u-1", "turn one", 1), ("u-2", "turn two", 2)] {
        core.doc_host
            .queue_command(
                "c-v167",
                SessionCommandPayload::Run {
                    request: agy_send(text),
                    message_id: mid.into(),
                    agent_prompt: None,
                },
            )
            .unwrap();
        support::wait_for_within(
            || {
                support::complete_assistant_count(&core, "c-v167") == want_done
                    && support::status(&core, "c-v167")
                        != Some(cypher_proto::SessionStatus::Working)
            },
            "turn settled",
            Duration::from_secs(20),
        )
        .await;
    }

    let entries = support::entries(&core, "c-v167");
    let first_answer_id = entries
        .iter()
        .find(|e| e.role == cypher_doc::MessageRole::Assistant)
        .unwrap()
        .id
        .clone();
    let second_user_id = entries
        .iter()
        .filter(|e| e.role == cypher_doc::MessageRole::User)
        .nth(1)
        .unwrap()
        .id
        .clone();

    // 1. Fork at the FIRST assistant reply (earlier than leaf): must use native per-turn fork!
    let fork_res = core
        .session_forks
        .fork(fork_request("c-v167-fork", "c-v167", &first_answer_id))
        .await
        .unwrap();
    assert!(matches!(
        fork_res,
        cypher_proto::SessionForkResponse::Created(_)
    ));
    core.doc_host
        .queue_command(
            "c-v167-fork",
            SessionCommandPayload::Run {
                request: agy_send("branch from turn 1"),
                message_id: "f-1".into(),
                agent_prompt: None,
            },
        )
        .unwrap();
    support::wait_for_within(
        || runs.lock().unwrap().len() >= 3,
        "native fork run",
        Duration::from_secs(20),
    )
    .await;
    {
        let recorded = runs.lock().unwrap();
        let (req, fork) = &recorded[2];
        assert_eq!(req.resume.as_deref(), Some("sess-agy-1"));
        assert_eq!(
            fork.as_ref().and_then(|f| f.resume_session_at.as_deref()),
            Some("step-2")
        );
        assert!(
            !req.prompt.contains("<cypher-handoff>"),
            "native per-turn fork must not inject handoff brief: {}",
            req.prompt
        );
    }

    // 2. Fork again from first_answer_id, but simulate agy rejecting step-2 (-32602):
    //    must transparently retry once with <cypher-handoff> brief (excluding retried prompt).
    fail_fork_once.store(true, Ordering::SeqCst);
    let fork_res2 = core
        .session_forks
        .fork(fork_request("c-v167-fallback", "c-v167", &first_answer_id))
        .await
        .unwrap();
    assert!(matches!(
        fork_res2,
        cypher_proto::SessionForkResponse::Created(_)
    ));
    core.doc_host
        .queue_command(
            "c-v167-fallback",
            SessionCommandPayload::Run {
                request: agy_send("retry me smoothly"),
                message_id: "fb-1".into(),
                agent_prompt: None,
            },
        )
        .unwrap();
    support::wait_for_within(
        || {
            runs.lock().unwrap().len() >= 5
                && support::complete_assistant_count(&core, "c-v167-fallback") == 2
                && support::status(&core, "c-v167-fallback")
                    != Some(cypher_proto::SessionStatus::Working)
        },
        "fallback retry settled",
        Duration::from_secs(20),
    )
    .await;
    {
        let recorded = runs.lock().unwrap();
        // Attempt 1 tried native fork with step-2.
        assert_eq!(
            recorded[3]
                .1
                .as_ref()
                .and_then(|f| f.resume_session_at.as_deref()),
            Some("step-2")
        );
        // Attempt 2 fell back to fresh handoff with turn one in the brief, NOT turn two,
        // and NOT duplicating "retry me smoothly" inside the handoff brief!
        let (fallback_req, fallback_fork) = &recorded[4];
        assert_eq!(fallback_req.resume, None);
        assert_eq!(fallback_fork, &None);
        assert!(fallback_req.prompt.contains("<cypher-handoff>"));
        assert!(fallback_req.prompt.contains("turn one"));
        assert!(!fallback_req.prompt.contains("turn two"));
        assert_eq!(
            fallback_req.prompt.matches("retry me smoothly").count(),
            1,
            "retried user prompt must appear once, not duplicated inside brief: {}",
            fallback_req.prompt
        );
    }

    // 3. Rewind c-v167 in place to before second_user_id: must use native per-turn fork!
    let rw_res = core
        .session_forks
        .rewind(cypher_proto::SessionRewindRequest {
            chat_id: "c-v167".into(),
            anchor_message_id: second_user_id,
        })
        .await
        .unwrap();
    assert!(matches!(
        rw_res,
        cypher_proto::SessionRewindResponse::Rewound(_)
    ));
    core.doc_host
        .queue_command(
            "c-v167",
            SessionCommandPayload::Run {
                request: agy_send("rewound natively"),
                message_id: "rw-1".into(),
                agent_prompt: None,
            },
        )
        .unwrap();
    support::wait_for_within(
        || runs.lock().unwrap().len() >= 6,
        "native rewind run",
        Duration::from_secs(20),
    )
    .await;
    {
        let recorded = runs.lock().unwrap();
        let (req, fork) = &recorded[5];
        assert_eq!(req.resume.as_deref(), Some("sess-agy-1"));
        assert_eq!(
            fork.as_ref().and_then(|f| f.resume_session_at.as_deref()),
            Some("step-2")
        );
        assert!(!req.prompt.contains("<cypher-handoff>"));
    }
}

/// Sidecar sanitization on Antigravity fork/rewind: forks drop background
/// subagent outbox (`agent-squad-task-state`), and truncated forks/rewinds
/// drop post-cut sidecar entries while keeping pre-cut mode switches.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_sidecar_is_sanitized_on_fork_and_truncated_rewind() {
    let rig = rig();
    two_turns(&rig, "c-sidecar").await;
    rig.core
        .registry
        .register_agy(Arc::new(cypher_harness::agy::AgyHarness::new(
            rig._dir.path().join("data"),
        )));
    let entries = support::entries(&rig.core, "c-sidecar");
    let first_answer = entries
        .iter()
        .find(|e| e.role == cypher_doc::MessageRole::Assistant)
        .unwrap()
        .id
        .clone();
    let second_user = entries
        .iter()
        .filter(|e| e.role == cypher_doc::MessageRole::User)
        .nth(1)
        .unwrap();
    let before_cut = chrono::DateTime::from_timestamp_millis(second_user.created_at - 10_000)
        .unwrap()
        .to_rfc3339();
    let after_cut = chrono::DateTime::from_timestamp_millis(second_user.created_at + 10_000)
        .unwrap()
        .to_rfc3339();

    let src_sidecar = rig.core.sessions.agy_sidecar_file("c-sidecar").unwrap();
    std::fs::create_dir_all(src_sidecar.parent().unwrap()).unwrap();
    std::fs::write(
        &src_sidecar,
        format!(
            concat!(
                r#"{{"type":"orchestrator-mode","data":{{"enabled":true}},"time":"{before}"}}"#,
                "\n",
                r#"{{"type":"agent-squad-task-state","data":{{"runId":"r-1"}},"time":"{before}"}}"#,
                "\n",
                r#"{{"type":"codemode-store","data":{{"set":{{"after":1}}}},"time":"{after}"}}"#,
                "\n",
            ),
            before = before_cut,
            after = after_cut,
        ),
    )
    .unwrap();

    // Truncated fork at first_answer: strips task outbox AND post-cut codemode-store,
    // keeps pre-cut orchestrator-mode.
    let res = rig
        .core
        .session_forks
        .fork(fork_request("c-sidecar-fork", "c-sidecar", &first_answer))
        .await
        .unwrap();
    assert!(matches!(res, cypher_proto::SessionForkResponse::Created(_)));
    let fork_sidecar = rig
        .core
        .sessions
        .agy_sidecar_file("c-sidecar-fork")
        .unwrap();
    let fork_text = std::fs::read_to_string(&fork_sidecar).unwrap();
    assert!(fork_text.contains("orchestrator-mode"), "{fork_text}");
    assert!(!fork_text.contains("agent-squad-task-state"), "{fork_text}");
    assert!(!fork_text.contains("codemode-store"), "{fork_text}");

    // Truncated rewind on c-sidecar in place: drops post-cut codemode-store,
    // keeps pre-cut orchestrator-mode.
    let rw = rig
        .core
        .session_forks
        .rewind(cypher_proto::SessionRewindRequest {
            chat_id: "c-sidecar".into(),
            anchor_message_id: second_user.id.clone(),
        })
        .await
        .unwrap();
    assert!(matches!(
        rw,
        cypher_proto::SessionRewindResponse::Rewound(_)
    ));
    let rw_text = std::fs::read_to_string(&src_sidecar).unwrap();
    assert!(rw_text.contains("orchestrator-mode"), "{rw_text}");
    assert!(!rw_text.contains("codemode-store"), "{rw_text}");
}
