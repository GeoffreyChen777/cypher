//! Shared cross-client vectors for Work v2 (`protocol/vectors/work-v2-v1.json`,
//! docs/design/work-v2.md).

use std::collections::HashSet;

use cypher_proto::{
    BotRoutine, BotSegment, BotWork, SteerBotWorkReply, SteerBotWorkRequest, TopicSpineChild,
    TopicWorkGroup, WorkHistoryEntry, WorkKind, all_work_entries, topic_spine_children,
    topic_work_groups, topic_works,
};
use serde_json::{Value, json};

fn vector() -> Value {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../protocol/vectors/work-v2-v1.json"
    )))
    .unwrap()
}

fn cases(section: &str) -> Vec<Value> {
    vector()[section]
        .as_array()
        .unwrap_or_else(|| panic!("missing vector section `{section}`"))
        .clone()
}

#[test]
fn work_v2_wire_compat_vectors() {
    let all = cases("wireCompat");
    assert!(all.len() >= 4);
    for case in all {
        let name = case["name"].as_str().unwrap();
        let work: BotWork = serde_json::from_value(case["input"].clone())
            .unwrap_or_else(|e| panic!("{name}: decode: {e}"));
        let expect_kind: WorkKind = serde_json::from_value(case["expectKind"].clone()).unwrap();
        assert_eq!(work.kind, expect_kind, "{name}: kind");
        assert_eq!(
            work.is_delegate(),
            case["expectIsDelegate"].as_bool().unwrap(),
            "{name}: is_delegate"
        );
        assert_eq!(
            work.context_entry_id.as_deref(),
            case["expectContextEntryId"].as_str(),
            "{name}: context_entry_id"
        );
        assert_eq!(
            work.worktree,
            case["expectWorktree"].as_bool(),
            "{name}: worktree"
        );

        let encoded = serde_json::to_value(&work).unwrap();
        let obj = encoded.as_object().unwrap();
        for key in case["expectEmittedKeys"].as_array().unwrap() {
            let key = key.as_str().unwrap();
            assert!(
                obj.contains_key(key),
                "{name}: expected key `{key}` in {encoded}"
            );
        }
        for key in case["expectOmittedKeys"].as_array().unwrap() {
            let key = key.as_str().unwrap();
            assert!(
                !obj.contains_key(key),
                "{name}: expected key `{key}` omitted from {encoded}"
            );
        }

        // Round-trip preserves the struct identically.
        let round_tripped: BotWork = serde_json::from_value(encoded).unwrap();
        assert_eq!(round_tripped, work, "{name}: round-trip");
    }
}

#[test]
fn work_v2_steer_target_vectors() {
    let all = cases("steerTarget");
    assert!(all.len() >= 7);
    for case in all {
        let name = case["name"].as_str().unwrap();
        let work: BotWork = serde_json::from_value(case["work"].clone())
            .unwrap_or_else(|e| panic!("{name}: decode: {e}"));
        let expect = case["expect"].as_str();
        assert_eq!(work.steer_target_chat_id(), expect, "{name}");
    }
}

#[test]
fn work_v2_spine_projection_vectors() {
    let all = cases("spineProjection");
    assert!(all.len() >= 2);
    for case in all {
        let name = case["name"].as_str().unwrap();
        let topic_chat_id = case["topicChatId"].as_str().unwrap();
        let works: Vec<BotWork> = serde_json::from_value(case["works"].clone())
            .unwrap_or_else(|e| panic!("{name}: works: {e}"));
        let routines: Vec<BotRoutine> = serde_json::from_value(case["routines"].clone())
            .unwrap_or_else(|e| panic!("{name}: routines: {e}"));
        let asking: HashSet<String> = serde_json::from_value(case["asking"].clone()).unwrap();

        let got = topic_spine_children(topic_chat_id, &works, &routines, |chat| {
            asking.contains(chat)
        });
        let expect: Vec<TopicSpineChild> = serde_json::from_value(case["expect"].clone())
            .unwrap_or_else(|e| panic!("{name}: expect: {e}"));
        assert_eq!(got, expect, "{name}");
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            case["expect"],
            "{name}: wire"
        );
    }
}

