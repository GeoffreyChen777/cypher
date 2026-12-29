//! Which chats a chat's delete removes (`protocol/vectors/chat-delete-v1.json`):
//! the chat and all its descendants. The iOS twin runs the same file
//! (`CypherTests/Sync/ChatDeleteVectorTests.swift`).

use cypher_proto::chat_tree::chat_and_descendants;
use serde_json::Value;

#[test]
fn a_delete_removes_the_chat_and_every_descendant() {
    let v: Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/chat-delete-v1.json"
    ))
    .unwrap();
    let cases = v["cases"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let chats: Vec<(&str, Option<&str>)> = case["chats"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["id"].as_str().unwrap(), c["parent"].as_str()))
            .collect();
        let removes: Vec<&str> = case["removes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap())
            .collect();
        assert_eq!(
            chat_and_descendants(case["delete"].as_str().unwrap(), chats),
            removes,
            "{name}"
        );
    }
}
