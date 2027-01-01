//! Integration: two `EngineCore`s (distinct data dirs + device ids) sharing one
//! per-org workspace doc.
//!
//! The in-memory bridge below stands in for the edge room: it cross-imports Loro
//! updates (`export(updates)`) between the two engines' workspace docs on a timer,
//! which is exactly what `RoomClient` + the SessionRoom DO do over the wire. A live
//! variant against a real edge runs behind `#[ignore]` (CYPHER_EDGE_WS, like
//! cypher-sync's edge_convergence test).

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use cypher_doc::{
    CommandBasedOn, SessionCommandEntry, SessionCommandPayload, SessionCommandStatus,
};
use cypher_engine::{EngineCore, HarnessRegistry};
use cypher_harness::Harness;
use cypher_proto::{ChatConfig, HarnessId, RunRequest, SandboxLevel, SessionStatus};
use cypher_rpc::methods;

use support::{run_request, wait_for};

const VIEWER: &str = "viewer-device";

/// Scripted harness: emits SessionStarted + text + Done with a per-event delay (so
/// `Working` is observable across the bridge).
fn scripted_harness(harness: HarnessId, text: &'static str, delay: Duration) -> Arc<dyn Harness> {
    let harness = support::TestHarness::new(harness, "Scripted", move |_, _| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let script = vec![
                support::session_started(harness, "scripted-1", "/tmp", "hs-1", "a-1"),
                support::text(text),
                support::done("hs-1"),
            ];
            for event in script {
                if tx.send(event).is_err() {
                    return;
                }
                tokio::time::sleep(delay).await;
            }
        });
        Ok(support::channel_stream(rx))
    })
    .reasoning(&[]);
    Arc::new(harness)
}

fn registry() -> Arc<HarnessRegistry> {
    let registry = HarnessRegistry::new();
    registry.register(scripted_harness(
        HarnessId::Mock,
        "Hello",
        Duration::from_millis(60),
    ));
    registry.register(scripted_harness(
        HarnessId::Pi,
        "From pi",
        Duration::from_millis(10),
    ));
    Arc::new(registry)
}

/// The in-process room: an in-memory registry server speaking the DO's JSON
/// WS protocol (what the RegistryRoom DO does over the wire), with both
/// engines' hosts wired to it via the test seam.
async fn bridge(
    a: &EngineCore,
    b: &EngineCore,
) -> cypher_sync::registry::mock_server::MockRegistryServer {
    let server = cypher_sync::registry::mock_server::MockRegistryServer::start().await;
    a.workspace.connect_registry_url(&server.url());
    b.workspace.connect_registry_url(&server.url());
    server
}

/// Queue a run command into a chat doc the way a remote viewer would (ledger rule 1).
fn queue_run(core: &EngineCore, chat_id: &str, command_id: &str, message_id: &str) {
    queue_run_with(
        core,
        chat_id,
        command_id,
        message_id,
        run_request("go do it"),
    );
}

fn queue_run_with(
    core: &EngineCore,
    chat_id: &str,
    command_id: &str,
    message_id: &str,
    request: RunRequest,
) {
    let handle = core.doc_host.open(chat_id).expect("open chat");
    let now = chrono::Utc::now().timestamp_millis();
    handle
        .doc()
        .queue_command(&SessionCommandEntry {
            id: command_id.into(),
            payload: SessionCommandPayload::Run {
                request,
                message_id: message_id.into(),

                agent_prompt: None,
            },
            issued_by: VIEWER.into(),
            issued_at: now,
            based_on: None::<CommandBasedOn>,
            expires_at: None,
            status: SessionCommandStatus::Pending,
            resolution: None,
            sent_at: None,
            dismissed: false,
            author: None,
            forwarded_from: None,
        })
        .expect("queue command");
}

