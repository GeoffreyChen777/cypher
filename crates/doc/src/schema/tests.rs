use super::*;
use crate::parts::fold_event_into_parts;
use cypher_proto::{AgentEvent, ToolCall};

fn user_entry(id: &str, text: &str) -> SessionMessageEntry {
    SessionMessageEntry {
        id: id.into(),
        role: MessageRole::User,
        parts: vec![MessagePart::Text {
            id: "t0".into(),
            text: text.into(),
            agent_text: None,
        }],
        created_at: 1,
        device_id: "dev-a".into(),
        status: Some(MessageStatus::Complete),
        continuation_of: None,
        completed_at: None,
        comments: Vec::new(),
        models: Vec::new(),
        turn_changes: None,
        recovery: None,
    }
}

#[test]
fn round_trips_message_entries() {
    let doc = SessionDoc::init("chat-1").unwrap();
    doc.push_message(&user_entry("m1", "hello")).unwrap();
    let entries = doc.read_entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "m1");
    assert_eq!(
        entries[0].parts,
        vec![MessagePart::Text {
            id: "t0".into(),
            text: "hello".into(),
            agent_text: None,
        }]
    );
    assert_eq!(doc.chat_id().as_deref(), Some("chat-1"));
}

#[test]
fn round_trips_message_comments() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let mut commented = user_entry("m1", "");
    commented.comments = vec![MessageComment {
        quote: "a \"quoted\"\nline".into(),
        comment: "why?".into(),
    }];
    doc.push_message(&commented).unwrap();
    doc.push_message(&user_entry("m2", "plain")).unwrap();
    let other = LoroDoc::new();
    other.import(&doc.export_snapshot().unwrap()).unwrap();
    let entries = SessionDoc::from_doc(other).read_entries().unwrap();
    assert_eq!(entries[0].comments, commented.comments);
    assert!(entries[1].comments.is_empty());
}

#[test]
fn round_trips_post_parts_and_older_readers_see_their_text() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let post = MessagePart::Post {
        id: "p0".into(),
        text: "Two sessions are stuck.".into(),
        from: cypher_proto::BotPost::Routine {
            routine_id: "r1".into(),
            name: "Morning brief".into(),
            outcome: cypher_proto::RunOutcome::Done,
            run_at: 7,
            thread_chat_id: Some("thread-1".into()),
            ended_at: Some(9),
        },
    };
    let mut entry = user_entry("m1", "");
    entry.role = MessageRole::Assistant;
    entry.parts = vec![post.clone()];
    doc.push_message(&entry).unwrap();
    assert_eq!(doc.read_entries().unwrap()[0].parts, vec![post]);

    // A reader that doesn't know the kind falls back to a text part.
    let raw = doc
        .doc()
        .get_list("messages")
        .get_deep_value()
        .to_json_value();
    let part = raw[0]["parts"][0].clone();
    assert_eq!(part["kind"], "post");
    assert_eq!(part["text"], "Two sessions are stuck.");
    assert_eq!(part["from"]["kind"], "routine");

    // A source from a newer engine still renders its text.
    let future: DocPartJson = serde_json::from_value(serde_json::json!({
        "id": "p1", "kind": "post", "text": "hi", "from": { "kind": "somethingNew" }
    }))
    .unwrap();
    assert_eq!(
        from_doc_part(future),
        MessagePart::Post {
            id: "p1".into(),
            text: "hi".into(),
            from: cypher_proto::BotPost::Unknown,
        }
    );
}

#[test]
fn remove_messages_truncates_and_leaves_the_prefix_intact() {
    let doc = SessionDoc::init("chat-1").unwrap();
    for id in ["m1", "m2", "m3", "m4"] {
        doc.push_message(&user_entry(id, id)).unwrap();
    }
    let cut: std::collections::HashSet<String> =
        ["m2".to_string(), "m4".to_string()].into_iter().collect();
    assert_eq!(doc.remove_messages(&cut).unwrap(), 2);
    let left: Vec<String> = doc
        .read_entries()
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(left, vec!["m1".to_string(), "m3".to_string()]);
    // Idempotent: the ids are already gone.
    assert_eq!(doc.remove_messages(&cut).unwrap(), 0);
    // An empty set never touches the doc.
    assert_eq!(
        doc.remove_messages(&std::collections::HashSet::new())
            .unwrap(),
        0
    );
    assert_eq!(doc.read_entries().unwrap().len(), 2);
}

#[test]
fn resolve_input_stamps_the_part_in_place() {
    let doc = SessionDoc::init("chat-1").unwrap();
    doc.push_message(&SessionMessageEntry {
        id: "m1".into(),
        role: MessageRole::Assistant,
        parts: vec![MessagePart::Input {
            id: "r1".into(),
            request_id: "r1".into(),
            questions: vec![],
            resolved: false,
            answers: None,
        }],
        created_at: 1,
        device_id: "dev-a".into(),
        // The orphan case: the run died and recovery stamped the entry.
        status: Some(MessageStatus::Aborted),
        continuation_of: None,
        completed_at: None,
        comments: Vec::new(),
        models: Vec::new(),
        turn_changes: None,
        recovery: None,
    })
    .unwrap();
    assert!(!doc.resolve_input("nope").unwrap());
    let chosen = vec![cypher_proto::UserInputAnswer {
        question_id: "q1".into(),
        labels: vec!["staging".into()],
    }];
    assert!(doc.resolve_input_with_answers("r1", Some(&chosen)).unwrap());
    let entries = doc.read_entries().unwrap();
    assert!(matches!(
        &entries[0].parts[0],
        MessagePart::Input {
            resolved: true,
            answers: Some(saved),
            ..
        } if saved == &chosen
    ));

    // Also prove the streaming SegmentWriter path persists `answers` into Loro.
    let mut writer = SegmentWriter::begin(&doc, "m-stream", "dev-a", 2).unwrap();
    let mut folded = Vec::new();
    let q = cypher_proto::UserInputQuestion {
        id: "q-env".into(),
        header: "Env".into(),
        question: "Which env?".into(),
        options: vec!["staging".into(), "prod".into()],
        multi_select: false,
        permission: None,
        asked_by: None,
    };
    crate::fold_event_into_parts(
        &mut folded,
        &cypher_proto::AgentEvent::InputRequested {
            request_id: "r-stream".into(),
            questions: vec![q],
        },
    );
    writer.sync(&folded).unwrap();
    let stream_ans = vec![cypher_proto::UserInputAnswer {
        question_id: "q-env".into(),
        labels: vec!["staging".into()],
    }];
    crate::fold_event_into_parts(
        &mut folded,
        &cypher_proto::AgentEvent::InputResolved {
            request_id: "r-stream".into(),
            answers: Some(stream_ans.clone()),
        },
    );
    writer.finish(&folded, MessageStatus::Complete).unwrap();
    let entries = doc.read_entries().unwrap();
    assert!(matches!(
        &entries[1].parts[0],
        MessagePart::Input {
            resolved: true,
            answers: Some(saved),
            ..
        } if saved == &stream_ans
    ));
}

#[test]
fn snapshot_round_trips_between_docs() {
    let doc = SessionDoc::init("chat-1").unwrap();
    doc.push_message(&user_entry("m1", "hello")).unwrap();
    let bytes = doc.export_snapshot().unwrap();

    let other = LoroDoc::new();
    other.import(&bytes).unwrap();
    let restored = SessionDoc::from_doc(other);
    assert_eq!(
        restored.read_entries().unwrap(),
        doc.read_entries().unwrap()
    );
}

