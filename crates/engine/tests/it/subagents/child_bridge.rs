//! Cypher child-subagent bridge (`StartSubagent` + `WatchAgentEvents`):
//! - `StartSubagent` idempotently creates the same-device child Chat with
//!   additive Cypher-owned metadata (parent chat id + parent run id + agent /
//!   task / mode + persisted profile + channel), Pi config, and a titled row;
//!   queues the normal durable Run command; returns `childChatId`.
//! - strict bounded params reject oversized frames before any row is written;
//! - a missing parent or a parent hosted elsewhere is rejected;
//! - the child run executes through the normal harness and its terminal
//!   `Done` is observable through the replayable `WatchAgentEvents` stream;
//! - parent `DeleteChat` cascades to child rows/docs/session interruption.

use crate::support;

use std::sync::{Arc, Mutex};

use cypher_engine::EngineCore;
use cypher_harness::Harness;
use futures::StreamExt;

use cypher_proto::{
    AgentEvent, ChildAgentProfile, DoneStatus, HarnessId, SandboxLevel, SessionStatus,
    SubagentRunMode,
};
use cypher_rpc::{RpcError, RpcReply, RpcService, methods};

const PARENT: &str = "chat-parent";

fn done_ok() -> AgentEvent {
    AgentEvent::Done {
        status: DoneStatus::Completed,
        result: Some("planner result text".into()),
        error: None,
        session_id: None,
    }
}

fn child_started(cwd: &str) -> AgentEvent {
    support::session_started(
        HarnessId::Pi,
        "anthropic/claude-sonnet-4",
        cwd,
        "child-hs",
        "a-1",
    )
}

/// An engine (default harness Mock) whose Pi harness is `harness`.
fn engine(dir: &std::path::Path, harness: support::TestHarness) -> EngineCore {
    support::assemble_with(
        dir,
        HarnessId::Mock,
        vec![Arc::new(harness) as Arc<dyn Harness>],
    )
}

/// One-liner Pi harness: the child run streams a fixed sequence ending in
/// Done with the final result text.
fn assemble() -> support::Rig {
    let harness = support::TestHarness::new(HarnessId::Pi, "OneLiner", |request, _| {
        support::script(vec![
            child_started(&request.cwd),
            support::text("planner result text"),
            done_ok(),
        ])
    })
    .steering();
    let dir = tempfile::tempdir().unwrap();
    let core = engine(dir.path(), harness);
    support::Rig { core, dir }
}

fn start_params(run_id: &str, parent: &str) -> serde_json::Value {
    serde_json::json!({
        "parentChatId": parent,
        "runId": run_id,
        "agent": "planner",
        "task": "Plan the panel",
        "mode": "async",
        "systemPrompt": "You are the planner.",
        "tools": ["read", "bash"],
        "model": "anthropic/claude-sonnet-4",
        "messageRoot": "/tmp/pi-subagents-messages/abc",
        "childIndex": 0,
        // The planner profile is read-only: its bash runs in a read-only sandbox.
        "readOnly": true,
    })
}

async fn start(core: &EngineCore, run_id: &str, parent: &str) -> Result<String, RpcError> {
    let reply = core
        .rpc_service()
        .handle(methods::START_SUBAGENT, start_params(run_id, parent))
        .await?;
    let RpcReply::Value(value) = reply else {
        panic!("StartSubagent must be unary");
    };
    value
        .get("childChatId")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .ok_or_else(|| RpcError::Failed("no childChatId in reply".into()))
}

#[tokio::test(flavor = "multi_thread")]
async fn start_subagent_creates_child_and_queues_run() {
    let rig = assemble();
    rig.core
        .workspace
        .create_chat(
            PARENT,
            None,
            Some(rig.core.device_id.as_str()),
            Some(cypher_proto::ChatConfig {
                harness: HarnessId::Pi,
                model: Some("parent-model".into()),
                reasoning: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                computer_use: None,
            }),
            Some("/tmp/repo".into()),
        )
        .expect("parent chat");

    let child_id = start(&rig.core, "run-1", PARENT).await.expect("start ok");
    let child = rig
        .core
        .workspace
        .chat(&child_id)
        .expect("chat read")
        .expect("child row exists");
    assert!(child.is_child(), "child row carries child metadata");
    assert_eq!(child.parent_chat_id(), Some(PARENT));
    assert_eq!(child.device_id, rig.core.device_id, "same-device child");
    assert_eq!(
        child.cwd.as_deref(),
        Some("/tmp/repo"),
        "inherits parent cwd"
    );
    assert_eq!(child.space_id, None, "project-less parent has no space");
    let meta = child.child.expect("metadata");
    assert_eq!(meta.agent, "planner");
    assert_eq!(meta.parent_run_id, "run-1");
    assert_eq!(meta.task, "Plan the panel");
    assert_eq!(meta.tool_call_id, None);
    assert_eq!(meta.profile.system_prompt, "You are the planner.");
    assert_eq!(meta.profile.tools, vec!["read", "bash"]);
    assert!(
        meta.profile.read_only,
        "a read-only profile is persisted as such"
    );
    assert_eq!(
        meta.profile.model.as_deref(),
        Some("anthropic/claude-sonnet-4")
    );
    // The messaging channel root is HOST-LOCAL — never persisted on the synced
    // child row (an absolute /tmp path would be stale after a reboot and leak
    // across the sync boundary). The profile alone is the durable child env.
    let serialized = serde_json::to_value(&meta).expect("child metadata serializes");
    assert!(
        serialized.get("messageRoot").is_none() && serialized.get("channel").is_none(),
        "no host-local channel path on the persisted child row"
    );
    let config = child.config.expect("Pi-configured");
    assert_eq!(config.harness, HarnessId::Pi);
    assert_eq!(config.model.as_deref(), Some("anthropic/claude-sonnet-4"));

    // The queued Run executes through the normal harness: the child chat ends
    // up with a user entry + a terminal assistant entry (harness emits Done).
    support::wait_for(
        || {
            rig.core
                .doc_host
                .open(&child_id)
                .ok()
                .and_then(|h| h.doc().read_entries().ok())
                .is_some_and(|entries| {
                    entries.iter().any(|e| {
                        e.role == cypher_doc::MessageRole::Assistant
                            && e.parts.iter().any(|p| {
                                matches!(p, cypher_doc::MessagePart::Text { text, .. } if text.contains("planner result text"))
                            })
                    })
                })
        },
        "child run to stream its terminal result",
    ).await;
    rig.core.shutdown().await;
}