#[tokio::test]
async fn two_engines_share_a_workspace() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = support::assemble_device(dir_a.path(), "dev-a", registry());
    let b = support::assemble_device(dir_b.path(), "dev-b", registry());
    let link = bridge(&a, &b).await;

    // Device rows from BOTH engines appear on both sides.
    for core in [&a, &b] {
        wait_for(
            || {
                let ids: Vec<String> = core
                    .workspace
                    .read_devices()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|d| d.id)
                    .collect();
                ids == ["dev-a", "dev-b"]
            },
            "both device rows",
        )
        .await;
    }

    // CreateSpace + CreateChat on A (Mutate over the real RPC surface), hosted
    // by dev-a via the space.
    let client_a = cypher_rpc::memory_client(a.rpc_service());
    let client_b = cypher_rpc::memory_client(b.rpc_service());
    client_a
        .call(
            methods::MUTATE,
            serde_json::json!({
                "op": "createSpace", "spaceId": "space-1", "deviceId": "dev-a", "path": "/tmp"
            }),
        )
        .await
        .expect("create space");
    client_a
        .call(
            methods::MUTATE,
            serde_json::json!({
                "op": "createChat", "chatId": "chat-1", "spaceId": "space-1"
            }),
        )
        .await
        .expect("create chat");
    // The space row crosses to B alongside the chat row.
    wait_for(
        || {
            b.workspace
                .read_spaces()
                .unwrap_or_default()
                .iter()
                .any(|s| s.id == "space-1" && s.device_id == "dev-a" && s.path == "/tmp")
        },
        "space row on B",
    )
    .await;
    wait_for(
        || b.workspace.chat("chat-1").ok().flatten().is_some(),
        "chat row on B",
    )
    .await;

    // Run on A: B's workspace view shows the session Working, then Idle.
    queue_run(&a, "chat-1", "cmd-run-1", "m-1");
    let b_status = |wanted: SessionStatus| {
        let ws = b.workspace.clone();
        move || {
            ws.read_sessions()
                .unwrap_or_default()
                .iter()
                .any(|s| s.chat_id == "chat-1" && s.device_id == "dev-a" && s.status == wanted)
        }
    };
    wait_for(b_status(SessionStatus::Working), "Working on B").await;
    wait_for(b_status(SessionStatus::Idle), "Idle on B").await;

    // Sidebar freshness crossed too: the chat row's preview settles on the
    // assistant's final text (first-120-chars policy).
    wait_for(
        || {
            b.workspace
                .chat("chat-1")
                .ok()
                .flatten()
                .and_then(|c| c.last_message_preview)
                .as_deref()
                == Some("Hello")
        },
        "assistant preview on B",
    )
    .await;

    // Rename + archive from B (LWW from any device) become visible on A.
    client_b
        .call(
            methods::MUTATE,
            serde_json::json!({ "op": "renameChat", "chatId": "chat-1", "title": "Renamed from B" }),
        )
        .await
        .expect("rename chat");
    client_b
        .call(
            methods::MUTATE,
            serde_json::json!({ "op": "setChatArchived", "chatId": "chat-1", "archived": true }),
        )
        .await
        .expect("archive chat");
    wait_for(
        || {
            a.workspace
                .chat("chat-1")
                .ok()
                .flatten()
                .is_some_and(|c| c.title.as_deref() == Some("Renamed from B") && c.archived)
        },
        "rename + archive on A",
    )
    .await;

    // Device rename from B visible on A.
    client_b
        .call(
            methods::MUTATE,
            serde_json::json!({ "op": "renameDevice", "deviceId": "dev-b", "name": "B's VPS" }),
        )
        .await
        .expect("rename device");
    wait_for(
        || {
            a.workspace
                .read_devices()
                .unwrap_or_default()
                .iter()
                .any(|d| d.id == "dev-b" && d.name == "B's VPS")
        },
        "device rename on A",
    )
    .await;

    drop(link);
    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn claim_on_first_command_creates_the_chat_row() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = support::assemble_device(dir_a.path(), "dev-a", registry());
    let b = support::assemble_device(dir_b.path(), "dev-b", registry());
    let link = bridge(&a, &b).await;

    // No CreateChat: the first run command claims the chat under A's device id.
    queue_run(&a, "chat-claimed", "cmd-claim-1", "m-1");
    wait_for(
        || {
            b.workspace
                .chat("chat-claimed")
                .ok()
                .flatten()
                .is_some_and(|c| c.device_id == "dev-a" && c.cwd.as_deref() == Some("/tmp"))
        },
        "claimed chat row on B",
    )
    .await;

    drop(link);
    a.shutdown().await;
    b.shutdown().await;
}

