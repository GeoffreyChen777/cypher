//! `post_shown_at` / `BotPost::ended_at` against
//! `protocol/vectors/result-notices-v1.json`, which the iPhone's twin
//! (`BotPost.shownAt(entryAt:)`, `ResultNoticeVectorTests`) runs too.

use cypher_proto::{BotPost, post_shown_at};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../../protocol/vectors/result-notices-v1.json"
    ))
    .unwrap()
}

#[test]
fn shown_at_vectors() {
    let vectors = vectors();
    let cases = vectors["shownAt"].as_array().unwrap();
    assert!(cases.len() >= 12);
    let (mut moved, mut kept) = (0, 0);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let from: BotPost = serde_json::from_value(case["from"].clone()).unwrap();
        let entry_at = case["entryAt"].as_i64().unwrap();
        let expect = case["expect"].as_i64().unwrap();
        assert_eq!(from.ended_at(), case["endedAt"].as_i64(), "{name}: endedAt");
        assert_eq!(post_shown_at(&from, entry_at), expect, "{name}");
        // Only ever the entry's time or the payload's end, and a card is
        // never dated after it was written.
        assert!(
            expect == entry_at || Some(expect) == from.ended_at(),
            "{name}: one of the two times"
        );
        assert!(entry_at <= 0 || expect <= entry_at, "{name}: not later");
        if expect == entry_at {
            kept += 1;
        } else {
            moved += 1;
        }
    }
    // The file proves both halves of the rule.
    assert!(moved >= 4 && kept >= 4, "{moved} moved, {kept} kept");
}
