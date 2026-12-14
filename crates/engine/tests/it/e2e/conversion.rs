//! Converting plaintext chats, workspaces and memory stores into encrypted
//! ones (docs/design/e2e-chats.md §9, §14.2 "Conversion"), through the
//! in-process Edge: a failure after every state and a restart still ends
//! `done` under the same key; stragglers pushed to `chat2` during the drain
//! land in `e2e1`; a shipped client pushing after the stub is refused with
//! `bad_push`; cancelling before the switch leaves the chat plaintext and
//! `e2e1` empty; a second run is a no-op; a workspace converts in order;
//! afterwards no plaintext canary is left anywhere on the Edge, backups and
//! blobs included.

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cypher_e2e::recovery::KdfParams;
use cypher_e2e::{RowState, Switch};
use cypher_engine::device_trust::DeviceTrust;
use cypher_engine::e2e::{ConvertOptions, E2e, Keyring, Step};
use cypher_engine::{EdgeConfig, EngineCore, HarnessRegistry};
use cypher_proto::HarnessId;
use cypher_sync::chat_frames::{self as wire, frame_type};
use cypher_trust::{DeviceKeys, TrustChain};
use futures::{SinkExt, StreamExt};

use support::e2e_edge::{MockEdge, Mode};
use support::{wait_for, wait_for_within};

const ORG: &str = "org-e2e";
const USER: &str = "user-e2e";
const PASSPHRASE: &str = "correct horse battery staple";

struct Device {
    core: EngineCore,
    keyring: Keyring,
    root: PathBuf,
}

