//! `protocol/vectors/ask-user-options-v1.json`: the one rule that recognises
//! `ask_user`'s freeform sentinel, shared with the desktop, the iPhone and the
//! runtime's own `ask_user`.

use cypher_proto::{ASK_USER_FREEFORM_OPTION, UserInputQuestion, is_freeform_option};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../../protocol/vectors/ask-user-options-v1.json"
    ))
    .unwrap()
}

#[test]
fn the_sentinel_is_the_runtimes_own() {
    assert_eq!(
        vectors()["sentinel"].as_str(),
        Some(ASK_USER_FREEFORM_OPTION)
    );
}

#[test]
fn labels() {
    let vectors = vectors();
    let cases = vectors["labels"].as_array().unwrap();
    assert!(cases.len() >= 6);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        assert_eq!(
            is_freeform_option(case["label"].as_str().unwrap()),
            case["freeform"].as_bool().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn questions() {
    let vectors = vectors();
    for case in vectors["questions"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let question = UserInputQuestion {
            id: "q".into(),
            header: String::new(),
            question: "Which?".into(),
            options: serde_json::from_value(case["options"].clone()).unwrap(),
            multi_select: false,
            permission: None,
            asked_by: None,
        };
        let choices: Vec<String> = serde_json::from_value(case["choices"].clone()).unwrap();
        assert_eq!(question.choices().collect::<Vec<_>>(), choices, "{name}");
        assert_eq!(
            question.offers_freeform(),
            case["freeform"].as_bool().unwrap(),
            "{name}"
        );
    }
}
