//! Which registry rows own sync rooms (`protocol/vectors/room-owners-v1.json`,
//! docs/design/cloud-delete.md §5.1): the engine's table, the memory store
//! and archive ids it names, and that every registry row kind the engine
//! declares is classified. The Edge runs the same file
//! (`apps/edge/src/registry/room-owners.test.ts`).

use std::collections::BTreeSet;
use std::path::Path;

use cypher_proto::MemoryScope;
use cypher_proto::rooms::{ROOM_OWNERS, RoomLifecycle, room_doc_ids};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../../protocol/vectors/room-owners-v1.json"
    ))
    .unwrap()
}

/// A doc rule as `(maxChars, suffix)`.
fn rule(value: &Value) -> (Option<usize>, String) {
    (
        value
            .get("maxChars")
            .and_then(Value::as_u64)
            .map(|n| n as usize),
        value
            .get("suffix")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    )
}

#[test]
fn the_table_is_the_vector_files() {
    let v = vectors();
    let kinds = v["kinds"].as_array().unwrap();
    assert_eq!(kinds.len(), ROOM_OWNERS.len(), "kinds differ in number");
    for (case, owner) in kinds.iter().zip(ROOM_OWNERS) {
        assert_eq!(case["kind"], owner.kind);
        let lifecycle = match owner.lifecycle {
            RoomLifecycle::Chat => "chat",
            RoomLifecycle::Kept => "kept",
        };
        assert_eq!(case["lifecycle"], lifecycle, "{}", owner.kind);
        let docs: Vec<_> = case["docs"].as_array().unwrap().iter().map(rule).collect();
        let table: Vec<_> = owner
            .docs
            .iter()
            .map(|r| (r.max_chars, r.suffix.to_string()))
            .collect();
        assert_eq!(docs, table, "{}", owner.kind);
    }
}

#[test]
fn rows_own_the_doc_ids_the_file_names() {
    for case in vectors()["docIds"].as_array().unwrap() {
        let expect: Vec<String> = case["docIds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            room_doc_ids(case["kind"].as_str().unwrap(), case["id"].as_str().unwrap()),
            expect,
            "{}",
            case["name"]
        );
    }
}

/// The ids the memory engine opens are the ones a `memoryStores` row owns.
#[test]
fn memory_stores_and_archives_are_named_as_the_file_says() {
    for case in vectors()["memoryScopes"].as_array().unwrap() {
        let scope: MemoryScope = serde_json::from_value(case["scope"].clone()).unwrap();
        let user_key = case["userKey"].as_str().unwrap();
        let store = scope.store_id(user_key);
        let archive = scope.archive_id(user_key);
        assert_eq!(store, case["storeId"].as_str().unwrap(), "{scope:?}");
        assert_eq!(archive, case["archiveId"].as_str().unwrap(), "{scope:?}");
        assert_eq!(
            room_doc_ids(cypher_proto::KIND_MEMORY_STORES, &store),
            [store.clone(), archive],
            "{scope:?}"
        );
    }
}

/// `pub const KIND_X: &str = "x";` declarations under `dir`, recursively.
fn declared_kinds(dir: &Path, out: &mut BTreeSet<(String, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            declared_kinds(&path, out);
            continue;
        }
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for line in text.lines() {
            let Some(rest) = line.trim().split("const KIND_").nth(1) else {
                continue;
            };
            let Some((_, value)) = rest.split_once(": &str = \"") else {
                continue;
            };
            let Some((value, _)) = value.split_once('"') else {
                continue;
            };
            out.insert((value.to_string(), path.display().to_string()));
        }
    }
}

/// A registry row kind the engine declares is either a room owner (and in
/// the table) or listed as owning none: adding a kind means deciding.
#[test]
fn every_declared_row_kind_is_classified() {
    let v = vectors();
    let owners: BTreeSet<&str> = v["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["kind"].as_str().unwrap())
        .collect();
    let none: BTreeSet<&str> = v["notRoomOwning"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k.as_str().unwrap())
        .collect();
    assert!(owners.is_disjoint(&none), "a kind is in both lists");

    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut declared = BTreeSet::new();
    for entry in std::fs::read_dir(&crates).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            declared_kinds(&src, &mut declared);
        }
    }
    let values: BTreeSet<&str> = declared.iter().map(|(v, _)| v.as_str()).collect();
    // The scan finds the kinds it must (one per crate that declares them).
    for known in ["chats", "devices", "memoryStores", "botWork", "botSegments"] {
        assert!(values.contains(known), "scan missed {known}");
    }
    for (kind, path) in &declared {
        assert!(
            owners.contains(kind.as_str()) || none.contains(kind.as_str()),
            "row kind {kind:?} ({path}) is in neither `kinds` nor `notRoomOwning` of \
             protocol/vectors/room-owners-v1.json: decide whether its rows own sync rooms"
        );
    }
    // And the file lists no kind the engine no longer has.
    for kind in owners.iter().chain(&none) {
        assert!(values.contains(kind), "{kind} is not declared anywhere");
    }
}
