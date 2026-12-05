//! The service's pure pieces; the tools, views and passes run against a
//! real engine in `tests/memory.rs`.

use loro::LoroDoc;

use cypher_proto::{MEMORY_INDEX, MemoryAction, MemoryAuthor};

use super::doc::StoreDoc;
use super::{Fit, Planned, Room, apply, check_limits, line_summary, over_target_note, user_key};

fn planned(path: &str, text: Option<&str>) -> Planned {
    Planned {
        path: path.into(),
        text: text.map(String::from),
        from: None,
    }
}

#[test]
fn line_summaries_say_what_changed() {
    assert_eq!(line_summary("a\nb\n", "a\nb\nc\n"), "Added 1 line");
    assert_eq!(line_summary("a\nb\nc\n", "a\n"), "Removed 2 lines");
    assert_eq!(line_summary("a\nb\n", "a\nB\n"), "Changed 1 line");
    assert_eq!(line_summary("a\n", "b\nc\n"), "Added 2 lines, removed 1");
    assert_eq!(line_summary("a\n", "a\n"), "Updated");
}

#[test]
fn the_user_key_is_stable_and_private() {
    let key = user_key("org", "user");
    assert_eq!(key, user_key("org", "user"));
    assert_ne!(key, user_key("org", "someone"));
    assert_eq!(key.len(), 16);
    assert!(!key.contains("user"));
}

#[test]
fn applying_logs_who_changed_what_and_flags_the_owners_text() {
    let doc = LoroDoc::new();
    let store = StoreDoc::new(&doc);
    apply(
        &store,
        &planned(MEMORY_INDEX, Some("- mine\n")),
        &MemoryAuthor::Owner,
        None,
    )
    .unwrap();
    let agent = MemoryAuthor::Session {
        chat_id: "c1".into(),
        title: Some("Fix the build".into()),
    };
    apply(
        &store,
        &planned(MEMORY_INDEX, Some("- mine, corrected\n")),
        &agent,
        None,
    )
    .unwrap();
    apply(
        &store,
        &planned("/testing.md", Some("cargo test")),
        &agent,
        Some("fetched a web page (https://example.com)"),
    )
    .unwrap();
    let changes = store.changes();
    assert_eq!(changes.len(), 3);
    assert_eq!(changes[0].path, "/testing.md");
    assert_eq!(changes[0].action, MemoryAction::Create);
    assert!(!changes[0].owner_text);
    assert_eq!(
        changes[0].untrusted.as_deref(),
        Some("fetched a web page (https://example.com)"),
        "saved, and marked with what the run had read"
    );
    assert!(changes[1].untrusted.is_none());
    assert_eq!(changes[1].action, MemoryAction::Edit);
    assert!(changes[1].owner_text, "an agent changed the owner's line");
    assert_eq!(changes[1].before.as_deref(), Some("- mine"));
    assert!(changes[1].undo.is_some());
    assert_eq!(store.file(MEMORY_INDEX).unwrap().author, agent);
    // Deleting a missing file is refused, not logged.
    assert!(apply(&store, &planned("/nope.md", None), &agent, None).is_err());
    assert_eq!(store.changes().len(), 3);
}

#[test]
fn limits_are_refused_with_the_reason() {
    let doc = LoroDoc::new();
    let store = StoreDoc::new(&doc);
    let big = "x".repeat(cypher_proto::MEMORY_FILE_MAX + 1);
    let err = check_limits(&store, &planned("/big.md", Some(&big)), Room::Reserve).unwrap_err();
    assert!(err.message.contains("at most 64 KB"), "{}", err.message);
    assert!(!err.reclaim, "a file too long is the write's to fix");
    let fine = check_limits(&store, &planned("/ok.md", Some("fine")), Room::Reserve);
    assert_eq!(fine.unwrap(), Fit::Under);
    let gone = check_limits(&store, &planned("/gone.md", None), Room::Reserve);
    assert_eq!(gone.unwrap(), Fit::Under);
}

const KB: usize = 1024;

/// A store of `files` files of `size` bytes each, `/f<n>.md`.
fn filled(files: usize, size: usize) -> LoroDoc {
    let doc = LoroDoc::new();
    let store = StoreDoc::new(&doc);
    for n in 0..files {
        store
            .put(
                &format!("/f{n}.md"),
                &"x".repeat(size),
                &MemoryAuthor::Owner,
                1,
            )
            .unwrap();
    }
    store.commit();
    doc
}

fn session() -> MemoryAuthor {
    MemoryAuthor::Session {
        chat_id: "c1".into(),
        title: None,
    }
}

