//! Boot recovery against encrypted chats (docs/design/e2e-chats.md §6): the
//! engine's boot recovery runs before the key ring is attached (and a key
//! may open later still, or never). What it writes to an encrypted chat's
//! session row must reach the other devices: a cleared question, progress
//! or notice is cleared there too, a value waits for the key instead of
//! being dropped, and a row it can't read is never written back from its
//! stand-ins.

use crate::support;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use cypher_e2e::Switch;
use cypher_e2e::recovery::KdfParams;
use cypher_engine::device_trust::DeviceTrust;
use cypher_engine::e2e::{E2e, Keyring};
use cypher_engine::{EdgeConfig, EngineCore, HarnessRegistry};
use cypher_proto::{HarnessId, Session, SessionAsk, SessionStatus, SubagentRun, SubagentRunStatus};
use cypher_trust::{DeviceKeys, TrustChain};

use support::e2e_edge::MockEdge;
use support::wait_for;

const ORG: &str = "org-e2e";
const USER: &str = "user-e2e";
const PASSPHRASE: &str = "correct horse battery staple";
const CHAT: &str = "c-enc";

struct Device {
    core: EngineCore,
    keyring: Keyring,
    root: std::path::PathBuf,
}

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

/// An engine for `keys` at `root` (reopened after a shutdown, as a
/// restart). As in the app, the key ring is attached after the core is
/// assembled, so after its boot recovery. `sync_keys`: fetch the key ring
/// from the Edge before attaching it (the app's first sync), else attach it
/// as it is on disk.
async fn device_at(edge: &MockEdge, keys: &DeviceKeys, root: &Path, sync_keys: bool) -> Device {
    let id = keys.device_id.clone();
    let data = root.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("device-id"), &id).unwrap();
    cypher_secrets::Secret::new(data.join("device-keys.json"))
        .write(&keys.to_bytes())
        .unwrap();
    let registry = Arc::new(HarnessRegistry::new());
    let config =
        EdgeConfig::with_static_token(edge.url(), format!("{USER}@{ORG}")).with_device(&id);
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
    let keyring = Keyring::open(&data, USER, Arc::new(trust), routes.clone()).unwrap();
    keyring.set_kdf_for_tests(KdfParams {
        m: 19_456,
        t: 1,
        ..KdfParams::with_salt([0; 16])
    });
    wait_for(|| core.workspace.registry_synced(), "registry joined").await;
    if sync_keys {
        let _ = keyring.sync().await;
    }
    core.set_e2e(E2e {
        keyring: keyring.clone(),
        edge: routes,
        convert: Default::default(),
    });
    Device {
        core,
        keyring,
        root: root.to_path_buf(),
    }
}

struct Rig {
    keys: Vec<DeviceKeys>,
    _dirs: [tempfile::TempDir; 2],
}

/// A and B in one group, encryption on, new chats encrypted; A hosts the
/// encrypted chat [`CHAT`].
async fn pair(edge: &MockEdge) -> (Device, Device, Rig) {
    edge.set_switch(Switch::Manual);
    let keys = group(edge, &["dev-a", "dev-b"]);
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let a_root = dirs[0].path().canonicalize().unwrap();
    let b_root = dirs[1].path().canonicalize().unwrap();
    let a = device_at(edge, &keys[0], &a_root, true).await;
    let b = device_at(edge, &keys[1], &b_root, true).await;
    a.keyring.set_up(PASSPHRASE).await.expect("set up");
    b.keyring.sync().await.unwrap();
    assert!(b.keyring.holds_key(), "B received its envelope");
    a.keyring
        .set_new_chats(true)
        .await
        .expect("encrypt new chats");
    let path = a.root.join("project");
    std::fs::create_dir_all(&path).unwrap();
    a.core
        .workspace
        .create_space("sp", "dev-a", path.to_str().unwrap(), None, false)
        .unwrap();
    a.core
        .workspace
        .create_chat(CHAT, Some("sp"), None, None, None)
        .unwrap();
    assert!(a.core.workspace.chat_encrypted(CHAT));
    (a, b, Rig { keys, _dirs: dirs })
}