/// The row's `task` is a 500-char label, but a subagent task can run to 64
/// KiB: the full text travels as `prompt` and is what the child is asked to
/// do. An oversized prompt is refused before any row exists.
#[tokio::test(flavor = "multi_thread")]
async fn start_subagent_runs_the_full_prompt_behind_a_short_label() {
    let rig = assemble();
    rig.core
        .workspace
        .create_chat(PARENT, None, Some(rig.core.device_id.as_str()), None, None)
        .expect("parent chat");

    let full = format!("Plan the panel. {}", "Detail. ".repeat(200));
    let mut params = start_params("run-long", PARENT);
    params["prompt"] = serde_json::Value::String(full.clone());
    let reply = rig
        .core
        .rpc_service()
        .handle(methods::START_SUBAGENT, params)
        .await
        .expect("start ok");
    let RpcReply::Value(value) = reply else {
        panic!("StartSubagent must be unary");
    };
    let child_id = value["childChatId"].as_str().expect("child id").to_owned();
    let meta = rig
        .core
        .workspace
        .chat(&child_id)
        .expect("chat read")
        .and_then(|c| c.child)
        .expect("child metadata");
    assert_eq!(meta.task, "Plan the panel", "the row keeps the short label");

    let expected = format!("Task: {full}");
    support::wait_for(
        || {
            rig.core
                .doc_host
                .open(&child_id)
                .ok()
                .and_then(|h| h.doc().read_entries().ok())
                .is_some_and(|entries| {
                    entries.iter().any(|e| {
                        e.role == cypher_doc::MessageRole::User
                            && e.parts.iter().any(|p| {
                                matches!(p, cypher_doc::MessagePart::Text { text, .. } if *text == expected)
                            })
                    })
                })
        },
        "child run to be asked the full prompt",
    ).await;

    let mut oversized = start_params("run-huge", PARENT);
    oversized["prompt"] = serde_json::Value::String("x".repeat(64 * 1024 + 1));
    let err = rig
        .core
        .rpc_service()
        .handle(methods::START_SUBAGENT, oversized)
        .await
        .err()
        .expect("an oversized prompt is refused");
    assert!(matches!(err, RpcError::BadParams(_)), "{err:?}");
    assert!(
        rig.core
            .workspace
            .child_chats(PARENT)
            .expect("children read")
            .iter()
            .all(|c| c
                .child
                .as_ref()
                .is_some_and(|m| m.parent_run_id != "run-huge")),
        "no row for a refused start"
    );
    rig.core.shutdown().await;
}

/// A `cwd` override belongs on the ROW, not just on the initial run: the child's
/// later turns rebuild their request from the row, so persisting only the run's
/// cwd would silently drop the child back into the parent's folder on turn two.
#[tokio::test(flavor = "multi_thread")]
async fn start_subagent_persists_a_cwd_override_on_the_child_row() {
    let rig = assemble();
    rig.core
        .workspace
        .create_chat(
            PARENT,
            None,
            Some(rig.core.device_id.as_str()),
            None,
            Some("/tmp/repo".into()),
        )
        .expect("parent chat");

    let mut params = start_params("run-1", PARENT);
    params["cwd"] = serde_json::json!("/tmp/other-checkout");
    let reply = rig
        .core
        .rpc_service()
        .handle(methods::START_SUBAGENT, params)
        .await
        .expect("start ok");
    let RpcReply::Value(value) = reply else {
        panic!("StartSubagent must be unary");
    };
    let child_id = value["childChatId"].as_str().expect("childChatId");

    let child = rig
        .core
        .workspace
        .chat(child_id)
        .expect("chat read")
        .expect("child row exists");
    assert_eq!(
        child.cwd.as_deref(),
        Some("/tmp/other-checkout"),
        "the override is persisted, so every later child turn runs there too"
    );
    rig.core.shutdown().await;
}

