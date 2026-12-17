//! What desktop 0.4.10 makes of an encrypted chat (docs/design/e2e-chats.md
//! §2.1, §8.3): a stub room's frames and an encrypted chat's and workspace's
//! registry rows, fed through copies of 0.4.10's decoders (taken from
//! `git show cypher-macos-v0.4.10-b1:<path>`; the decode-relevant shape:
//! every required field and its type, `serde(default)` where 0.4.10 has it).
//!
//! Expected: placeholder title and preview, the stub's message imported, a
//! `bad_push` answer retires the batch, leaf records dropped, the `bots` row
//! kept — no error and no redial loop, and nothing of the content.

use std::sync::Arc;

use cypher_doc::{RegistryDoc, RowKeys, Sealer, SessionDoc};
use cypher_e2e::fields::{CHAT_PREVIEW, CHAT_TITLE, WORKSPACE_NAME};
use cypher_e2e::{AccountKey, KeyRing, RowE2e, RowState};
use serde::Deserialize;
use serde_json::{Value, json};

// ── 0.4.10 copies ────────────────────────────────────────────────────────────

/// `crates/sync/src/chat_frames.rs` `StateHeader` at 0.4.10.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct StateHeader0410 {
    head_seq: u64,
    seq_floor: u64,
    checkpoint_seq: u64,
    checkpoint_size: u64,
    #[serde(default)]
    row_count: u64,
    #[serde(default)]
    row_bytes: u64,
}

/// `crates/sync/src/chat_client/actor.rs` `handle_frame`'s ERROR arm at
/// 0.4.10.
#[derive(Debug, PartialEq, Eq)]
enum Verdict0410 {
    RetireBatch,
    KeepAndRetry,
    Redial,
}

fn classify_0410(header: &Value) -> Verdict0410 {
    let code = header["code"].as_str().unwrap_or("?");
    let batch_id = header["batchId"].as_str().unwrap_or("");
    match code {
        "too_large" | "empty" | "bad_push" if !batch_id.is_empty() => Verdict0410::RetireBatch,
        "quota" => Verdict0410::KeepAndRetry,
        _ => Verdict0410::Redial,
    }
}

/// `crates/proto/src/entities.rs` `ChildChat` / `ChildAgentProfile` at
/// 0.4.10 (`mode` as its enum's wire strings).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct ChildChat0410 {
    parent_chat_id: String,
    parent_run_id: String,
    agent: String,
    task: String,
    mode: Mode0410,
    #[serde(default)]
    tool_call_id: Option<String>,
    profile: ChildAgentProfile0410,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
enum Mode0410 {
    Sync,
    Async,
    Message,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct ChildAgentProfile0410 {
    system_prompt: String,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
}

/// `crates/doc/src/registry/rows.rs` `RawChat` at 0.4.10 (typed objects it
/// keeps raw are `Value` there too).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct RawChat0410 {
    id: String,
    device_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    checkout_id: Option<String>,
    #[serde(default)]
    config: Option<Value>,
    #[serde(default)]
    last_message_preview: Option<String>,
    #[serde(default)]
    last_message_at: Option<i64>,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    harness_session_id: Option<String>,
    #[serde(default)]
    harness_session_cwd: Option<String>,
    #[serde(default)]
    space_id: Option<String>,
    #[serde(default)]
    last_seen_at: Option<i64>,
    #[serde(default)]
    room_gen: Option<u32>,
    #[serde(default)]
    child: Option<ChildChat0410>,
    #[serde(default)]
    pinned: bool,
}

/// `RawBot` at 0.4.10.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct RawBot0410 {
    id: String,
    name: String,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    color: Option<String>,
    host_device_id: String,
    chat_id: String,
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    scope: Option<Value>,
    #[serde(default)]
    created_at: i64,
}

/// `crates/proto/src/bot_records.rs` `BotWork` at 0.4.10: its required
/// fields (everything else there is `serde(default)`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct BotWork0410 {
    id: String,
    bot_id: String,
    title: String,
    #[serde(default)]
    instruction: String,
    chat_id: String,
    created_at: i64,
}

// ── fixtures ─────────────────────────────────────────────────────────────────