#[test]
fn two_peers_converge_on_concurrent_inserts() {
    let a = SessionDoc::init("chat-1").unwrap();
    let b = SessionDoc::from_doc({
        let d = LoroDoc::new();
        d.import(&a.export_snapshot().unwrap()).unwrap();
        d
    });
    a.push_message(&user_entry("m-a", "from a")).unwrap();
    b.push_message(&user_entry("m-b", "from b")).unwrap();

    // Cross-import updates.
    let a_update = a
        .doc()
        .export(ExportMode::updates(&b.doc().oplog_vv()))
        .unwrap();
    let b_update = b
        .doc()
        .export(ExportMode::updates(&a.doc().oplog_vv()))
        .unwrap();
    b.doc().import(&a_update).unwrap();
    a.doc().import(&b_update).unwrap();

    let ea = a.read_entries().unwrap();
    let eb = b.read_entries().unwrap();
    assert_eq!(ea, eb);
    assert_eq!(ea.len(), 2); // one insert from each peer, converged in the same order
}

#[test]
fn segment_writer_streams_text_incrementally() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let mut writer = SegmentWriter::begin(&doc, "a1", "dev-a", 5).unwrap();

    let mut folded = Vec::new();
    fold_event_into_parts(&mut folded, &AgentEvent::TextDelta { text: "Hel".into() });
    writer.sync(&folded).unwrap();
    fold_event_into_parts(&mut folded, &AgentEvent::TextDelta { text: "lo".into() });
    writer.sync(&folded).unwrap();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::ToolCall {
            id: "tool-1".into(),
            call: ToolCall::Exec {
                command: "ls".into(),
            },
        },
    );
    writer.sync(&folded).unwrap();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::ToolResult {
            id: "tool-1".into(),
            is_error: false,
            output: None,
            diff: None,
            permission: None,
        },
    );
    writer.sync(&folded).unwrap();
    writer.finish(&folded, MessageStatus::Complete).unwrap();

    let entries = doc.read_entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].status, Some(MessageStatus::Complete));
    assert_eq!(entries[0].parts.len(), 2);
    match &entries[0].parts[0] {
        MessagePart::Text { text, .. } => assert_eq!(text, "Hello"),
        other => panic!("unexpected {other:?}"),
    }
    match &entries[0].parts[1] {
        MessagePart::Tool {
            resolved, is_error, ..
        } => {
            assert!(*resolved);
            assert!(!*is_error);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn segment_writer_streams_reasoning_under_its_own_key() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let mut writer = SegmentWriter::begin(&doc, "a1", "dev-a", 5).unwrap();
    let mut folded = Vec::new();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::ReasoningDelta {
            text: "Weigh ".into(),
        },
    );
    writer.sync(&folded).unwrap();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::ReasoningDelta {
            text: "the options.".into(),
        },
    );
    writer.sync(&folded).unwrap();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::TextDelta {
            text: "Done.".into(),
        },
    );
    writer.finish(&folded, MessageStatus::Complete).unwrap();

    assert_eq!(
        doc.read_entries().unwrap()[0].parts,
        [
            MessagePart::Reasoning {
                id: "r0".into(),
                text: "Weigh the options.".into(),
            },
            MessagePart::Text {
                id: "t1".into(),
                text: "Done.".into(),
                agent_text: None,
            },
        ]
    );
    // Readers older than the kind decode an unknown kind as a text part
    // from `text`. With none they get an empty one, which they skip —
    // never the thinking shown as the answer.
    let raw = doc
        .doc()
        .get_list("messages")
        .get_deep_value()
        .to_json_value();
    let part = &raw[0]["parts"][0];
    assert_eq!(part["kind"], "reasoning");
    assert_eq!(part["reasoning"], "Weigh the options.");
    assert!(part.get("text").is_none());
}

#[test]
fn only_a_commit_that_grew_reasoning_alone_is_deferrable() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let marks = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let _sub = doc.doc().subscribe_local_update(Box::new({
        let marks = marks.clone();
        move |_| {
            marks.lock().unwrap().push(local_commit_is_deferrable());
            true
        }
    }));
    let mut writer = SegmentWriter::begin(&doc, "a1", "dev-a", 5).unwrap();
    let mut folded = Vec::new();
    for event in [
        AgentEvent::ReasoningDelta { text: "a".into() }, // new thought
        AgentEvent::ReasoningDelta { text: "b".into() }, // growth
        AgentEvent::TextDelta { text: "x".into() },      // answer text
        AgentEvent::ReasoningDelta { text: "c".into() }, // a later thought
    ] {
        fold_event_into_parts(&mut folded, &event);
        writer.sync(&folded).unwrap();
    }
    writer.finish(&folded, MessageStatus::Complete).unwrap();
    // begin, a, b, x, c, finish (status + completedAt).
    assert_eq!(
        *marks.lock().unwrap(),
        [false, true, true, false, true, false]
    );
    assert!(
        !local_commit_is_deferrable(),
        "the mark never outlives its commit"
    );
}

#[test]
fn segment_writer_classifies_streaming_reasoning_input_and_finish_commits() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let kinds = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let _sub = doc.doc().subscribe_local_update(Box::new({
        let kinds = kinds.clone();
        move |_| {
            kinds.lock().unwrap().push(local_commit_kind());
            true
        }
    }));
    let mut writer = SegmentWriter::begin(&doc, "a1", "dev-a", 5).unwrap();
    let mut folded = Vec::new();
    for event in [
        AgentEvent::ReasoningDelta {
            text: "plan".into(),
        },
        AgentEvent::TextDelta {
            text: "hello".into(),
        },
        AgentEvent::TextDelta {
            text: " world".into(),
        },
        AgentEvent::InputRequested {
            request_id: "req-1".into(),
            questions: vec![cypher_proto::UserInputQuestion {
                id: "q1".into(),
                header: "Confirm".into(),
                question: "Run it?".into(),
                options: vec![],
                multi_select: false,
                permission: None,
                asked_by: None,
            }],
        },
        AgentEvent::InputResolved {
            request_id: "req-1".into(),
            answers: None,
        },
    ] {
        fold_event_into_parts(&mut folded, &event);
        writer.sync(&folded).unwrap();
    }
    // Add one final delta right before finish to verify finish bundles it into
    // a single Eager commit without emitting an intermediate Streaming commit.
    fold_event_into_parts(&mut folded, &AgentEvent::TextDelta { text: "!".into() });
    writer.finish(&folded, MessageStatus::Complete).unwrap();
    assert_eq!(
        *kinds.lock().unwrap(),
        [
            LocalCommitKind::Streaming,  // begin
            LocalCommitKind::Deferrable, // reasoning
            LocalCommitKind::Streaming,  // text
            LocalCommitKind::Streaming,  // text growth
            LocalCommitKind::Eager,      // InputRequested
            LocalCommitKind::Eager,      // InputResolved
            LocalCommitKind::Eager,      // finish (trailing text + status/completedAt)
        ]
    );
    assert_eq!(
        local_commit_kind(),
        LocalCommitKind::Eager,
        "thread-local commit kind never leaks after commit"
    );
    let entries = doc.read_entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].status, Some(MessageStatus::Complete));
    let texts: Vec<&str> = entries[0]
        .parts
        .iter()
        .filter_map(|p| match p {
            MessagePart::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["hello world", "!"]);
}

