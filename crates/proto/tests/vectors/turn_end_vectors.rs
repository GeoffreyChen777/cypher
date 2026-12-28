//! protocol/vectors/turn-end-marks-v1.json against `view::turn_end_mark`.
use cypher_proto::view::turn_end_mark;

#[test]
fn the_turn_end_mark_follows_the_shared_cases() {
    let root: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/turn-end-marks-v1.json"
    ))
    .unwrap();
    let cases = root["cases"].as_array().unwrap();
    assert!(cases.len() >= 5);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let has_error = case["parts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|kind| kind == "error");
        assert_eq!(
            turn_end_mark(case["status"].as_str(), has_error),
            case["mark"].as_str(),
            "{name}"
        );
    }
}
