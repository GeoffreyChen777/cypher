//! Recycling parked runs when something they read at start changes
//! (`SessionsEngine::recycle_idle_sessions`): a Pi package change restarts
//! only Pi runs (owner decision 2026-12-12); a parked Claude run and a parked
//! Antigravity run keep their warm process. A change every runtime reads (the
//! Runtime, the appended system prompt, MCP servers) still ends them all.

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cypher_doc::SessionCommandPayload;
use cypher_engine::{EngineCore, Recycle};
use cypher_proto::{AgentEvent, HarnessId, RunRequest, SessionStatus};
use tokio::sync::mpsc;

use support::run_request;

/// Per harness: how many processes it started and how many ended.
type Lives = Arc<Mutex<Vec<(HarnessId, &'static str)>>>;

struct Rig {
    core: EngineCore,
    client: cypher_rpc::RpcClient,
    lives: Lives,
    _dir: tempfile::TempDir,
}

/// A steerable harness that answers, parks, and stays until interrupted,
/// recording its start and its end.
fn parking(id: HarnessId, lives: Lives) -> Arc<dyn cypher_harness::Harness> {
    Arc::new(
        support::TestHarness::new(id, "Parking", move |request, controls| {
            if request.prompt.contains("concise 3-5 word title") {
                return support::script(vec![support::done("sess-title")]);
            }
            lives.lock().unwrap().push((id, "start"));
            let lives = lives.clone();
            let (tx, rx) = mpsc::unbounded_channel::<AgentEvent>();
            let mut steering = controls.steering;
            let interrupt = controls.interrupt.clone();
            let session = format!("sess-{id:?}");
            tokio::spawn(async move {
                let _ = tx.send(support::session_started(id, "m", "/tmp", &session, "a-1"));
                let _ = tx.send(support::text("first"));
                let _ = tx.send(support::done(&session));
                loop {
                    tokio::select! {
                        steer = steering.recv() => match steer {
                            Some(_) => {
                                let _ = tx.send(AgentEvent::Steered {
                                    assistant_message_id: None,
                                    next_assistant_message_id: None,
                                });
                                let _ = tx.send(support::text("routed"));
                                let _ = tx.send(support::done(&session));
                            }
                            None => break,
                        },
                        _ = interrupt.cancelled() => break,
                    }
                }
                lives.lock().unwrap().push((id, "end"));
            });
            Ok(support::channel_stream(rx))
        })
        .steering(),
    )
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let lives: Lives = Arc::default();
    let core = support::assemble_with(
        &dir.path().join("data"),
        HarnessId::Pi,
        vec![
            parking(HarnessId::Pi, lives.clone()),
            parking(HarnessId::ClaudeCode, lives.clone()),
            parking(HarnessId::Antigravity, lives.clone()),
        ],
    );
    let client = cypher_rpc::memory_client(core.rpc_service());
    Rig {
        core,
        client,
        lives,
        _dir: dir,
    }
}

impl Rig {
    /// A titled chat configured on `harness`/`model`, sent one turn that
    /// parks; returns once it is parked (Idle with its run kept).
    async fn parked_chat(&self, chat: &str, harness: &str, model: &str, request: RunRequest) {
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
        self.core
            .doc_host
            .queue_command(
                chat,
                SessionCommandPayload::Run {
                    request,
                    message_id: format!("{chat}-m1"),
                    agent_prompt: None,
                },
            )
            .expect("queue run");
        support::wait_for_within(
            || {
                self.core.sessions.has_run(chat)
                    && support::status(&self.core, chat) == Some(SessionStatus::Idle)
            },
            "the run to park",
            Duration::from_secs(20),
        )
        .await;
    }

    fn count(&self, harness: HarnessId, what: &str) -> usize {
        self.lives
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, event)| *id == harness && *event == what)
            .count()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pi_package_change_recycles_pi_runs_only() {
    let rig = rig();
    // Hold all three parked runs simultaneously even on <=8 GiB hosts (default
    // warm-pool cap is 2) so `recycle_idle_sessions` itself recycles `c-pi`.
    rig.core.sessions.set_max_parked_sessions(4);
    rig.parked_chat(
        "c-pi",
        "pi",
        "openai/gpt-5",
        RunRequest {
            harness: Some(HarnessId::Pi),
            model: Some("openai/gpt-5".into()),
            ..run_request("pi")
        },
    )
    .await;
    // A Claude-subscription pick on a fresh chat becomes a native Claude chat.
    rig.parked_chat(
        "c-claude",
        "pi",
        "claude-bridge/claude-haiku-5-5",
        RunRequest {
            harness: Some(HarnessId::Pi),
            model: Some("claude-bridge/claude-haiku-5-5".into()),
            ..run_request("claude")
        },
    )
    .await;
    rig.parked_chat(
        "c-agy",
        "antigravity",
        "gemini-4-hydrogen",
        RunRequest {
            harness: Some(HarnessId::Antigravity),
            model: Some("gemini-4-hydrogen".into()),
            ..run_request("agy")
        },
    )
    .await;
    for harness in [HarnessId::Pi, HarnessId::ClaudeCode, HarnessId::Antigravity] {
        assert_eq!(rig.count(harness, "start"), 1, "{harness:?}");
    }
    assert!(rig.core.sessions.has_run("c-pi"));

    rig.core
        .sessions
        .recycle_idle_sessions(Recycle::PiPackages)
        .await;
    // recycle_idle_sessions returns once each recycled run has gone.
    assert!(!rig.core.sessions.has_run("c-pi"));
    support::wait_for_within(
        || rig.count(HarnessId::Pi, "end") == 1,
        "the parked Pi process to end",
        Duration::from_secs(20),
    )
    .await;
    assert!(rig.core.sessions.has_run("c-claude"));
    assert!(rig.core.sessions.has_run("c-agy"));
    assert_eq!(rig.count(HarnessId::ClaudeCode, "end"), 0);
    assert_eq!(rig.count(HarnessId::Antigravity, "end"), 0);
    assert_eq!(
        support::status(&rig.core, "c-claude"),
        Some(SessionStatus::Idle)
    );

    // A change every runtime reads still ends them all.
    rig.core
        .sessions
        .recycle_idle_sessions(Recycle::AllRuntimes)
        .await;
    assert!(!rig.core.sessions.has_run("c-claude"));
    assert!(!rig.core.sessions.has_run("c-agy"));
    support::wait_for_within(
        || {
            rig.count(HarnessId::ClaudeCode, "end") == 1
                && rig.count(HarnessId::Antigravity, "end") == 1
        },
        "the parked processes to end",
        Duration::from_secs(20),
    )
    .await;
    rig.core.shutdown().await;
}

/// Which runtimes each change restarts, as a table.
#[test]
fn the_recycle_table() {
    for (what, harness, ends) in [
        (Recycle::PiPackages, HarnessId::Pi, true),
        (Recycle::PiPackages, HarnessId::ClaudeCode, false),
        (Recycle::PiPackages, HarnessId::Antigravity, false),
        (Recycle::AllRuntimes, HarnessId::Pi, true),
        (Recycle::AllRuntimes, HarnessId::ClaudeCode, true),
        (Recycle::AllRuntimes, HarnessId::Antigravity, true),
    ] {
        assert_eq!(what.ends(harness), ends, "{what:?} {harness:?}");
    }
}