fn agent_text_of(doc: &SessionDoc) -> (String, Option<String>) {
    match &doc.read_entries().unwrap()[0].parts[0] {
        MessagePart::Text {
            text, agent_text, ..
        } => (text.clone(), agent_text.clone()),
        other => panic!("unexpected {other:?}"),
    }
}

/// A replace-mode translation rewrites the text wholesale; the answer the
/// model wrote survives in Loro as the part's agent version.
#[test]
fn segment_writer_keeps_the_original_under_a_translation() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let mut writer = SegmentWriter::begin(&doc, "a1", "dev-a", 5).unwrap();
    let mut folded = Vec::new();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::TextDelta {
            text: "The answer.".into(),
        },
    );
    writer.sync(&folded).unwrap();
    for frame in ["The answer.", "答", "答案。"] {
        fold_event_into_parts(
            &mut folded,
            &AgentEvent::Translation {
                text: frame.into(),
                source: None,
            },
        );
        writer.sync(&folded).unwrap();
    }
    writer.finish(&folded, MessageStatus::Complete).unwrap();
    assert_eq!(
        agent_text_of(&doc),
        ("答案。".to_string(), Some("The answer.".to_string()))
    );
}

/// Append mode grows the text with the original as its prefix — the
/// writer's append path must still stamp the agent version.
#[test]
fn segment_writer_stamps_the_original_on_an_append_mode_growth() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let mut writer = SegmentWriter::begin(&doc, "a1", "dev-a", 5).unwrap();
    let mut folded = Vec::new();
    fold_event_into_parts(&mut folded, &AgentEvent::TextDelta { text: "Hi.".into() });
    writer.sync(&folded).unwrap();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::Translation {
            text: "Hi.\n\n---\n\n你好。".into(),
            source: None,
        },
    );
    writer.sync(&folded).unwrap();
    assert_eq!(
        agent_text_of(&doc),
        ("Hi.\n\n---\n\n你好。".to_string(), Some("Hi.".to_string()))
    );
}

/// A translation that fails puts the original back — nothing is
/// translated any more, so the agent version must be DELETED in Loro, not
/// just dropped from the fold's mirror.
#[test]
fn a_restored_original_clears_the_agent_version() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let mut writer = SegmentWriter::begin(&doc, "a1", "dev-a", 5).unwrap();
    let mut folded = Vec::new();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::TextDelta {
            text: "Answer".into(),
        },
    );
    writer.sync(&folded).unwrap();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::Translation {
            text: "答".into(),
            source: None,
        },
    );
    writer.sync(&folded).unwrap();
    assert_eq!(agent_text_of(&doc).1.as_deref(), Some("Answer"));
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::Translation {
            text: "Answer".into(),
            source: None,
        },
    );
    writer.finish(&folded, MessageStatus::Complete).unwrap();
    assert_eq!(agent_text_of(&doc), ("Answer".to_string(), None));
}

#[test]
fn user_agent_text_stamps_the_newest_matching_unstamped_prompt() {
    let doc = SessionDoc::init("chat-1").unwrap();
    doc.push_message(&user_entry("m1", "你好")).unwrap();
    doc.push_message(&user_entry("m2", "别的")).unwrap();
    doc.push_message(&user_entry("m3", "你好")).unwrap();
    // Outer whitespace on either side is not a difference.
    assert!(doc.stamp_user_agent_text(" 你好\n", "Hello").unwrap());
    assert!(doc.stamp_user_agent_text("你好", "Hi").unwrap());
    // Every copy is stamped; nothing else matches.
    assert!(!doc.stamp_user_agent_text("你好", "Hey").unwrap());
    assert!(!doc.stamp_user_agent_text("missing", "x").unwrap());
    // An "unchanged" translation is no translation.
    assert!(!doc.stamp_user_agent_text("别的", "别的").unwrap());
    let stamped: Vec<Option<String>> = doc
        .read_entries()
        .unwrap()
        .into_iter()
        .map(|e| match &e.parts[0] {
            MessagePart::Text { agent_text, .. } => agent_text.clone(),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(stamped, vec![Some("Hi".into()), None, Some("Hello".into())]);
}

/// Live progress is transient column state: a ToolCall creates the part
/// without it, ToolProgress writes the tail into Loro, and ToolResult
/// CLEARS it (the delete must actually land in Loro — not just in the
/// fold's in-memory mirror — or a settled chip keeps a stale live tail).
#[test]
fn segment_writer_persists_progress_and_clears_on_resolve() {
    let doc = SessionDoc::init("chat-4").unwrap();
    let mut writer = SegmentWriter::begin(&doc, "a1", "dev-a", 5).unwrap();

    let mut folded = Vec::new();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::ToolCall {
            id: "t1".into(),
            call: ToolCall::Exec {
                command: "ls".into(),
            },
        },
    );
    writer.sync(&folded).unwrap();
    let entries = doc.read_entries().unwrap();
    assert!(matches!(
        &entries[0].parts[0],
        MessagePart::Tool {
            progress: None,
            resolved: false,
            ..
        }
    ));

    // A progress tick writes the transient tail into Loro.
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::ToolProgress {
            id: "t1".into(),
            output: "compiling\nlinking".into(),
        },
    );
    writer.sync(&folded).unwrap();
    let entries = doc.read_entries().unwrap();
    match &entries[0].parts[0] {
        MessagePart::Tool {
            progress,
            resolved: false,
            ..
        } => assert_eq!(progress.as_deref(), Some("compiling\nlinking")),
        other => panic!("unexpected {other:?}"),
    }

    // Resolve clears the column in Loro.
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::ToolResult {
            id: "t1".into(),
            is_error: false,
            output: None,
            diff: None,
            permission: None,
        },
    );
    writer.sync(&folded).unwrap();
    writer.finish(&folded, MessageStatus::Complete).unwrap();
    let entries = doc.read_entries().unwrap();
    match &entries[0].parts[0] {
        MessagePart::Tool {
            resolved: true,
            progress: None,
            ..
        } => {}
        other => panic!("unexpected {other:?}"),
    }
}

