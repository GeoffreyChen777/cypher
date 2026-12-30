//! The Antigravity runtime's proto additions (docs/design/antigravity.md §Q1,
//! §4): the `antigravity` harness id, the `switchRuntime` request flag, and
//! every driver line of `protocol/vectors/agy-acp-v1.json` decoding as the
//! `AgentEvent`s this build folds (no new variant, no new tool kind).

use cypher_proto::{AgentEvent, Chat, HarnessId, RunRequest, SWITCH_RUNTIME_OPTION, ToolCall};
use serde_json::{Value, json};

fn vectors(name: &str) -> Value {
    let path = format!(
        "{}/../../protocol/vectors/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

#[test]
fn the_harness_id_round_trips_as_antigravity() {
    assert_eq!(
        serde_json::to_value(HarnessId::Antigravity).unwrap(),
        json!("antigravity")
    );
    assert_eq!(
        serde_json::from_value::<HarnessId>(json!("antigravity")).unwrap(),
        HarnessId::Antigravity
    );
}

/// A desktop 0.4.11 `Run` (`crates/ui/src/composer/send.rs:1824-1839` at
/// `f0bfcebe`): no `switchRuntime`, so it never moves a chat off agy.
fn old_client_run() -> Value {
    json!({
        "prompt": "hello",
        "harness": "pi",
        "model": "anthropic/claude-opus-5-5",
        "reasoning": "high",
        "modelOptions": {},
        "cwd": "/Users/owner/src/app",
        "sandbox": "workspace-write",
        "autoApprove": false,
        "resume": null
    })
}

#[test]
fn a_shipped_clients_run_never_asks_to_switch_runtime() {
    let request: RunRequest = serde_json::from_value(old_client_run()).unwrap();
    assert!(!request.switch_runtime());
}

#[test]
fn a_new_clients_switch_rides_model_options_and_is_taken_out() {
    let mut run = old_client_run();
    run["modelOptions"] = json!({ SWITCH_RUNTIME_OPTION: true, "fast": true });
    let mut request: RunRequest = serde_json::from_value(run).unwrap();
    assert!(request.switch_runtime());
    assert!(request.take_switch_runtime());
    assert!(!request.switch_runtime());
    // The chat's own options stay.
    assert_eq!(request.model_options.get("fast"), Some(&json!(true)));
    // A non-boolean value is no switch.
    let mut run = old_client_run();
    run["modelOptions"] = json!({ SWITCH_RUNTIME_OPTION: "yes" });
    let request: RunRequest = serde_json::from_value(run).unwrap();
    assert!(!request.switch_runtime());
}

#[test]
fn an_antigravity_chat_row_decodes_and_is_driven() {
    let mut row = vectors("chat-controls-v1.json")["baseRow"].clone();
    row["config"]["harness"] = json!("antigravity");
    row["config"]["model"] = json!("gemini-4-hydrogen");
    let chat: Chat = serde_json::from_value(row).unwrap();
    assert_eq!(
        chat.config.as_ref().unwrap().harness,
        HarnessId::Antigravity
    );
    assert!(chat.is_controllable() && chat.is_forkable() && chat.is_compactable());
    assert!(!chat.is_claude_native());
}

/// Every `{"type":"event"}` line in the vector file, by case name.
fn agy_events() -> Vec<(String, AgentEvent)> {
    let root = vectors("agy-acp-v1.json");
    let mut out = Vec::new();
    for section in ["handshake", "updates", "requests", "turns"] {
        for case in root[section].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            for line in case["lines"].as_array().unwrap() {
                if line["type"] == "event" {
                    let event: AgentEvent = serde_json::from_value(line["event"].clone())
                        .unwrap_or_else(|e| panic!("{name}: {e}"));
                    out.push((name.to_owned(), event));
                }
            }
        }
    }
    for addition in root["wireAdditions"].as_array().unwrap() {
        let line = &addition["line"];
        if line["type"] == "event" {
            out.push((
                addition["frame"].as_str().unwrap().to_owned(),
                serde_json::from_value(line["event"].clone()).unwrap(),
            ));
        }
    }
    out
}

#[test]
fn every_agy_driver_event_decodes() {
    let events = agy_events();
    assert!(events.len() >= 20, "{}", events.len());
    let started = events
        .iter()
        .find_map(|(_, event)| match event {
            AgentEvent::SessionStarted { harness, .. } => Some(*harness),
            _ => None,
        })
        .unwrap();
    assert_eq!(started, HarnessId::Antigravity);
    // agy's own subagent tool rides `Unknown` (§4: no new tool kind).
    assert!(events.iter().any(|(_, event)| matches!(
        event,
        AgentEvent::ToolCall { call: ToolCall::Unknown { name, .. }, .. } if name == "invoke_subagent"
    )));
    // Each re-encodes to the same JSON (nothing the driver sends is lost).
    for (name, event) in &events {
        let wire = serde_json::to_value(event).unwrap();
        let back: AgentEvent = serde_json::from_value(wire).unwrap();
        assert_eq!(&back, event, "{name}");
    }
}

/// Every `policyAsk` question in the vector file decodes as the proto's
/// `UserInputQuestion` — so every permission ask names a proto kind
/// (`escalate|access|network|tool`; agy's file asks are `access`, as the
/// driver sends them). A vector carrying any other kind is wrong data that
/// shipped clients would refuse.
#[test]
fn every_agy_permission_ask_names_a_proto_kind() {
    let root = vectors("agy-acp-v1.json");
    let mut asks = 0;
    for section in ["handshake", "updates", "requests", "turns"] {
        for case in root[section].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            for line in case["lines"].as_array().unwrap() {
                if line["type"] != "policyAsk" {
                    continue;
                }
                let questions: Vec<cypher_proto::UserInputQuestion> =
                    serde_json::from_value(line["questions"].clone())
                        .unwrap_or_else(|e| panic!("{name}: {e}"));
                asks += questions.iter().filter(|q| q.permission.is_some()).count();
            }
        }
    }
    assert!(asks >= 2, "{asks}");
    // The rule the vectors are held to: anything else is refused.
    for bad in ["write", "read", "edit", ""] {
        let question = json!({
            "id": "q", "header": "h", "question": "q", "options": ["Allow once"],
            "permission": { "kind": bad, "toolCallId": "call_1" }
        });
        assert!(
            serde_json::from_value::<cypher_proto::UserInputQuestion>(question).is_err(),
            "{bad:?} is not a permission kind"
        );
    }
}
