//! The migration (docs/design/workspace-segments.md §9) on a copy of a real
//! store, by hand: `#[ignore]`d, driven by environment variables, writing
//! only into a fresh private data dir. Nothing here names a real store,
//! chat or person; the copy and the data dir are the caller's.
//!
//! ```text
//! TOPICS_COPY_SRC=<a read-only copy of a docs.sqlite3>
//! TOPICS_COPY_CHAT=<the workspace chat to migrate>
//! TOPICS_COPY_DIR=<a dir; `data/` in it must not exist yet>
//! cargo test -p cypher-engine --test it -- --ignored --nocapture migrate_a_copy
//! ```
//!
//! It imports the chat's doc (snapshot and deltas, merged by the store's own
//! code) and the registry rows the migration reads (the workspace's row,
//! the chat's row and session row, the workspace's plans and activity) into
//! a local engine with no Edge and recording harnesses, then: the dry run at
//! 2/6/12/24 h, the migration killed after its rollover published the new
//! topic (the fault hook, then an engine restart on the same data dir), the
//! resume, and one more look that must write nothing. The numbers go to
//! `report.json` beside `data/`; the data dir stays for a dev instance.

use std::time::Instant;

use cypher_proto::{self as p, BotSegment};
use cypher_sync::{DocsStore, StoredDoc};
use serde_json::{Value, json};

use super::{Rig, TopicFault, now};

const IDLE_CHOICES: [u32; 4] = [120, 360, 720, 1440];

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name}"))
}

/// The source copy, opened read-only and immutable (never written).
fn source(path: &str) -> rusqlite::Connection {
    rusqlite::Connection::open_with_flags(
        format!("file:{path}?mode=ro&immutable=1"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("open the copy read-only")
}

/// `doc_id`'s stored doc in the copy.
fn stored_doc(src: &rusqlite::Connection, doc_id: &str) -> StoredDoc {
    let base: Vec<u8> = src
        .query_row(
            "SELECT bytes FROM snapshots WHERE doc_id = ?1",
            [doc_id],
            |row| row.get(0),
        )
        .expect("the chat's snapshot");
    let mut stmt = src
        .prepare("SELECT bytes FROM snapshot_deltas WHERE doc_id = ?1 ORDER BY rowid")
        .unwrap();
    let deltas = stmt
        .query_map([doc_id], |row| row.get::<_, Vec<u8>>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    StoredDoc {
        base,
        deltas,
        cursor: 0,
        epoch: 0,
        generation: 0,
    }
}

/// The copy's registry `meta` item: its clock, so this engine's writes
/// order after the rows it imports.
fn meta(src: &rusqlite::Connection) -> Value {
    let bytes: Vec<u8> = src
        .query_row(
            "SELECT bytes FROM registry_items WHERE key = 'meta'",
            [],
            |row| row.get(0),
        )
        .expect("the registry's meta item");
    serde_json::from_slice(&bytes).unwrap()
}

/// Registry items (`row/<kind>/<id>` → the stored JSON item).
fn items(src: &rusqlite::Connection) -> Vec<(String, Value)> {
    let mut stmt = src
        .prepare("SELECT key, bytes FROM registry_items WHERE key LIKE 'row/%'")
        .unwrap();
    stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
    })
    .unwrap()
    .filter_map(Result::ok)
    .filter_map(|(key, bytes)| Some((key, serde_json::from_slice(&bytes).ok()?)))
    .collect()
}

fn field<'a>(item: &'a Value, name: &str) -> &'a Value {
    &item["fields"][name]
}

fn ranges_of(preview: &Value) -> Vec<Value> {
    preview["ranges"].as_array().cloned().unwrap_or_default()
}

/// A range for the report: its numbers, not its words.
fn range_row(range: &Value) -> Value {
    json!({
        "n": range["n"],
        "firstAt": range["firstAt"],
        "lastAt": range["lastAt"],
        "entries": range["entries"],
        "ownerMessages": range["ownerMessages"],
        "bytes": range["bytes"],
    })
}

async fn set_idle(rig: &Rig, bot_id: &str, minutes: u32) {
    let mut fields = serde_json::Map::new();
    fields.insert("topics".into(), json!({ "idleMinutes": minutes }));
    assert!(
        rig.core
            .workspace
            .update_record("bots", bot_id, fields)
            .unwrap()
    );
}

async fn preview(rig: &Rig, bot_id: &str) -> Value {
    rig.client()
        .call(
            cypher_rpc::methods::PREVIEW_TOPIC_CUT,
            json!({ "botId": bot_id }),
        )
        .await
        .expect("PreviewTopicCut")
}