/// A blank override is NOT an override — it falls back to the parent's cwd
/// rather than persisting an empty cwd (which would spawn in the engine's own
/// working directory).
#[tokio::test(flavor = "multi_thread")]
async fn start_subagent_blank_cwd_falls_back_to_the_parent() {
    let rig = assemble();
    rig.core
        .workspace
        .create_chat(
            PARENT,
            None,
            Some(rig.core.device_id.as_str()),
            None,
            Some("/tmp/repo".into()),
        )
        .expect("parent chat");

    let mut params = start_params("run-1", PARENT);
    params["cwd"] = serde_json::json!("   ");
    let reply = rig
        .core
        .rpc_service()
        .handle(methods::START_SUBAGENT, params)
        .await
        .expect("start ok");
    let RpcReply::Value(value) = reply else {
        panic!("StartSubagent must be unary");
    };
    let child_id = value["childChatId"].as_str().expect("childChatId");

    let child = rig
        .core
        .workspace
        .chat(child_id)
        .expect("chat read")
        .expect("child row exists");
    assert_eq!(child.cwd.as_deref(), Some("/tmp/repo"), "parent cwd");
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn start_subagent_is_idempotent_by_parent_and_run() {
    let rig = assemble();
    rig.core
        .workspace
        .create_chat(
            PARENT,
            None,
            Some(rig.core.device_id.as_str()),
            None,
            Some("/tmp".into()),
        )
        .expect("parent chat");

    let first = start(&rig.core, "run-1", PARENT)
        .await
        .expect("first start");
    let second = start(&rig.core, "run-1", PARENT)
        .await
        .expect("second start");
    assert_eq!(
        first, second,
        "same (parent, run) returns the existing child"
    );
    let children = rig
        .core
        .workspace
        .child_chats(PARENT)
        .expect("children list");
    assert_eq!(children.len(), 1, "no duplicate child rows");

    // A different run id mints a distinct child.
    let other = start(&rig.core, "run-2", PARENT)
        .await
        .expect("other start");
    assert_ne!(first, other);
    let children = rig
        .core
        .workspace
        .child_chats(PARENT)
        .expect("children list");
    assert_eq!(children.len(), 2);
    rig.core.shutdown().await;
}

/// CRITICAL: a retried `StartSubagent` for the same `(parentChatId, runId)`
/// must NOT queue a second initial Run — the durable command plane holds one
/// run command, so the child doc ends up with EXACTLY ONE user prompt entry.
#[tokio::test(flavor = "multi_thread")]
async fn start_subagent_retry_queues_exactly_one_run() {
    let rig = assemble();
    rig.core
        .workspace
        .create_chat(
            PARENT,
            None,
            Some(rig.core.device_id.as_str()),
            None,
            Some("/tmp".into()),
        )
        .expect("parent chat");

    // Two StartSubagent calls, back to back (before the first run even
    // dispatches — the idempotence must hold at ANY interleaving).
    let a = start(&rig.core, "run-1", PARENT).await.expect("first");
    let b = start(&rig.core, "run-1", PARENT).await.expect("retry");
    assert_eq!(a, b);

    // Let the (single) queued run execute through the harness.
    support::wait_for(
        || {
            rig.core
                .sessions
                .session_status(&a)
                .is_some_and(|s| s.status == SessionStatus::Idle)
        },
        "child run to settle",
    )
    .await;
    let entries = rig
        .core
        .doc_host
        .open(&a)
        .expect("doc open")
        .doc()
        .read_entries()
        .expect("entries");
    let user_entries = entries
        .iter()
        .filter(|e| e.role == cypher_doc::MessageRole::User)
        .count();
    assert_eq!(
        user_entries, 1,
        "two StartSubagent calls must produce exactly one user prompt/run command"
    );
    rig.core.shutdown().await;
}

/// CONCURRENCY: N racing `StartSubagent` calls for the same (parent, run)
/// must serialize through the engine-side mutex — one child row, and exactly
/// one initial Run queued (never a twin from the read-then-create scan race,
/// never a double-queue).
#[tokio::test(flavor = "multi_thread")]
async fn start_subagent_concurrent_calls_make_one_child_one_run() {
    let rig = assemble();
    rig.core
        .workspace
        .create_chat(
            PARENT,
            None,
            Some(rig.core.device_id.as_str()),
            None,
            Some("/tmp".into()),
        )
        .expect("parent chat");

    // Fire 8 concurrent starts before any run dispatches. All borrow the same
    // core; the RPC mutex serializes their critical sections.
    let futures: Vec<_> = (0..8).map(|_| start(&rig.core, "run-1", PARENT)).collect();
    let results = futures::future::join_all(futures).await;
    for result in &results {
        result.as_ref().expect("every concurrent start succeeds");
    }
    let child_ids: std::collections::HashSet<String> =
        results.into_iter().map(|r| r.expect("start ok")).collect();
    assert_eq!(
        child_ids.len(),
        1,
        "concurrent starts of the same (parent, run) must mint exactly one child"
    );
    let child_id = child_ids.into_iter().next().expect("one child");
    let children = rig
        .core
        .workspace
        .child_chats(PARENT)
        .expect("children list");
    assert_eq!(children.len(), 1, "no duplicate child rows");

    // Let the (single) queued run execute, then count user prompt entries.
    support::wait_for(
        || {
            rig.core
                .sessions
                .session_status(&child_id)
                .is_some_and(|s| s.status == SessionStatus::Idle)
        },
        "the single child run to settle",
    )
    .await;
    let entries = rig
        .core
        .doc_host
        .open(&child_id)
        .expect("doc open")
        .doc()
        .read_entries()
        .expect("entries");
    let user_entries = entries
        .iter()
        .filter(|e| e.role == cypher_doc::MessageRole::User)
        .count();
    assert_eq!(
        user_entries, 1,
        "8 concurrent starts must queue exactly one initial run"
    );
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn start_subagent_validates_parent_and_bounds() {
    let rig = assemble();

    // Missing parent.
    let err = start(&rig.core, "run-1", "no-such-parent")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("parent chat not found"), "{err}");

    // Oversized task / runId / systemPrompt are rejected before any write.
    rig.core
        .workspace
        .create_chat(PARENT, None, Some(rig.core.device_id.as_str()), None, None)
        .expect("parent chat");
    let mut params = start_params("run-1", PARENT);
    params["task"] = serde_json::json!("x".repeat(501));
    let err = rig
        .core
        .rpc_service()
        .handle(methods::START_SUBAGENT, params)
        .await
        .err()
        .expect("start must be rejected");
    assert!(err.to_string().contains("task too long"), "{err}");

    let mut params = start_params("run-1", PARENT);
    params["runId"] = serde_json::json!("r".repeat(201));
    let err = rig
        .core
        .rpc_service()
        .handle(methods::START_SUBAGENT, params)
        .await
        .err()
        .expect("start must be rejected");
    assert!(err.to_string().contains("runId too long"), "{err}");

    let mut params = start_params("run-1", PARENT);
    params["systemPrompt"] = serde_json::json!("p".repeat(70 * 1024));
    let err = rig
        .core
        .rpc_service()
        .handle(methods::START_SUBAGENT, params)
        .await
        .err()
        .expect("start must be rejected");
    assert!(err.to_string().contains("systemPrompt too large"), "{err}");

    // Optional model/thinking are bounded too.
    let mut params = start_params("run-1", PARENT);
    params["model"] = serde_json::json!("m".repeat(201));
    let err = rig
        .core
        .rpc_service()
        .handle(methods::START_SUBAGENT, params)
        .await
        .err()
        .expect("start must be rejected");
    assert!(err.to_string().contains("model invalid"), "{err}");

    let mut params = start_params("run-1", PARENT);
    params["thinking"] = serde_json::json!("t".repeat(33));
    let err = rig
        .core
        .rpc_service()
        .handle(methods::START_SUBAGENT, params)
        .await
        .err()
        .expect("start must be rejected");
    assert!(err.to_string().contains("thinking invalid"), "{err}");

    // No child row was minted by any rejected frame.
    assert!(
        rig.core
            .workspace
            .child_chats(PARENT)
            .expect("children list")
            .is_empty()
    );
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn start_subagent_refuses_a_parent_hosted_elsewhere() {
    let rig = assemble();
    rig.core
        .workspace
        .create_chat(PARENT, None, Some("remote-device"), None, None)
        .expect("parent chat");
    let err = start(&rig.core, "run-1", PARENT).await.unwrap_err();
    assert!(
        err.to_string().contains("not hosted on this device"),
        "{err}"
    );
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn watch_agent_events_replays_terminal_done() {
    let rig = assemble();
    rig.core
        .workspace
        .create_chat(PARENT, None, Some(rig.core.device_id.as_str()), None, None)
        .expect("parent chat");
    let child_id = start(&rig.core, "run-1", PARENT).await.expect("start ok");

    // The harness streams its fixed sequence immediately — wait for the child
    // run to settle (its session flips Idle after Done).
    support::wait_for(
        || {
            rig.core
                .sessions
                .session_status(&child_id)
                .is_some_and(|s| s.status == SessionStatus::Idle)
        },
        "child run to settle",
    )
    .await;

    // WatchAgentEvents replays from the journal: the stream must contain a
    // terminal Done whose result carries the child's final text.
    let reply = rig
        .core
        .rpc_service()
        .handle(
            methods::WATCH_AGENT_EVENTS,
            serde_json::json!({ "chatId": child_id }),
        )
        .await
        .expect("watch starts");
    let RpcReply::Stream(stream) = reply else {
        panic!("WatchAgentEvents must stream");
    };
    // The stream is live (never ends), so drain until the terminal Done.
    let mut stream = Box::pin(stream);
    let done = support::within("a replayed Done event", async {
        while let Some(item) = stream.next().await {
            if item.get("type").and_then(|t| t.as_str()) == Some("done") {
                return item;
            }
        }
        panic!("stream ended before a Done event");
    })
    .await;
    assert_eq!(
        done.get("result").and_then(|r| r.as_str()),
        Some("planner result text")
    );
    rig.core.shutdown().await;
}

/// A harness that records the `RunControls.host` it received (the engine's
/// child-env seam) so a test can assert the child run got the persisted
/// profile + chat identity, while the harness itself streams a quick Done.
fn capturing_harness(
    host: Arc<Mutex<Option<cypher_harness::RunHostContext>>>,
) -> support::TestHarness {
    support::TestHarness::new(HarnessId::Pi, "Capture", move |request, controls| {
        *host.lock().unwrap() = Some(controls.host);
        support::script(vec![
            child_started(&request.cwd),
            support::text("child output"),
            done_ok(),
        ])
    })
    .steering()
}

/// The engine builds the child run's `RunHostContext` from the persisted
/// `ChildChat` metadata (never from `RunRequest`): the child chat's run sees
/// its own chat id and the full child env (system prompt / tools / model /
/// channel), which the pi harness injects as env + CLI flags.
#[tokio::test(flavor = "multi_thread")]
async fn child_runs_receive_child_env_via_host_context() {
    let host = Arc::new(Mutex::new(None));
    let dir = tempfile::tempdir().unwrap();
    let core = engine(dir.path(), capturing_harness(host.clone()));
    core.workspace
        .create_chat(PARENT, None, Some(core.device_id.as_str()), None, None)
        .expect("parent chat");
    let child_id = start(&core, "run-1", PARENT).await.expect("start ok");
    support::wait_for(
        || host.lock().unwrap().is_some(),
        "child run to reach the harness",
    )
    .await;
    let received = host.lock().unwrap().clone().expect("host captured");
    assert_eq!(received.chat_id.as_deref(), Some(child_id.as_str()));
    let child_env = received
        .profile
        .child()
        .cloned()
        .expect("child env present");
    assert_eq!(child_env.system_prompt, "You are the planner.");
    assert_eq!(child_env.tools, vec!["read", "bash"]);
    assert_eq!(
        child_env.model.as_deref(),
        Some("anthropic/claude-sonnet-4")
    );
    // The messaging channel is engine-LOCAL: the initial run gets it from the
    // runtime map (registered by StartSubagent, never synced/persisted).
    assert_eq!(
        child_env.channel_root.as_deref(),
        Some("/tmp/pi-subagents-messages/abc")
    );
    assert_eq!(child_env.run_id, "run-1");
    assert_eq!(child_env.agent, "planner");
    assert_eq!(child_env.child_index, 0);
    assert!(
        child_env.read_only,
        "the run is held to the read-only profile"
    );
    // The channel is consumed at first dispatch (one-shot for the initial
    // run) — later child turns have no channel.
    assert!(
        core.sessions.remove_child_channel(&child_id).is_none(),
        "the local channel is consumed by the initial run"
    );
    core.shutdown().await;
}

/// A second concurrent planner messages as `planner#1a2b3c4d`: the initial
/// run's channel identity is that address, while the synced row (and so the
/// Inspector) keeps the agent name. The address is host-local like the channel
/// it names — it never reaches the row.
#[tokio::test(flavor = "multi_thread")]
async fn child_run_messages_under_its_address_but_the_row_keeps_the_agent() {
    let host = Arc::new(Mutex::new(None));
    let dir = tempfile::tempdir().unwrap();
    let core = engine(dir.path(), capturing_harness(host.clone()));
    core.workspace
        .create_chat(PARENT, None, Some(core.device_id.as_str()), None, None)
        .expect("parent chat");
    let mut params = start_params("run-2", PARENT);
    params["address"] = serde_json::Value::String("planner#1a2b3c4d".into());
    let reply = core
        .rpc_service()
        .handle(methods::START_SUBAGENT, params)
        .await
        .expect("start ok");
    let RpcReply::Value(value) = reply else {
        panic!("StartSubagent must be unary");
    };
    let child_id = value["childChatId"].as_str().expect("child id").to_owned();
    support::wait_for(
        || host.lock().unwrap().is_some(),
        "child run to reach the harness",
    )
    .await;
    let child_env = host
        .lock()
        .unwrap()
        .clone()
        .and_then(|h| h.profile.child().cloned())
        .expect("child env");
    assert_eq!(child_env.agent, "planner#1a2b3c4d");
    let row = core.workspace.chat(&child_id).expect("read").expect("row");
    assert_eq!(row.child.expect("metadata").agent, "planner");
    assert!(
        !serde_json::to_string(&row.title).unwrap().contains('#'),
        "the title names the agent, not the address"
    );
    core.shutdown().await;
}

/// ORPHAN RECOVERY: an existing child whose initial Run never made it into
/// the durable ledger (the crash gap between row creation and queueing, or a
/// child whose only run command was rejected/expired/cancelled) must be
/// recovered by a retried `StartSubagent` — the fresh local channel is
/// registered and exactly one initial Run is queued (never skipped as an
/// ordinary retry, never double-queued).
#[tokio::test(flavor = "multi_thread")]
async fn start_subagent_recovers_an_orphan_existing_child() {
    let host = Arc::new(Mutex::new(None));
    let dir = tempfile::tempdir().unwrap();
    let core = engine(dir.path(), capturing_harness(host.clone()));
    core.workspace
        .create_chat(
            PARENT,
            None,
            Some(core.device_id.as_str()),
            None,
            Some("/tmp".into()),
        )
        .expect("parent chat");
    let parent = core
        .workspace
        .chat(PARENT)
        .expect("read")
        .expect("parent exists");

    // The crash gap: the child row exists (a StartSubagent died between
    // create_child_chat and queue_command) but no initial Run was ever queued
    // — no Pending/Applied Run command, no dispatch evidence.
    let orphan = core
        .workspace
        .create_child_chat(
            &parent,
            "run-1",
            "planner",
            "Plan the panel",
            SubagentRunMode::Async,
            None,
            ChildAgentProfile {
                read_only: false,
                system_prompt: "You are the planner.".into(),
                tools: vec!["read".into()],
                model: None,
                thinking: None,
            },
            "planner · Plan the panel",
            None,
        )
        .expect("orphan row created");
    let orphan_id = orphan.id().to_string();

    // The retried StartSubagent sees the Existing row, finds NO initial-run
    // evidence, and recovers: reuses the orphan row, registers the fresh
    // local channel, and queues exactly one initial Run.
    let child_id = start(&core, "run-1", PARENT)
        .await
        .expect("orphan recovery start");
    assert_eq!(child_id, orphan_id, "recovery reuses the orphan row");

    // The recovered run dispatches with the freshly registered channel (the
    // crash-gap recovery must not lose the parent's message root).
    support::wait_for(
        || host.lock().unwrap().is_some(),
        "recovered run to reach the harness",
    )
    .await;
    let received = host.lock().unwrap().clone().expect("host captured");
    let child_env = received
        .profile
        .child()
        .cloned()
        .expect("child env present");
    assert_eq!(
        child_env.channel_root.as_deref(),
        Some("/tmp/pi-subagents-messages/abc")
    );
    assert_eq!(child_env.run_id, "run-1");

    // Exactly one initial Run was queued (recovery is not a duplicate).
    support::wait_for(
        || {
            core.sessions
                .session_status(&child_id)
                .is_some_and(|s| s.status == SessionStatus::Idle)
        },
        "recovered run to settle",
    )
    .await;
    let entries = core
        .doc_host
        .open(&child_id)
        .expect("doc open")
        .doc()
        .read_entries()
        .expect("entries");
    let user_entries = entries
        .iter()
        .filter(|e| e.role == cypher_doc::MessageRole::User)
        .count();
    assert_eq!(
        user_entries, 1,
        "orphan recovery queues exactly one initial run"
    );
    core.shutdown().await;
}

/// A LATER child turn (after the initial run consumed the channel — e.g. a
/// restart, or a queued follow-up command) keeps the persisted profile but
/// has NO messaging channel: the child runs `PI_SUBAGENT_ROLE=child` without
/// the channel env, so its messaging tools honestly report unavailable.
#[tokio::test(flavor = "multi_thread")]
async fn later_child_turn_has_no_messaging_channel() {
    // A harness that records EVERY run's host context (so the follow-up turn's
    // channel absence is asserted) and streams a quick Done per run.
    // Non-steerable so a follow-up command forces a FRESH run task (whose
    // host context is what this test inspects) instead of routing into the
    // parked session.
    let hosts = Arc::new(Mutex::new(Vec::new()));
    let recorded = hosts.clone();
    let harness =
        support::TestHarness::new(HarnessId::Pi, "Recording", move |request, controls| {
            recorded.lock().unwrap().push(controls.host.clone());
            support::script(vec![child_started(&request.cwd), done_ok()])
        });

    let dir = tempfile::tempdir().unwrap();
    let core = engine(dir.path(), harness);
    core.workspace
        .create_chat(PARENT, None, Some(core.device_id.as_str()), None, None)
        .expect("parent chat");
    let child_id = start(&core, "run-1", PARENT).await.expect("start ok");
    // Initial run settles (its channel was registered then consumed).
    support::wait_for(
        || {
            core.sessions
                .session_status(&child_id)
                .is_some_and(|s| s.status == SessionStatus::Idle)
        },
        "initial child run to settle",
    )
    .await;
    // Queue a SECOND normal run command (a later child turn).
    core.doc_host
        .queue_command(
            &child_id,
            cypher_doc::SessionCommandPayload::Run {
                request: cypher_proto::RunRequest {
                    prompt: "Follow-up turn".into(),
                    harness: Some(HarnessId::Pi),
                    model: None,
                    reasoning: None,
                    model_options: Default::default(),
                    cwd: "/tmp".into(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    auto_approve: false,
                    resume: None,
                    worktree: None,
                    attachments: Vec::new(),
                    pending_attachments: Vec::new(),
                },
                message_id: String::new(),

                agent_prompt: None,
            },
        )
        .expect("queue follow-up");
    support::wait_for(
        || hosts.lock().unwrap().len() >= 2,
        "the follow-up run to reach the harness",
    )
    .await;
    let recorded = hosts.lock().unwrap().clone();
    let first = recorded[0].profile.child().expect("first run child env");
    assert_eq!(
        first.channel_root.as_deref(),
        Some("/tmp/pi-subagents-messages/abc"),
        "the initial run carries the engine-local channel"
    );
    let second = recorded[1].profile.child().expect("second run child env");
    assert_eq!(
        second.channel_root, None,
        "a later child turn has NO messaging channel (profile only)"
    );
    assert_eq!(
        second.run_id, "run-1",
        "the persisted profile still applies"
    );
    assert_eq!(second.agent, "planner");
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn parent_delete_cascades_to_children() {
    let rig = assemble();
    rig.core
        .workspace
        .create_chat(PARENT, None, Some(rig.core.device_id.as_str()), None, None)
        .expect("parent chat");
    let child_id = start(&rig.core, "run-1", PARENT).await.expect("start ok");
    // Let the child run fully settle first: cascade deletion interrupts live
    // children best-effort, and a settled run is the clean (deterministic)
    // case — its terminal bookkeeping has landed before the row goes.
    support::wait_for(
        || {
            rig.core
                .sessions
                .session_status(&child_id)
                .is_some_and(|s| s.status == SessionStatus::Idle)
        },
        "child run to settle before cascade delete",
    )
    .await;

    let reply = rig
        .core
        .rpc_service()
        .handle(
            methods::MUTATE,
            serde_json::json!({ "op": "deleteChat", "chatId": PARENT }),
        )
        .await
        .expect("delete chat");
    let RpcReply::Value(_) = reply else {
        panic!("Mutate must be unary");
    };
    // Both rows are gone (child cascade), including the child's session row.
    // The child teardown is a spawned task, so wait for it to land.
    assert!(rig.core.workspace.chat(PARENT).expect("read").is_none());
    // The child teardown is a spawned task and interrupts a possibly-live
    // run first (settlement is bounded at ~3s), so wait generously.
    support::wait_for(
        || rig.core.workspace.chat(&child_id).expect("read").is_none(),
        "child row cascade delete",
    )
    .await;
    assert!(
        rig.core
            .workspace
            .read_sessions()
            .expect("sessions")
            .iter()
            .all(|s| s.chat_id != child_id)
    );
    rig.core.shutdown().await;
}

/// Child runs ask one question and finish with whatever they were answered;
/// the parent's run stays live until `release` fires.
struct AskingRig {
    core: EngineCore,
    _dir: tempfile::TempDir,
    /// What the child's question was answered with (`None` until it was).
    answered: Arc<Mutex<Option<Vec<cypher_proto::UserInputAnswer>>>>,
    release: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<AgentEvent>>>>,
}

fn asking_rig() -> AskingRig {
    let answered = Arc::new(Mutex::new(None));
    let release = Arc::new(Mutex::new(None));
    let (seen, parent_feed) = (answered.clone(), release.clone());
    let harness = support::TestHarness::new(HarnessId::Pi, "Asking", move |request, controls| {
        if controls.host.profile.child().is_none() && request.prompt != "delegate it" {
            // The auto-titler.
            return support::script(vec![done_ok()]);
        }
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let _ = tx.send(child_started(&request.cwd));
        if controls.host.profile.child().is_none() {
            // The parent: Working until the test ends its turn.
            *parent_feed.lock().unwrap() = Some(tx);
            return Ok(support::channel_stream(rx));
        }
        let seen = seen.clone();
        tokio::spawn(async move {
            let answer = (controls.request_input)(vec![cypher_proto::UserInputQuestion {
                id: "q1".into(),
                header: "Which layout?".into(),
                question: "Which layout?".into(),
                options: vec!["grid".into(), "list".into()],
                multi_select: false,
                permission: Some(cypher_proto::PermissionPrompt {
                    kind: cypher_proto::PermissionPromptKind::Access,
                    tool_call_id: Some("child-call".into()),
                    card: Some(sample_card()),
                }),
                asked_by: None,
            }]);
            let answers = answer.await.unwrap_or_default();
            *seen.lock().unwrap() = Some(answers);
            let _ = tx.send(support::text("child done"));
            let _ = tx.send(done_ok());
        });
        Ok(support::channel_stream(rx))
    })
    .steering();
    let dir = tempfile::tempdir().unwrap();
    let core = engine(dir.path(), harness);
    core.workspace
        .create_chat(PARENT, None, Some(core.device_id.as_str()), None, None)
        .expect("parent chat");
    AskingRig {
        core,
        _dir: dir,
        answered,
        release,
    }
}

fn pi_run(prompt: &str) -> cypher_doc::SessionCommandPayload {
    cypher_doc::SessionCommandPayload::Run {
        request: cypher_proto::RunRequest {
            harness: Some(HarnessId::Pi),
            ..support::run_request(prompt)
        },
        message_id: String::new(),
        agent_prompt: None,
    }
}

/// The open question in `chat`'s transcript: its request id and questions.
/// A permission card as the policy sends it (protocol/vectors/permission-card-v1.json,
/// the file tool's sensitive read): it rides the question wherever the question goes.
fn sample_card() -> cypher_proto::PermissionCard {
    let vectors: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../protocol/vectors/permission-card-v1.json"
    ))
    .unwrap();
    let row = vectors["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["permission"]["kind"] == "access")
        .expect("an access row");
    serde_json::from_value(row["permission"]["card"].clone()).unwrap()
}

/// The open question in `chat`, once it is fully written. `push_message`
/// writes an entry as several Loro operations and readers on other threads
/// can see it between them: an Input part whose question list is still
/// empty (seen here under load: `questions[0]` out of bounds). A forwarded
/// question always carries at least one.
fn open_question(
    core: &EngineCore,
    chat: &str,
) -> Option<(String, Vec<cypher_proto::UserInputQuestion>)> {
    support::entries(core, chat).iter().find_map(|e| {
        e.parts.iter().find_map(|p| match p {
            cypher_doc::MessagePart::Input {
                request_id,
                questions,
                resolved: false,
                ..
            } if !questions.is_empty() => Some((request_id.clone(), questions.clone())),
            _ => None,
        })
    })
}

fn has_resolved_question(core: &EngineCore, chat: &str) -> bool {
    support::entries(core, chat).iter().any(|e| {
        e.parts
            .iter()
            .any(|p| matches!(p, cypher_doc::MessagePart::Input { resolved: true, .. }))
    })
}

fn answer(label: &str) -> cypher_doc::SessionCommandPayload {
    cypher_doc::SessionCommandPayload::RespondInput {
        request_id: String::new(),
        answers: vec![cypher_proto::UserInputAnswer {
            question_id: "q1".into(),
            labels: vec![label.into()],
        }],
    }
}

fn answer_to(request_id: String, label: &str) -> cypher_doc::SessionCommandPayload {
    match answer(label) {
        cypher_doc::SessionCommandPayload::RespondInput { answers, .. } => {
            cypher_doc::SessionCommandPayload::RespondInput {
                request_id,
                answers,
            }
        }
        _ => unreachable!(),
    }
}

/// A subagent's question reaches the chat the user is in: it is asked in
/// the parent too (labelled with the agent), and the parent's answer is the
/// one the child receives.
#[tokio::test(flavor = "multi_thread")]
async fn child_question_is_forwarded_to_the_parent_and_answered_there() {
    let rig = asking_rig();
    let core = &rig.core;
    core.doc_host
        .queue_command(PARENT, pi_run("delegate it"))
        .expect("parent run");
    support::wait_for(
        || support::status(core, PARENT) == Some(SessionStatus::Working),
        "parent turn running",
    )
    .await;
    let child_id = start(core, "run-1", PARENT).await.expect("start ok");

    let (mirror_id, questions) =
        support::wait_for_some("forwarded question", || open_question(core, PARENT)).await;
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].asked_by.as_deref(), Some("planner"));
    assert_eq!(questions[0].options, ["grid", "list"]);
    let permission = questions[0]
        .permission
        .as_ref()
        .expect("still a permission prompt");
    assert_eq!(
        permission.tool_call_id, None,
        "the gated call lives in the child's transcript"
    );
    support::wait_for(
        || support::status(core, PARENT) == Some(SessionStatus::AwaitingInput),
        "parent awaiting input",
    )
    .await;
    let (child_request, _) =
        support::wait_for_some("child's own question", || open_question(core, &child_id)).await;
    assert_ne!(child_request, mirror_id);

    core.doc_host
        .queue_command(PARENT, answer_to(mirror_id, "list"))
        .expect("answer in parent");
    let answers =
        support::wait_for_some("child answered", || rig.answered.lock().unwrap().clone()).await;
    assert_eq!(answers[0].labels, ["list"]);
    support::wait_for(
        || {
            support::status(core, &child_id) == Some(SessionStatus::Idle)
                && has_resolved_question(core, PARENT)
                && has_resolved_question(core, &child_id)
                && support::status(core, PARENT) == Some(SessionStatus::Working)
        },
        "both questions resolved, parent working again",
    )
    .await;

    let feed = rig.release.lock().unwrap().take().expect("parent feed");
    let _ = feed.send(done_ok());
    support::wait_for(
        || support::status(core, PARENT) == Some(SessionStatus::Idle),
        "parent settles",
    )
    .await;
    core.shutdown().await;
}

/// Answered in the child chat instead, the question is withdrawn from the
/// parent: no stale card is left behind.
#[tokio::test(flavor = "multi_thread")]
async fn answering_in_the_child_retires_the_parent_copy() {
    let rig = asking_rig();
    let core = &rig.core;
    core.doc_host
        .queue_command(PARENT, pi_run("delegate it"))
        .expect("parent run");
    support::wait_for(
        || support::status(core, PARENT) == Some(SessionStatus::Working),
        "parent turn running",
    )
    .await;
    let child_id = start(core, "run-1", PARENT).await.expect("start ok");
    support::wait_for_some("forwarded question", || open_question(core, PARENT)).await;
    let (child_request, _) =
        support::wait_for_some("child's own question", || open_question(core, &child_id)).await;

    core.doc_host
        .queue_command(&child_id, answer_to(child_request, "grid"))
        .expect("answer in child");
    let answers =
        support::wait_for_some("child answered", || rig.answered.lock().unwrap().clone()).await;
    assert_eq!(answers[0].labels, ["grid"]);
    support::wait_for(
        || {
            open_question(core, PARENT).is_none()
                && has_resolved_question(core, PARENT)
                && support::status(core, PARENT) == Some(SessionStatus::Working)
        },
        "parent copy retired",
    )
    .await;

    let feed = rig.release.lock().unwrap().take().expect("parent feed");
    let _ = feed.send(done_ok());
    core.shutdown().await;
}

/// A background subagent usually asks after the parent's turn is over:
/// the question is forwarded all the same, shows the parent as awaiting
/// input, and the parent settles back to idle once it is answered there.
#[tokio::test(flavor = "multi_thread")]
async fn a_parent_between_turns_still_gets_the_question() {
    let rig = asking_rig();
    let core = &rig.core;
    core.doc_host
        .queue_command(PARENT, pi_run("delegate it"))
        .expect("parent run");
    // Working lands before the run task reaches the harness, so wait for
    // the parent's feed too.
    support::wait_for(
        || {
            support::status(core, PARENT) == Some(SessionStatus::Working)
                && rig.release.lock().unwrap().is_some()
        },
        "parent turn running",
    )
    .await;
    // The parent's turn ends before the subagent starts asking.
    let feed = rig.release.lock().unwrap().take().expect("parent feed");
    let _ = feed.send(done_ok());
    support::wait_for(
        || support::status(core, PARENT) == Some(SessionStatus::Idle),
        "parent turn over",
    )
    .await;

    let child_id = start(core, "run-1", PARENT).await.expect("start ok");
    let (mirror_id, questions) =
        support::wait_for_some("forwarded question", || open_question(core, PARENT)).await;
    assert_eq!(questions[0].asked_by.as_deref(), Some("planner"));
    support::wait_for(
        || support::status(core, PARENT) == Some(SessionStatus::AwaitingInput),
        "parent awaiting input",
    )
    .await;

    core.doc_host
        .queue_command(PARENT, answer_to(mirror_id, "grid"))
        .expect("answer in parent");
    let answers =
        support::wait_for_some("child answered", || rig.answered.lock().unwrap().clone()).await;
    assert_eq!(answers[0].labels, ["grid"]);
    support::wait_for(
        || {
            open_question(core, PARENT).is_none()
                && has_resolved_question(core, PARENT)
                && support::status(core, PARENT) == Some(SessionStatus::Idle)
                && support::status(core, &child_id) == Some(SessionStatus::Idle)
        },
        "parent back to idle, child done",
    )
    .await;
    core.shutdown().await;
}

/// The parent's turn ending while a forwarded question is open neither
/// closes the question nor drops the awaiting-input status.
#[tokio::test(flavor = "multi_thread")]
async fn the_parent_turn_ending_keeps_the_question_open() {
    let rig = asking_rig();
    let core = &rig.core;
    core.doc_host
        .queue_command(PARENT, pi_run("delegate it"))
        .expect("parent run");
    support::wait_for(
        || support::status(core, PARENT) == Some(SessionStatus::Working),
        "parent turn running",
    )
    .await;
    let child_id = start(core, "run-1", PARENT).await.expect("start ok");
    let (mirror_id, _) =
        support::wait_for_some("forwarded question", || open_question(core, PARENT)).await;

    let feed = rig.release.lock().unwrap().take().expect("parent feed");
    let _ = feed.send(support::text("started the planner"));
    let _ = feed.send(done_ok());
    support::wait_for(
        || support::complete_assistant_count(core, PARENT) >= 2,
        "parent turn settled",
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        open_question(core, PARENT).map(|(id, _)| id),
        Some(mirror_id.clone()),
        "the question outlives the parent's turn"
    );
    assert_eq!(
        support::status(core, PARENT),
        Some(SessionStatus::AwaitingInput)
    );

    core.doc_host
        .queue_command(PARENT, answer_to(mirror_id, "list"))
        .expect("answer in parent");
    let answers =
        support::wait_for_some("child answered", || rig.answered.lock().unwrap().clone()).await;
    assert_eq!(answers[0].labels, ["list"]);
    support::wait_for(
        || {
            support::status(core, PARENT) == Some(SessionStatus::Idle)
                && support::status(core, &child_id) == Some(SessionStatus::Idle)
        },
        "parent back to idle",
    )
    .await;
    core.shutdown().await;
}

fn local_parent(rig: &support::Rig) {
    rig.core
        .workspace
        .create_chat(
            PARENT,
            None,
            Some(rig.core.device_id.as_str()),
            None,
            Some("/tmp/repo".into()),
        )
        .expect("parent chat");
}

async fn agent_call(
    rig: &support::Rig,
    method: &str,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    rig.core.agent_rpc_service().handle(method, params).await
}

/// The agent socket reaches subagents on this device and nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_socket_serves_only_local_subagent_calls() {
    let rig = assemble();
    local_parent(&rig);

    let reply = agent_call(&rig, methods::START_SUBAGENT, start_params("run-a", PARENT))
        .await
        .expect("agents start subagents");
    let RpcReply::Value(value) = reply else {
        panic!("StartSubagent must be unary");
    };
    let child = value["childChatId"].as_str().unwrap().to_owned();

    let interrupt = serde_json::json!({ "chatId": child, "command": { "kind": "interrupt" } });
    agent_call(&rig, methods::QUEUE_COMMAND, interrupt)
        .await
        .expect("agents steer their own children");
    assert!(
        agent_call(
            &rig,
            methods::WATCH_AGENT_EVENTS,
            serde_json::json!({ "chatId": child })
        )
        .await
        .is_ok()
    );

    // The parent is an ordinary chat, not a subagent: no prompts into it.
    let into_parent = serde_json::json!({ "chatId": PARENT, "command": { "kind": "interrupt" } });
    let err = agent_call(&rig, methods::QUEUE_COMMAND, into_parent)
        .await
        .err()
        .expect("an ordinary chat is refused");
    assert!(
        err.to_string().contains("subagent chats on this device"),
        "{err}"
    );
    assert!(
        agent_call(
            &rig,
            methods::WATCH_AGENT_EVENTS,
            serde_json::json!({ "chatId": PARENT })
        )
        .await
        .is_err()
    );

    // Never another device, whatever the method.
    let mut remote = start_params("run-b", PARENT);
    remote["targetDeviceId"] = "remote-device".into();
    let err = agent_call(&rig, methods::START_SUBAGENT, remote)
        .await
        .err()
        .expect("a device-addressed call is refused");
    assert!(err.to_string().contains("other devices"), "{err}");

    for method in [
        methods::OPEN_TERMINAL,
        methods::WRITE_WORKSPACE_FILE,
        methods::SET_PI_PERMISSION_SETTINGS,
        methods::INSTALL_PI_PACKAGE,
        methods::APPLY_UPDATE,
        methods::MUTATE,
        methods::RETRY_COMMAND,
        methods::STOP_ENGINE,
    ] {
        assert!(
            matches!(
                agent_call(&rig, method, serde_json::json!({})).await,
                Err(RpcError::UnknownMethod(_))
            ),
            "{method} must not be served to agents"
        );
    }
}

/// docs/design/plan-asks.md, case d′: an async subagent asks after its
/// parent's run has ended (the parent's persistent session parks when its
/// turn is done and is reaped 30 minutes later). The question is mirrored
/// into the parent, and the parent's row carries it (`asking`) while it is
/// open, so it reads as asking however old the row gets: nothing has to
/// heartbeat it. The child's question is the plan's through the parent
/// either way (`ChatTree::question`). Answered from the parent (Needs you),
/// the answer reaches the subagent and both rows stop asking.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_forwarded_into_an_ended_parent_stays_asking() {
    use cypher_proto::view::{
        ChatTree, Indicator, SESSION_STALE_MS, effective_indicator, plan_question,
    };

    let rig = asking_rig();
    let core = &rig.core;
    core.doc_host
        .queue_command(PARENT, pi_run("delegate it"))
        .expect("parent run");
    support::wait_for(
        || {
            support::status(core, PARENT) == Some(SessionStatus::Working)
                && rig.release.lock().unwrap().is_some()
        },
        "parent turn running",
    )
    .await;
    // The turn ends and the harness stream closes: the parent's run is gone,
    // as after the idle reaper.
    let feed = rig.release.lock().unwrap().take().expect("parent feed");
    let _ = feed.send(done_ok());
    drop(feed);
    support::wait_for(
        || {
            support::status(core, PARENT) == Some(SessionStatus::Idle)
                && !core.sessions.has_run(PARENT)
        },
        "parent run ended",
    )
    .await;

    let child_id = start(core, "run-1", PARENT).await.expect("start ok");
    let (mirror_id, mirrored) =
        support::wait_for_some("forwarded question", || open_question(core, PARENT)).await;
    // The permission card rides the question into its mirror in the root's doc (what
    // Needs you and the phone read, docs/design/permission-card.md §2).
    let card = |questions: &[cypher_proto::UserInputQuestion]| {
        questions[0]
            .permission
            .as_ref()
            .and_then(|prompt| prompt.card.clone())
    };
    // The mirror names the subagent in the card's "Requested by" field (its header
    // never does): the root's copy is the child's card with the agent named once.
    let mut named = sample_card();
    named.name_requester("planner");
    assert_eq!(card(&mirrored), Some(named));
    support::wait_for(
        || {
            core.sessions
                .session_status(PARENT)
                .is_some_and(|s| s.status == SessionStatus::AwaitingInput && s.asking.is_some())
        },
        "parent held at awaiting input, with the question on its row",
    )
    .await;
    let parent = core.sessions.session_status(PARENT).expect("parent row");
    let ask = parent.asking.clone().expect("asking");
    assert_eq!(ask.request_id, mirror_id);
    assert_eq!(ask.from_chat_id.as_deref(), Some(child_id.as_str()));
    assert_eq!(ask.asked_by.as_deref(), Some("planner"));
    assert_eq!(
        ask.permission,
        Some(cypher_proto::PermissionPromptKind::Access)
    );
    // The durable row (what every other device reads) carries it too.
    let durable = core
        .workspace
        .read_sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.chat_id == PARENT)
        .expect("durable parent row");
    assert_eq!(
        durable.asking.as_ref().map(|a| &a.request_id),
        Some(&mirror_id)
    );

    // Read long after the row was last written, as a client would once
    // nothing heartbeats it: still asking.
    let later = parent.updated_at + chrono::Duration::milliseconds(SESSION_STALE_MS * 40);
    assert_eq!(
        effective_indicator(Some(&parent), later),
        Indicator::AwaitingInput
    );
    let chats = core.workspace.read_chats().unwrap();
    let tree = ChatTree::new(&chats);
    let rows = core.workspace.read_sessions().unwrap();
    let q = plan_question(
        &tree,
        PARENT,
        |id| rows.iter().find(|r| r.chat_id == id),
        |_| true,
        later,
    )
    .expect("a plan question under the step session");
    assert_eq!(q.chat_id, PARENT, "the mirror in the parent answers for it");
    // The child's own row carries its own question, not a mirror.
    let child = core.sessions.session_status(&child_id).expect("child row");
    let child_ask = child.asking.expect("child asking");
    assert_eq!(child_ask.from_chat_id, None);

    // Answered from the parent (what Needs you sends): the subagent gets it.
    core.doc_host
        .queue_command(PARENT, answer_to(mirror_id, "list"))
        .expect("answer in parent");
    let answers =
        support::wait_for_some("child answered", || rig.answered.lock().unwrap().clone()).await;
    assert_eq!(answers[0].labels, ["list"]);
    support::wait_for(
        || {
            let rows = core.workspace.read_sessions().unwrap();
            has_resolved_question(core, PARENT)
                && rows.iter().all(|r| r.asking.is_none())
                && support::status(core, PARENT) == Some(SessionStatus::Idle)
        },
        "question resolved; neither row asks; parent back to idle",
    )
    .await;
    core.shutdown().await;
}