#[test]
fn work_v2_display_label_vectors() {
    let all = cases("displayLabels");
    assert!(all.len() >= 10);
    for case in all {
        let name = case["name"].as_str().unwrap();
        let work: BotWork = serde_json::from_value(case["work"].clone())
            .unwrap_or_else(|e| panic!("{name}: work: {e}"));
        let place = case["place"].as_str();
        let limit_minutes = case["limitMinutes"].as_u64().map(|v| v as u32);
        let now_ms = case["nowMs"].as_i64().unwrap();
        let expect = &case["expect"];

        assert_eq!(
            work.progress_badge().as_deref(),
            expect["progressBadge"].as_str(),
            "{name}: progress_badge"
        );
        assert_eq!(
            work.step_count_label().as_deref(),
            expect["stepCountLabel"].as_str(),
            "{name}: step_count_label"
        );
        assert_eq!(
            work.card_subtitle(place, limit_minutes),
            expect["cardSubtitle"].as_str().unwrap(),
            "{name}: card_subtitle"
        );
        assert_eq!(
            work.phase_summary(now_ms),
            expect["phaseSummary"].as_str().unwrap(),
            "{name}: phase_summary"
        );
        assert_eq!(
            work.running_step_summary(),
            expect["runningStepSummary"].as_str().unwrap(),
            "{name}: running_step_summary"
        );
    }
}

#[test]
fn work_v2_history_projection_vectors() {
    let root = vector();
    let section = &root["historyProjection"];
    let bot_id = section["botId"].as_str().unwrap();
    let segments: Vec<BotSegment> = serde_json::from_value(section["segments"].clone()).unwrap();
    let works: Vec<BotWork> = serde_json::from_value(section["works"].clone()).unwrap();

    for case in section["topicWorksCases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let topic_chat_id = case["topicChatId"].as_str().unwrap();
        let got: Vec<&str> = topic_works(&works, bot_id, topic_chat_id)
            .into_iter()
            .map(|w| w.id.as_str())
            .collect();
        assert_eq!(json!(got), case["expectWorkIds"], "{name}: topic_works");
    }

    for case in section["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let query = case["query"].as_str().unwrap();
        let include_cancelled = case["includeCancelled"].as_bool().unwrap();

        let got_groups = topic_work_groups(&works, &segments, bot_id, query, include_cancelled);
        let expect_groups: Vec<TopicWorkGroup> =
            serde_json::from_value(case["expectGroups"].clone())
                .unwrap_or_else(|e| panic!("{name}: expectGroups: {e}"));
        assert_eq!(got_groups, expect_groups, "{name}: topic_work_groups");
        assert_eq!(
            serde_json::to_value(&got_groups).unwrap(),
            case["expectGroups"],
            "{name}: topic_work_groups wire"
        );

        let got_all = all_work_entries(&works, &segments, bot_id, query, include_cancelled);
        let expect_all: Vec<WorkHistoryEntry> =
            serde_json::from_value(case["expectAllWork"].clone())
                .unwrap_or_else(|e| panic!("{name}: expectAllWork: {e}"));
        assert_eq!(got_all, expect_all, "{name}: all_work_entries");
        assert_eq!(
            serde_json::to_value(&got_all).unwrap(),
            case["expectAllWork"],
            "{name}: all_work_entries wire"
        );
    }
}

#[test]
fn steer_bot_work_wire_shapes_and_clamp() {
    let req: SteerBotWorkRequest = serde_json::from_value(json!({
        "workId": "w1",
        "prompt": "Skip the simulator run",
        "messageId": "m1",
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&req).unwrap(),
        json!({
            "workId": "w1",
            "prompt": "Skip the simulator run",
            "messageId": "m1",
        })
    );
    let minimal: SteerBotWorkRequest = serde_json::from_value(json!({
        "workId": "w1",
        "prompt": "Continue",
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&minimal).unwrap(),
        json!({ "workId": "w1", "prompt": "Continue" })
    );
    assert!(
        serde_json::from_value::<SteerBotWorkRequest>(json!({
            "workId": "w1",
            "prompt": "Continue",
            "extra": true,
        }))
        .is_err(),
        "deny_unknown_fields on request"
    );

    let reply = SteerBotWorkReply {
        work_id: "w1".into(),
        target_chat_id: "sess-1".into(),
        command_id: "cmd-1".into(),
    };
    let encoded = serde_json::to_value(&reply).unwrap();
    assert_eq!(
        encoded,
        json!({
            "workId": "w1",
            "targetChatId": "sess-1",
            "commandId": "cmd-1",
        })
    );
    assert_eq!(
        serde_json::from_value::<SteerBotWorkReply>(encoded).unwrap(),
        reply
    );

    // Host-owned additive fields are not in OWNER_FIELDS and context_entry_id is clamped.
    for field in ["kind", "contextEntryId", "worktree"] {
        assert!(!BotWork::OWNER_FIELDS.contains(&field), "{field}");
    }
    let mut work: BotWork = serde_json::from_value(json!({
        "id": "w-clamp",
        "botId": "b1",
        "kind": "delegate",
        "contextEntryId": "   ",
        "worktree": true,
        "title": "Test",
        "chatId": "topic-1",
        "createdAt": 1
    }))
    .unwrap();
    work.clamp();
    assert_eq!(work.context_entry_id, None);
}