fn row_shape(rows: &[BotSegment]) -> Vec<String> {
    rows.iter()
        .map(|s| {
            format!(
                "{} {} {:?} {:?} {:?} {:?}",
                s.id, s.seq, s.state, s.range, s.seal, s.next
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "by hand, on a copy of real data (TOPICS_COPY_*)"]
async fn migrate_a_copy_of_real_data() {
    let src_path = env("TOPICS_COPY_SRC");
    let chat_id = env("TOPICS_COPY_CHAT");
    let dir = std::path::PathBuf::from(env("TOPICS_COPY_DIR"));
    let data = dir.join("data");
    assert!(!data.exists(), "{} exists: use a fresh dir", data.display());
    let mut report = serde_json::Map::new();

    // ── import ──
    let started = Instant::now();
    let src = source(&src_path);
    let stored = stored_doc(&src, &chat_id);
    let stored_bytes = stored.stored_len();
    let deltas = stored.deltas.len();
    let snapshot = stored.into_snapshot().expect("merge the doc");
    let all = items(&src);
    let bot = all
        .iter()
        .find(|(key, item)| {
            key.starts_with("row/bots/") && field(item, "chatId") == chat_id.as_str()
        })
        .map(|(_, item)| item.clone())
        .expect("the workspace whose chat this is");
    let bot_id = bot["id"].as_str().unwrap().to_string();
    let wanted = |key: &str, item: &Value| -> bool {
        key == format!("row/chats/{chat_id}")
            || key == format!("row/sessions/{chat_id}")
            || ((key.starts_with("row/botWork/") || key.starts_with("row/botActivity/"))
                && field(item, "botId") == bot_id.as_str())
    };
    // This engine stands in for the workspace's host: its device id
    // replaces the host's on the rows it imports.
    let host_device = field(&bot, "hostDeviceId").as_str().unwrap().to_string();
    let device = super::uuid();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("device-id"), &device).unwrap();
    let mut rows: Vec<(String, Vec<u8>)> = all
        .iter()
        .filter(|(key, item)| wanted(key, item))
        .map(|(key, item)| {
            let mut item = item.clone();
            if let Some(fields) = item["fields"].as_object_mut() {
                for name in ["deviceId", "hostDeviceId"] {
                    if fields.get(name).and_then(Value::as_str) == Some(host_device.as_str()) {
                        fields.insert(name.into(), json!(device));
                    }
                }
            }
            (key.clone(), serde_json::to_vec(&item).unwrap())
        })
        .collect();
    let plans = rows
        .iter()
        .filter(|(key, _)| key.starts_with("row/botWork/"))
        .count();
    // The workspace is first hosted elsewhere, so nothing acts on it before
    // the dry runs; it moves to this engine for the migration.
    let mut foreign = bot.clone();
    foreign["fields"]["hostDeviceId"] = json!("elsewhere");
    rows.push((
        format!("row/bots/{bot_id}"),
        serde_json::to_vec(&foreign).unwrap(),
    ));
    let source_meta = meta(&src);
    rows.push((
        "meta".into(),
        serde_json::to_vec(&json!({
            "v": 1,
            "resyncEpoch": source_meta["resyncEpoch"],
            "deviceId": "copy",
            "serverSeq": 0,
            "gcFloor": 0,
            "clock": source_meta["clock"],
        }))
        .unwrap(),
    ));
    let profile = cypher_engine::EngineProfile::development(
        &data,
        cypher_engine::DEFAULT_ORG_ID,
        cypher_engine::DEFAULT_USER_ID,
    );
    let store = DocsStore::open(profile.store_root()).unwrap();
    store.write_registry_items(&rows, &[], None).unwrap();
    store.save_snapshot(&chat_id, &snapshot).unwrap();
    drop(store);
    drop(src);
    report.insert(
        "import".into(),
        json!({
            "storedBytes": stored_bytes,
            "deltas": deltas,
            "snapshotBytes": snapshot.len(),
            "registryRows": rows.len() - 1,
            "plans": plans,
            "ms": started.elapsed().as_millis() as u64,
        }),
    );

    let rig = Rig::at(&data);
    rig.core.bots.hold_topics_host(true);
    assert_eq!(rig.core.device_id, device);
    let raw = super::support::entries(&rig.core, &chat_id);
    let joined = cypher_doc::join_continuation_entries(raw.clone());
    let owner_like = joined
        .iter()
        .filter(|e| e.role == cypher_doc::MessageRole::User)
        .count();
    report.insert(
        "doc".into(),
        json!({
            "docBytes": rig.core.doc_host.doc_bytes(&chat_id).unwrap(),
            "entries": raw.len(),
            "joinedEntries": joined.len(),
            "userEntries": owner_like,
            "firstAt": joined.first().map(|e| e.created_at),
            "lastAt": joined.last().map(|e| e.completed_at.unwrap_or(e.created_at)),
        }),
    );

    // ── dry runs ──
    let mut dry = serde_json::Map::new();
    for minutes in IDLE_CHOICES {
        set_idle(&rig, &bot_id, minutes).await;
        let started = Instant::now();
        let cut = preview(&rig, &bot_id).await;
        let ranges = ranges_of(&cut);
        dry.insert(
            format!("{minutes}"),
            json!({
                "ms": started.elapsed().as_millis() as u64,
                "ranges": ranges.iter().map(range_row).collect::<Vec<_>>(),
            }),
        );
    }
    report.insert("preview".into(), Value::Object(dry));
    set_idle(&rig, &bot_id, p::DEFAULT_IDLE_MINUTES).await;
    assert!(rig.rows(&bot_id).is_empty(), "the dry runs wrote nothing");
    let expected = ranges_of(&preview(&rig, &bot_id).await);

    // ── the migration, killed half-way ──
    let mut host = serde_json::Map::new();
    host.insert("hostDeviceId".into(), json!(rig.core.device_id));
    assert!(
        rig.core
            .workspace
            .update_record("bots", &bot_id, host)
            .unwrap()
    );
    rig.core
        .bots
        .set_topic_fault(Some(TopicFault::MigrationAfter(5)));
    let started = Instant::now();
    rig.tick(now()).await;
    let first_run_ms = started.elapsed().as_millis() as u64;
    let killed_rows = rig.rows(&bot_id).len();
    let killed_chat = rig.bot(&bot_id).chat_id;
    let started = Instant::now();
    let rig = rig.restart().await;
    rig.core.bots.hold_topics_host(true);
    let restart_ms = started.elapsed().as_millis() as u64;
    let started = Instant::now();
    rig.tick(now()).await;
    let resume_ms = started.elapsed().as_millis() as u64;
    let moved = rig.bot(&bot_id);
    eprintln!(
        "migrate_a_copy: first run {first_run_ms} ms ({killed_rows} rows, moved: {}), \
         resume {resume_ms} ms, now {} rows, moved: {}",
        killed_chat != chat_id,
        rig.rows(&bot_id).len(),
        moved.chat_id != chat_id
    );
    assert_ne!(moved.chat_id, chat_id, "the workspace moved to a new topic");
    let rows = rig.rows(&bot_id);
    let ranges: Vec<&BotSegment> = rows.iter().filter(|s| s.range.is_some()).collect();
    assert_eq!(ranges.len(), expected.len(), "the ranges the dry run named");
    for (row, want) in ranges.iter().zip(&expected) {
        assert_eq!(row.entries, want["entries"].as_u64().unwrap() as u32);
        assert_eq!(row.bytes, want["bytes"].as_u64().unwrap());
    }
    // Every entry once, in order.
    let ids: Vec<String> =
        cypher_doc::join_continuation_entries(super::support::entries(&rig.core, &chat_id))
            .into_iter()
            .map(|e| e.id)
            .collect();
    let mut covered = Vec::new();
    for range in &ranges {
        let r = range.range.as_ref().unwrap();
        let from = ids.iter().position(|id| *id == r.from).unwrap();
        let to = ids.iter().position(|id| *id == r.to).unwrap();
        covered.extend(ids[from..=to].iter().cloned());
    }
    let sealed_entries = covered.len();
    let after_seal = ids.len().saturating_sub(sealed_entries);
    assert_eq!(
        covered[..],
        ids[..sealed_entries],
        "every entry once, in order"
    );
    let posts = super::support::entries(&rig.core, &moved.chat_id)
        .iter()
        .filter(|e| e.id.starts_with(p::TOPIC_POST_PREFIX))
        .count();
    assert_eq!(posts, 1, "one topic post");

    // ── once more: nothing to do ──
    let shape = row_shape(&rows);
    let chats = rig.core.workspace.read_chats().unwrap().len();
    let started = Instant::now();
    rig.tick(now()).await;
    rig.tick(now() + 60_000).await;
    let again_ms = started.elapsed().as_millis() as u64;
    assert_eq!(row_shape(&rig.rows(&bot_id)), shape, "nothing rewritten");
    assert_eq!(
        rig.core.workspace.read_chats().unwrap().len(),
        chats,
        "no chat made"
    );

    let digest = rig
        .client()
        .call(
            cypher_rpc::methods::GET_TOPIC_DIGEST,
            json!({ "chatId": moved.chat_id }),
        )
        .await
        .unwrap();
    report.insert(
        "migration".into(),
        json!({
            "killedAfterStep": 5,
            "firstRunMs": first_run_ms,
            "rowsWhenKilled": killed_rows,
            "chatMovedWhenKilled": killed_chat != chat_id,
            "restartMs": restart_ms,
            "resumeMs": resume_ms,
            "againMs": again_ms,
            "ranges": ranges.len(),
            "current": { "seq": rows.iter().find(|s| s.id == moved.chat_id).map(|s| s.seq) },
            "entriesInRanges": sealed_entries,
            "entriesAfterTheCut": after_seal,
            "legacyThread": format!("{:?}", rig.core.workspace.chat(&chat_id).unwrap().unwrap().bot.unwrap().thread),
        }),
    );
    report.insert("newTopic".into(), json!(moved.chat_id));
    report.insert("digest".into(), digest);
    rig.core.workspace.flush();
    rig.core.shutdown().await;
    let report = Value::Object(report);
    std::fs::write(
        dir.join("report.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
    let mut shown = report.clone();
    shown["digest"] = json!("(in report.json)");
    println!(
        "migrate_a_copy: {}",
        serde_json::to_string_pretty(&shown).unwrap()
    );
}