/// docs/design/plan-asks.md, case e2 (and e1's own half): the engine died
/// with a subagent's question mirrored into a step session and its own
/// question open. The mirror's forward was memory, so the subagent can never
/// get an answer: boot recovery resolves it and ends the awaiting-input
/// hold. The session's own question stays open (answerable through the
/// dead-run fallback) and stays on its row.
#[tokio::test(flavor = "multi_thread")]
async fn boot_recovery_resolves_dead_mirrors_and_keeps_own_questions() {
    let rig = asking_rig();
    let core = &rig.core;
    let question = |asked_by: Option<&str>| cypher_proto::UserInputQuestion {
        id: "q1".into(),
        header: "Which?".into(),
        question: "Which layout?".into(),
        options: vec!["grid".into(), "list".into()],
        multi_select: false,
        permission: None,
        asked_by: asked_by.map(Into::into),
    };
    let handle = core.doc_host.open(PARENT).expect("parent doc");
    for (id, asked_by) in [("own-1", None), ("mirror-1", Some("planner"))] {
        let mut entry = support::message_entry(
            &format!("msg-{id}"),
            cypher_doc::MessageRole::Assistant,
            "",
            "dev-a",
            Some(cypher_doc::MessageStatus::Complete),
        );
        entry.parts = vec![cypher_doc::MessagePart::Input {
            id: id.into(),
            request_id: id.into(),
            questions: vec![question(asked_by)],
            resolved: false,
            answers: None,
        }];
        handle.doc().push_message(&entry).expect("push question");
    }
    // The row the previous engine left: held at awaiting input on the mirror.
    let device = core.workspace.device_id().to_string();
    let row = cypher_proto::Session {
        chat_id: PARENT.into(),
        device_id: device,
        status: SessionStatus::AwaitingInput,
        started_at: None,
        updated_at: chrono::Utc::now() - chrono::Duration::minutes(30),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: Some(cypher_proto::SessionAsk {
            request_id: "mirror-1".into(),
            asked_at: 1,
            permission: None,
            tone: None,
            asked_by: Some("planner".into()),
            from_chat_id: Some("gone-child".into()),
            goal: None,
        }),
    };
    core.workspace.record_session(&row);

    let fixed = core
        .sessions
        .recover_open_questions(&Default::default())
        .expect("recovery");
    assert_eq!(fixed, 1);
    let parts: Vec<(String, bool)> = support::entries(core, PARENT)
        .iter()
        .flat_map(|e| e.parts.iter())
        .filter_map(|p| match p {
            cypher_doc::MessagePart::Input {
                request_id,
                resolved,
                ..
            } => Some((request_id.clone(), *resolved)),
            _ => None,
        })
        .collect();
    assert_eq!(
        parts,
        vec![("own-1".into(), false), ("mirror-1".into(), true)]
    );
    let row = core
        .workspace
        .read_sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.chat_id == PARENT)
        .expect("parent row");
    assert_eq!(row.status, SessionStatus::Idle);
    assert_eq!(row.asking.map(|a| a.request_id).as_deref(), Some("own-1"));
    core.shutdown().await;
}

