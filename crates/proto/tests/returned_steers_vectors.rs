//! `returned_steers_notice` / `restore_draft` against
//! `protocol/vectors/returned-steers-v1.json`, which the iPhone's twin
//! (`apps/ios/Cypher/Session/ReturnedSteers.swift`, `ReturnedSteersTests`) runs too.

use chrono::{TimeZone, Utc};
use cypher_proto::{NoticeLevel, restore_draft, returned_steers_notice};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../protocol/vectors/returned-steers-v1.json"
    ))
    .unwrap()
}

#[test]
fn notice_vectors() {
    let at = Utc.with_ymd_and_hms(2026, 12, 12, 21, 0, 0).unwrap();
    let vectors = vectors();
    let cases = vectors["notice"].as_array().unwrap();
    assert!(cases.len() >= 4);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let steers: Vec<String> = case["steers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect();
        let notice = returned_steers_notice(&steers, at);
        assert_eq!(
            notice.as_ref().map(|n| n.text.as_str()),
            case["text"].as_str(),
            "{name}"
        );
        assert_eq!(
            notice.as_ref().and_then(|n| n.draft.as_deref()),
            case["draft"].as_str(),
            "{name}"
        );
        if let Some(notice) = notice {
            assert_eq!(notice.level, NoticeLevel::Warning, "{name}");
            assert_eq!(notice.at, at, "{name}");
        }
    }
}

#[test]
fn restore_vectors() {
    let vectors = vectors();
    let cases = vectors["restore"].as_array().unwrap();
    assert!(cases.len() >= 6);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        assert_eq!(
            restore_draft(
                case["existing"].as_str().unwrap(),
                case["draft"].as_str().unwrap()
            ),
            case["expect"].as_str().unwrap(),
            "{name}"
        );
    }
}

/// The draft rides the session row; rows without it (every other notice,
/// older hosts) read none.
#[test]
fn the_draft_is_optional_on_the_row() {
    let old: cypher_proto::SessionNotice = serde_json::from_str(
        r#"{"level":"info","text":"x","at":"2026-12-12T21:00:00Z"}"#,
    )
    .unwrap();
    assert_eq!(old.draft, None);
    assert!(!serde_json::to_string(&old).unwrap().contains("draft"));
}