struct RingSealer(KeyRing);

impl Sealer for RingSealer {
    fn keys(&self, kind: &str, id: &str, e2e: &RowE2e) -> RowKeys {
        let (read, _) = RowE2e::open_keys(&e2e.keys, &self.0, kind, id);
        let write = e2e
            .keys
            .last()
            .and_then(|last| read.iter().find(|k| k.id() == last.id).cloned());
        RowKeys { read, write }
    }
}

fn fields(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().unwrap().clone()
}

/// The registry rows an encrypted chat and workspace put on the Edge, as a
/// current host writes them.
fn encrypted_rows() -> RegistryDoc {
    let ak = AccountKey::from_bytes(1, [9; 32]);
    let mut ring = KeyRing::default();
    ring.insert(ak.clone());
    let mut doc = RegistryDoc::new("dev-host");
    doc.set_sealer(Arc::new(RingSealer(ring)));
    // The chat: a subagent child with its task and profile.
    doc.put_record(
        "chats",
        "c1",
        fields(json!({"id": "c1", "deviceId": "dev-host", "createdAt": 1})),
    )
    .unwrap();
    let (e2e, _) = RowE2e::mint(&ak, "chats", "c1", RowState::On, Some(1));
    doc.set_row_e2e("chats", "c1", &e2e).unwrap();
    doc.update_record(
        "chats",
        "c1",
        fields(json!({
            "title": "Quarterly numbers",
            "lastMessagePreview": "revenue is up 12%",
            "child": {"parentChatId": "p1", "parentRunId": "r1", "agent": "scout",
                      "task": "read the board minutes", "mode": "sync",
                      "profile": {"systemPrompt": "you are discreet", "tools": ["read"]}},
        })),
    )
    .unwrap();
    // The workspace and one plan.
    doc.put_record(
        "bots",
        "w1",
        fields(json!({"id": "w1", "hostDeviceId": "dev-host", "chatId": "c1", "createdAt": 1})),
    )
    .unwrap();
    let (e2e, _) = RowE2e::mint(&ak, "bots", "w1", RowState::On, Some(1));
    doc.set_row_e2e("bots", "w1", &e2e).unwrap();
    doc.update_record(
        "bots",
        "w1",
        fields(json!({"name": "Acquisition", "instructions": "keep it quiet"})),
    )
    .unwrap();
    doc.put_record(
        "botWork",
        "k1",
        fields(
            json!({"id": "k1", "botId": "w1", "title": "Buy the competitor",
                      "instruction": "make an offer", "chatId": "c1", "createdAt": 2,
                      "state": "planning"}),
        ),
    )
    .unwrap();
    doc
}

fn raw_fields(doc: &RegistryDoc, kind: &str, id: &str) -> Value {
    Value::Object(doc.raw_row(kind, id).unwrap().fields.into_iter().collect())
}

// ── the cases ────────────────────────────────────────────────────────────────

#[test]
fn a_stub_rooms_frames_import_as_the_placeholder_message() {
    let (snapshot, frontier) = cypher_doc::e2e_stub("c1", 1_000).unwrap();
    // The stub room's `state`: normal plus `stub`, which 0.4.10 ignores.
    let state: StateHeader0410 = serde_json::from_value(json!({
        "headSeq": 7, "seqFloor": 7, "checkpointSeq": 7,
        "checkpointSize": snapshot.len(), "rowCount": 0, "rowBytes": 0, "stub": "e2e1"
    }))
    .expect("0.4.10 decodes the stub's state");
    assert_eq!(state.checkpoint_seq, 7);
    // Its frontier is a version vector 0.4.10 decodes; a fresh doc doesn't
    // contain it, so it fetches the checkpoint, which imports.
    let vv = loro::VersionVector::decode(&frontier).expect("a version vector");
    let doc = loro::LoroDoc::new();
    assert!(!doc.oplog_vv().includes_vv(&vv));
    doc.import(&snapshot)
        .expect("0.4.10's sink imports the stub");
    assert!(doc.oplog_vv().includes_vv(&vv), "after it, no refetch loop");
    // What it shows: the one placeholder message.
    let entries = SessionDoc::from_doc(doc).read_entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert!(
        serde_json::to_string(&entries[0])
            .unwrap()
            .contains(CHAT_PREVIEW)
    );
    // A device that held the plaintext chat keeps its own copy and merges
    // the stub in (§8.4): nothing it had is lost.
    let old = SessionDoc::init("c1").unwrap();
    old.push_message(&cypher_doc::SessionMessageEntry {
        id: "m1".into(),
        role: cypher_doc::MessageRole::User,
        parts: vec![cypher_doc::MessagePart::Text {
            id: "p0".into(),
            text: "what the old copy had".into(),
            agent_text: None,
        }],
        created_at: 500,
        device_id: "ios-old".into(),
        status: None,
        continuation_of: None,
        completed_at: None,
        comments: Vec::new(),
        models: Vec::new(),
        turn_changes: None,
        recovery: None,
    })
    .unwrap();
    old.doc().import(&snapshot).unwrap();
    assert_eq!(old.read_entries().unwrap().len(), 2);
}

