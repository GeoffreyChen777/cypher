//! `protocol/vectors/permission-card-v1.json` (docs/design/permission-card.md):
//! the permission card rides `PermissionPrompt.card`. Every row's `permission`
//! decodes, its card survives a round trip unchanged (field names match the
//! vectors), and a card that doesn't decode costs nothing else (§2, lenient
//! decoding).

use cypher_proto::{PermissionPrompt, PermissionPromptKind, UserInputQuestion};
use serde_json::{Value, json};

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../protocol/vectors/permission-card-v1.json"
    ))
    .expect("vectors parse")
}

#[test]
fn every_rows_card_decodes_and_round_trips() {
    let vectors = vectors();
    let cases = vectors["cases"].as_array().expect("cases");
    assert!(cases.len() >= 10);
    for row in cases {
        let name = row["name"].as_str().unwrap();
        let prompt: PermissionPrompt = serde_json::from_value(row["permission"].clone())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(prompt.tool_call_id.as_deref(), Some("call-1"), "{name}");
        match row["permission"].get("card") {
            None => assert!(prompt.card.is_none(), "{name}: the fallback row has none"),
            Some(card) => {
                let decoded = prompt
                    .card
                    .as_ref()
                    .unwrap_or_else(|| panic!("{name}: card"));
                assert_eq!(
                    &serde_json::to_value(decoded).unwrap(),
                    card,
                    "{name}: round trip"
                );
                assert_eq!(
                    serde_json::to_value(&prompt).unwrap(),
                    row["permission"],
                    "{name}: the whole prompt"
                );
                // What a client shows: the card's language, else English.
                let shown = decoded.shown_text();
                let lang = row["permission"]["card"]["lang"].as_str().unwrap();
                assert_eq!(
                    shown.risk,
                    card["text"][lang]["risk"].as_str().unwrap(),
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn a_card_that_does_not_decode_leaves_the_prompt_whole() {
    for card in [
        json!({ "version": "one" }),
        json!({ "version": 1, "lang": "zh" }),
        json!("a string"),
        json!([1, 2]),
        json!({ "version": 1, "lang": "en", "category": "x", "text": { "en": { "risk": 7 } }, "targets": [], "details": { "body": [] } }),
    ] {
        let prompt: PermissionPrompt = serde_json::from_value(
            json!({ "kind": "escalate", "toolCallId": "call-9", "card": card.clone() }),
        )
        .unwrap_or_else(|e| panic!("{card}: {e}"));
        assert_eq!(prompt.kind, PermissionPromptKind::Escalate, "{card}");
        assert_eq!(prompt.tool_call_id.as_deref(), Some("call-9"), "{card}");
        assert!(prompt.card.is_none(), "{card}");
    }
    // A null card is no card; a question carrying a bad card still decodes whole.
    let question: UserInputQuestion = serde_json::from_value(json!({
        "id": "", "header": "Run?", "question": "Run?", "options": ["Run once", "Deny", "Deny and stop"],
        "permission": { "kind": "access", "card": null }
    }))
    .unwrap();
    assert_eq!(
        question.permission.unwrap().kind,
        PermissionPromptKind::Access
    );
}

#[test]
fn a_newer_card_with_values_and_fields_this_build_does_not_know_still_decodes() {
    let vectors = vectors();
    let mut card = vectors["cases"][0]["permission"]["card"].clone();
    card["category"] = json!("a-category-from-later");
    card["details"]["body"][1]["mark"] = json!("a-new-mark");
    card["somethingNew"] = json!({ "x": 1 });
    card["text"]["en"]["extra"] = json!(true);
    let prompt: PermissionPrompt =
        serde_json::from_value(json!({ "kind": "escalate", "card": card })).unwrap();
    let decoded = prompt.card.expect("decoded");
    assert_eq!(decoded.category, "a-category-from-later");
    assert_eq!(decoded.details.body[1].mark.as_deref(), Some("a-new-mark"));
    // The coordinator's quoted title is the English one.
    assert_eq!(decoded.title_text(true), "Send .env to httpbin.org");
    assert_eq!(decoded.title_text(false), "把 .env 发到 httpbin.org");
}
