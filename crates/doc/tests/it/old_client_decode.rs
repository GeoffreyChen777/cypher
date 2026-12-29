//! What a shipped client (desktop 0.4.10 and iOS build 51, both built from
//! main `ff27ee87`) reads of a native Claude chat (docs/design/runtimes.md
//! §9, §15.10). A client never sees the driver's events: the host folds each
//! `AgentEvent` into the chat's doc parts, and the client decodes the parts.
//! `crates/proto/src/agent.rs` (`AgentEvent`, `ToolCall`),
//! `crates/proto/src/view/tool_chips.rs` and `crates/doc/src/parts.rs` are
//! byte-identical to `ff27ee87` on this branch (`git diff --quiet ff27ee87 --
//! <those paths>`), so these types ARE the shipped decoders. If one of them
//! changes, this test still pins the property shipped clients rely on: every
//! event and tool kind a native chat emits decodes, and a tool they do not
//! know is a generic "Tool" row naming the tool.

use cypher_doc::{MessagePart, fold_event_into_parts};
use cypher_proto::{AgentEvent, ToolCall, view::tool_chip_content};
use serde_json::Value;

fn vectors(name: &str) -> Value {
    let path = format!(
        "{}/../../protocol/vectors/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

/// Every `AgentEvent` the driver's frames become (agent-events-v1.json:
/// `events[].lines` and `sideBand[].line`).
fn native_events() -> Vec<(String, AgentEvent)> {
    let root = vectors("agent-events-v1.json");
    let mut out = Vec::new();
    let mut take = |name: &str, line: &Value| {
        if line["type"] == "event" {
            let event = serde_json::from_value(line["event"].clone())
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            out.push((name.to_string(), event));
        }
    };
    for case in root["events"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        for line in case["lines"].as_array().unwrap() {
            take(name, line);
        }
    }
    for case in root["sideBand"].as_array().unwrap() {
        take(case["name"].as_str().unwrap(), &case["line"]);
    }
    out
}

#[test]
fn every_native_event_folds_into_parts_a_shipped_client_decodes() {
    let events = native_events();
    assert!(events.len() >= 18, "{}", events.len());
    let mut parts = Vec::new();
    let mut tools = 0;
    for (name, event) in &events {
        fold_event_into_parts(&mut parts, event);
        // The doc carries the parts' serde form (a steer starts a new
        // segment, so check after every event); a client decodes it back.
        for part in &parts {
            let wire = serde_json::to_value(part).unwrap();
            let decoded: MessagePart = serde_json::from_value(wire.clone())
                .unwrap_or_else(|e| panic!("{name}: {wire}: {e}"));
            assert_eq!(&decoded, part, "{name}");
            if matches!(part, MessagePart::Tool { .. }) {
                tools += 1;
            }
        }
    }
    assert!(tools > 0);
}

#[test]
fn every_tool_kind_of_a_native_chat_decodes_and_unknown_ones_are_generic_rows() {
    let root = vectors("tool-kinds-v1.json");
    let claude: Vec<&Value> = root["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["runtime"] == "claude")
        .collect();
    assert!(claude.len() >= 27, "{}", claude.len());
    let mut unknown = 0;
    for case in claude {
        let name = case["name"].as_str().unwrap();
        let call: ToolCall = serde_json::from_value(case["expect"].clone())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let (label, detail) = tool_chip_content(&call);
        assert!(!label.is_empty(), "{name}");
        if let ToolCall::Unknown { name: tool, .. } = &call {
            unknown += 1;
            // Cypher's own tools (bot tools, codemode, tool search) have their
            // own chips; any other unknown name is the generic row.
            if label == "Tool" {
                assert_eq!(&detail, tool, "{name}");
            }
        }
    }
    assert!(unknown > 0);
    // A kind a later release might add is not one a shipped client knows,
    // so new tools must keep riding `unknown` (§9: no new ToolCall variant).
    assert!(
        serde_json::from_value::<ToolCall>(serde_json::json!({"kind": "artifact", "name": "x"}))
            .is_err()
    );
}

/// The Subagents inspector's rows: every snapshot of
/// `protocol/vectors/subagent-status-v1.json` (what the shared board
/// publishes on both runtimes since D5, docs/design/runtimes.md §15.15)
/// decodes with the shipped `SubagentRun` (`agent.rs` is the 0.4.10/iOS 51
/// decoder, see the header), `childChatId` included, and round-trips to the
/// same row; the board is session-row state, never a transcript part.
#[test]
fn every_board_snapshot_decodes_with_the_shipped_subagent_run() {
    let root = vectors("subagent-status-v1.json");
    let mut linked = 0;
    for row in root["snapshots"].as_array().unwrap() {
        if row["runs"].is_null() {
            continue;
        }
        let name = row["name"].as_str().unwrap();
        let runs: Vec<cypher_proto::SubagentRun> =
            serde_json::from_value(row["runs"].clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(serde_json::to_value(&runs).unwrap(), row["runs"], "{name}");
        linked += runs
            .iter()
            .filter(|run| run.child_chat_id.is_some())
            .count();
        let mut parts = Vec::new();
        fold_event_into_parts(&mut parts, &AgentEvent::SubagentStatus { runs });
        assert!(parts.is_empty(), "{name}: {parts:?}");
    }
    assert!(linked > 0, "the vector links runs to their child chats");
}

/// A chat's goal (docs/design/commands.md §3.1) is two new `meta` keys,
/// `goal` and `goalContract`, plain strings: a shipped client reads the
/// same transcript, commands and chat id from a doc that has them (iOS
/// build 51 reads `meta` as a deep value and looks up only the keys it
/// knows; the desktop reads through the engine), and the doc survives a
/// snapshot round trip with the goal intact.
#[test]
fn a_goal_in_meta_leaves_what_shipped_clients_read_unchanged() {
    use cypher_doc::{MessageRole, MessageStatus, SessionDoc, SessionMessageEntry};
    let doc = SessionDoc::init("chat-goal").unwrap();
    doc.push_message(&SessionMessageEntry {
        id: "u1".into(),
        role: MessageRole::User,
        parts: vec![MessagePart::Text {
            id: "t0".into(),
            text: "/goal Ship it".into(),
            agent_text: None,
        }],
        created_at: 1,
        device_id: "d".into(),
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
    let commands = doc.read_commands().unwrap();
    let goal: cypher_proto::ChatGoal = serde_json::from_value(serde_json::json!({
        "id": "goal-1", "objective": "Ship it", "status": "active",
        "startedAt": 1, "updatedAt": 2, "pending": "continue:i1",
        "waiting": {"reason": "CI", "cause": "tool"},
    }))
    .unwrap();
    assert!(doc.set_goal(Some(&goal)).unwrap());
    assert!(
        !doc.set_goal(Some(&goal)).unwrap(),
        "an equal write is skipped"
    );
    doc.set_goal_contract("active:0123456789abcdef").unwrap();

    let snapshot = doc.export_snapshot().unwrap();
    let loro = loro::LoroDoc::new();
    loro.import(&snapshot).unwrap();
    let reread = SessionDoc::from_doc(loro);
    assert_eq!(reread.read_entries().unwrap(), entries);
    assert_eq!(reread.read_commands().unwrap(), commands);
    assert_eq!(reread.chat_id().as_deref(), Some("chat-goal"));
    assert_eq!(reread.preview_coverage(), None);
    assert_eq!(reread.goal(), Some(goal));
    // Plain string values: the phone's `mapValue?["…"]?.stringValue` reads
    // stay what they were, and no container appears under `meta`.
    let meta = reread.doc().get_map("meta").get_deep_value();
    let loro::LoroValue::Map(meta) = meta else {
        panic!("meta is a map")
    };
    assert!(matches!(meta.get("goal"), Some(loro::LoroValue::String(_))));
    assert!(matches!(
        meta.get("goalContract"),
        Some(loro::LoroValue::String(_))
    ));
    assert!(matches!(
        meta.get("chatId"),
        Some(loro::LoroValue::String(_))
    ));
    // Cleared: the key is gone.
    assert!(reread.set_goal(None).unwrap());
    assert_eq!(reread.goal(), None);
}