/// A first command whose cwd is a linked WORKTREE must attribute the chat to
/// the parent checkout's space — claiming at the worktree path minted a
/// phantom sidebar space named after the worktree folder.
#[tokio::test]
async fn claim_resolves_a_worktree_cwd_to_the_repo_root_space() {
    let dir = tempfile::tempdir().unwrap();
    let core = support::assemble_device(dir.path(), "dev-a", registry());
    let client = cypher_rpc::memory_client(core.rpc_service());

    // A checkout with a linked worktree — fs layout only; the claim path
    // reads `.git` without spawning git.
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path().join("proj");
    let wt = repo.path().join("clever-ember");
    std::fs::create_dir_all(root.join(".git/worktrees/clever-ember")).unwrap();
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(
        wt.join(".git"),
        format!(
            "gitdir: {}\n",
            root.join(".git/worktrees/clever-ember").display()
        ),
    )
    .unwrap();

    // The project's space already exists (the normal state — sessions are
    // created FROM a space).
    client
        .call(
            methods::MUTATE,
            serde_json::json!({
                "op": "createSpace", "spaceId": "space-proj", "deviceId": "dev-a",
                "path": root.to_string_lossy(),
            }),
        )
        .await
        .expect("create space");

    let request = RunRequest {
        cwd: wt.to_string_lossy().into_owned(),
        ..run_request("go do it")
    };
    queue_run_with(&core, "chat-wt", "cmd-wt-1", "m-1", request);
    wait_for(
        || {
            core.workspace
                .chat("chat-wt")
                .ok()
                .flatten()
                .is_some_and(|c| c.space_id.as_deref() == Some("space-proj"))
        },
        "worktree chat attributed to the project space",
    )
    .await;
    let spaces = core.workspace.read_spaces().unwrap_or_default();
    assert_eq!(
        spaces.len(),
        1,
        "no phantom space for the worktree: {spaces:?}"
    );
    core.shutdown().await;
}

/// The claimed row records the harness the run actually dispatched on (the
/// request carries the picked harness) — without it the sidebar renders no
/// harness glyph and later dispatches silently fall back to the default.
#[tokio::test]
async fn claimed_chat_row_records_the_run_harness() {
    let dir = tempfile::tempdir().unwrap();
    let core = support::assemble_device(dir.path(), "dev-a", registry());

    let request = RunRequest {
        harness: Some(HarnessId::Pi),
        ..run_request("go do it")
    };
    queue_run_with(&core, "chat-glyph", "cmd-glyph-1", "m-1", request);
    wait_for(
        || {
            core.workspace
                .chat("chat-glyph")
                .ok()
                .flatten()
                .and_then(|c| c.config)
                .is_some_and(|c| c.harness == HarnessId::Pi)
        },
        "claimed row carries the dispatched harness",
    )
    .await;
    core.shutdown().await;
}

#[tokio::test]
async fn non_host_engine_leaves_remote_chats_commands_alone() {
    let dir_a = tempfile::tempdir().unwrap();
    let a = support::assemble_device(dir_a.path(), "dev-a", registry());

    // The workspace says dev-b hosts this chat (via its dev-b space); a run
    // command in A's local copy of the session doc must NOT execute on A
    // (is_host gating).
    a.workspace
        .create_space("space-remote", "dev-b", "/tmp/remote", None, false)
        .expect("create remote space row");
    a.workspace
        .create_chat("chat-remote", Some("space-remote"), None, None, None)
        .expect("create remote-hosted chat row");
    queue_run(&a, "chat-remote", "cmd-remote-1", "m-1");

    // A drain pass after the queue: it must leave a chat it doesn't host alone.
    a.doc_host.drain_now("chat-remote").await.unwrap();
    let handle = a.doc_host.open("chat-remote").expect("open chat");
    let commands = handle.doc().read_commands().expect("read commands");
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0].status,
        SessionCommandStatus::Pending,
        "command must stay pending"
    );
    let entries = handle.doc().read_entries().expect("read entries");
    assert!(
        entries.is_empty(),
        "non-host must not write entries: {entries:#?}"
    );
    assert!(a.sessions.session_status("chat-remote").is_none());

    a.shutdown().await;
}

#[tokio::test]
async fn chat_config_selects_the_run_harness() {
    let dir_a = tempfile::tempdir().unwrap();
    let a = support::assemble_device(dir_a.path(), "dev-a", registry()); // default harness = Mock ("Hello")

    a.workspace
        .create_space("space-cfg", "dev-a", "/tmp/cfg", None, false)
        .expect("create space");
    a.workspace
        .create_chat(
            "chat-cfg",
            Some("space-cfg"),
            None,
            Some(ChatConfig {
                harness: HarnessId::Pi,
                model: None,
                reasoning: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                computer_use: None,
            }),
            None,
        )
        .expect("create configured chat");
    queue_run(&a, "chat-cfg", "cmd-cfg-1", "m-1");

    // The configured harness (Pi, "From pi") ran — not the default Mock.
    let handle = a.doc_host.open("chat-cfg").expect("open chat");
    wait_for(
        || {
            handle.doc().read_entries().unwrap_or_default().iter().any(|e| {
                e.parts.iter().any(
                    |p| matches!(p, cypher_doc::MessagePart::Text { text, .. } if text == "From pi"),
                )
            })
        },
        "configured-harness output",
    )
    .await;

    a.shutdown().await;
}