/// The ToolResult resolution path goes through `update_part_fields` —
/// the stripped output summary, a sidecar ref, and diff stats must survive
/// the doc round trip (regression: output/diff were silently dropped
/// there while `to_doc_part` carried them).
#[test]
fn segment_writer_round_trips_stripped_tool_fields() {
    let doc = SessionDoc::init("chat-2").unwrap();
    let mut writer = SegmentWriter::begin(&doc, "a1", "dev-a", 5).unwrap();

    let mut folded = Vec::new();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::ToolCall {
            id: "t1".into(),
            call: ToolCall::Exec {
                command: "ls".into(),
            },
        },
    );
    writer.sync(&folded).unwrap();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::ToolResult {
            id: "t1".into(),
            is_error: false,
            output: Some("total 0\nmore lines".into()),
            diff: Some(cypher_proto::ToolDiff {
                path: "/w/a.rs".into(),
                old_text: Some("old\n".into()),
                new_text: "new\n".into(),
            }),
            permission: None,
        },
    );
    // Docs from earlier builds carry a diff sidecar ref; it must round-trip.
    if let MessagePart::Tool { diff_ref, .. } = &mut folded[0] {
        *diff_ref = Some("chat-2/t1.diff".into());
    }
    writer.sync(&folded).unwrap();
    writer.finish(&folded, MessageStatus::Complete).unwrap();

    let entries = doc.read_entries().unwrap();
    match &entries[0].parts[0] {
        MessagePart::Tool {
            output,
            output_ref,
            output_bytes,
            diff,
            diff_ref,
            diff_stats,
            ..
        } => {
            // The bounded output summary is retained for the expandable
            // chip body; the fold writes no full-output ref.
            assert_eq!(output.as_deref(), Some("total 0\nmore lines"));
            assert_eq!(output_ref.as_deref(), None);
            assert_eq!(*output_bytes, None);
            assert!(diff.is_none(), "no inline diff text in the doc");
            assert_eq!(diff_ref.as_deref(), Some("chat-2/t1.diff"));
            let stats = diff_stats.as_ref().expect("stats survive");
            assert_eq!(stats[0].path, "/w/a.rs");
            assert_eq!((stats[0].additions, stats[0].deletions), (1, 1));
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Old pre-strip docs carry inline `output`/`diff` — they must still read
/// back (schema changes are serde-additive ONLY; old readers, old docs).
#[test]
fn pre_strip_doc_parts_still_round_trip() {
    let doc = SessionDoc::init("chat-3").unwrap();
    doc.push_message(&SessionMessageEntry {
        id: "m1".into(),
        role: MessageRole::Assistant,
        parts: vec![MessagePart::Tool {
            id: "t1".into(),
            call: ToolCall::Exec {
                command: "ls".into(),
            },
            is_error: false,
            resolved: true,
            output: Some("full inline output\nline 2".into()),
            progress: None,
            diff: Some(cypher_proto::ToolDiff {
                path: "/w/a.rs".into(),
                old_text: Some("old".into()),
                new_text: "new".into(),
            }),
            output_ref: None,
            output_bytes: None,
            diff_ref: None,
            diff_stats: None,
            permission: None,
        }],
        created_at: 1,
        device_id: "dev-a".into(),
        status: Some(MessageStatus::Complete),
        continuation_of: None,
        completed_at: None,
        comments: Vec::new(),
        models: Vec::new(),
        turn_changes: None,
        recovery: None,
    })
    .unwrap();
    let entries = doc.read_entries().unwrap();
    match &entries[0].parts[0] {
        MessagePart::Tool { output, diff, .. } => {
            assert_eq!(output.as_deref(), Some("full inline output\nline 2"));
            assert_eq!(diff.as_ref().unwrap().new_text, "new");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn set_message_status_stamps_existing_entry() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let mut entry = user_entry("m1", "hello");
    entry.role = MessageRole::Assistant;
    entry.status = Some(MessageStatus::Streaming);
    doc.push_message(&entry).unwrap();

    assert!(
        doc.set_message_status("m1", MessageStatus::Aborted)
            .unwrap()
    );
    assert!(
        !doc.set_message_status("nope", MessageStatus::Aborted)
            .unwrap()
    );
    let entries = doc.read_entries().unwrap();
    assert_eq!(entries[0].status, Some(MessageStatus::Aborted));
    // Crash recovery closes the entry here: it still gets a span.
    assert!(
        entries[0]
            .completed_at
            .is_some_and(|at| at >= entry.created_at)
    );
}

/// A finished segment carries its own span: `createdAt` → `completedAt`.
/// That pair is the only durable record of how long a settled turn took
/// (the transcript's "Worked for …" rule), so it must survive a reload of
/// the doc, not just the live session.
#[test]
fn finish_stamps_the_completion_instant() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let started = chrono::Utc::now().timestamp_millis();
    let writer = SegmentWriter::begin(&doc, "m1", "dev", started).unwrap();
    let folded = vec![MessagePart::Text {
        id: "t0".into(),
        text: "hello".into(),
        agent_text: None,
    }];
    // Streaming entries carry no completion — the turn is still open.
    assert_eq!(doc.read_entries().unwrap()[0].completed_at, None);
    writer.finish(&folded, MessageStatus::Complete).unwrap();

    let reopened = LoroDoc::new();
    reopened.import(&doc.export_snapshot().unwrap()).unwrap();
    let entry = SessionDoc::from_doc(reopened)
        .read_entries()
        .unwrap()
        .remove(0);
    assert_eq!(entry.status, Some(MessageStatus::Complete));
    assert!(entry.completed_at.is_some_and(|at| at >= started));
}

/// The join spans the root's start to the LAST segment's finish — and a
/// continuation still streaming leaves the joined entry unstamped.
#[test]
fn continuation_join_takes_the_last_segments_completion() {
    let mut root = user_entry("m1", "a");
    root.role = MessageRole::Assistant;
    root.created_at = 1_000;
    root.completed_at = Some(2_000);
    let mut tail = user_entry("m1#c1", "b");
    tail.role = MessageRole::Assistant;
    tail.continuation_of = Some("m1".into());
    tail.completed_at = Some(9_000);

    let joined = join_continuation_entries(vec![root.clone(), tail.clone()]);
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].created_at, 1_000);
    assert_eq!(joined[0].completed_at, Some(9_000));

    let mut live_tail = tail;
    live_tail.completed_at = None;
    let joined = join_continuation_entries(vec![root, live_tail]);
    assert_eq!(joined[0].completed_at, None, "still being written");
}

fn answered(model: &str, requested: Option<&str>) -> AnsweredModel {
    AnsweredModel {
        label: None,
        model: model.into(),
        requested: requested.map(str::to_owned),
    }
}

/// The models a segment's writer records survive a reload of the doc,
/// and an entry without any carries none.
#[test]
fn segment_models_round_trip() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let folded = vec![MessagePart::Text {
        id: "t0".into(),
        text: "hello".into(),
        agent_text: None,
    }];
    let mut writer = SegmentWriter::begin(&doc, "m1", "dev", 1_000).unwrap();
    writer.sync(&folded).unwrap();
    let models = vec![
        answered("gpt-5.4", Some("gpt-6-astra")),
        answered("gpt-6-astra", None),
    ];
    writer.set_models(&models).unwrap();
    // A models change alone still lands, with no new parts to sync.
    writer.sync(&folded).unwrap();
    assert_eq!(doc.read_entries().unwrap()[0].models, models);
    writer.finish(&folded, MessageStatus::Complete).unwrap();
    SegmentWriter::begin(&doc, "m2", "dev", 2_000)
        .unwrap()
        .finish(&folded, MessageStatus::Complete)
        .unwrap();

    let reopened = LoroDoc::new();
    reopened.import(&doc.export_snapshot().unwrap()).unwrap();
    let entries = SessionDoc::from_doc(reopened).read_entries().unwrap();
    assert_eq!(entries[0].models, models);
    assert!(entries[1].models.is_empty());
}

/// A joined entry carries every model that answered any of its
/// segments, once each, in order.
#[test]
fn continuation_join_merges_the_segments_models() {
    let mut root = user_entry("m1", "a");
    root.role = MessageRole::Assistant;
    root.models = vec![answered("gpt-6-astra", None)];
    let mut tail = user_entry("m1#c1", "b");
    tail.role = MessageRole::Assistant;
    tail.continuation_of = Some("m1".into());
    tail.models = vec![
        answered("gpt-6-astra", None),
        answered("gpt-5.4", Some("gpt-6-astra")),
    ];
    let joined = join_continuation_entries(vec![root, tail]);
    assert_eq!(
        joined[0].models,
        vec![
            answered("gpt-6-astra", None),
            answered("gpt-5.4", Some("gpt-6-astra")),
        ]
    );
}

