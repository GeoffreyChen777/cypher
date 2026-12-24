//! `protocol/vectors/workspace-topics-v1.json` parallel-topics sections
//! (`topicColours`, `openTopics`, `topicSpineChildren`, `standingRoutines`,
//! `needsYouTopicContext`) plus backward-compatibility checks for older rows.

use std::collections::{HashMap, HashSet};

use cypher_proto::{
    AggregatedNeedsYouItem, BotRecords, BotRoutine, BotSegment, BotWork, OPEN_TOPICS_SOFT_CAP,
    RoutineScope, TOPIC_PALETTE, TopicActivity, TopicSpineChild, aggregated_needs_you, open_topics,
    open_topics_cap, standing_routine_is_unread, standing_routines, topic_colour_index,
    topic_colours, topic_spine_children,
};
use serde_json::{Value, json};

fn vector() -> Value {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../protocol/vectors/workspace-topics-v1.json"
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
fn topic_colours_vectors() {
    let all = cases("topicColours");
    assert!(all.len() >= 8);
    assert_eq!(TOPIC_PALETTE.len(), 6);
    for case in all {
        let name = case["name"].as_str().unwrap();
        let seqs: Vec<u32> = serde_json::from_value(case["seqs"].clone()).unwrap();
        let got = topic_colours(&seqs);
        assert_eq!(json!(got), case["expect"], "{name}: topic_colours");
        let own: Vec<usize> = seqs.iter().map(|&s| topic_colour_index(s)).collect();
        assert_eq!(json!(own), case["expectOwn"], "{name}: topic_colour_index");
        if seqs.len() <= TOPIC_PALETTE.len() {
            let unique: HashSet<usize> = got.iter().copied().collect();
            assert_eq!(unique.len(), got.len(), "{name}: collision-free up to 6");
        }
    }
}

#[test]
fn open_topics_vectors() {
    let all = cases("openTopics");
    assert!(all.len() >= 8);
    assert_eq!(OPEN_TOPICS_SOFT_CAP, 5);
    for case in all {
        let name = case["name"].as_str().unwrap();
        let bot_id = case["botId"].as_str().unwrap();
        let primary = case["primaryChat"].as_str();
        let segments: Vec<BotSegment> = serde_json::from_value(case["segments"].clone())
            .unwrap_or_else(|e| panic!("{name}: segments: {e}"));
        let activity: HashMap<String, TopicActivity> =
            serde_json::from_value(case["activity"].clone())
                .unwrap_or_else(|e| panic!("{name}: activity: {e}"));

        let got = open_topics(&segments, bot_id, primary, |chat| {
            activity.get(chat).copied()
        });
        let ids: Vec<&str> = got.iter().map(|s| s.chat_id.as_str()).collect();
        assert_eq!(json!(ids), case["expect"], "{name}: open_topics");

        let cap = open_topics_cap(&segments, bot_id);
        assert_eq!(
            cap.open_count as u64,
            case["expectOpenCount"].as_u64().unwrap(),
            "{name}: openCount"
        );
        assert_eq!(
            cap.reached,
            case["expectSoftCapReached"].as_bool().unwrap(),
            "{name}: softCapReached"
        );
        assert_eq!(
            cap.exceeded,
            case["expectSoftCapExceeded"].as_bool().unwrap(),
            "{name}: softCapExceeded"
        );
    }
}

#[test]
fn topic_spine_children_vectors() {
    let all = cases("topicSpineChildren");
    assert!(all.len() >= 7);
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
fn standing_routines_vectors() {
    let all = cases("standingRoutines");
    assert!(all.len() >= 5);
    for case in all {
        let name = case["name"].as_str().unwrap();
        let bot_id = case["botId"].as_str().unwrap();
        let open_topic_ids: Vec<String> =
            serde_json::from_value(case["openTopicIds"].clone()).unwrap();
        let routines: Vec<BotRoutine> = serde_json::from_value(case["routines"].clone())
            .unwrap_or_else(|e| panic!("{name}: routines: {e}"));

        let got: Vec<Value> = standing_routines(&routines, bot_id, &open_topic_ids)
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "unread": standing_routine_is_unread(r),
                })
            })
            .collect();
        assert_eq!(Value::Array(got), case["expect"], "{name}");
    }
}

#[test]
fn needs_you_topic_context_vectors() {
    let all = cases("needsYouTopicContext");
    assert!(all.len() >= 6);
    for case in all {
        let name = case["name"].as_str().unwrap();
        let bot_id = case["botId"].as_str().unwrap();
        let primary = case["primaryChat"].as_str();
        let records: BotRecords = serde_json::from_value(case["records"].clone())
            .unwrap_or_else(|e| panic!("{name}: records: {e}"));
        let asking: HashSet<String> = serde_json::from_value(case["asking"].clone()).unwrap();

        let got = aggregated_needs_you(&records, bot_id, primary, |chat| asking.contains(chat));
        let expect: Vec<AggregatedNeedsYouItem> = serde_json::from_value(case["expect"].clone())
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
fn backward_compatibility_for_older_routine_work_and_segment_rows() {
    // Old BotRoutine JSON without topicChatId or lastSeenRunAt decodes cleanly as standing Workspace routine.
    let legacy_routine: BotRoutine = serde_json::from_value(json!({
        "id": "r-old",
        "botId": "b",
        "name": "Nightly",
        "prompt": "Check logs",
        "createdAt": 1000,
        "updatedAt": 1000,
        "lastRun": { "at": 2000, "endedAt": 2100, "outcome": "done" }
    }))
    .unwrap();
    assert_eq!(legacy_routine.topic_chat_id, None);
    assert_eq!(legacy_routine.last_seen_run_at, None);
    assert_eq!(legacy_routine.scope(), RoutineScope::Workspace);
    assert!(standing_routine_is_unread(&legacy_routine));
    let wire_r = serde_json::to_value(&legacy_routine).unwrap();
    assert!(wire_r.get("topicChatId").is_none());
    assert!(wire_r.get("lastSeenRunAt").is_none());

    // Old BotWork JSON without lastSeenAt decodes cleanly.
    let legacy_work: BotWork = serde_json::from_value(json!({
        "id": "w-old",
        "botId": "b",
        "title": "Old plan",
        "chatId": "c1",
        "state": "done",
        "createdAt": 1000,
        "endedAt": 1500
    }))
    .unwrap();
    assert_eq!(legacy_work.last_seen_at, None);
    assert!(legacy_work.is_unread());
    assert!(
        serde_json::to_value(&legacy_work)
            .unwrap()
            .get("lastSeenAt")
            .is_none()
    );

    // Old BotSegment JSON without worktreePath decodes cleanly.
    let legacy_seg: BotSegment = serde_json::from_value(json!({
        "id": "c1",
        "botId": "b",
        "chatId": "c1",
        "seq": 1,
        "state": "open",
        "openedAt": 1000
    }))
    .unwrap();
    assert_eq!(legacy_seg.worktree_path, None);
    assert!(
        serde_json::to_value(&legacy_seg)
            .unwrap()
            .get("worktreePath")
            .is_none()
    );
}