/// Shut `device` down and start it again on the same disk.
async fn restart(edge: &MockEdge, device: Device, keys: &DeviceKeys, sync_keys: bool) -> Device {
    let root = device.root.clone();
    device.core.shutdown().await;
    drop(device);
    tokio::time::sleep(Duration::from_millis(100)).await;
    device_at(edge, keys, &root, sync_keys).await
}

fn ask(request_id: &str, asked_by: &str) -> SessionAsk {
    SessionAsk {
        request_id: request_id.into(),
        asked_at: Utc::now().timestamp_millis(),
        permission: None,
        asked_by: Some(asked_by.into()),
        from_chat_id: None,
        goal: None,
    }
}

fn row(status: SessionStatus) -> Session {
    Session {
        chat_id: CHAT.into(),
        device_id: "dev-a".into(),
        status,
        started_at: None,
        updated_at: Utc::now(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: None,
    }
}

/// The chat's session row as `device` reads it.
fn session(device: &Device) -> Option<Session> {
    device
        .core
        .workspace
        .read_sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.chat_id == CHAT)
}

/// The row as the Edge stores it (B's copy, sealed).
fn wire(device: &Device) -> String {
    let row = device.core.workspace.raw_row("sessions", CHAT);
    serde_json::to_string(&row).unwrap()
}

/// A's row says a run was going, with a question, a progress line and a
/// notice; A's engine dies. Its boot recovery settles the lost run: B must
/// see the question, the progress and the notice gone, not the stale ones.
#[tokio::test(flavor = "multi_thread")]
async fn boot_recovery_clears_an_encrypted_chats_question_progress_and_notice_everywhere() {
    let edge = MockEdge::start().await;
    let (a, b, rig) = pair(&edge).await;

    let mut before = row(SessionStatus::AwaitingInput);
    before.asking = Some(ask("q-stale", "QUESTION-CANARY-1"));
    before.progress = Some(
        serde_json::from_value(serde_json::json!({
            "percent": 40,
            "current": "PROGRESS-CANARY-2",
            "updatedAt": Utc::now(),
        }))
        .unwrap(),
    );
    before.notice = Some(
        serde_json::from_value(serde_json::json!({
            "level": "info",
            "text": "NOTICE-CANARY-3",
            "at": Utc::now(),
        }))
        .unwrap(),
    );
    a.core.workspace.record_session(&before);
    wait_for(
        || session(&b).is_some_and(|s| s.asking.is_some() && s.notice.is_some()),
        "B sees the open question",
    )
    .await;
    assert!(
        !wire(&b).contains("QUESTION-CANARY-1"),
        "sealed on the wire"
    );

    let a = restart(&edge, a, &rig.keys[0], true).await;
    let _ = &a;
    wait_for(
        || session(&b).is_some_and(|s| s.status == SessionStatus::Idle),
        "B sees the recovered row",
    )
    .await;
    // One op carries the status and the sealed fields: once B sees Idle it
    // has every field boot recovery wrote.
    let after = session(&b).unwrap();
    assert_eq!(after.asking, None, "stale question on B: {after:?}");
    assert_eq!(after.progress, None, "stale progress on B: {after:?}");
    assert_eq!(after.notice, None, "stale notice on B: {after:?}");
    let raw = wire(&b);
    for canary in ["QUESTION-CANARY-1", "PROGRESS-CANARY-2", "NOTICE-CANARY-3"] {
        assert!(!raw.contains(canary), "{canary} on the wire: {raw}");
    }
}