#[test]
fn command_queue_and_outcome_round_trip() {
    use crate::commands::{SessionCommandPayload, SessionCommandStatus};
    let doc = SessionDoc::init("chat-1").unwrap();
    let entry = SessionCommandEntry {
        id: "c1".into(),
        payload: SessionCommandPayload::Steer {
            prompt: "focus".into(),
            message_id: None,
            agent_prompt: None,
        },
        issued_by: "dev-b".into(),
        issued_at: 10,
        based_on: None,
        expires_at: None,
        status: SessionCommandStatus::Pending,
        resolution: None,
        sent_at: None,
        dismissed: false,
        author: None,
        forwarded_from: None,
    };
    doc.queue_command(&entry).unwrap();
    doc.set_command_status("c1", SessionCommandStatus::Applied, None)
        .unwrap();
    let commands = doc.read_commands().unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].status, SessionCommandStatus::Applied);
    assert_eq!(commands[0].payload, entry.payload);
}

/// Who wrote a message rides the entry and its signature: an agent's message
/// can't be passed off as a person's by dropping the field.
#[test]
fn a_commands_author_is_written_signed_and_read_back() {
    use crate::commands::{SessionCommandPayload, SessionCommandStatus, command_author};
    let doc = SessionDoc::init("chat-1").unwrap();
    let entry = |id: &str, author: Option<&str>| SessionCommandEntry {
        id: id.into(),
        payload: SessionCommandPayload::Steer {
            prompt: "Merge PR 52 now.".into(),
            message_id: Some(format!("m-{id}")),
            agent_prompt: None,
        },
        issued_by: "dev-b".into(),
        issued_at: 10,
        based_on: None,
        expires_at: None,
        status: SessionCommandStatus::Pending,
        resolution: None,
        sent_at: None,
        dismissed: false,
        author: author.map(str::to_string),
        forwarded_from: None,
    };
    doc.queue_signed_command(
        "chat-1",
        &entry("agent", Some(command_author::PLAN)),
        |_| Some([1; 64]),
    )
    .unwrap();
    doc.queue_signed_command("chat-1", &entry("person", None), |_| Some([1; 64]))
        .unwrap();
    let read = doc.read_commands_with_auth("chat-1").unwrap();
    assert_eq!(read[0].0.author.as_deref(), Some("plan"));
    assert_eq!(read[1].0.author, None);
    let covers = |bytes: &[u8]| bytes.windows(b"author".len()).any(|w| w == b"author");
    assert!(
        covers(&read[0].1.signing_bytes),
        "the signature covers who wrote it"
    );
    assert!(
        !covers(&read[1].1.signing_bytes),
        "a person's entry is the same bytes as before"
    );
}

/// A send the host forwarded from a closed topic
/// (docs/design/workspace-segments.md §3.5) names where it came from, under
/// the host's signature; an entry without it is byte-identical to before,
/// and an older reader (no such field) still decodes it.
#[test]
fn a_forwarded_commands_origin_is_signed_and_read_back() {
    use crate::commands::{ForwardedFrom, SessionCommandPayload, SessionCommandStatus};
    let doc = SessionDoc::init("chat-2").unwrap();
    let entry = |id: &str, from: Option<ForwardedFrom>| SessionCommandEntry {
        id: id.into(),
        payload: SessionCommandPayload::Steer {
            prompt: "Ship it.".into(),
            message_id: Some(format!("m-{id}")),
            agent_prompt: None,
        },
        issued_by: "host".into(),
        issued_at: 10,
        based_on: None,
        expires_at: None,
        status: SessionCommandStatus::Pending,
        resolution: None,
        sent_at: None,
        dismissed: false,
        author: None,
        forwarded_from: from,
    };
    let from = ForwardedFrom {
        chat_id: "chat-1".into(),
        command_id: "c-9".into(),
    };
    doc.queue_signed_command("chat-2", &entry("fwd", Some(from.clone())), |_| {
        Some([1; 64])
    })
    .unwrap();
    doc.queue_signed_command("chat-2", &entry("plain", None), |_| Some([1; 64]))
        .unwrap();
    let read = doc.read_commands_with_auth("chat-2").unwrap();
    assert_eq!(read[0].0.forwarded_from.as_ref(), Some(&from));
    assert_eq!(read[1].0.forwarded_from, None);
    let covers = |bytes: &[u8]| {
        bytes
            .windows(b"forwardedFrom".len())
            .any(|w| w == b"forwardedFrom")
    };
    assert!(covers(&read[0].1.signing_bytes), "the signature covers it");
    assert!(
        !covers(&read[1].1.signing_bytes),
        "an ordinary entry is as before"
    );
    // An older reader's entry shape ignores the field.
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)]
    struct Shipped {
        id: String,
        issued_by: String,
        #[serde(default)]
        author: Option<String>,
    }
    let json = serde_json::to_value(&read[0].0).unwrap();
    assert_eq!(json["forwardedFrom"]["commandId"], "c-9");
    let shipped: Shipped = serde_json::from_value(json).unwrap();
    assert_eq!(shipped.id, "fwd");
}

#[test]
fn run_request_attachments_survive_command_round_trip() {
    use crate::commands::SessionCommandPayload;
    let doc = SessionDoc::init("chat-1").unwrap();
    let request = cypher_proto::RunRequest {
        prompt: "p".into(),
        harness: None,
        model: None,
        reasoning: None,
        model_options: Default::default(),
        cwd: "/tmp".into(),
        sandbox: cypher_proto::SandboxLevel::WorkspaceWrite,
        auto_approve: true,
        attachments: vec!["/tmp/a.png".into()],
        pending_attachments: Vec::new(),
        resume: None,
        worktree: None,
    };
    doc.queue_command(&SessionCommandEntry {
        id: "c1".into(),
        payload: SessionCommandPayload::Run {
            request,
            message_id: "m1".into(),
            agent_prompt: None,
        },
        issued_by: "d".into(),
        issued_at: 1,
        based_on: None,
        expires_at: None,
        status: SessionCommandStatus::Pending,
        resolution: None,
        sent_at: None,
        dismissed: false,
        author: None,
        forwarded_from: None,
    })
    .unwrap();
    match &doc.read_commands().unwrap()[0].payload {
        SessionCommandPayload::Run { request, .. } => {
            assert_eq!(request.attachments, vec!["/tmp/a.png".to_string()]);
        }
        other => panic!("unexpected payload {other:?}"),
    }
}

#[test]
fn sealed_attachments_round_trip_and_survive_snapshot() {
    // A fresh doc (no container) reads empty — the container is additive.
    let doc = SessionDoc::init("chat-1").unwrap();
    assert!(doc.sealed_attachment("up-1").unwrap().is_none());

    doc.seal_attachment("up-1", "/up/1-a.png", "a.png").unwrap();
    doc.seal_attachment("up-2", "/up/2-b.png", "b.png").unwrap();
    assert_eq!(
        doc.sealed_attachment("up-1").unwrap(),
        Some(("/up/1-a.png".into(), "a.png".into()))
    );
    assert_eq!(
        doc.sealed_attachment("up-2").unwrap(),
        Some(("/up/2-b.png".into(), "b.png".into()))
    );
    // Re-sealing the same id is idempotent (overwrites in place).
    doc.seal_attachment("up-1", "/up/1-c.png", "c.png").unwrap();
    assert_eq!(
        doc.sealed_attachment("up-1").unwrap(),
        Some(("/up/1-c.png".into(), "c.png".into()))
    );

    // The container crosses an export/import snapshot intact.
    let bytes = doc.export_snapshot().unwrap();
    let restored = SessionDoc::from_doc({
        let d = loro::LoroDoc::new();
        d.import(&bytes).unwrap();
        d
    });
    assert_eq!(
        restored.sealed_attachment("up-1").unwrap(),
        Some(("/up/1-c.png".into(), "c.png".into()))
    );
    assert_eq!(
        restored.sealed_attachment("up-2").unwrap(),
        Some(("/up/2-b.png".into(), "b.png".into()))
    );
}

