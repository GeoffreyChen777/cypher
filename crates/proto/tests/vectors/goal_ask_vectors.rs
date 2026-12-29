//! `protocol/vectors/goal-strip-v1.json` `needsYou`: which goals wait on the
//! owner, so their host writes them as the session row's `asking`
//! (`SessionAsk::for_goal`, docs/design/commands.md §14.5).

use cypher_proto::{ChatGoal, GOAL_ASK_PREFIX, SessionAsk};
use serde_json::Value;

#[test]
fn only_a_blocked_goal_asks_the_owner() {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/goal-strip-v1.json"
    ))
    .unwrap();
    let cases = vectors["cases"].as_array().unwrap();
    assert!(cases.iter().any(|c| c["needsYou"] == true));
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let needs_you = case["needsYou"].as_bool().unwrap();
        let goal = &case["frame"]["goal"];
        if goal.is_null() {
            assert!(!needs_you, "{name}");
            continue;
        }
        let goal: ChatGoal = serde_json::from_value(goal.clone()).unwrap();
        let ask = SessionAsk::for_goal(&goal);
        assert_eq!(ask.is_some(), needs_you, "{name}");
        if let Some(ask) = ask {
            assert_eq!(
                ask.request_id,
                format!("{GOAL_ASK_PREFIX}{}", goal.id),
                "{name}"
            );
            let shown = ask.goal.unwrap();
            assert_eq!(shown.objective, goal.objective, "{name}");
            assert_eq!(shown.reason, goal.stopped_reason, "{name}");
            assert_eq!(ask.permission, None);
            // The row's shape, as the Worker and the phone read it.
            let json = serde_json::to_value(SessionAsk::for_goal(&goal)).unwrap();
            assert_eq!(json["requestId"], format!("goal:{}", goal.id));
            assert_eq!(json["goal"]["goalId"], goal.id);
        }
    }
}
