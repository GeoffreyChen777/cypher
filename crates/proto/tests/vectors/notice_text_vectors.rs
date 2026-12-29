//! `compact_notice` / `strip_reply_notices` against
//! `protocol/vectors/notice-text-v1.json`, which the iPhone's twin
//! (`apps/ios/Cypher/Session/NoticeText.swift`, `NoticeTextTests`) runs too.

use cypher_proto::{
    NOTHING_TO_COMPACT, compact_notice, is_compact_refusal, is_reply_notice, strip_reply_notices,
};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../../protocol/vectors/notice-text-v1.json"
    ))
    .unwrap()
}

#[test]
fn compact_vectors() {
    let vectors = vectors();
    let cases = vectors["compact"].as_array().unwrap();
    assert!(cases.len() >= 8);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let text = case["text"].as_str().unwrap();
        assert_eq!(
            compact_notice(text),
            case["expect"].as_str().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn compact_refusal_vectors() {
    let vectors = vectors();
    assert_eq!(
        vectors["nothingToCompact"].as_str(),
        Some(NOTHING_TO_COMPACT)
    );
    let cases = vectors["compactRefusal"].as_array().unwrap();
    assert!(cases.len() >= 8);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let text = case["text"].as_str().unwrap();
        assert_eq!(
            is_compact_refusal(text),
            case["refusal"].as_bool().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn strip_vectors() {
    let vectors = vectors();
    let cases = vectors["strip"].as_array().unwrap();
    assert!(cases.len() >= 8);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let text = case["text"].as_str().unwrap();
        let expect = case["expect"].as_str();
        assert_eq!(strip_reply_notices(text).as_deref(), expect, "{name}");
        // A part that strips to nothing is exactly a whole-part notice.
        assert_eq!(is_reply_notice(text), expect == Some(""), "{name}");
    }
}