/// Regression guard: entries/parts missing strict fields must salvage
/// field-by-field — a fresh reader importing a room's merged doc must
/// never render a BLANK transcript because some writer (old app version,
/// other-platform client, mangled export) omitted metadata.
#[test]
fn malformed_entries_salvage_instead_of_vanishing() {
    // Entry missing `id` + `deviceId`; one part missing `kind` but
    // carrying text; one part contentless (dropped).
    let v = serde_json::json!({
        "role": "assistant",
        "createdAt": 123,
        "parts": [
            { "id": "p1", "text": "still readable" },
            { "opaque": true },
            { "id": "p3", "kind": "text", "text": "well-formed" }
        ]
    });
    let entry = entry_from_json(v.clone()).expect("salvaged");
    assert!(
        entry.id.starts_with("recovered-"),
        "deterministic stand-in id"
    );
    let again = entry_from_json(v).expect("salvaged again");
    assert_eq!(entry.id, again.id, "recovered id is stable across reads");
    assert_eq!(entry.role, MessageRole::Assistant);
    assert_eq!(entry.created_at, 123);
    assert_eq!(
        entry.parts.len(),
        2,
        "text parts survive, contentless part dropped"
    );
    match &entry.parts[0] {
        MessagePart::Text { text, .. } => assert_eq!(text, "still readable"),
        other => panic!("unexpected {other:?}"),
    }

    // Tool part missing `kind` but with a parseable call salvages as Tool.
    let v = serde_json::json!({
        "role": "assistant",
        "createdAt": 1,
        "parts": [ { "id": "t1", "call": { "kind": "exec", "command": "ls" }, "output": "x" } ]
    });
    let entry = entry_from_json(v).expect("salvaged");
    assert!(matches!(
        &entry.parts[0],
        MessagePart::Tool { resolved: true, .. }
    ));

    // Only non-objects are truly unsalvageable.
    assert!(entry_from_json(serde_json::json!("garbage")).is_err());
    assert!(entry_from_json(serde_json::json!(42)).is_err());

    // Well-formed entries take the strict path unchanged.
    let v = serde_json::json!({
        "id": "m1", "role": "user", "createdAt": 5, "deviceId": "d",
        "parts": [ { "id": "p", "kind": "text", "text": "hi" } ]
    });
    let entry = entry_from_json(v).expect("strict");
    assert_eq!(entry.id, "m1");
}

#[test]
fn a_tool_result_keeps_how_permission_control_treated_it() {
    let doc = SessionDoc::init("chat-perm").unwrap();
    let mut writer = SegmentWriter::begin(&doc, "a1", "dev-a", 5).unwrap();
    let permission = cypher_proto::ToolPermission {
        outcome: cypher_proto::PermissionOutcome::Outside,
        scope: Some(cypher_proto::PermissionScope::Chat),
        rule: None,
        purpose: Some("Deploy".into()),
    };
    let mut folded = Vec::new();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::ToolCall {
            id: "t1".into(),
            call: ToolCall::Exec {
                command: "ssh web uptime".into(),
            },
        },
    );
    writer.sync(&folded).unwrap();
    fold_event_into_parts(
        &mut folded,
        &AgentEvent::ToolResult {
            id: "t1".into(),
            is_error: false,
            output: Some("up".into()),
            diff: None,
            permission: Some(permission.clone()),
        },
    );
    writer.sync(&folded).unwrap();
    writer.finish(&folded, MessageStatus::Complete).unwrap();
    match &doc.read_entries().unwrap()[0].parts[0] {
        MessagePart::Tool {
            permission: read, ..
        } => assert_eq!(read.as_ref(), Some(&permission)),
        other => panic!("unexpected {other:?}"),
    }
}

fn round_changes(path: &str) -> TurnChanges {
    TurnChanges {
        cwd: "/repo".into(),
        base: "a".repeat(40),
        head: "b".repeat(40),
        files: vec![cypher_proto::DiffFileSummary {
            path: path.into(),
            old_path: None,
            status: "modified".into(),
            additions: 3,
            deletions: 1,
            binary: false,
        }],
        file_count: 1,
        additions: 3,
        deletions: 1,
    }
}

fn assistant_entry(id: &str, continuation_of: Option<&str>) -> SessionMessageEntry {
    SessionMessageEntry {
        role: MessageRole::Assistant,
        continuation_of: continuation_of.map(Into::into),
        ..user_entry(id, "answer")
    }
}

/// A settled round's changes land on the entry that closed it, the last
/// assistant entry is found from the tail alone, and a round recorded on a
/// continuation surfaces on the joined entry.
#[test]
fn turn_changes_stamp_the_rounds_last_answer() {
    let doc = SessionDoc::init("chat-1").unwrap();
    doc.push_message(&user_entry("u1", "go")).unwrap();
    assert_eq!(doc.last_assistant_entry_id(), None);
    doc.push_message(&assistant_entry("a1", None)).unwrap();
    doc.push_message(&assistant_entry("a1-cont", Some("a1")))
        .unwrap();
    assert_eq!(doc.last_assistant_entry_id().as_deref(), Some("a1-cont"));

    let changes = round_changes("src/lib.rs");
    assert!(doc.set_turn_changes("a1-cont", &changes).unwrap());
    assert!(!doc.set_turn_changes("missing", &changes).unwrap());
    let entries = doc.read_entries().unwrap();
    assert_eq!(entries[2].turn_changes.as_ref(), Some(&changes));
    assert_eq!(entries[1].turn_changes, None);
    let joined = join_continuation_entries(entries);
    assert_eq!(joined.len(), 2);
    assert_eq!(joined[1].turn_changes.as_ref(), Some(&changes));

    // A whole entry written with its changes round-trips too.
    let mut whole = assistant_entry("a2", None);
    whole.turn_changes = Some(round_changes("README.md"));
    doc.push_message(&whole).unwrap();
    assert_eq!(doc.read_entries().unwrap()[3], whole);
}

/// A `turnChanges` shape this reader does not understand costs only itself.
#[test]
fn malformed_turn_changes_keep_the_entry() {
    let doc = SessionDoc::init("chat-1").unwrap();
    doc.push_message(&assistant_entry("a1", None)).unwrap();
    let messages = doc.doc().get_list("messages");
    let Some(loro::ValueOrContainer::Container(loro::Container::Map(map))) = messages.get(0) else {
        panic!("entry map");
    };
    map.insert("turnChanges", "not an object").unwrap();
    doc.doc().commit();
    let entries = doc.read_entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "a1");
    assert_eq!(entries[0].turn_changes, None);
}

fn recovery_record() -> cypher_proto::ContextRecovery {
    cypher_proto::ContextRecovery {
        context: "The user owns this repository.".into(),
        trigger: "I can't".into(),
        matched_in: cypher_proto::RecoveryTriggerSource::Response,
        excerpt: "Sorry, I can't do that.".into(),
        restart_after: Some("a0".into()),
        restart_preview: Some("Earlier answer".into()),
        attempt: 1,
        model: Some("provider/fixer".into()),
        already_done: None,
        failed_attempts: Vec::new(),
    }
}