/// A restarts without its key (it opens later, by the recovery
/// passphrase). Boot recovery's clears still reach B; a question asked
/// before the key opens waits for it, never travels in plaintext, and is
/// written sealed once the key opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_opens_late_writes_what_waited_for_it() {
    let edge = MockEdge::start().await;
    let (a, b, rig) = pair(&edge).await;

    let mut before = row(SessionStatus::AwaitingInput);
    before.asking = Some(ask("q-stale", "QUESTION-CANARY-1"));
    a.core.workspace.record_session(&before);
    wait_for(
        || session(&b).is_some_and(|s| s.asking.is_some()),
        "B sees the open question",
    )
    .await;

    // The key ring is lost (A must unlock again); the engine restarts.
    let root = a.root.clone();
    a.core.shutdown().await;
    drop(a);
    let ring_file = root
        .join("data")
        .join("trust")
        .join(USER)
        .join("e2e-keys.json");
    std::fs::remove_file(&ring_file).expect("the stored key ring");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let a = device_at(&edge, &rig.keys[0], &root, false).await;
    assert!(!a.keyring.holds_key(), "A boots without its key");

    wait_for(
        || session(&b).is_some_and(|s| s.status == SessionStatus::Idle),
        "B sees the recovered row",
    )
    .await;
    assert_eq!(
        session(&b).unwrap().asking,
        None,
        "the dead question is gone"
    );

    // A question while the key is still shut: B neither sees it nor any
    // plaintext of it.
    let mut asking = row(SessionStatus::AwaitingInput);
    asking.asking = Some(ask("q-late", "QUESTION-CANARY-4"));
    a.core.workspace.record_session(&asking);
    wait_for(
        || session(&b).is_some_and(|s| s.status == SessionStatus::AwaitingInput),
        "B sees the new status",
    )
    .await;
    assert!(!wire(&b).contains("QUESTION-CANARY-4"), "{}", wire(&b));
    assert_eq!(session(&b).unwrap().asking, None);

    // The key opens: the question is written, sealed.
    a.keyring.unlock(PASSPHRASE).await.expect("unlock");
    assert!(a.keyring.holds_key());
    wait_for(
        || {
            session(&b).is_some_and(|s| {
                s.asking.as_ref().map(|q| q.request_id.as_str()) == Some("q-late")
                    && s.asking.as_ref().and_then(|q| q.asked_by.as_deref())
                        == Some("QUESTION-CANARY-4")
            })
        },
        "B sees the question once A's key opened",
    )
    .await;
    assert!(!wire(&b).contains("QUESTION-CANARY-4"), "{}", wire(&b));
}

/// A's engine died with a subagent running. Boot recovery reads the row
/// before the key ring is attached, when its subagent list shows only its
/// stand-in: it must settle the run without writing the stand-in back (the
/// task text survives), once it can read the row.
#[tokio::test(flavor = "multi_thread")]
async fn orphaned_subagents_of_an_encrypted_chat_settle_with_their_task_intact() {
    let edge = MockEdge::start().await;
    let (a, b, rig) = pair(&edge).await;

    let mut before = row(SessionStatus::Idle);
    before.subagents = vec![
        serde_json::from_value::<SubagentRun>(serde_json::json!({
            "runId": "r1",
            "agent": "scout",
            "task": "TASK-CANARY-5",
            "mode": "sync",
            "status": "running",
            "startedAt": 1,
            "updatedAt": 2,
        }))
        .unwrap(),
    ];
    a.core.workspace.record_session(&before);
    wait_for(
        || session(&b).is_some_and(|s| s.subagents.len() == 1),
        "B sees the running subagent",
    )
    .await;

    let a = restart(&edge, a, &rig.keys[0], true).await;
    let _ = &a;
    wait_for(
        || {
            session(&b).is_some_and(|s| {
                s.subagents
                    .first()
                    .is_some_and(|run| run.status == SubagentRunStatus::Error)
            })
        },
        "B sees the orphaned run settled",
    )
    .await;
    let run = session(&b).unwrap().subagents[0].clone();
    assert_eq!(run.task, "TASK-CANARY-5", "the task survived: {run:?}");
    assert!(!wire(&b).contains("TASK-CANARY-5"), "sealed on the wire");
}
