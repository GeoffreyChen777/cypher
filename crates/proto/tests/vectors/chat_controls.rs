//! Which chats a client may drive (`protocol/vectors/chat-controls-v1.json`,
//! docs/design/runtimes.md §15.10): a Pi chat and a native Claude chat, not
//! a legacy one. iOS runs the same file (ChatControlsTests), cypher-ui its
//! `fork` column through the transcript's fork and rewind gates and its
//! `compact` column through the composer's context ring; cypher-harness its
//! `nativeCommands`.

use cypher_proto::Chat;
use serde_json::Value;

/// Every case's row, as the host writes it, with the case's name and
/// expectations.
fn cases() -> Vec<(String, Value, Value)> {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/chat-controls-v1.json"
    ))
    .unwrap();
    let base = &vectors["baseRow"];
    vectors["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| {
            let mut row = base.clone();
            let object = row.as_object_mut().unwrap();
            match &case["harness"] {
                Value::Null => {
                    object.remove("config");
                }
                harness => object["config"]["harness"] = harness.clone(),
            }
            if let Some(runtime) = case.get("runtime") {
                object.insert("runtime".into(), runtime.clone());
            }
            (
                case["name"].as_str().unwrap().to_string(),
                row,
                case["expect"].clone(),
            )
        })
        .collect()
}

#[test]
fn chat_controls_vectors() {
    let cases = cases();
    assert!(cases.len() >= 9);
    for (name, row, expect) in cases {
        let chat: Chat = serde_json::from_value(row).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            chat.is_controllable(),
            expect["control"].as_bool().unwrap(),
            "{name}: control"
        );
        assert_eq!(
            chat.is_forkable(),
            expect["fork"].as_bool().unwrap(),
            "{name}: fork"
        );
        assert_eq!(
            chat.is_compactable(),
            expect["compact"].as_bool().unwrap(),
            "{name}: compact"
        );
    }
}