/// A run someone waits on writes past the target into the reserve (saved,
/// with a reclaim asked for); only past the reserve is it refused, and then
/// it is told a reclaim comes, not to tidy. A pass gets no reserve.
#[test]
fn an_interactive_write_may_go_over_the_target_a_pass_may_not() {
    assert_eq!(Room::of(&session()), Room::Reserve);
    assert_eq!(Room::of(&MemoryAuthor::Owner), Room::Reserve);
    assert_eq!(
        Room::of(&MemoryAuthor::Consolidation {
            pass_id: "p".into()
        }),
        Room::Target
    );
    // 8 × 63 KB = 504 KB, under the 512 KB target.
    let doc = filled(8, 63 * KB);
    let store = StoreDoc::new(&doc);
    let write = |path: &str, size: usize, room: Room| {
        check_limits(&store, &planned(path, Some(&"y".repeat(size))), room)
    };

    // Under the target: as ever.
    assert_eq!(write("/a.md", 4 * KB, Room::Reserve).unwrap(), Fit::Under);
    assert_eq!(write("/a.md", 8 * KB, Room::Target).unwrap(), Fit::Under);

    // Crossing it: saved, over the target.
    assert_eq!(
        write("/a.md", 10 * KB, Room::Reserve).unwrap(),
        Fit::OverTarget {
            bytes: 514 * KB,
            files: 9
        }
    );
    // A pass may not cross it.
    let err = write("/a.md", 10 * KB, Room::Target).unwrap_err();
    assert!(
        err.message
            .contains("over its 512 KB target, which a pass must leave it under"),
        "{}",
        err.message
    );
    assert!(!err.reclaim, "the pass is the reclaim");

    // Within the reserve: 504 + 64 = 568 KB ≤ 576 KB.
    assert!(matches!(
        write("/a.md", 64 * KB, Room::Reserve).unwrap(),
        Fit::OverTarget { bytes, .. } if bytes == 568 * KB
    ));

    // Beyond the reserve: refused, saying a reclaim comes.
    store
        .put("/a.md", &"y".repeat(60 * KB), &session(), 2)
        .unwrap();
    let err = write("/b.md", 20 * KB, Room::Reserve).unwrap_err();
    assert!(
        err.reclaim,
        "a write past the reserve asks for a reclaim too"
    );
    assert!(
        err.message
            .contains("584 KB; 576 KB is the most until it is tidied")
            && err
                .message
                .contains("A background pass has been asked to tidy it")
            && err.message.contains("save this again later")
            && err.message.contains("Don't delete or merge notes"),
        "{}",
        err.message
    );
    assert!(!err.message.contains("Remove or merge what is stale first"));

    // A write that doesn't grow an over-full store always fits, so
    // anyone (the pass most of all) can edit it down.
    for room in [Room::Reserve, Room::Target] {
        assert_eq!(write("/f0.md", 10 * KB, room).unwrap(), Fit::Under);
        assert_eq!(write("/a.md", 60 * KB, room).unwrap(), Fit::Under);
        assert_eq!(
            check_limits(&store, &planned("/f1.md", None), room).unwrap(),
            Fit::Under
        );
    }
}

/// Files count the same way: 200 is the target, 20 more the reserve.
#[test]
fn files_have_a_target_and_a_reserve_too() {
    let doc = filled(cypher_proto::MEMORY_FILES_TARGET, 10);
    let store = StoreDoc::new(&doc);
    let new = |path: &str, room: Room| check_limits(&store, &planned(path, Some("z")), room);
    assert_eq!(
        new("/new.md", Room::Reserve).unwrap(),
        Fit::OverTarget {
            bytes: 200 * 10 + 1,
            files: 201
        }
    );
    let err = new("/new.md", Room::Target).unwrap_err();
    assert!(
        err.message.contains("200 files, its target"),
        "{}",
        err.message
    );
    assert!(!err.reclaim);
    // Editing one there is fits.
    assert_eq!(new("/f3.md", Room::Target).unwrap(), Fit::Under);

    let doc = filled(
        cypher_proto::MEMORY_FILES_TARGET + cypher_proto::MEMORY_FILES_RESERVE,
        10,
    );
    let store = StoreDoc::new(&doc);
    let err = check_limits(&store, &planned("/new.md", Some("z")), Room::Reserve).unwrap_err();
    assert!(err.reclaim);
    assert!(
        err.message
            .contains("memory has 220 files, the most until it is tidied")
            && err.message.contains("asked to tidy it"),
        "{}",
        err.message
    );
    // An edit, or a rename (no new file), still fits.
    assert_eq!(
        check_limits(&store, &planned("/f3.md", Some("zz")), Room::Reserve).unwrap(),
        Fit::Under
    );
    let rename = Planned {
        path: "/moved.md".into(),
        text: Some("x".repeat(10)),
        from: Some("/f3.md".into()),
    };
    assert_eq!(
        check_limits(&store, &rename, Room::Target).unwrap(),
        Fit::Under
    );
}

/// The note on a write over the target asks nothing of the run.
#[test]
fn the_over_target_note_is_quiet() {
    let note = over_target_note(530 * KB, 12);
    assert_eq!(
        note,
        "(Memory is now 530 KB, over its 512 KB target; a background pass will tidy it. \
         Nothing to do here: carry on and keep saving as usual.)"
    );
    let note = over_target_note(100 * KB, 201);
    assert!(
        note.starts_with("(Memory now has 201 files, over its target of 200;"),
        "{note}"
    );
    for word in ["delete", "remove", "merge", "stale"] {
        assert!(!note.to_lowercase().contains(word), "{note}");
    }
}