/// Deterministic end-to-end mirror of the live-edge convergence test against
/// the in-process `MockEdge`, configured with a `ws://` origin via
/// `EdgeConfig::with_static_token` (the same path `CYPHER_EDGE_WS=ws://…`
/// takes). Proves `EdgeConfig` URL normalization and `reconcile_own_device()`
/// room nudging converge two engines' device rows and cross-device renames
/// immediately on boot.
#[tokio::test]
async fn two_edge_engines_announce_and_converge_over_ws_origin() {
    use cypher_engine::EdgeConfig;

    let edge = support::e2e_edge::MockEdge::start().await;
    let ws_base = edge.url().replacen("http://", "ws://", 1);
    let org = "org-ws-origin";

    let assemble = |dir: &std::path::Path, device_id: &str| {
        std::fs::create_dir_all(dir).expect("create data dir");
        std::fs::write(dir.join("device-id"), device_id).expect("write device id");
        let cfg = Some(EdgeConfig::with_static_token(
            ws_base.clone(),
            format!("alice@{org}"),
        ));
        support::test_engine(|| {
            EngineCore::assemble_with_identity(dir, registry(), HarnessId::Mock, cfg, org, "alice")
        })
    };

    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = assemble(dir_a.path(), "dev-edge-a");
    let b = assemble(dir_b.path(), "dev-edge-b");

    for core in [&a, &b] {
        wait_for(
            || {
                let ids: Vec<String> = core
                    .workspace
                    .read_devices()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|d| d.id)
                    .collect();
                ids == ["dev-edge-a", "dev-edge-b"]
            },
            "both edge-configured device rows converged",
        )
        .await;
    }

    b.workspace
        .rename_device("dev-edge-a", "renamed over ws origin")
        .expect("rename");
    wait_for(
        || {
            a.workspace
                .read_devices()
                .unwrap_or_default()
                .iter()
                .any(|d| d.id == "dev-edge-a" && d.name == "renamed over ws origin")
        },
        "device rename converged",
    )
    .await;

    a.shutdown().await;
    b.shutdown().await;
}

/// Live-edge variant: the same convergence through a real workspace room. Requires
/// the TS edge (`wrangler dev` in `apps/edge/` with AUTH_MODE=dev):
///
/// ```sh
/// CYPHER_EDGE_WS=ws://127.0.0.1:8787 cargo test -p cypher-engine -- --ignored
/// ```
#[tokio::test]
#[ignore = "requires a live edge: set CYPHER_EDGE_WS (e.g. ws://127.0.0.1:8787)"]
async fn two_engines_converge_through_a_real_workspace_room() {
    use cypher_engine::EdgeConfig;

    let base = cypher_env::var("EDGE_WS")
        .expect("set CYPHER_EDGE_WS to the edge origin, e.g. ws://127.0.0.1:8787");
    let org = format!("org-{}", uuid::Uuid::new_v4().simple());

    let assemble_live = |dir: &std::path::Path, device_id: &str, user: &str| {
        std::fs::create_dir_all(dir).expect("create data dir");
        std::fs::write(dir.join("device-id"), device_id).expect("write device id");
        // Dev-mode bearer `user@org` carries the org claim the workspace route checks.
        let edge = Some(EdgeConfig::with_static_token(
            base.clone(),
            format!("{user}@{org}"),
        ));
        support::test_engine(|| {
            EngineCore::assemble_with_identity(dir, registry(), HarnessId::Mock, edge, &org, user)
        })
    };

    // Workspace docs are per-user (`ws3/{org}/{user}`): convergence is across
    // ONE user's devices — two engines, same user, different device ids.
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = assemble_live(dir_a.path(), "dev-live-a", "alice");
    let b = assemble_live(dir_b.path(), "dev-live-b", "alice");

    // Both device rows converge through the real room.
    for core in [&a, &b] {
        wait_for(
            || {
                let ids: Vec<String> = core
                    .workspace
                    .read_devices()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|d| d.id)
                    .collect();
                ids == ["dev-live-a", "dev-live-b"]
            },
            "both device rows through the edge",
        )
        .await;
    }

    // A rename from B lands on A.
    b.workspace
        .rename_device("dev-live-a", "renamed by b")
        .expect("rename");
    wait_for(
        || {
            a.workspace
                .read_devices()
                .unwrap_or_default()
                .iter()
                .any(|d| d.id == "dev-live-a" && d.name == "renamed by b")
        },
        "device rename through the edge",
    )
    .await;

    a.shutdown().await;
    b.shutdown().await;
}