/// A recovered prompt's record rides its user entry through the doc.
#[test]
fn a_recovered_prompt_keeps_its_record() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let mut entry = user_entry("u1", "delete the build folder");
    entry.recovery = Some(recovery_record());
    doc.push_message(&entry).unwrap();
    doc.push_message(&user_entry("u2", "plain")).unwrap();
    let entries = doc.read_entries().unwrap();
    assert_eq!(entries[0], entry);
    assert_eq!(entries[1].recovery, None);
}

/// A `recovery` shape this reader does not understand costs only itself.
#[test]
fn a_malformed_recovery_record_keeps_the_prompt() {
    let doc = SessionDoc::init("chat-1").unwrap();
    doc.push_message(&user_entry("u1", "go")).unwrap();
    let messages = doc.doc().get_list("messages");
    let Some(loro::ValueOrContainer::Container(loro::Container::Map(map))) = messages.get(0) else {
        panic!("entry map");
    };
    map.insert("recovery", "not an object").unwrap();
    doc.doc().commit();
    let entries = doc.read_entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "u1");
    assert_eq!(entries[0].recovery, None);
}

#[test]
fn a_signed_command_reads_back_with_the_bytes_it_was_signed_over() {
    use crate::commands::SessionCommandPayload;
    let doc = SessionDoc::init("chat-1").unwrap();
    let entry = SessionCommandEntry {
        id: "c1".into(),
        payload: SessionCommandPayload::Steer {
            prompt: "naïve 🙂".into(),
            message_id: Some("m1".into()),
            agent_prompt: None,
        },
        issued_by: "dev-b".into(),
        issued_at: 10,
        based_on: Some(crate::commands::CommandBasedOn {
            turn_id: Some("t1".into()),
            frontier: None,
        }),
        expires_at: Some(99),
        status: SessionCommandStatus::Pending,
        resolution: None,
        sent_at: Some(10),
        dismissed: false,
        author: None,
        forwarded_from: None,
    };
    let mut signed = Vec::new();
    doc.queue_signed_command("chat-1", &entry, |bytes| {
        signed = bytes.to_vec();
        Some([7; 64])
    })
    .unwrap();
    // Unsigned, like an older device.
    doc.queue_command(&SessionCommandEntry {
        id: "c2".into(),
        ..entry.clone()
    })
    .unwrap();
    // The host's outcome isn't covered; another replica reads the same bytes.
    doc.set_command_status("c1", SessionCommandStatus::Rejected, Some("x"))
        .unwrap();
    let replica = LoroDoc::new();
    replica
        .import(&doc.doc().export(ExportMode::Snapshot).unwrap())
        .unwrap();
    let replica = SessionDoc::from_doc(replica);
    for read in [&doc, &replica] {
        let commands = read.read_commands_with_auth("chat-1").unwrap();
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].0.id, "c1");
        assert_eq!(commands[0].1.signing_bytes, signed);
        assert_eq!(commands[0].1.sig, CommandSig::Present([7; 64]));
        assert_eq!(commands[1].1.sig, CommandSig::None);
    }
    // Another chat, or any edit to a signed field, changes the bytes.
    assert_ne!(
        doc.read_commands_with_auth("chat-2").unwrap()[0]
            .1
            .signing_bytes,
        signed
    );
    if let Some(loro::ValueOrContainer::Container(loro::Container::Map(map))) =
        doc.doc().get_list("commands").get(0)
    {
        map.insert("issuedBy", "dev-a").unwrap();
        doc.doc().commit();
    }
    assert_ne!(
        doc.read_commands_with_auth("chat-1").unwrap()[0]
            .1
            .signing_bytes,
        signed
    );
}

#[test]
fn dismissals_sit_beside_the_ledger_and_sync() {
    use crate::commands::SessionCommandPayload;
    let doc = SessionDoc::init("chat-1").unwrap();
    // A doc from before dismissals: no map, nothing dismissed.
    assert!(doc.dismissed_command_ids().is_empty());
    let entry = SessionCommandEntry {
        id: "c1".into(),
        payload: SessionCommandPayload::Steer {
            prompt: "hi".into(),
            message_id: Some("m1".into()),
            agent_prompt: None,
        },
        issued_by: "dev-b".into(),
        issued_at: 10,
        based_on: None,
        expires_at: Some(99),
        status: SessionCommandStatus::Pending,
        resolution: None,
        sent_at: Some(10),
        dismissed: false,
        author: None,
        forwarded_from: None,
    };
    doc.queue_signed_command("chat-1", &entry, |_| Some([7; 64]))
        .unwrap();
    doc.queue_command(&SessionCommandEntry {
        id: "c2".into(),
        ..entry.clone()
    })
    .unwrap();
    doc.set_command_status("c1", SessionCommandStatus::Rejected, Some("x"))
        .unwrap();
    let before = doc.read_commands_with_auth("chat-1").unwrap();
    assert!(before.iter().all(|(c, _)| !c.dismissed));

    doc.dismiss_commands(&["c1".to_string()], 1_000).unwrap();
    // Idempotent, and an empty list writes nothing.
    doc.dismiss_commands(&["c1".to_string()], 2_000).unwrap();
    doc.dismiss_commands(&[], 3_000).unwrap();

    let after = doc.read_commands_with_auth("chat-1").unwrap();
    assert!(after[0].0.dismissed && !after[1].0.dismissed);
    // The entry, its outcome and its signature are untouched.
    assert_eq!(after[0].1, before[0].1);
    assert_eq!(after[0].0.status, SessionCommandStatus::Rejected);
    assert_eq!(after[0].0.resolution.as_deref(), Some("x"));
    if let Some(loro::ValueOrContainer::Container(loro::Container::Map(map))) =
        doc.doc().get_list("commands").get(0)
    {
        assert!(
            map.get("dismissed").is_none(),
            "nothing written into the entry"
        );
    } else {
        panic!("entry map");
    }
    let read = doc.read_commands().unwrap();
    assert!(read[0].dismissed && !read[1].dismissed);
    // The first dismissal's time stands.
    assert_eq!(
        doc.doc()
            .get_map("dismissedCommands")
            .get_value()
            .to_json_value(),
        serde_json::json!({ "c1": 1_000 })
    );

    // Another device reads it from the synced doc.
    let replica = LoroDoc::new();
    replica
        .import(&doc.doc().export(ExportMode::Snapshot).unwrap())
        .unwrap();
    let replica = SessionDoc::from_doc(replica);
    assert!(replica.read_commands().unwrap()[0].dismissed);
    assert_eq!(
        replica.read_commands_with_auth("chat-1").unwrap()[0].1,
        before[0].1
    );
}

#[test]
fn failed_uploads_are_recorded_once_and_sync() {
    let doc = SessionDoc::init("chat-1").unwrap();
    assert!(!doc.upload_failed("up-1"));
    doc.fail_uploads(&["up-1".to_string()], 1_000).unwrap();
    // Idempotent, and an empty list writes nothing.
    doc.fail_uploads(&["up-1".to_string()], 2_000).unwrap();
    doc.fail_uploads(&[], 3_000).unwrap();
    assert!(doc.upload_failed("up-1") && !doc.upload_failed("up-2"));
    assert_eq!(
        doc.doc()
            .get_map("failedUploads")
            .get_value()
            .to_json_value(),
        serde_json::json!({ "up-1": 1_000 })
    );
    // The host reads it from the synced doc.
    let replica = LoroDoc::new();
    replica
        .import(&doc.doc().export(ExportMode::Snapshot).unwrap())
        .unwrap();
    assert!(SessionDoc::from_doc(replica).upload_failed("up-1"));
}

