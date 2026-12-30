//! Which encryption mark a chat carries, and when its page shows the no-key
//! notice (`protocol/vectors/encryption-marks-v1.json`,
//! docs/design/e2e-chats.md §11, §15 Q15): a chat is marked only when its
//! encryption differs from the account's default. Every desktop surface
//! draws `EncryptionBadge::for_chat`; iOS runs the same file.

use cypher_proto::{Chat, EncryptionBadge, EncryptionPolicy, EncryptionState, chat_locked_here};
use serde_json::{Value, json};

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../../protocol/vectors/encryption-marks-v1.json"
    ))
    .unwrap()
}

/// The case's `state` as the engine answers it.
fn state(case: &Value) -> Option<EncryptionState> {
    let state = case.get("state").filter(|s| !s.is_null())?;
    Some(EncryptionState {
        switch: state["switch"].as_str().unwrap().into(),
        key_held: state["keyHeld"].as_bool().unwrap(),
        synced: state["synced"].as_bool().unwrap(),
        policy: state["newChats"]
            .as_str()
            .map(|new_chats| EncryptionPolicy {
                new_chats: new_chats.into(),
                since: 1,
                rev: 1,
            }),
        ..Default::default()
    })
}

/// A chat row with the case's `encryption`, as the engine sends it.
fn chat(case: &Value) -> Chat {
    let mut row = json!({
        "id": "c-1",
        "deviceId": "mac-1",
        "archived": false,
        "createdAt": "2026-12-01T00:00:00Z",
    });
    if let Some(mark) = case.get("chatEncryption").filter(|m| !m.is_null()) {
        row["encryption"] = mark.clone();
    }
    serde_json::from_value(row).unwrap()
}

#[test]
fn encryption_marks_vectors() {
    let vectors = vectors();
    assert_eq!(vectors["version"], 1);
    let cases = vectors["cases"].as_array().unwrap();
    assert!(cases.len() >= 7);
    let mut seen = std::collections::HashSet::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let (state, chat) = (state(case), chat(case));
        let mark = EncryptionBadge::for_chat(&chat, state.as_ref());
        assert_eq!(
            serde_json::to_value(mark).unwrap(),
            case["expect"]["mark"],
            "{name}: mark"
        );
        assert_eq!(
            mark,
            EncryptionBadge::of(
                chat.encrypted(),
                state.as_ref().map(EncryptionState::default_encrypted)
            ),
            "{name}: for_chat is `of` over the chat and the default"
        );
        assert_eq!(
            chat_locked_here(chat.encrypted(), state.as_ref()),
            case["expect"]["locked"].as_bool().unwrap(),
            "{name}: locked"
        );
        seen.insert(mark);
    }
    // Every mark appears in the table.
    for mark in [
        EncryptionBadge::None,
        EncryptionBadge::Encrypted,
        EncryptionBadge::Plaintext,
    ] {
        assert!(seen.contains(&mark), "{mark:?} has no case");
    }
}
