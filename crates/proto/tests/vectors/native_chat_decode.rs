//! A native Claude chat's row (`protocol/vectors/native-claude-models-v1.json`
//! `nativeChatRow`; docs/design/runtimes.md §9, D1) decodes on every
//! client: on this one as a native chat, and on shipped ones (desktop
//! 0.4.7, iOS build 48), which predate `runtime`, as a `claude-code` chat.
//! Those rely on two properties checked here: `Chat` ignores a key it does
//! not know (0.4.7's `Chat` has no `deny_unknown_fields`, nor does this
//! one), and `claude-code` is a harness id they decode.

use cypher_proto::{CLAUDE_SDK_RUNTIME, Chat, HarnessId, ReasoningLevel};

fn row() -> serde_json::Value {
    let vectors: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/native-claude-models-v1.json"
    ))
    .unwrap();
    vectors["nativeChatRow"].clone()
}

#[test]
fn a_native_chat_row_decodes_as_a_native_chat() {
    let chat: Chat = serde_json::from_value(row()).unwrap();
    assert!(chat.is_claude_native());
    assert_eq!(chat.runtime.as_deref(), Some(CLAUDE_SDK_RUNTIME));
    let config = chat.config.as_ref().unwrap();
    assert_eq!(config.harness, HarnessId::ClaudeCode);
    assert_eq!(config.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(config.reasoning, Some(ReasoningLevel::XHigh));
    // It writes back the same row (the marker is kept).
    assert_eq!(
        serde_json::to_value(&chat).unwrap()["runtime"],
        "claude-sdk"
    );
}

#[test]
fn a_client_that_predates_the_marker_decodes_the_row() {
    // As a shipped client sees it: the marker is a key it does not know.
    let mut row = row();
    let object = row.as_object_mut().unwrap();
    let marker = object.remove("runtime").unwrap();
    object.insert("someLaterKey".into(), marker);
    let chat: Chat = serde_json::from_value(row).unwrap();
    assert_eq!(chat.runtime, None);
    assert!(!chat.is_claude_native());
    assert_eq!(chat.config.unwrap().harness, HarnessId::ClaudeCode);
    // And every shipped client knows the harness id itself.
    assert_eq!(
        serde_json::from_value::<HarnessId>(serde_json::json!("claude-code")).unwrap(),
        HarnessId::ClaudeCode
    );
}