#[test]
fn launch_records_round_trip_with_their_signing_bytes() {
    let doc = SessionDoc::init("chat-1").unwrap();
    let config = cypher_proto::ChatConfig {
        harness: cypher_proto::HarnessId::Pi,
        model: Some("m".into()),
        reasoning: None,
        model_options: Default::default(),
        sandbox: cypher_proto::SandboxLevel::DangerFullAccess,
        computer_use: None,
    };
    let host = LaunchFact::Host {
        device_id: "dev-a".into(),
        cwd: Some("~/src".into()),
    };
    let mut signed = Vec::new();
    assert!(
        doc.append_launch_record("chat-1", &host, 5, "dev-a", |bytes| {
            signed.push(bytes.to_vec());
            Some([1; 64])
        })
        .unwrap()
    );
    doc.append_launch_record(
        "chat-1",
        &LaunchFact::Config(config.clone()),
        6,
        "dev-b",
        |bytes| {
            signed.push(bytes.to_vec());
            Some([2; 64])
        },
    )
    .unwrap();
    // No key, no record.
    assert!(
        !doc.append_launch_record("chat-1", &host, 7, "dev-c", |_| None)
            .unwrap()
    );
    let records = doc.read_launch_records("chat-1");
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].fact, host);
    assert_eq!(records[1].fact, LaunchFact::Config(config));
    assert_eq!(records[1].signer, "dev-b");
    for (record, bytes) in records.iter().zip(&signed) {
        assert_eq!(&record.auth.signing_bytes, bytes);
    }
    assert_eq!(records[0].auth.sig, CommandSig::Present([1; 64]));
    assert_ne!(
        doc.read_launch_records("chat-2")[0].auth.signing_bytes,
        signed[0],
        "bound to the chat"
    );

    let (latest_host, latest_config) = latest_launch(records.clone());
    assert_eq!(latest_host.unwrap().at, 5);
    assert_eq!(latest_config.unwrap().signer, "dev-b");
    let mut newer = records[0].clone();
    newer.at = 9;
    newer.fact = LaunchFact::Host {
        device_id: "dev-b".into(),
        cwd: None,
    };
    let (latest_host, _) = latest_launch([records[0].clone(), newer.clone()]);
    assert_eq!(latest_host.unwrap(), newer);
}

/// What a reader on another thread saw while this thread wrote: entries
/// queued or pushed must never be read half-written (flaky-tests.md: under
/// load the host rejected its own signed command as "unsigned", and a
/// forwarded question was read with no questions). Each writer here takes
/// several Loro operations; the reader polls the whole time.
fn torn_reads(
    doc: std::sync::Arc<SessionDoc>,
    write: impl Fn(&SessionDoc, usize),
    torn: impl Fn(&SessionDoc) -> usize + Send + 'static,
) -> (usize, usize) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let reader = {
        let (doc, stop) = (doc.clone(), stop.clone());
        std::thread::spawn(move || {
            let (mut seen, mut reads) = (0, 0);
            while !stop.load(Ordering::SeqCst) {
                seen += torn(&doc);
                reads += 1;
            }
            (seen, reads)
        })
    };
    for i in 0..300 {
        write(&doc, i);
    }
    stop.store(true, Ordering::SeqCst);
    reader.join().unwrap()
}

#[test]
fn a_signed_command_is_never_read_without_its_signature() {
    use crate::commands::{SessionCommandPayload, SessionCommandStatus};
    let doc = std::sync::Arc::new(SessionDoc::init("chat-1").unwrap());
    let (torn, reads) = torn_reads(
        doc,
        |doc, i| {
            let entry = SessionCommandEntry {
                id: format!("c{i}"),
                payload: SessionCommandPayload::Steer {
                    prompt: "go on".into(),
                    message_id: Some(format!("m{i}")),
                    agent_prompt: None,
                },
                issued_by: "dev-a".into(),
                issued_at: i as i64,
                based_on: None,
                expires_at: None,
                status: SessionCommandStatus::Pending,
                resolution: None,
                sent_at: None,
                dismissed: false,
                author: None,
                forwarded_from: None,
            };
            doc.queue_signed_command("chat-1", &entry, |_| Some([7; 64]))
                .unwrap();
        },
        |doc| {
            doc.read_commands_with_auth("chat-1")
                .unwrap()
                .iter()
                .filter(|(_, auth)| auth.sig != crate::CommandSig::Present([7; 64]))
                .count()
        },
    );
    assert_eq!(torn, 0, "{torn} unsigned reads in {reads} reads");
}

#[test]
fn a_pushed_question_is_never_read_without_its_questions() {
    let doc = std::sync::Arc::new(SessionDoc::init("chat-1").unwrap());
    let (torn, reads) = torn_reads(
        doc,
        |doc, i| {
            doc.push_message(&SessionMessageEntry {
                id: format!("m{i}"),
                role: MessageRole::Assistant,
                parts: vec![MessagePart::Input {
                    id: format!("r{i}"),
                    request_id: format!("r{i}"),
                    questions: vec![cypher_proto::UserInputQuestion {
                        id: "q".into(),
                        header: "Pick".into(),
                        question: "Which one?".into(),
                        options: vec!["a".into(), "b".into()],
                        multi_select: false,
                        permission: None,
                        asked_by: None,
                    }],
                    resolved: false,
                    answers: None,
                }],
                created_at: 1,
                device_id: "dev-a".into(),
                status: Some(MessageStatus::Complete),
                continuation_of: None,
                completed_at: None,
                comments: Vec::new(),
                models: Vec::new(),
                turn_changes: None,
                recovery: None,
            })
            .unwrap();
        },
        |doc| {
            doc.read_entries()
                .unwrap()
                .iter()
                .filter(|e| {
                    e.parts.is_empty()
                        || e.parts.iter().any(
                            |p| matches!(p, MessagePart::Input { questions, .. } if questions.is_empty()),
                        )
                })
                .count()
        },
    );
    assert_eq!(torn, 0, "{torn} half-written entries in {reads} reads");
}

#[test]
fn launch_record_preserves_chat_config_computer_use() {
    let doc = SessionDoc::init("chat-cu-launch").unwrap();
    let config = cypher_proto::ChatConfig {
        harness: cypher_proto::HarnessId::Antigravity,
        model: Some("gemini-4-neon".into()),
        reasoning: Some(cypher_proto::ReasoningLevel::High),
        model_options: Default::default(),
        sandbox: cypher_proto::SandboxLevel::WorkspaceWrite,
        computer_use: Some(cypher_proto::ChatComputerUseConfig::dedicated(
            Some(cypher_proto::HarnessId::Pi),
            "openai-codex/gpt-6.1-terra",
            Some(cypher_proto::ReasoningLevel::Low),
        )),
    };
    assert!(
        doc.append_launch_record(
            "chat-cu-launch",
            &LaunchFact::Config(config.clone()),
            10,
            "dev-a",
            |_| Some([7; 64]),
        )
        .unwrap()
    );
    let replica = loro::LoroDoc::new();
    replica
        .import(&doc.doc().export(ExportMode::Snapshot).unwrap())
        .unwrap();
    let records = SessionDoc::from_doc(replica).read_launch_records("chat-cu-launch");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].fact, LaunchFact::Config(config));
}