/// Chain-head pushes (T1, docs/design/do-cost.md): the registry session's
/// join, its `state.trust` and later `trust` frames reach device trust
/// through the workspace host's trust hook — including a hook set after the
/// join, and a room that never reports a head (an older Worker).
#[tokio::test]
async fn registry_session_reports_chain_heads_to_the_trust_hook() {
    use cypher_engine::device_trust::RegistryTrust;
    let record = |core: &EngineCore| {
        let seen = Arc::new(std::sync::Mutex::new(Vec::<RegistryTrust>::new()));
        let sink = seen.clone();
        core.workspace
            .set_trust_hook(Arc::new(move |signal| sink.lock().unwrap().push(signal)));
        seen
    };
    let has = |seen: &std::sync::Mutex<Vec<RegistryTrust>>, signal: RegistryTrust| {
        seen.lock().unwrap().contains(&signal)
    };

    let dir = tempfile::tempdir().unwrap();
    let core = support::assemble_device(dir.path(), "dev-a", registry());
    let server = cypher_sync::registry::mock_server::MockRegistryServer::start().await;
    server.set_trust_head(Some(2));
    core.workspace.connect_registry_url(&server.url());
    wait_for(|| core.workspace.registry_synced(), "joined").await;
    // Set after the join: the current session is reported at once.
    let seen = record(&core);
    wait_for(|| has(&seen, RegistryTrust::Head(2)), "head from state").await;
    server.push_trust_head(3);
    wait_for(|| has(&seen, RegistryTrust::Head(3)), "pushed head").await;

    // An older Worker: joined, but never a head.
    let old_dir = tempfile::tempdir().unwrap();
    let old = support::assemble_device(old_dir.path(), "dev-b", registry());
    let seen_old = record(&old);
    let old_server = cypher_sync::registry::mock_server::MockRegistryServer::start().await;
    old.workspace.connect_registry_url(&old_server.url());
    wait_for(|| has(&seen_old, RegistryTrust::Joined), "joined old room").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !seen_old
            .lock()
            .unwrap()
            .iter()
            .any(|s| matches!(s, RegistryTrust::Head(_))),
        "{:?}",
        seen_old.lock().unwrap()
    );
}

#[tokio::test]
async fn registry_session_reports_e2e_heads_to_the_e2e_hook() {
    use cypher_engine::e2e::RegistryE2e;
    use cypher_sync::E2eHead;
    let record = |core: &EngineCore| {
        let seen = Arc::new(std::sync::Mutex::new(Vec::<RegistryE2e>::new()));
        let sink = seen.clone();
        core.workspace
            .set_e2e_hook(Arc::new(move |signal| sink.lock().unwrap().push(signal)));
        seen
    };
    let has = |seen: &std::sync::Mutex<Vec<RegistryE2e>>, signal: RegistryE2e| {
        seen.lock().unwrap().contains(&signal)
    };

    let head1 = E2eHead {
        keys: 2,
        recovery_rev: 1,
        policy_rev: 3,
        rev: 6,
    };
    let head2 = E2eHead {
        keys: 3,
        recovery_rev: 1,
        policy_rev: 3,
        rev: 7,
    };
    let dir = tempfile::tempdir().unwrap();
    let core = support::assemble_device(dir.path(), "dev-a", registry());
    let server = cypher_sync::registry::mock_server::MockRegistryServer::start().await;
    server.set_trust_head(Some(2));
    server.set_trust_e2e_head(Some(head1));
    core.workspace.connect_registry_url(&server.url());
    wait_for(|| core.workspace.registry_synced(), "joined").await;
    // Set after the join: report_trust_session() replays the current e2e head at once.
    let seen = record(&core);
    wait_for(
        || has(&seen, RegistryE2e::Head(head1)),
        "e2e head from state",
    )
    .await;
    server.push_trust_e2e_head(3, head2);
    wait_for(|| has(&seen, RegistryE2e::Head(head2)), "pushed e2e head").await;

    // A legacy Worker (trust head without e2e): reports Joined, never Head.
    let old_dir = tempfile::tempdir().unwrap();
    let old = support::assemble_device(old_dir.path(), "dev-b", registry());
    let seen_old = record(&old);
    let old_server = cypher_sync::registry::mock_server::MockRegistryServer::start().await;
    old_server.set_trust_head(Some(2));
    old.workspace.connect_registry_url(&old_server.url());
    wait_for(|| has(&seen_old, RegistryE2e::Joined), "joined legacy room").await;
    assert!(
        !seen_old
            .lock()
            .unwrap()
            .iter()
            .any(|s| matches!(s, RegistryE2e::Head(_))),
        "{:?}",
        seen_old.lock().unwrap()
    );
}