/// docs/design/plan-asks.md, case h: a second subagent asks while the
/// parent already shows the first one's question. The status stays awaiting
/// input, but the row's `asking` moves to the newest question (a real row
/// write, so it is reported); answering it falls back to the older one, and
/// the last answer clears it.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_question_moves_the_row_to_the_newest() {
    let rig = asking_rig();
    let core = &rig.core;
    core.doc_host
        .queue_command(PARENT, pi_run("delegate it"))
        .expect("parent run");
    support::wait_for(
        || support::status(core, PARENT) == Some(SessionStatus::Working),
        "parent turn running",
    )
    .await;
    let asking = || {
        core.sessions
            .session_status(PARENT)
            .and_then(|s| s.asking)
            .map(|a| (a.request_id, a.from_chat_id))
    };
    let first_child = start(core, "run-1", PARENT).await.expect("start ok");
    let (first, _) = support::wait_for_some("first question", &asking).await;
    let second_child = start(core, "run-2", PARENT).await.expect("start ok");
    let (second, from) = support::wait_for_some("second question", || {
        asking().filter(|(id, _)| *id != first)
    })
    .await;
    assert_eq!(from.as_deref(), Some(second_child.as_str()));
    assert_eq!(
        support::status(core, PARENT),
        Some(SessionStatus::AwaitingInput)
    );

    core.doc_host
        .queue_command(PARENT, answer_to(second, "grid"))
        .expect("answer the newest");
    support::wait_for(
        || asking() == Some((first.clone(), Some(first_child.clone()))),
        "the row falls back to the older question",
    )
    .await;
    core.doc_host
        .queue_command(PARENT, answer_to(first, "list"))
        .expect("answer the first");
    support::wait_for(
        || asking().is_none() && support::status(core, PARENT) == Some(SessionStatus::Working),
        "no question left; the parent's own run shows again",
    )
    .await;
    core.shutdown().await;
}

