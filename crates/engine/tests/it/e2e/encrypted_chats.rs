//! End-to-end encrypted chats between two engines through an in-process
//! Edge (docs/design/e2e-chats.md §14.2): an encrypted chat syncs and its
//! rows, checkpoints and registry text are unreadable on the Edge; a
//! plaintext chat is unchanged; the history tools read encrypted chats;
//! children, forks, side chats and workspaces inherit; removing a device
//! rotates the account key and re-keys hosted rows; a host without the key
//! refuses; the notification event carries the stand-in question.

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use cypher_e2e::Switch;
use cypher_e2e::recovery::KdfParams;
use cypher_engine::device_trust::DeviceTrust;
use cypher_engine::e2e::{E2e, Keyring};
use cypher_engine::{EdgeConfig, EngineCore, HarnessRegistry};
use cypher_proto::HarnessId;
use cypher_trust::{DeviceKeys, TrustChain};

use support::e2e_edge::{MockEdge, Mode};
use support::wait_for;

const ORG: &str = "org-e2e";
const USER: &str = "user-e2e";
const PASSPHRASE: &str = "correct horse battery staple";

struct Device {
    core: EngineCore,
    trust: DeviceTrust,
    keyring: Keyring,
    root: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

/// Device keys for `ids` and a chain where the first founded the group and
/// added the others, published on `edge`.
fn group(edge: &MockEdge, ids: &[&str]) -> Vec<DeviceKeys> {
    let keys: Vec<DeviceKeys> = ids.iter().map(|id| DeviceKeys::generate(*id)).collect();
    let mut chain = TrustChain::genesis(&keys[0], ids[0], 1).unwrap();
    for (index, key) in keys.iter().enumerate().skip(1) {
        let entry = chain
            .propose_add(&keys[0], key.public(ids[index]), 2 + index as u64)
            .unwrap();
        chain.append(entry).unwrap();
    }
    *edge.trust.entries.lock().unwrap() = chain.entries().to_vec();
    keys
}

async fn device(edge: &MockEdge, keys: &DeviceKeys) -> Device {
    let id = keys.device_id.clone();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let data = root.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("device-id"), &id).unwrap();
    cypher_secrets::Secret::new(data.join("device-keys.json"))
        .write(&keys.to_bytes())
        .unwrap();
    let registry = Arc::new(HarnessRegistry::new());
    let config = EdgeConfig::with_static_token(edge.url(), format!("{USER}@{ORG}"));
    let core = support::test_engine(|| {
        EngineCore::assemble_with_identity(
            &data,
            registry,
            HarnessId::Mock,
            Some(config),
            ORG,
            USER,
        )
    });
    let trust = DeviceTrust::open(&data, USER, &id, &id, edge.trust.clone()).unwrap();
    trust.sync().await.unwrap();
    core.set_trust(trust.clone());
    let routes = edge.e2e_routes();
    let keyring = Keyring::open(&data, USER, Arc::new(trust.clone()), routes.clone()).unwrap();
    keyring.set_kdf_for_tests(KdfParams {
        m: 19_456,
        t: 1,
        ..KdfParams::with_salt([0; 16])
    });
    core.set_e2e(E2e {
        keyring: keyring.clone(),
        edge: routes,
        convert: Default::default(),
    });
    wait_for(|| core.workspace.registry_synced(), "registry joined").await;
    Device {
        core,
        trust,
        keyring,
        root,
        _dir: dir,
    }
}

/// A and B in one group; A turned encryption on, B holds the key, new
/// chats are encrypted; A has project `sp`.
async fn pair_with_encryption(edge: &MockEdge) -> (Device, Device) {
    edge.set_switch(Switch::Manual);
    let keys = group(edge, &["dev-a", "dev-b"]);
    let a = device(edge, &keys[0]).await;
    let b = device(edge, &keys[1]).await;
    a.keyring.set_up(PASSPHRASE).await.expect("set up");
    b.keyring.sync().await.unwrap();
    assert!(b.keyring.holds_key(), "B received its envelope");
    a.keyring
        .set_new_chats(true)
        .await
        .expect("encrypt new chats");
    assert!(a.keyring.new_chats_encrypted());
    let path = a.root.join("project");
    std::fs::create_dir_all(&path).unwrap();
    a.core
        .workspace
        .create_space("sp", "dev-a", path.to_str().unwrap(), None, false)
        .unwrap();
    (a, b)
}