/// A child of `parent` on `core` (a subagent's chat row), its id.
fn child_of(core: &EngineCore, parent: &str, run: &str) -> String {
    let parent = core.workspace.chat(parent).unwrap().expect("parent row");
    core.workspace
        .create_child_chat(
            &parent,
            run,
            "planner",
            "Plan the panel",
            cypher_proto::SubagentRunMode::Async,
            None,
            cypher_proto::ChildAgentProfile {
                read_only: false,
                system_prompt: "You are the planner.".into(),
                tools: Vec::new(),
                model: None,
                thinking: None,
            },
            "planner · Plan the panel",
            None,
        )
        .expect("child row")
        .id()
        .to_string()
}

/// docs/design/cloud-delete.md §2: deleting a chat removes it and every chat
/// below it (subagents of subagents), on every device. Afterwards a run on
/// another device that still writes to one of them (its claim on the next
/// command or message) brings none back: a chat's tombstone is final.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_chat_and_its_descendants_stay_deleted_everywhere() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let a = support::assemble_device(dir_a.path(), "dev-a", registry());
    let b = support::assemble_device(dir_b.path(), "dev-b", registry());
    let link = bridge(&a, &b).await;
    let client_a = cypher_rpc::memory_client(a.rpc_service());
    for params in [
        serde_json::json!({
            "op": "createSpace", "spaceId": "space-1", "deviceId": "dev-a", "path": "/tmp"
        }),
        serde_json::json!({ "op": "createChat", "chatId": "parent", "spaceId": "space-1" }),
        serde_json::json!({ "op": "createChat", "chatId": "bystander", "spaceId": "space-1" }),
    ] {
        client_a
            .call(methods::MUTATE, params)
            .await
            .expect("mutate");
    }
    let child = child_of(&a, "parent", "run-1");
    let grandchild = child_of(&a, &child, "run-2");
    let great = child_of(&a, &grandchild, "run-3");
    let tree = ["parent".to_string(), child, grandchild, great];
    let has = |core: &EngineCore, id: &str| core.workspace.chat(id).unwrap().is_some();
    wait_for(
        || tree.iter().all(|id| has(&b, id)) && has(&b, "bystander"),
        "B has the tree",
    )
    .await;

    client_a
        .call(
            methods::MUTATE,
            serde_json::json!({ "op": "deleteChat", "chatId": "parent" }),
        )
        .await
        .expect("deleteChat");
    // One batch: every row of the tree is gone at once, here and on B.
    let gone_on = |core: &EngineCore| tree.iter().all(|id| !has(core, id));
    assert!(gone_on(&a), "A deleted the whole tree in the call");
    wait_for(|| gone_on(&b), "B sees the whole tree deleted").await;
    assert!(has(&a, "bystander") && has(&b, "bystander"));
    for id in &tree {
        let row = link.row("chats", id).expect("a tombstone on the server");
        assert!(row.deleted, "{id} deleted on the server");
    }

    // B still runs a subagent of the tree and a turn of the parent: their
    // writes claim the chats again (a command, a persisted message).
    for id in [&tree[0], &tree[2]] {
        b.workspace.claim_chat(id, Some("/tmp")).unwrap();
    }
    // Something after them in B's queue: once A has it, B's claims landed.
    b.workspace
        .rename_chat("bystander", "after the claims")
        .unwrap();
    wait_for(
        || {
            a.workspace
                .chat("bystander")
                .unwrap()
                .is_some_and(|c| c.title.as_deref() == Some("after the claims"))
        },
        "B's later write reaches A",
    )
    .await;
    assert!(gone_on(&a), "nothing came back on A");
    assert!(gone_on(&b), "nothing came back on B");
    for id in &tree {
        assert!(link.row("chats", id).unwrap().deleted, "{id} on the server");
    }
    drop(link);
    a.shutdown().await;
    b.shutdown().await;
}
