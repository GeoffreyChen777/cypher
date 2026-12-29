//! `protocol/vectors/agent-events-v1.json` (docs/design/runtimes.md §2): the
//! Claude driver's wire. Every `event` a driver line carries, and every event
//! the engine emits around a `policyAsk`, is an `AgentEvent` in exactly its
//! serde form; the questions and answers the frames carry are
//! `UserInputQuestion` / `UserInputAnswer`. The driver's mapper and the Rust
//! harness (crates/harness/src/claude/) test their halves against the same file.

use cypher_proto::{AgentEvent, UserInputAnswer, UserInputQuestion};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../../protocol/vectors/agent-events-v1.json"
    ))
    .unwrap()
}

fn round_trips(name: &str, event: &Value) {
    let decoded: AgentEvent =
        serde_json::from_value(event.clone()).unwrap_or_else(|e| panic!("{name}: {e}\n{event}"));
    assert_eq!(&serde_json::to_value(&decoded).unwrap(), event, "{name}");
}

#[test]
fn every_event_line_is_an_agent_event_in_serde_form() {
    let vectors = vectors();
    assert_eq!(vectors["wire"]["major"], 1);
    let events = vectors["events"].as_array().unwrap();
    assert!(events.len() >= 15);
    let mut kinds = std::collections::BTreeSet::new();
    for case in events {
        let name = case["name"].as_str().unwrap();
        for line in case["lines"].as_array().unwrap() {
            assert_eq!(line["type"], "event", "{name}");
            round_trips(name, &line["event"]);
            kinds.insert(line["event"]["type"].as_str().unwrap().to_owned());
        }
    }
    for frame in vectors["driverFrames"].as_array().unwrap() {
        let name = frame["name"].as_str().unwrap();
        for event in frame["engineEvents"].as_array().into_iter().flatten() {
            round_trips(name, event);
            kinds.insert(event["type"].as_str().unwrap().to_owned());
        }
        for question in frame["line"]["questions"].as_array().into_iter().flatten() {
            let decoded: UserInputQuestion = serde_json::from_value(question.clone()).unwrap();
            assert_eq!(&serde_json::to_value(&decoded).unwrap(), question, "{name}");
        }
    }
    // §2.1's rows, each pinned at least once.
    for kind in [
        "sessionStarted",
        "availableCommands",
        "textDelta",
        "reasoningDelta",
        "steered",
        "toolCall",
        "assistantMessageCompleted",
        "toolResult",
        "toolProgress",
        "contextUsage",
        "usage",
        "notice",
        "inputRequested",
        "inputResolved",
        "error",
        "done",
    ] {
        assert!(kinds.contains(kind), "no vector for {kind}");
    }
}

#[test]
fn answer_frames_carry_user_input_answers() {
    let vectors = vectors();
    let mut answers = 0;
    for frame in vectors["control"].as_array().unwrap() {
        if frame["line"]["type"] != "answer" {
            continue;
        }
        let list = frame["line"]["answers"].clone();
        let decoded: Vec<UserInputAnswer> = serde_json::from_value(list.clone()).unwrap();
        assert_eq!(serde_json::to_value(&decoded).unwrap(), list);
        answers += 1;
    }
    assert!(answers >= 2);
}