/// Fast conversions: a one-second drain, quick retries.
fn fast(halt_after: Option<Step>) -> ConvertOptions {
    ConvertOptions {
        drain_min: Duration::from_secs(1),
        drain_quiet: Duration::from_secs(1),
        drain_max: Duration::from_secs(60),
        poll: Duration::from_millis(100),
        retry: [Duration::from_millis(200); 3],
        halt_after,
    }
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

/// An engine for `keys` at `root` (created on first use; reopened after a
/// shutdown, as a restart).
async fn device_at(
    edge: &MockEdge,
    keys: &DeviceKeys,
    root: &Path,
    convert: ConvertOptions,
) -> Device {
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
    let _ = keyring.sync().await;
    core.set_e2e(E2e {
        keyring: keyring.clone(),
        edge: routes,
        convert,
    });
    Device {
        core,
        keyring,
        root: root.to_path_buf(),
    }
}

/// A and B in one group with encryption on (new chats stay plaintext); A
/// hosts project `sp`.
struct Rig {
    keys: Vec<DeviceKeys>,
    _dirs: [tempfile::TempDir; 2],
}

async fn pair(edge: &MockEdge, a_options: ConvertOptions) -> (Device, Device, Rig) {
    edge.set_switch(Switch::Manual);
    let keys = group(edge, &["dev-a", "dev-b"]);
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let a_root = dirs[0].path().canonicalize().unwrap();
    let b_root = dirs[1].path().canonicalize().unwrap();
    let a = device_at(edge, &keys[0], &a_root, a_options).await;
    let b = device_at(edge, &keys[1], &b_root, fast(None)).await;
    a.keyring.set_up(PASSPHRASE).await.expect("set up");
    b.keyring.sync().await.unwrap();
    assert!(b.keyring.holds_key(), "B received its envelope");
    assert!(!a.keyring.new_chats_encrypted());
    let path = a.root.join("project");
    std::fs::create_dir_all(&path).unwrap();
    a.core
        .workspace
        .create_space("sp", "dev-a", path.to_str().unwrap(), None, false)
        .unwrap();
    (a, b, Rig { keys, _dirs: dirs })
}

/// Shut `device` down and start it again on the same disk (a restart).
async fn restart(
    edge: &MockEdge,
    device: Device,
    keys: &DeviceKeys,
    convert: ConvertOptions,
) -> Device {
    let root = device.root.clone();
    device.core.shutdown().await;
    drop(device);
    tokio::time::sleep(Duration::from_millis(100)).await;
    device_at(edge, keys, &root, convert).await
}

fn transcript(core: &EngineCore, chat: &str) -> String {
    serde_json::to_string(&support::entries(core, chat)).unwrap()
}

fn conversion_state(device: &Device, kind: &str, id: &str) -> Option<String> {
    device
        .core
        .doc_host
        .converter()?
        .rows()
        .into_iter()
        .find(|row| row.kind == kind && row.id == id)
        .map(|row| row.state)
}

fn no_conversions(device: &Device) -> bool {
    device
        .core
        .doc_host
        .converter()
        .is_some_and(|c| c.rows().is_empty())
}

/// What a shipped client holding a copy of the chat pushes into `chat2`: a
/// user message on top of `base` (a snapshot), as one Loro update.
fn straggler(base: &[u8], id: &str, text: &str) -> Vec<u8> {
    let doc = loro::LoroDoc::new();
    doc.import(base).unwrap();
    doc.set_peer_id(0x0123_4567).unwrap();
    let before = doc.oplog_vv();
    let session = cypher_doc::SessionDoc::from_doc(doc);
    session
        .push_message(&cypher_doc::SessionMessageEntry {
            id: id.to_string(),
            role: cypher_doc::MessageRole::User,
            parts: vec![cypher_doc::MessagePart::Text {
                id: "p0".into(),
                text: text.to_string(),
                agent_text: None,
            }],
            created_at: 5_000,
            device_id: "old-phone".into(),
            status: Some(cypher_doc::MessageStatus::Complete),
            continuation_of: None,
            completed_at: Some(5_000),
            comments: Vec::new(),
            models: Vec::new(),
            turn_changes: None,
            recovery: None,
        })
        .unwrap();
    session
        .doc()
        .export(loro::ExportMode::updates(&before))
        .unwrap()
}

async fn push_http(edge: &MockEdge, room: &str, chat: &str, batch: &str, bytes: Vec<u8>) -> u16 {
    reqwest::Client::new()
        .post(format!("{}/{room}/{chat}/rows", edge.url()))
        .query(&[("batchId", batch), ("device", "old-phone")])
        .bearer_auth(format!("{USER}@{ORG}"))
        .body(bytes)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// A shipped client's push over the socket: what the room answers.
async fn push_ws(edge: &MockEdge, chat: &str, batch: &str, bytes: &[u8]) -> serde_json::Value {
    let url = format!(
        "{}/chat2/{chat}/ws?device=old-phone",
        edge.url().replace("http://", "ws://")
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    use tokio_tungstenite::tungstenite::Message;
    ws.send(Message::Binary(wire::encode(
        frame_type::HELLO,
        &serde_json::json!({"device": "old-phone", "cursor": 0}),
        &[],
    )))
    .await
    .unwrap();
    ws.send(Message::Binary(wire::encode(
        frame_type::PUSH,
        &serde_json::json!({"batchId": batch}),
        bytes,
    )))
    .await
    .unwrap();
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .expect("an answer")
            .expect("open")
            .unwrap();
        if let Message::Binary(bytes) = frame
            && let Some(frame) = wire::decode(&bytes)
            && frame.kind == 0x0b
        {
            return frame.header;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversion_survives_a_crash_after_every_state_and_leaves_no_plaintext() {
    let edge = MockEdge::start().await;
    let (a, b, rig) = pair(&edge, fast(Some(Step::Requested))).await;
    let chat = "c-conv";
    a.core
        .workspace
        .create_chat(chat, Some("sp"), None, None, None)
        .unwrap();
    assert!(!a.core.workspace.chat_encrypted(chat), "a plaintext chat");
    a.core
        .workspace
        .rename_chat(chat, "TITLE-CANARY-a1")
        .unwrap();
    a.core
        .doc_host
        .open(chat)
        .unwrap()
        .write_user_message("m1", "BODY-CANARY-b2 the vault code is 4711", 1_000)
        .unwrap();
    b.core.doc_host.open(chat).unwrap();
    wait_for(
        || transcript(&b.core, chat).contains("BODY-CANARY-b2"),
        "B reads the plaintext chat",
    )
    .await;
    // What the Edge holds of a plaintext chat: its rows, last night's
    // backup, a retired s2 backup and tool-output blobs from before
    // d94eef57.
    edge.backup_now();
    edge.put_r2(
        &format!("backup/{chat}/latest.loro"),
        b"S2-CANARY-c3 an old s2 backup",
    );
    edge.put_r2(
        &format!("blob/{USER}/{chat}/tool-1"),
        b"BLOB-CANARY-d4 a tool output",
    );
    assert!(
        !edge.find("BODY-CANARY-b2").is_empty(),
        "the scan finds plaintext (control)"
    );

    // Requested; the host "dies" right after each state is stored and
    // comes back.
    a.core
        .workspace
        .set_chat_encrypt_requested(chat, Some(1))
        .unwrap();
    a.core.doc_host.converter().unwrap().wake();
    wait_for(
        || conversion_state(&a, "chats", chat).as_deref() == Some("requested"),
        "requested",
    )
    .await;
    let mut a = a;
    let mut ck = None;
    let mut straggled = false;
    for (halted, next) in [
        (Step::Requested, Some(Step::Keyed)),
        (Step::Keyed, Some(Step::Seeded)),
        (Step::Seeded, Some(Step::Switched)),
        (Step::Switched, Some(Step::Draining)),
        (Step::Draining, Some(Step::Stubbed)),
        (Step::Stubbed, None),
    ] {
        assert_eq!(
            conversion_state(&a, "chats", chat).as_deref(),
            Some(halted.as_str()),
            "halted after {halted:?}"
        );
        if halted == Step::Keyed {
            let e2e = a.core.workspace.row_e2e("chats", chat).expect("keyed");
            assert_eq!(e2e.state, RowState::Converting);
            ck = Some(e2e.keys[0].id);
        }
        if halted >= Step::Keyed && halted < Step::Switched {
            assert!(!a.core.workspace.chat_encrypted(chat), "still plaintext");
        }
        if halted == Step::Switched {
            // A shipped phone that hadn't seen the switch pushes into chat2
            // while the host is down: the drain must carry it over.
            let base = a
                .core
                .doc_host
                .open(chat)
                .unwrap()
                .doc()
                .export_snapshot()
                .unwrap();
            let row = straggler(&base, "m-late", "STRAGGLER-CANARY-e5 sent late");
            assert_eq!(push_http(&edge, "chat2", chat, "old-1", row).await, 200);
            straggled = true;
        }
        a = restart(&edge, a, &rig.keys[0], fast(next)).await;
        match next {
            Some(next) => {
                wait_for(
                    || conversion_state(&a, "chats", chat).as_deref() == Some(next.as_str()),
                    &format!("resumed to {next:?}"),
                )
                .await;
            }
            None => wait_for(|| no_conversions(&a), "done").await,
        }
    }
    assert!(straggled);

    // Done under the key minted first.
    let e2e = a.core.workspace.row_e2e("chats", chat).unwrap();
    assert_eq!(e2e.state, RowState::On);
    assert_eq!(e2e.keys.len(), 1);
    assert_eq!(Some(e2e.keys[0].id), ck, "the same chat key");
    assert!(a.core.workspace.chat_encrypted(chat));
    assert_eq!(edge.room_mode(&format!("chat2/{chat}")), Some(Mode::Stub));
    assert_eq!(edge.room_rows(&format!("chat2/{chat}")), 0);

    // The straggler went into e2e1 (under its chat2 seq), and every
    // current device reads it.
    assert!(
        edge.room_batches(&format!("e2e1/{chat}"))
            .iter()
            .any(|batch| batch.starts_with("cv-")),
        "{:?}",
        edge.room_batches(&format!("e2e1/{chat}"))
    );
    wait_for(
        || transcript(&a.core, chat).contains("STRAGGLER-CANARY-e5"),
        "the host has the straggler",
    )
    .await;
    wait_for(
        || transcript(&b.core, chat).contains("STRAGGLER-CANARY-e5"),
        "B reads the straggler through e2e1",
    )
    .await;
    // And both keep talking through e2e1.
    b.core
        .doc_host
        .open(chat)
        .unwrap()
        .write_user_message("m3", "AFTER-CANARY-f6 sealed now", 9_000)
        .unwrap();
    wait_for(
        || transcript(&a.core, chat).contains("AFTER-CANARY-f6"),
        "A reads B's sealed row",
    )
    .await;

    // A shipped client pushing after the stub is refused with `bad_push`
    // naming its batch (the code both shipped clients retire a batch on).
    let refused = push_ws(&edge, chat, "old-2", b"plain bytes").await;
    assert_eq!(refused["code"], "bad_push");
    assert_eq!(refused["batchId"], "old-2");
    assert_ne!(
        push_http(&edge, "chat2", chat, "old-3", b"x".to_vec()).await,
        200
    );
    assert_eq!(edge.room_rows(&format!("chat2/{chat}")), 0);

    // Nothing plaintext anywhere: rooms, backups (tonight's included),
    // blobs, the registry.
    edge.backup_now();
    assert!(
        !edge
            .r2_keys()
            .iter()
            .any(|key| key.contains(&format!("chat2/{chat}")) || key.contains("blob/")),
        "{:?}",
        edge.r2_keys()
    );
    for canary in [
        "TITLE-CANARY-a1",
        "BODY-CANARY-b2",
        "vault code",
        "S2-CANARY-c3",
        "BLOB-CANARY-d4",
        "STRAGGLER-CANARY-e5",
        "AFTER-CANARY-f6",
    ] {
        let found = edge.find(canary);
        assert!(found.is_empty(), "{canary} on the Edge in {found:?}");
    }

    // A second request on the encrypted chat does nothing.
    let stub_before = edge.room_has_checkpoint(&format!("chat2/{chat}"));
    a.core
        .workspace
        .set_chat_encrypt_requested(chat, Some(2))
        .unwrap();
    a.core.doc_host.converter().unwrap().wake();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(no_conversions(&a), "no new conversion");
    assert_eq!(
        a.core.workspace.row_e2e("chats", chat).unwrap().keys.len(),
        1
    );
    assert_eq!(
        edge.room_has_checkpoint(&format!("chat2/{chat}")),
        stub_before
    );
}

/// The batches `device` still has queued for `chat` (`chat_outbox`), read
/// from its store on disk.
fn outbox(device: &Device, chat: &str) -> Vec<String> {
    fn find(dir: &Path) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.file_name().is_some_and(|name| name == "docs.sqlite3") {
                return Some(path);
            }
            if path.is_dir()
                && let Some(found) = find(&path)
            {
                return Some(found);
            }
        }
        None
    }
    let path = find(&device.root).expect("the device's store");
    let sql =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let mut query = sql
        .prepare("SELECT batch_id FROM chat_outbox WHERE doc_id = ?1 ORDER BY rowid")
        .unwrap();
    query
        .query_map([chat], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The 0.4.12 encrypted-chat sync wedge (docs/development/e2e-sync-wedge.md):
/// the conversion's switch drops the host's `chat2` client while its HTTPS
/// push of the queue is still in flight and starts the `e2e1` client over
/// the same outbox. The dropped client's HTTPS task used to live on, take
/// the `chat2` ACK and retire the row the `e2e1` client had just loaded;
/// that client's own ACK then failed to persist ("ACK does not name this
/// document's queued batch"), it redialed, resent, failed again — forever,
/// and nothing the host wrote reached the other devices again. The rooms'
/// holds order the two ACKs the way they landed on the owner's devices.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_switch_with_a_push_in_flight_keeps_the_chat_syncing() {
    let edge = MockEdge::start().await;
    let (a, b, _rig) = pair(&edge, fast(None)).await;
    let chat = "c-wedge";
    let plain = format!("chat2/{chat}");
    let sealed = format!("e2e1/{chat}");
    // A reaches `chat2` over HTTPS only.
    edge.refuse_sockets(&plain);
    a.core
        .workspace
        .create_chat(chat, Some("sp"), None, None, None)
        .unwrap();
    a.core
        .doc_host
        .open(chat)
        .unwrap()
        .write_user_message("m0", "ZERO-from-a", 500)
        .unwrap();
    // Caught up over HTTPS (the conversion's seed waits for that) ...
    wait_for(
        || outbox(&a, chat).is_empty() && edge.room_rows(&plain) > 0,
        "A's first write reached chat2",
    )
    .await;
    // ... then both rooms hold pushes, and A's next write waits in chat2.
    let plain_hold = edge.hold_pushes(&plain);
    let sealed_hold = edge.hold_pushes(&sealed);
    a.core
        .doc_host
        .open(chat)
        .unwrap()
        .write_user_message("m1", "FIRST-from-a", 1_000)
        .unwrap();
    wait_for(|| plain_hold.waiting() > 0, "A's push into chat2 waits").await;
    let queued = outbox(&a, chat);
    assert!(!queued.is_empty(), "A has a queue");

    // The switch moves A to `e2e1` while that push still waits.
    a.core
        .workspace
        .set_chat_encrypt_requested(chat, Some(1))
        .unwrap();
    a.core.doc_host.converter().unwrap().wake();
    wait_for(
        || sealed_hold.waiting() > 0,
        "A's e2e1 client pushes the queue",
    )
    .await;
    // `chat2` answers the old push first. A dropped client that still took
    // that ACK retires the queued row now; give it its chance.
    let plain_rows = edge.room_rows(&plain);
    plain_hold.release();
    wait_for(
        || edge.room_rows(&plain) > plain_rows,
        "chat2 took the old push",
    )
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while outbox(&a, chat) == queued && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let after_old_ack = outbox(&a, chat);
    sealed_hold.release();

    // The chat keeps syncing both ways.
    wait_for(|| no_conversions(&a), "the conversion finished").await;
    wait_for_within(
        || outbox(&a, chat).is_empty(),
        &format!("A's queue drains (was {queued:?}, after the old ACK {after_old_ack:?})"),
        Duration::from_secs(30),
    )
    .await;
    a.core
        .doc_host
        .open(chat)
        .unwrap()
        .write_user_message("m2", "LATER-from-a", 3_000)
        .unwrap();
    wait_for(
        || b.core.workspace.chat_encrypted(chat),
        "B sees the switch",
    )
    .await;
    b.core.doc_host.open(chat).unwrap();
    wait_for(
        || transcript(&b.core, chat).contains("LATER-from-a"),
        "B reads what A wrote after the switch",
    )
    .await;
    b.core
        .doc_host
        .open(chat)
        .unwrap()
        .write_user_message("m3", "ANSWER-from-b", 4_000)
        .unwrap();
    wait_for(
        || transcript(&a.core, chat).contains("ANSWER-from-b"),
        "A applies B's sealed row",
    )
    .await;
    wait_for(|| outbox(&a, chat).is_empty(), "A's queue stays drained").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_before_the_switch_leaves_the_chat_plaintext_and_e2e1_empty() {
    cancel_before_the_switch(None).await;
}

/// The cancelling device hears of the chat only after the host has halted
/// (a loaded machine): it cancels once it sees the request, and the cancel
/// lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_from_a_device_that_hears_of_the_chat_late_still_lands() {
    cancel_before_the_switch(Some(Duration::from_secs(1))).await;
}

/// `encryptChat` / `cancelEncryptChat` on a chat whose row this device
/// doesn't have (it hasn't synced here yet) wrote nothing: the RPC says so
/// instead of answering OK. Once the row is there, both land.
#[tokio::test(flavor = "multi_thread")]
async fn an_encryption_request_on_a_chat_this_device_lacks_is_refused() {
    let edge = MockEdge::start().await;
    let (a, b, _rig) = pair(&edge, fast(Some(Step::Requested))).await;
    edge.delay_registry_to("dev-b", Duration::from_secs(2));
    let chat = "c-not-here-yet";
    a.core
        .workspace
        .create_chat(chat, Some("sp"), None, None, None)
        .unwrap();
    let client = cypher_rpc::memory_client(b.core.rpc_service());
    let client = &client;
    let mutate = |op: &str| {
        client.call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({ "op": op, "chatId": chat }),
        )
    };
    assert!(
        b.core.workspace.chat(chat).unwrap().is_none(),
        "B lacks the row"
    );
    let encrypt = mutate("encryptChat").await;
    assert!(
        encrypt.is_err(),
        "encryptChat on a missing row: {encrypt:?}"
    );
    let cancel = mutate("cancelEncryptChat").await;
    assert!(
        cancel.is_err(),
        "cancelEncryptChat on a missing row: {cancel:?}"
    );
    assert!(!b.core.workspace.encrypt_requested(chat));
    wait_for(
        || b.core.workspace.chat(chat).unwrap().is_some(),
        "B gets the row",
    )
    .await;
    mutate("encryptChat").await.expect("encryptChat lands");
    assert!(b.core.workspace.encrypt_requested(chat));
    mutate("cancelEncryptChat").await.expect("cancel lands");
    assert!(!b.core.workspace.encrypt_requested(chat));
}

/// A converts a chat and halts after seeding `e2e1`; B cancels. With
/// `b_late`, the registry reaches B that late.
async fn cancel_before_the_switch(b_late: Option<Duration>) {
    let edge = MockEdge::start().await;
    let (a, b, rig) = pair(&edge, fast(Some(Step::Seeded))).await;
    if let Some(late) = b_late {
        edge.delay_registry_to("dev-b", late);
    }
    let chat = "c-cancel";
    a.core
        .workspace
        .create_chat(chat, Some("sp"), None, None, None)
        .unwrap();
    a.core
        .doc_host
        .open(chat)
        .unwrap()
        .write_user_message("m1", "kept in plaintext", 1_000)
        .unwrap();
    a.core
        .workspace
        .set_chat_encrypt_requested(chat, Some(1))
        .unwrap();
    a.core.doc_host.converter().unwrap().wake();
    wait_for(
        || conversion_state(&a, "chats", chat).as_deref() == Some("seeded"),
        "seeded (and halted)",
    )
    .await;
    assert!(
        edge.room_has_checkpoint(&format!("e2e1/{chat}")),
        "the seed"
    );
    // The owner cancels (any device that shows the request: a device
    // without the row yet writes nothing); the host comes back and undoes
    // it.
    wait_for(
        || b.core.workspace.encrypt_requested(chat),
        "B sees the request",
    )
    .await;
    assert!(
        b.core
            .workspace
            .set_chat_encrypt_requested(chat, None)
            .unwrap(),
        "B's cancel was written"
    );
    wait_for(
        || !a.core.workspace.encrypt_requested(chat),
        "A sees the cancel",
    )
    .await;
    let a = restart(&edge, a, &rig.keys[0], fast(None)).await;
    wait_for(|| no_conversions(&a), "the conversion is over").await;
    assert!(a.core.workspace.row_e2e("chats", chat).is_none());
    assert!(!a.core.workspace.chat_encrypted(chat));
    assert!(!edge.room_has_checkpoint(&format!("e2e1/{chat}")));
    assert_eq!(edge.room_rows(&format!("e2e1/{chat}")), 0, "e2e1 is empty");
    assert_eq!(edge.room_mode(&format!("chat2/{chat}")), Some(Mode::Plain));
    // It still syncs in plaintext.
    a.core
        .doc_host
        .open(chat)
        .unwrap()
        .write_user_message("m2", "PLAIN-AGAIN-77", 2_000)
        .unwrap();
    b.core.doc_host.open(chat).unwrap();
    wait_for(
        || transcript(&b.core, chat).contains("PLAIN-AGAIN-77"),
        "B reads it through chat2",
    )
    .await;
    assert!(
        edge.find("PLAIN-AGAIN-77")
            .iter()
            .any(|place| place.starts_with(&format!("chat2/{chat}")))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_converts_as_a_unit_closed_topics_first() {
    let edge = MockEdge::start().await;
    let (a, _b, _rig) = pair(&edge, fast(None)).await;
    let client = cypher_rpc::memory_client(a.core.rpc_service());
    let bot: cypher_proto::Bot = serde_json::from_value(
        client
            .call(
                cypher_rpc::methods::CREATE_BOT,
                serde_json::json!({
                    "targetDeviceId": "dev-a",
                    "name": "WS-NAME-CANARY-11",
                }),
            )
            .await
            .expect("CreateBot"),
    )
    .unwrap();
    let main = a.core.workspace.chat(&bot.chat_id).unwrap().unwrap();
    // Two closed topics, a plan's thread, and a plan record.
    let topic = |id: &str, thread: cypher_proto::BotThread, at: i64| {
        let mut chat = main.clone();
        chat.id = id.to_string();
        chat.title = Some(format!("{id} TOPIC-TITLE-CANARY"));
        chat.created_at = chrono::DateTime::from_timestamp_millis(at).unwrap();
        let mut marker = cypher_proto::BotChat::owner(bot.id.clone());
        marker.thread = thread;
        chat.bot = Some(marker);
        a.core.workspace.create_bot(&bot, &chat).unwrap();
    };
    topic("t-1", cypher_proto::BotThread::Segment, 1_000);
    topic("t-2", cypher_proto::BotThread::Segment, 2_000);
    topic(
        "th-1",
        cypher_proto::BotThread::Work {
            work_id: "k1".into(),
        },
        3_000,
    );
    for (seq, id) in [(1, "t-1"), (2, "t-2")] {
        a.core
            .workspace
            .put_record(
                cypher_proto::KIND_BOT_SEGMENTS,
                id,
                &serde_json::json!({
                    "id": id, "botId": bot.id, "chatId": id, "seq": seq, "state": "closed",
                    "openedAt": seq * 1_000, "closedAt": seq * 1_000 + 500,
                    "title": format!("SEGMENT-CANARY-{seq}"),
                }),
                cypher_engine::RecordFields::All,
            )
            .unwrap();
    }
    a.core
        .workspace
        .put_record(
            cypher_proto::KIND_BOT_WORK,
            "k1",
            &serde_json::json!({
                "id": "k1", "botId": bot.id, "chatId": bot.chat_id, "title": "PLAN-CANARY-22",
                "state": "planning", "createdAt": 1, "updatedAt": 1,
            }),
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    for id in ["t-1", "t-2", "th-1", bot.chat_id.as_str()] {
        a.core
            .doc_host
            .open(id)
            .unwrap()
            .write_user_message("m1", &format!("{id} WS-BODY-CANARY"), 1_000)
            .unwrap();
    }
    wait_for(
        || {
            edge.room_rows(&format!("chat2/{}", bot.chat_id)) >= 1
                && edge.room_rows("chat2/t-1") >= 1
        },
        "the plaintext rows on the Edge",
    )
    .await;
    assert!(!edge.find("WS-BODY-CANARY").is_empty(), "control");

    // "Encrypt this workspace" = a request on its own chat.
    a.core
        .workspace
        .set_chat_encrypt_requested(&bot.chat_id, Some(1))
        .unwrap();
    a.core.doc_host.converter().unwrap().wake();
    wait_for_within(
        || {
            a.core
                .workspace
                .row_e2e("bots", &bot.id)
                .is_some_and(|e2e| e2e.state == RowState::On)
                && no_conversions(&a)
        },
        "the workspace converted",
        Duration::from_secs(60),
    )
    .await;
    let since = |id: &str| {
        a.core
            .workspace
            .row_e2e("chats", id)
            .filter(|e2e| e2e.state == RowState::On)
            .and_then(|e2e| e2e.since)
            .unwrap_or_else(|| panic!("{id} is encrypted"))
    };
    // Closed topics, then the thread, then the current topic, then the
    // workspace (its name and records).
    let order = [
        since("t-1"),
        since("t-2"),
        since("th-1"),
        since(&bot.chat_id),
    ];
    assert!(order.windows(2).all(|w| w[0] <= w[1]), "{order:?}");
    let ws_since = a
        .core
        .workspace
        .row_e2e("bots", &bot.id)
        .unwrap()
        .since
        .unwrap();
    assert!(order[3] <= ws_since);
    for id in ["t-1", "t-2", "th-1", bot.chat_id.as_str()] {
        assert_eq!(
            edge.room_mode(&format!("chat2/{id}")),
            Some(Mode::Stub),
            "{id}"
        );
    }
    // The records read plain here and are sealed on the Edge.
    let work: serde_json::Value = a
        .core
        .workspace
        .record(cypher_proto::KIND_BOT_WORK, "k1")
        .unwrap();
    assert_eq!(work["title"], "PLAN-CANARY-22");
    assert_eq!(
        a.core.workspace.bot(&bot.id).unwrap().unwrap().name,
        "WS-NAME-CANARY-11"
    );
    edge.backup_now();
    for canary in [
        "WS-NAME-CANARY-11",
        "TOPIC-TITLE-CANARY",
        "SEGMENT-CANARY",
        "PLAN-CANARY-22",
        "WS-BODY-CANARY",
    ] {
        let found = edge.find(canary);
        assert!(found.is_empty(), "{canary} on the Edge in {found:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_memory_store_is_encrypted_before_an_encrypted_chat_writes_to_it() {
    let edge = MockEdge::start().await;
    let (a, _b, _rig) = pair(&edge, fast(None)).await;
    a.core
        .workspace
        .create_chat_encrypted("c-secret", Some("sp"), None, None, None, Some(true))
        .unwrap();
    assert!(a.core.workspace.chat_encrypted("c-secret"));
    let client = cypher_rpc::memory_client(a.core.rpc_service());
    let answer = client
        .call(
            cypher_rpc::methods::MEMORY_TOOL,
            serde_json::json!({
                "chatId": "c-secret",
                "tool": "memory",
                "args": {
                    "command": "create",
                    "path": "/you/MEMORY.md",
                    "file_text": "- MEMORY-CANARY-33 likes hazelnut\n",
                },
            }),
        )
        .await
        .expect("MemoryTool answers");
    assert!(
        answer["text"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Created"),
        "{answer}"
    );
    let store = a
        .core
        .workspace
        .records::<cypher_proto::MemoryStore>(cypher_proto::KIND_MEMORY_STORES)
        .into_iter()
        .find(|store| store.scope == cypher_proto::MemoryScope::You)
        .expect("the /you store");
    assert!(a.core.workspace.doc_encrypted(&store.id), "encrypted first");
    wait_for(
        || edge.room_rows(&format!("e2e1/{}", store.id)) >= 1,
        "the write reaches e2e1",
    )
    .await;
    wait_for(
        || edge.room_mode(&format!("chat2/{}", store.id)) == Some(Mode::Stub),
        "the store's chat2 room is a stub",
    )
    .await;
    edge.backup_now();
    let found = edge.find("MEMORY-CANARY-33");
    assert!(
        found.is_empty(),
        "the memory write on the Edge in {found:?}"
    );
    let found = edge.find("hazelnut");
    assert!(
        found.is_empty(),
        "the store's preview on the Edge in {found:?}"
    );
}

/// The `/you` store's row on `device`.
fn you_store(device: &Device) -> cypher_proto::MemoryStore {
    device
        .core
        .workspace
        .records::<cypher_proto::MemoryStore>(cypher_proto::KIND_MEMORY_STORES)
        .into_iter()
        .find(|store| store.scope == cypher_proto::MemoryScope::You)
        .expect("the /you store")
}

/// What `device`'s app shows of the `/you` store's archive.
async fn archive_text(device: &Device) -> String {
    let client = cypher_rpc::memory_client(device.core.rpc_service());
    let mut frames = client
        .subscribe(
            cypher_rpc::methods::WATCH_MEMORY,
            serde_json::json!({ "scope": cypher_proto::MemoryScope::You }),
        )
        .await
        .expect("WatchMemory");
    let frame = tokio::time::timeout(Duration::from_secs(5), frames.recv())
        .await
        .expect("a frame")
        .expect("open");
    let view: cypher_proto::MemoryView = serde_json::from_value(frame).expect("a MemoryView");
    view.archive
        .iter()
        .map(|file| file.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// An encrypted chat writes to `/you`: the store is encrypted first.
async fn encrypted_write_to_you(a: &Device, chat: &str, text: &str) {
    a.core
        .workspace
        .create_chat_encrypted(chat, Some("sp"), None, None, None, Some(true))
        .unwrap();
    let client = cypher_rpc::memory_client(a.core.rpc_service());
    let answer = client
        .call(
            cypher_rpc::methods::MEMORY_TOOL,
            serde_json::json!({
                "chatId": chat,
                "tool": "memory",
                "args": { "command": "create", "path": "/you/MEMORY.md", "file_text": text },
            }),
        )
        .await
        .expect("MemoryTool answers");
    assert!(
        answer["text"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Created"),
        "{answer}"
    );
}

/// §9.5 with the archive: an encrypted memory store's archive (the doc its
/// reclaim moves cold notes into, `<store>-archive`) is encrypted with it.
/// What goes into it syncs sealed in `e2e1` under the store's keys, the
/// other device reads it, and no plaintext of it reaches the Edge.
#[tokio::test(flavor = "multi_thread")]
async fn an_encrypted_stores_archive_is_encrypted_too() {
    let edge = MockEdge::start().await;
    let (a, b, _rig) = pair(&edge, fast(None)).await;
    encrypted_write_to_you(&a, "c-secret", "- MEMORY-CANARY-41\n").await;
    let store = you_store(&a);
    assert!(a.core.workspace.doc_encrypted(&store.id));
    let archive = format!("{}-archive", store.id);
    a.core
        .memory
        .seed_archive_file(
            &cypher_proto::MemoryScope::You,
            "/old.md",
            "- ARCHIVE-CANARY-44 cold note\n",
            "pass-1",
        )
        .await
        .unwrap();
    assert!(
        a.core.workspace.doc_encrypted(&archive),
        "the archive follows its store"
    );
    wait_for(
        || edge.room_rows(&format!("e2e1/{archive}")) >= 1,
        "the archive's write reaches e2e1",
    )
    .await;
    wait_for(
        || {
            edge.room_mode(&format!("chat2/{archive}"))
                .is_none_or(|mode| mode == Mode::Stub)
        },
        "no plaintext archive room",
    )
    .await;
    wait_for(
        || you_store(&b).archive_files == 1,
        "B sees the archive's row",
    )
    .await;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let text = archive_text(&b).await;
        if text.contains("ARCHIVE-CANARY-44") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "B reads the archive: {text:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    edge.backup_now();
    let found = edge.find("ARCHIVE-CANARY-44");
    assert!(
        found.is_empty(),
        "the archive's note on the Edge in {found:?}"
    );
}

/// A plaintext store that already has an archive is converted whole: its
/// archive is seeded into `e2e1` before the store switches, then drained
/// and stubbed like the store, so neither room keeps plaintext.
#[tokio::test(flavor = "multi_thread")]
async fn converting_a_store_converts_its_archive() {
    let edge = MockEdge::start().await;
    let (a, b, _rig) = pair(&edge, fast(None)).await;
    let you = cypher_proto::MemoryScope::You;
    a.core
        .memory
        .seed_file(&you, "/you/notes.md", "- PLAIN-STORE-52\n", 1_000)
        .await
        .unwrap();
    a.core
        .memory
        .seed_archive_file(&you, "/old.md", "- PLAIN-ARCHIVE-55 cold note\n", "pass-1")
        .await
        .unwrap();
    let store = you_store(&a);
    let archive = format!("{}-archive", store.id);
    assert!(!a.core.workspace.doc_encrypted(&archive));
    wait_for(
        || edge.room_rows(&format!("chat2/{archive}")) >= 1,
        "the plaintext archive synced",
    )
    .await;

    encrypted_write_to_you(&a, "c-secret", "- MEMORY-CANARY-53\n").await;
    assert!(a.core.workspace.doc_encrypted(&store.id));
    assert!(a.core.workspace.doc_encrypted(&archive));
    wait_for(|| no_conversions(&a), "every conversion is over").await;
    for doc in [&store.id, &archive] {
        assert!(
            edge.room_has_checkpoint(&format!("e2e1/{doc}")),
            "{doc} seeded"
        );
        assert_eq!(
            edge.room_mode(&format!("chat2/{doc}")),
            Some(Mode::Stub),
            "{doc}'s plaintext room is a stub"
        );
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let text = archive_text(&b).await;
        if text.contains("PLAIN-ARCHIVE-55") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "B reads the archive: {text:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    edge.backup_now();
    for canary in ["PLAIN-STORE-52", "PLAIN-ARCHIVE-55", "MEMORY-CANARY-53"] {
        let found = edge.find(canary);
        assert!(found.is_empty(), "{canary} on the Edge in {found:?}");
    }
}