/// docs/design/runtimes.md §15.12: a subagent started with no model (neither
/// the call nor its profile names one) ran on Pi's default model. It inherits
/// its Pi parent's model, as it inherits the parent's effort and level; a
/// named model still wins.
#[tokio::test(flavor = "multi_thread")]
async fn a_child_with_no_model_runs_its_pi_parents_model() {
    let runs: Arc<Mutex<Vec<cypher_proto::RunRequest>>> = Arc::default();
    let log = runs.clone();
    let harness = support::TestHarness::new(HarnessId::Pi, "Record", move |request, _| {
        log.lock().unwrap().push(request.clone());
        support::script(vec![child_started(&request.cwd), done_ok()])
    })
    .steering();
    let dir = tempfile::tempdir().unwrap();
    let core = engine(dir.path(), harness);
    core.workspace
        .create_chat(
            PARENT,
            None,
            Some(core.device_id.as_str()),
            Some(cypher_proto::ChatConfig {
                harness: HarnessId::Pi,
                model: Some("openai/gpt-5.5".into()),
                reasoning: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                computer_use: None,
            }),
            Some("/tmp/repo".into()),
        )
        .expect("parent chat");
    let mut params = start_params("run-unnamed", PARENT);
    params.as_object_mut().unwrap().remove("model");
    let reply = core
        .rpc_service()
        .handle(methods::START_SUBAGENT, params)
        .await
        .expect("StartSubagent");
    let RpcReply::Value(value) = reply else {
        panic!("StartSubagent must be unary");
    };
    let child_id = value["childChatId"].as_str().unwrap().to_owned();
    support::wait_for(|| !runs.lock().unwrap().is_empty(), "the child's run").await;
    let run = runs.lock().unwrap()[0].clone();
    assert_eq!(run.harness, Some(HarnessId::Pi));
    assert_eq!(
        run.model.as_deref(),
        Some("openai/gpt-5.5"),
        "the parent's model"
    );
    let child = core.workspace.chat(&child_id).unwrap().unwrap();
    let config = child.config.clone().unwrap();
    assert_eq!(
        (config.harness, config.model.as_deref()),
        (HarnessId::Pi, Some("openai/gpt-5.5")),
        "the chip shows it"
    );
    assert!(!child.is_claude_native());
    assert_eq!(
        child.child.unwrap().profile.model,
        None,
        "the profile as asked"
    );

    // A named model still wins.
    child_id_with_named_model(&core, &runs).await;
    core.shutdown().await;
}

async fn child_id_with_named_model(
    core: &EngineCore,
    runs: &Arc<Mutex<Vec<cypher_proto::RunRequest>>>,
) {
    start(core, "run-named", PARENT).await.expect("start ok");
    support::wait_for(|| runs.lock().unwrap().len() > 1, "the second child's run").await;
    assert_eq!(
        runs.lock().unwrap()[1].model.as_deref(),
        Some("anthropic/claude-sonnet-4")
    );
}