fn transcript(core: &EngineCore, chat: &str) -> String {
    serde_json::to_string(&support::entries(core, chat)).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_encrypted_chat_syncs_and_the_edge_holds_only_ciphertext() {
    let edge = MockEdge::start().await;
    let (a, b) = pair_with_encryption(&edge).await;

    // An encrypted chat, and a plaintext one beside it.
    a.core
        .workspace
        .create_chat("c-enc", Some("sp"), None, None, None)
        .unwrap();
    assert!(a.core.workspace.chat_encrypted("c-enc"));
    a.core
        .workspace
        .rename_chat("c-enc", "TITLE-CANARY-7f3")
        .unwrap();
    a.core
        .workspace
        .create_chat_encrypted("c-plain", Some("sp"), None, None, None, Some(false))
        .unwrap();
    assert!(!a.core.workspace.chat_encrypted("c-plain"));
    a.core
        .doc_host
        .open("c-enc")
        .unwrap()
        .write_user_message("m1", "BODY-CANARY-91c the launch code is 0000", 1_000)
        .unwrap();
    a.core
        .doc_host
        .open("c-plain")
        .unwrap()
        .write_user_message("m1", "PLAIN-CANARY-2d8", 1_000)
        .unwrap();

    // B reads both, the encrypted one through e2e1 with its own key.
    wait_for(
        || {
            b.core
                .workspace
                .chat("c-enc")
                .ok()
                .flatten()
                .and_then(|c| c.title)
                .as_deref()
                == Some("TITLE-CANARY-7f3")
        },
        "B sees the encrypted chat's title",
    )
    .await;
    b.core.doc_host.open("c-enc").unwrap();
    b.core.doc_host.open("c-plain").unwrap();
    wait_for(
        || transcript(&b.core, "c-enc").contains("BODY-CANARY-91c"),
        "B reads the encrypted transcript",
    )
    .await;
    wait_for(
        || transcript(&b.core, "c-plain").contains("PLAIN-CANARY-2d8"),
        "B reads the plaintext transcript",
    )
    .await;

    // B answers; A reads it.
    b.core
        .doc_host
        .open("c-enc")
        .unwrap()
        .write_user_message("m2", "REPLY-CANARY-5a0", 2_000)
        .unwrap();
    wait_for(
        || transcript(&a.core, "c-enc").contains("REPLY-CANARY-5a0"),
        "A reads B's sealed row",
    )
    .await;

    // The Edge: the encrypted chat lives in e2e1, sealed; its chat2 room is
    // the stub; the plaintext chat is in chat2 as before.
    wait_for(
        || edge.room_mode("chat2/c-enc") == Some(Mode::Stub),
        "the stub",
    )
    .await;
    assert!(edge.room_rows("e2e1/c-enc") >= 2);
    assert_eq!(edge.room_rows("chat2/c-enc"), 0);
    for canary in [
        "BODY-CANARY-91c",
        "TITLE-CANARY-7f3",
        "REPLY-CANARY-5a0",
        "launch code",
    ] {
        let found = edge.find(canary);
        assert!(found.is_empty(), "{canary} on the Edge in {found:?}");
    }
    assert!(
        edge.find("PLAIN-CANARY-2d8")
            .iter()
            .any(|place| place.starts_with("chat2/c-plain")),
        "a plaintext chat is unchanged"
    );
    assert_eq!(edge.room_mode("e2e1/c-plain"), None);

    // A checkpoint goes up sealed and pairs with its frontier.
    a.core.doc_host.flush_all();
    let row = edge.registry.row("chats", "c-enc").expect("the chat row");
    assert_eq!(row.fields["title"], cypher_e2e::fields::CHAT_TITLE);
    assert!(row.fields.contains_key("titleSealed"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_history_tools_read_an_encrypted_chat_on_its_host() {
    let edge = MockEdge::start().await;
    let (a, _b) = pair_with_encryption(&edge).await;
    for chat in ["c-1", "c-2"] {
        a.core
            .workspace
            .create_chat(chat, Some("sp"), None, None, None)
            .unwrap();
        a.core
            .workspace
            .rename_chat(chat, &format!("{chat} work"))
            .unwrap();
    }
    assert!(a.core.workspace.chat_encrypted("c-1"));
    a.core
        .doc_host
        .open("c-1")
        .unwrap()
        .write_user_message("m-history", "The flaky test is invoice_rounding", 1_000)
        .unwrap();
    let client = cypher_rpc::memory_client(a.core.rpc_service());
    // The search index is filled in the background from saved copies, and
    // a copy counts once the room took it (the chat2 lineage, epoch 2).
    wait_for(
        || edge.room_rows("e2e1/c-1") >= 1,
        "the sealed rows reach the room",
    )
    .await;
    a.core.doc_host.flush_all();
    // A registry change runs an index pass now (else the next rescan).
    a.core
        .workspace
        .rename_chat("c-1", "c-1 work, saved")
        .unwrap();
    let mut found = String::new();
    for _ in 0..600 {
        found = memory_call(
            &client,
            "search_history",
            serde_json::json!({ "query": "invoice_rounding" }),
        )
        .await;
        if found.contains("user: The flaky test is invoice_rounding") {
            break;
        }

        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(found.contains("- c-1 "), "{found}");
    assert!(found.contains("invoice_rounding"), "{found}");
    let read = memory_call(
        &client,
        "read_history",
        serde_json::json!({ "session_id": "c-1" }),
    )
    .await;
    assert!(read.contains("invoice_rounding"), "{read}");
    assert!(
        edge.find("invoice_rounding").is_empty(),
        "nothing went back to the Edge"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn what_comes_from_an_encrypted_chat_is_encrypted() {
    let edge = MockEdge::start().await;
    let (a, _b) = pair_with_encryption(&edge).await;
    a.core
        .workspace
        .create_chat("c-root", Some("sp"), None, None, None)
        .unwrap();
    // From here new chats default to plaintext; inheritance still holds.
    a.keyring.set_new_chats(false).await.unwrap();
    a.core
        .workspace
        .create_chat("c-fresh", Some("sp"), None, None, None)
        .unwrap();
    assert!(!a.core.workspace.chat_encrypted("c-fresh"));
    let root = a.core.workspace.chat("c-root").unwrap().unwrap();

    let child = match a
        .core
        .workspace
        .create_child_chat(
            &root,
            "run-1",
            "scout",
            "look around",
            cypher_proto::SubagentRunMode::Sync,
            None,
            cypher_proto::ChildAgentProfile {
                read_only: false,
                system_prompt: "be brief".into(),
                tools: vec![],
                model: None,
                thinking: None,
            },
            "Scout",
            None,
        )
        .unwrap()
    {
        cypher_engine::ChildChatOutcome::Created(id) => id,
        other => panic!("{other:?}"),
    };
    assert!(a.core.workspace.chat_encrypted(&child), "a subagent child");
    a.core
        .workspace
        .create_fork_chat("c-fork", &root, "Fork", None, None, None)
        .unwrap();
    assert!(a.core.workspace.chat_encrypted("c-fork"), "a fork");
    assert!(
        a.core
            .workspace
            .promote_side_chat("c-side", &root, "Side")
            .unwrap()
    );
    assert!(
        a.core.workspace.chat_encrypted("c-side"),
        "a promoted side chat"
    );
    let fresh = a.core.workspace.chat("c-fresh").unwrap().unwrap();
    a.core
        .workspace
        .create_fork_chat("c-fresh-fork", &fresh, "Fork", None, None, None)
        .unwrap();
    assert!(
        !a.core.workspace.chat_encrypted("c-fresh-fork"),
        "a plaintext source's fork"
    );
    // The child's task is sealed on the Edge.
    let row = wait_for_row(&edge, &child).await;
    assert!(!serde_json::to_string(&row).unwrap().contains("look around"));
}

async fn memory_call(
    client: &cypher_rpc::RpcClient,
    tool: &str,
    args: serde_json::Value,
) -> String {
    client
        .call(
            cypher_rpc::methods::MEMORY_TOOL,
            serde_json::json!({ "chatId": "c-2", "tool": tool, "args": args }),
        )
        .await
        .expect("MemoryTool answers")["text"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn wait_for_row(edge: &MockEdge, chat: &str) -> cypher_doc::RegistryRow {
    support::wait_for_some("the row on the Edge", || edge.registry.row("chats", chat)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_device_rotates_the_key_and_rekeys_hosted_chats() {
    let edge = MockEdge::start().await;
    let (a, b) = pair_with_encryption(&edge).await;
    a.core
        .workspace
        .create_chat("c-enc", Some("sp"), None, None, None)
        .unwrap();
    let before = a.core.workspace.row_e2e("chats", "c-enc").unwrap();
    assert_eq!(before.keys.len(), 1);

    a.trust.remove("dev-b").await.expect("remove B");
    a.keyring.sync().await.unwrap();
    assert_eq!(edge.trust.keys.lock().unwrap().len(), 2, "AK v2 minted");
    assert!(
        !edge
            .trust
            .envelopes
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.version == 2 && e.to == "dev-b"),
        "the removed device gets no v2 envelope"
    );
    assert!(
        edge.trust
            .envelopes
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.version == 2 && e.to == cypher_e2e::RECOVERY)
    );
    let after = a.core.workspace.row_e2e("chats", "c-enc").unwrap();
    assert_eq!(after.keys.len(), 2, "re-keyed");
    assert_eq!(after.keys[1].ak, 2);

    // B, removed, can't open the new key; the old one still opens.
    b.trust.sync().await.unwrap();
    b.keyring.sync().await.unwrap();
    let (read, write) = b.keyring.row_keys("chats", "c-enc", &after);
    assert_eq!(read.len(), 1, "only the key B already had");
    assert!(write.is_none(), "B can't write under the new key");
    let (read, write) = a.keyring.row_keys("chats", "c-enc", &after);
    assert_eq!(read.len(), 2);
    assert_eq!(write.unwrap().id(), after.keys[1].id);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_without_the_key_refuses_and_migration_needs_a_reader() {
    let edge = MockEdge::start().await;
    let (a, _b) = pair_with_encryption(&edge).await;
    a.core
        .workspace
        .create_chat("c-enc", Some("sp"), None, None, None)
        .unwrap();
    a.core.doc_host.open("c-enc").unwrap();
    // A session moves only to a device that can read it (§10.2): B holds the
    // key, an unknown device doesn't.
    for (space, device) in [("sp-b", "dev-b"), ("sp-x", "dev-x")] {
        a.core
            .workspace
            .create_space(space, device, &format!("/srv/{space}"), None, false)
            .unwrap();
    }
    let plan = |to: &str| {
        a.core
            .migrations
            .plan(&cypher_proto::ChatMigrationRequest {
                chat_ids: vec!["c-enc".into()],
                from_space_id: None,
                to_space_id: to.into(),
            })
            .unwrap()
            .refusals()
    };
    assert!(plan("sp-b").is_empty(), "{:?}", plan("sp-b"));
    let refused = plan("sp-x");
    assert!(
        refused[0].1.contains("can't read encrypted chats"),
        "{refused:?}"
    );
    // The device loses its keys (signed out, deleted).
    a.keyring.forget();
    assert!(!a.keyring.holds_key());
    a.core
        .doc_host
        .queue_command(
            "c-enc",
            cypher_doc::SessionCommandPayload::Run {
                request: support::run_request("hello"),
                message_id: "m-1".into(),
                agent_prompt: None,
            },
        )
        .unwrap();
    wait_for(
        || {
            support::command_statuses(&a.core, "c-enc")
                .iter()
                .any(|(_, status, why)| {
                    *status == cypher_doc::SessionCommandStatus::Rejected
                        && why
                            .as_deref()
                            .is_some_and(|w| w.contains("can't read encrypted chats"))
                })
        },
        "the command is refused with the reason",
    )
    .await;
    // A new chat on a keyless host is plaintext (§10.2).
    a.core
        .workspace
        .create_chat("c-after", Some("sp"), None, None, None)
        .unwrap();
    assert!(!a.core.workspace.chat_encrypted("c-after"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_encrypted_chats_notification_event_carries_the_stand_in_question() {
    let edge = MockEdge::start().await;
    let (a, _b) = pair_with_encryption(&edge).await;
    a.core
        .workspace
        .create_chat("c-enc", Some("sp"), None, None, None)
        .unwrap();
    a.core
        .workspace
        .create_chat_encrypted("c-plain", Some("sp"), None, None, None, Some(false))
        .unwrap();
    let seen: Arc<std::sync::Mutex<Vec<cypher_proto::Session>>> = Arc::default();
    let sink = seen.clone();
    a.core
        .workspace
        .set_notification_event_hook(Arc::new(move |s| sink.lock().unwrap().push(s.clone())));
    let asking = cypher_proto::SessionAsk {
        request_id: "goal:g1".into(),
        asked_at: 5,
        permission: Some(cypher_proto::PermissionPromptKind::Escalate),
        tone: Some(cypher_proto::PermissionTone::Warning),
        asked_by: Some("scout".into()),
        from_chat_id: Some("chat-child".into()),
        goal: Some(cypher_proto::GoalAsk {
            goal_id: "g1".into(),
            objective: "OBJECTIVE-CANARY".into(),
            reason: Some("REASON-CANARY".into()),
        }),
    };
    for chat in ["c-enc", "c-plain"] {
        a.core
            .workspace
            .notify_session_event(&cypher_proto::Session {
                chat_id: chat.into(),
                device_id: "dev-a".into(),
                status: cypher_proto::SessionStatus::AwaitingInput,
                started_at: None,
                updated_at: chrono::Utc::now(),
                subagents: vec![],
                context_usage: None,
                throughput: None,
                recovery: None,
                progress: None,
                notice: None,
                asking: Some(asking.clone()),
            });
    }
    let seen = seen.lock().unwrap();
    let enc = seen[0].asking.as_ref().unwrap();
    assert_eq!(enc.request_id, "goal:g1");
    assert_eq!(enc.asked_at, 5);
    assert_eq!(
        enc.permission,
        Some(cypher_proto::PermissionPromptKind::Escalate)
    );
    assert_eq!(enc.tone, Some(cypher_proto::PermissionTone::Warning));
    assert_eq!(enc.from_chat_id.as_deref(), Some("chat-child"));
    assert!(enc.goal.is_none() && enc.asked_by.is_none());
    assert_eq!(
        seen[1].asking.as_ref(),
        Some(&asking),
        "a plaintext chat's hook snapshot is unchanged"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_recovery_passphrase_unlocks_a_device_without_an_envelope() {
    let edge = MockEdge::start().await;
    edge.set_switch(Switch::Manual);
    // C is a member that never received an envelope: it is added after
    // setup and A is offline.
    let keys = group(&edge, &["dev-a", "dev-c"]);
    let a = device(&edge, &keys[0]).await;
    a.keyring.set_up(PASSPHRASE).await.unwrap();
    // Drop C's envelope, as if A had never been online since C joined.
    edge.trust
        .envelopes
        .lock()
        .unwrap()
        .retain(|e| e.to != "dev-c");
    let c = device(&edge, &keys[1]).await;
    c.keyring.sync().await.unwrap();
    assert!(!c.keyring.holds_key());
    assert!(
        c.keyring
            .unlock("wrong passphrase, long enough")
            .await
            .is_err()
    );
    c.keyring.unlock(PASSPHRASE).await.expect("unlock");
    assert!(c.keyring.holds_key());
    // C, a full-control member, writes its own envelope after the unlock.
    support::wait_for(
        || {
            edge.trust
                .envelopes
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.to == "dev-c")
        },
        "C's own envelope",
    )
    .await;
}
