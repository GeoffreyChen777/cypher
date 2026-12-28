//! protocol/vectors/subagent-pill-v1.json against `view::subagent_pill`.
use cypher_proto::view::{SubagentPillCounts, subagent_pill};

#[test]
fn the_pill_follows_the_shared_cases() {
    let root: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/subagent-pill-v1.json"
    ))
    .unwrap();
    let cases = root["cases"].as_array().unwrap();
    assert!(cases.len() >= 5);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let n = |key: &str| case["counts"][key].as_u64().unwrap_or(0) as usize;
        let counts = SubagentPillCounts {
            running: n("running"),
            starting: n("starting"),
            stale: n("stale"),
            done: n("done"),
            failed: n("failed"),
        };
        let (lead, label) = subagent_pill(&counts);
        assert_eq!(lead.as_str(), case["lead"].as_str().unwrap(), "{name}");
        assert_eq!(label, case["label"].as_str().unwrap(), "{name}");
    }
}
