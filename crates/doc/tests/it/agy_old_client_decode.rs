//! What a shipped client (desktop 0.4.11, iOS b53) reads of an Antigravity
//! chat (docs/design/antigravity.md §Q1, §4). A client never sees the
//! driver's events: the host folds each `AgentEvent` into doc parts and the
//! client decodes the parts. `SessionStarted` (the only event naming the
//! new `antigravity` id) is a turn boundary there and is not stored, so the
//! id never reaches an old decoder through the transcript; every agy tool
//! rides a kind shipped clients know (`unknown` for agy's own).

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

fn agy_events() -> Vec<(String, AgentEvent)> {
    let root = vectors("agy-acp-v1.json");
    let mut out = Vec::new();
    for section in ["handshake", "updates", "requests", "turns"] {
        for case in root[section].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            for line in case["lines"].as_array().unwrap() {
                if line["type"] == "event" {
                    out.push((
                        name.to_owned(),
                        serde_json::from_value(line["event"].clone())
                            .unwrap_or_else(|e| panic!("{name}: {e}")),
                    ));
                }
            }
        }
    }
    out
}

#[test]
fn every_agy_event_folds_into_parts_a_shipped_client_decodes() {
    let events = agy_events();
    assert!(events.len() >= 20, "{}", events.len());
    let mut parts = Vec::new();
    let mut tools = 0;
    for (name, event) in &events {
        fold_event_into_parts(&mut parts, event);
        for part in &parts {
            let wire = serde_json::to_value(part).unwrap();
            assert!(
                !wire.to_string().contains("\"antigravity\""),
                "{name}: the harness id reached a part: {wire}"
            );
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
fn every_agy_tool_kind_is_one_a_shipped_client_shows() {
    let root = vectors("tool-kinds-v1.json");
    let agy: Vec<&Value> = root["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["runtime"] == "agy")
        .collect();
    assert!(agy.len() >= 5, "{}", agy.len());
    for case in agy {
        let name = case["name"].as_str().unwrap();
        let call: ToolCall = serde_json::from_value(case["expect"].clone())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let (label, _) = tool_chip_content(&call);
        assert!(!label.is_empty(), "{name}");
    }
}
