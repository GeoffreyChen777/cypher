//! `protocol/vectors/permission-card-v1.json` (docs/design/permission-card.md):
//! the permission card rides `PermissionPrompt.card`. Every row's `permission`
//! decodes, its card survives a round trip unchanged (field names match the
//! vectors), and a card that doesn't decode costs nothing else (§2, lenient
//! decoding).

use cypher_proto::{PermissionPrompt, PermissionPromptKind, UserInputQuestion};
use serde_json::{Value, json};

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../../protocol/vectors/permission-card-v1.json"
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
    assert_eq!(
        decoded.title_text(true),
        "Send credentials file .env to httpbin.org"
    );
    assert_eq!(
        decoded.title_text(false),
        "将凭据文件 .env 发送至 httpbin.org"
    );
}

/// permission-card-2: every carded row has the formal layout (heading, the
/// five fields, a body label), and a card from a Runtime before it (no
/// heading, body label or more rows) still decodes, those fields empty.
#[test]
fn the_formal_layout_decodes_and_an_earlier_card_still_does() {
    let vectors = vectors();
    for row in vectors["cases"].as_array().unwrap() {
        let Some(card) = row["permission"].get("card") else {
            continue;
        };
        let name = row["name"].as_str().unwrap();
        let card: cypher_proto::PermissionCard = serde_json::from_value(card.clone()).unwrap();
        for text in [&card.text.en, card.text.zh.as_ref().unwrap()] {
            assert!(text.heading.is_some(), "{name}: heading");
            assert!(text.body_label.is_some(), "{name}: body label");
            assert_eq!(text.relation.len(), 5, "{name}: the five fields");
            assert!(
                text.relation
                    .iter()
                    .chain(&text.more)
                    .all(|row| row[0].label),
                "{name}: each row opens with its label"
            );
        }
    }
    let mut earlier = vectors["cases"][0]["permission"]["card"].clone();
    for lang in ["en", "zh"] {
        let text = earlier["text"][lang].as_object_mut().unwrap();
        text.remove("heading");
        text.remove("bodyLabel");
        text.remove("more");
    }
    earlier.as_object_mut().unwrap().remove("reviewCause");
    let card: cypher_proto::PermissionCard = serde_json::from_value(earlier).unwrap();
    assert_eq!(card.text.en.heading, None);
    assert!(card.text.en.more.is_empty());
}

/// The card header's tone rule, shared by the card and the Needs you item
/// (permission-card-3b): every row's card reads as its `lines.tone`; a
/// prompt without a card is neutral; a row's tone survives the session row
/// and a newer engine's unknown tone reads as none.
#[test]
fn every_rows_tone_is_the_shared_rule() {
    use cypher_proto::{PermissionTone, SessionAsk};
    for row in vectors()["cases"].as_array().unwrap() {
        let name = row["name"].as_str().unwrap();
        let prompt: PermissionPrompt = serde_json::from_value(row["permission"].clone()).unwrap();
        let want = match prompt.card.as_ref() {
            Some(_) => row["lines"]["en"]["tone"].as_str().unwrap(),
            None => "neutral",
        };
        assert_eq!(prompt.tone().name(), want, "{name}");
    }
    let ask: SessionAsk = serde_json::from_value(
        json!({ "requestId": "r", "askedAt": 1, "permission": "escalate", "tone": "warning" }),
    )
    .unwrap();
    assert_eq!(ask.tone, Some(PermissionTone::Warning));
    assert_eq!(serde_json::to_value(&ask).unwrap()["tone"], "warning");
    let newer: SessionAsk = serde_json::from_value(
        json!({ "requestId": "r", "askedAt": 1, "permission": "escalate", "tone": "critical" }),
    )
    .unwrap();
    assert_eq!(newer.tone, None, "an unknown tone costs the row nothing");
    let older: SessionAsk =
        serde_json::from_value(json!({ "requestId": "r", "askedAt": 1 })).unwrap();
    assert_eq!(older.tone, None);
    assert!(serde_json::to_value(&older).unwrap().get("tone").is_none());
}

/// A subagent's request names the agent in "Requested by" (the engine does
/// it where it forwards the request; the header never names it): the first
/// field of every formal card, in both languages, once.
#[test]
fn a_forwarded_card_names_its_subagent_in_requested_by() {
    let flat = |row: &[cypher_proto::CardSegment]| -> String {
        row.iter().map(|segment| segment.text.as_str()).collect()
    };
    let mut named = 0;
    for row in vectors()["cases"].as_array().unwrap() {
        let name = row["name"].as_str().unwrap();
        let prompt: PermissionPrompt = serde_json::from_value(row["permission"].clone()).unwrap();
        let Some(card) = prompt.card else { continue };
        let mut forwarded = card.clone();
        forwarded.name_requester("actor");
        forwarded.name_requester("actor");
        for (lang, before, after) in [
            ("en", Some(&card.text.en), Some(&forwarded.text.en)),
            ("zh", card.text.zh.as_ref(), forwarded.text.zh.as_ref()),
        ] {
            let (Some(before), Some(after)) = (before, after) else {
                continue;
            };
            if before.heading.is_none() {
                assert_eq!(
                    before, after,
                    "{name} ({lang}): an earlier card is left alone"
                );
                continue;
            }
            let label = &before.relation[0][0];
            assert!(
                label.label,
                "{name} ({lang}): the field opens with its label"
            );
            let host = flat(&before.relation[0][1..]);
            assert_eq!(
                flat(&after.relation[0]),
                format!("{}actor · {host}", label.text),
                "{name} ({lang}): Requested by names the agent first, once"
            );
            assert_eq!(after.relation[1..], before.relation[1..], "{name} ({lang})");
            assert_eq!(
                after.heading, before.heading,
                "{name} ({lang}): header unchanged"
            );
            assert_eq!(after.title, before.title, "{name} ({lang})");
            named += 1;
        }
        // Nothing else on the card changes.
        let mut stripped = forwarded.clone();
        stripped.text = card.text.clone();
        assert_eq!(stripped, card, "{name}");
    }
    assert!(named >= 20, "both languages of every formal row ({named})");
}