#[test]
fn a_push_into_the_stub_is_retired_not_replayed() {
    assert_eq!(
        classify_0410(&json!({"code": "bad_push", "batchId": "b1", "message": "stub"})),
        Verdict0410::RetireBatch
    );
}

#[test]
fn an_encrypted_chat_row_decodes_with_placeholders_and_no_content() {
    let doc = encrypted_rows();
    let row = raw_fields(&doc, "chats", "c1");
    let wire = row.to_string();
    for secret in ["Quarterly", "revenue", "board minutes", "discreet"] {
        assert!(!wire.contains(secret), "{secret} in {wire}");
    }
    let chat: RawChat0410 = serde_json::from_value(row).expect("0.4.10 keeps the chat row");
    assert_eq!(chat.title.as_deref(), Some(CHAT_TITLE));
    assert_eq!(chat.last_message_preview.as_deref(), Some(CHAT_PREVIEW));
    let child = chat.child.expect("the child link stays");
    assert_eq!(child.parent_chat_id, "p1");
    assert_eq!(child.task, "");
    assert_eq!(child.profile.system_prompt, "");
}

#[test]
fn an_encrypted_workspace_keeps_its_row_and_drops_its_records() {
    let doc = encrypted_rows();
    let bot = raw_fields(&doc, "bots", "w1");
    assert!(!bot.to_string().contains("Acquisition") && !bot.to_string().contains("quiet"));
    let bot: RawBot0410 = serde_json::from_value(bot).expect("0.4.10 keeps the workspace");
    assert_eq!(bot.name, WORKSPACE_NAME);
    assert_eq!(bot.instructions, None);
    let work = raw_fields(&doc, "botWork", "k1");
    assert!(!work.to_string().contains("competitor"));
    assert_eq!(
        work["state"], "planning",
        "the Worker's Needs you rule still reads it"
    );
    assert!(
        serde_json::from_value::<BotWork0410>(work).is_err(),
        "0.4.10 drops a plan it can't read instead of showing or approving it"
    );
}

#[test]
fn a_migrated_encrypted_workspace_with_room_and_watermark_still_decodes_on_0410() {
    let mut doc = encrypted_rows();
    assert!(
        doc.transfer_bot_host(
            "w1",
            "dev-dest",
            "c2",
            1_764_270_000_000,
            Some("room-w1"),
            None,
        )
        .unwrap()
    );
    let raw = raw_fields(&doc, "bots", "w1");
    assert!(!raw.to_string().contains("Acquisition") && !raw.to_string().contains("quiet"));
    assert_eq!(raw["hostDeviceId"], "dev-dest");
    assert_eq!(raw["chatId"], "c2");
    assert_eq!(raw["botRoomId"], "room-w1");
    assert_eq!(raw["migratedAt"], 1_764_270_000_000i64);
    let bot: RawBot0410 =
        serde_json::from_value(raw).expect("0.4.10 ignores botRoomId and migratedAt");
    assert_eq!(bot.host_device_id, "dev-dest");
    assert_eq!(bot.chat_id, "c2");
    assert_eq!(bot.name, WORKSPACE_NAME);
    assert_eq!(bot.instructions, None);
}
