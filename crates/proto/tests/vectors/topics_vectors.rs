//! `protocol/vectors/workspace-topics-v1.json` against cypher-proto: the
//! rows, markers and posts decode with the values the vector names, the pure
//! rules (timeline, decision order, the migration cut, quote matching, the
//! quiet card's date, abstract, detail line and decisions) give its
//! answers, and the shapes desktop 0.4.10 and iOS build 52 shipped with
//! (copied below) decode every new row, marker and part without an error.

use cypher_proto::{
    Bot, BotChat, BotDecision, BotPost, BotRecords, BotSegment, BotThread, CutEntry, CutRange,
    DecisionSource, SegmentReason, SegmentState, SummaryState, TimelineItem,
};
use serde::Deserialize;
use serde_json::{Value, json};

fn vector() -> Value {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../protocol/vectors/workspace-topics-v1.json"
    )))
    .unwrap()
}

fn cases(section: &str) -> Vec<Value> {
    vector()[section].as_array().unwrap().clone()
}

fn wire<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).unwrap()
}

#[test]
fn rows_decode_and_derive() {
    for case in cases("rows") {
        let name = case["name"].as_str().unwrap();
        let expect = &case["expect"];
        match case["kind"].as_str().unwrap() {
            cypher_proto::KIND_BOT_SEGMENTS => {
                let row: BotSegment = serde_json::from_value(case["fields"].clone())
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                if let Some(title) = expect.get("cardTitle") {
                    assert_eq!(
                        cypher_proto::card_title(&row),
                        title.as_str().unwrap(),
                        "{name}"
                    );
                }
                if let Some(state) = expect.get("state") {
                    assert_eq!(wire(row.state), *state, "{name}");
                }
                if let Some(reason) = expect.get("reason") {
                    assert_eq!(wire(row.reason), *reason, "{name}");
                }
                if let Some(state) = expect.get("summaryState") {
                    assert_eq!(wire(row.summary_state), *state, "{name}");
                }
                // A row with only known values writes back what it read.
                if row.state != SegmentState::Unknown {
                    let back: BotSegment = serde_json::from_value(wire(&row)).unwrap();
                    assert_eq!(back, row, "{name}: round trip");
                }
            }
            cypher_proto::KIND_BOT_DECISIONS => {
                let row: BotDecision = serde_json::from_value(case["fields"].clone())
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                if let Some(text) = expect.get("shownText") {
                    assert_eq!(row.shown_text(), text.as_str().unwrap(), "{name}");
                }
                if let Some(active) = expect.get("active") {
                    assert_eq!(row.is_active(), active.as_bool().unwrap(), "{name}");
                }
                if let Some(source) = expect.get("source") {
                    assert_eq!(wire(row.source), *source, "{name}");
                }
                if row.source != DecisionSource::Unknown {
                    let back: BotDecision = serde_json::from_value(wire(&row)).unwrap();
                    assert_eq!(back, row, "{name}: round trip");
                }
            }
            other => panic!("{name}: unknown kind {other}"),
        }
    }
}

#[test]
fn unknown_values_read_as_unknown() {
    assert_eq!(
        serde_json::from_value::<SegmentReason>(json!("weekly")).unwrap(),
        SegmentReason::Unknown
    );
    assert_eq!(
        serde_json::from_value::<SummaryState>(json!("queued")).unwrap(),
        SummaryState::Unknown
    );
}

#[test]
fn threads_decode() {
    for case in cases("threads") {
        let name = case["name"].as_str().unwrap();
        let marker: BotChat = serde_json::from_value(case["bot"].clone()).unwrap();
        let expect = &case["expect"];
        let kind = wire(&marker.thread)["kind"].clone();
        assert_eq!(kind, expect["thread"], "{name}");
        assert_eq!(
            marker.is_main(),
            expect["isMain"].as_bool().unwrap(),
            "{name}"
        );
        assert_eq!(
            marker.is_owner_chat(),
            expect["isOwnerChat"].as_bool().unwrap(),
            "{name}"
        );
        assert_eq!(
            marker.is_bot_thread(),
            expect["isBotThread"].as_bool().unwrap(),
            "{name}"
        );
        assert_eq!(wire(&marker), case["bot"], "{name}: round trip");
        let shipped: ShippedBotChat = serde_json::from_value(case["bot"].clone())
            .unwrap_or_else(|e| panic!("{name}: shipped: {e}"));
        let read = match shipped.thread {
            ShippedBotThread::Main => "main",
            ShippedBotThread::Unknown => "unknown",
            _ => "other",
        };
        assert_eq!(read, expect["shippedReadsAs"].as_str().unwrap(), "{name}");
    }
    assert_eq!(wire(BotThread::Segment), json!({"kind": "segment"}));
}

#[test]
fn topic_posts_decode() {
    for case in cases("posts") {
        let name = case["name"].as_str().unwrap();
        let from: BotPost = serde_json::from_value(case["part"]["from"].clone()).unwrap();
        let BotPost::Topic { segment_id, .. } = &from else {
            panic!("{name}: not a topic post: {from:?}");
        };
        assert_eq!(segment_id, case["expect"]["divider"].as_str().unwrap());
        assert_eq!(
            case["part"]["id"].as_str().unwrap(),
            cypher_proto::topic_post_id(segment_id),
            "{name}: the post's entry id"
        );
        assert_eq!(wire(&from), case["part"]["from"], "{name}: round trip");
        // The whole part decodes as a doc message part on this build, and
        // the shipped source reads as one it doesn't know (plain text).
        let shipped: ShippedBotPost = serde_json::from_value(case["part"]["from"].clone())
            .unwrap_or_else(|e| panic!("{name}: shipped: {e}"));
        assert!(matches!(shipped, ShippedBotPost::Unknown), "{name}");
    }
}

fn bot(case: &Value) -> Bot {
    serde_json::from_value(json!({
        "id": case["bot"]["id"],
        "name": "Workspace",
        "hostDeviceId": "host",
        "chatId": case["bot"]["chatId"],
        "createdAt": "2026-11-28T00:00:00Z",
    }))
    .unwrap()
}

#[test]
fn timeline_matches() {
    for case in cases("timeline") {
        let name = case["name"].as_str().unwrap();
        let segments: Vec<BotSegment> = serde_json::from_value(case["segments"].clone()).unwrap();
        let got: Vec<Value> = cypher_proto::timeline(&bot(&case), &segments)
            .into_iter()
            .map(|item| match item {
                TimelineItem::Card(id) => json!(["card", id]),
                TimelineItem::Divider(id) => json!(["divider", id]),
                TimelineItem::Current(id) => json!(["current", id]),
            })
            .collect();
        assert_eq!(Value::Array(got), case["expect"], "{name}");
    }
}

#[test]
fn decisions_order_matches() {
    for case in cases("decisionsOrder") {
        let name = case["name"].as_str().unwrap();
        let decisions: Vec<BotDecision> =
            serde_json::from_value(case["decisions"].clone()).unwrap();
        let got: Vec<&str> =
            cypher_proto::active_decisions(&decisions, case["bot"].as_str().unwrap())
                .into_iter()
                .map(|d| d.id.as_str())
                .collect();
        assert_eq!(json!(got), case["expect"], "{name}");
    }
}

#[test]
fn search_hits_open_where_they_say() {
    let rows: Vec<BotSegment> = cases("rows")
        .into_iter()
        .filter(|c| c["kind"] == cypher_proto::KIND_BOT_SEGMENTS)
        .map(|c| serde_json::from_value(c["fields"].clone()).unwrap())
        .collect();
    for case in cases("searchHits") {
        let name = case["name"].as_str().unwrap();
        let hit = &case["hit"];
        let segment = rows
            .iter()
            .find(|s| s.id == hit["segmentId"].as_str().unwrap())
            .unwrap_or_else(|| panic!("{name}: no row for the hit"));
        assert_eq!(segment.chat_id, case["expect"]["open"].as_str().unwrap());
        let range = segment
            .range
            .as_ref()
            .map(|r| json!([r.from, r.to]))
            .unwrap_or(Value::Null);
        assert_eq!(range, case["expect"]["range"], "{name}");
        assert_eq!(hit["entryId"], case["expect"]["scrollTo"], "{name}");
        // Matches index the excerpt in UTF-16 units.
        let excerpt: Vec<u16> = hit["excerpt"].as_str().unwrap().encode_utf16().collect();
        for m in hit["matches"].as_array().unwrap() {
            let (start, len) = (
                m[0].as_u64().unwrap() as usize,
                m[1].as_u64().unwrap() as usize,
            );
            assert!(
                start + len <= excerpt.len(),
                "{name}: match inside the excerpt"
            );
        }
    }
}

#[test]
fn cut_matches() {
    for case in cases("cut") {
        let name = case["name"].as_str().unwrap();
        let entries: Vec<CutEntry> = case["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| CutEntry {
                id: e["id"].as_str().unwrap().into(),
                at: e["at"].as_i64().unwrap(),
                owner: e["owner"].as_bool().unwrap(),
                bytes: e["bytes"].as_u64().unwrap(),
            })
            .collect();
        let got: Vec<Value> =
            cypher_proto::cut_ranges(&entries, case["idleMinutes"].as_u64().unwrap() as u32)
                .into_iter()
                .map(|CutRange { from, to }| json!([from, to]))
                .collect();
        assert_eq!(Value::Array(got.clone()), case["expect"], "{name}");
        // Every entry is in exactly one range, in order.
        let mut next = 0;
        for range in &got {
            assert_eq!(
                range[0].as_u64().unwrap() as usize,
                next,
                "{name}: contiguous"
            );
            next = range[1].as_u64().unwrap() as usize + 1;
        }
        assert_eq!(next, entries.len(), "{name}: every entry");
    }
}

#[test]
fn quotes_match() {
    for case in cases("quotes") {
        let name = case["name"].as_str().unwrap();
        let messages: Vec<String> = serde_json::from_value(case["messages"].clone()).unwrap();
        let got = cypher_proto::find_quote(&messages, case["quote"].as_str().unwrap());
        assert_eq!(json!(got), case["expect"], "{name}");
    }
}

// ── the shapes desktop 0.4.10 and iOS build 52 shipped with ────────────────

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum ShippedBotThread {
    Main,
    #[serde(rename_all = "camelCase")]
    Work {
        work_id: String,
    },
    #[serde(rename_all = "camelCase")]
    Routine {
        routine_id: String,
    },
    #[serde(rename_all = "camelCase")]
    RoutineSession {
        routine_id: String,
    },
    #[serde(rename_all = "camelCase")]
    Peer {
        connection_id: String,
    },
    #[serde(other)]
    Unknown,
}

/// The words a card and a divider say (`labels`), in the owner's offset.
#[test]
fn labels_match() {
    let labels = &vector()["labels"];
    let tz = |case: &Value| {
        chrono::FixedOffset::east_opt(case["utcOffsetMinutes"].as_i64().unwrap() as i32 * 60)
            .unwrap()
    };
    let text = |value: &Value| value.as_str().map(str::to_owned);
    for case in labels["quiet"].as_array().unwrap() {
        let ms = case["ms"].as_i64().unwrap();
        assert_eq!(cypher_proto::topic_quiet_words(ms), case["expect"], "{ms}");
    }
    for case in labels["spans"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let got = cypher_proto::topic_span(
            case["first"].as_i64().unwrap(),
            case["last"].as_i64(),
            &tz(case),
        );
        assert_eq!(got, case["expect"], "{name}");
    }
    for case in labels["dividers"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let got = cypher_proto::topic_divider_label(case["at"].as_i64().unwrap(), &tz(case));
        assert_eq!(got, case["expect"], "{name}");
    }
    for case in labels["reasons"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let segment: BotSegment = serde_json::from_value(case["segment"].clone()).unwrap();
        let prev: Option<BotSegment> = serde_json::from_value(case["prev"].clone()).unwrap();
        assert_eq!(
            cypher_proto::topic_divider_reason(&segment, prev.as_ref()),
            text(&case["expect"]),
            "{name}"
        );
    }
    let counts = labels["counts"].as_array().unwrap();
    for case in counts {
        if let Some(n) = case["messages"].as_u64() {
            assert_eq!(
                cypher_proto::topic_messages_label(n as u32),
                text(&case["expect"]),
                "{n} messages"
            );
        }
        if let Some(n) = case["decisions"].as_u64() {
            assert_eq!(
                cypher_proto::topic_decisions_label(n as usize),
                case["expect"],
                "{n} decisions"
            );
        }
    }
    assert!(counts.len() >= 4);
}

/// The quiet card (option A): its date, its abstract, the line it shows
/// expanded and the decisions it stands for.
#[test]
fn quiet_card_matches() {
    let tz = |case: &Value| {
        chrono::FixedOffset::east_opt(case["utcOffsetMinutes"].as_i64().unwrap() as i32 * 60)
            .unwrap()
    };
    for case in cases("cardDate") {
        let name = case["name"].as_str().unwrap();
        let got = cypher_proto::topic_card_date(
            case["at"].as_i64().unwrap(),
            case["now"].as_i64().unwrap(),
            &tz(&case),
        );
        assert_eq!(got, case["expect"].as_str().unwrap(), "{name}");
    }
    for case in cases("abstractCols") {
        let name = case["name"].as_str().unwrap();
        let got = cypher_proto::topic_abstract_cols(
            case["widthPx"].as_f64().unwrap(),
            case["fontPx"].as_f64().unwrap(),
        );
        assert_eq!(got as u64, case["expect"].as_u64().unwrap(), "{name}");
    }
    // The wide card's columns are the ones the constant names.
    assert_eq!(cypher_proto::TOPIC_ABSTRACT_COLS, 92);
    for case in cases("summaryAbstract") {
        let name = case["name"].as_str().unwrap();
        // A row without a summary reads as an empty one.
        let summary = case["summary"].as_str().unwrap_or_default();
        let lines = case["lines"].as_u64().unwrap() as usize;
        // Every case names the columns its card has: that is the budget.
        let cols = case["cols"].as_u64().unwrap() as usize;
        let (text, cut) = cypher_proto::topic_summary_abstract(summary, lines, cols);
        assert_eq!(text, case["expect"].as_str().unwrap(), "{name}");
        assert_eq!(cut, case["cut"].as_bool().unwrap(), "{name}: cut");
        if cut && !text.is_empty() {
            // A cut abstract says so: its own sentence mark, or the '…'.
            assert!(
                cypher_proto::topic_abstract_ends_sentence(&text),
                "{name}: a cut abstract ends on a mark"
            );
            // And only one of the two: never "…for the class.…".
            let without = text.strip_suffix('…');
            assert!(
                !without.is_some_and(cypher_proto::topic_abstract_ends_sentence),
                "{name}: a sentence's mark and an '…' after it"
            );
        } else if !cut {
            assert_eq!(
                text.ends_with('…'),
                summary.trim_end().ends_with('…'),
                "{name}: nothing cut, nothing added"
            );
        }
        if cut {
            assert!(
                summary.chars().count() >= text.chars().count(),
                "{name}: an abstract only shortens"
            );
        }
    }
    for case in cases("cardDetail") {
        let name = case["name"].as_str().unwrap();
        let segment: BotSegment = serde_json::from_value(case["segment"].clone()).unwrap();
        let decisions = case["decisions"].as_u64().unwrap() as usize;
        let got = cypher_proto::topic_card_detail(&segment, decisions, &tz(&case));
        assert_eq!(got, case["expect"].as_str().unwrap(), "{name}");
        if let Some(title) = case.get("expectTitle") {
            assert_eq!(cypher_proto::card_title(&segment), *title, "{name}: title");
        }
    }
    for case in cases("cardDecisions") {
        let name = case["name"].as_str().unwrap();
        let decisions: Vec<BotDecision> =
            serde_json::from_value(case["decisions"].clone()).unwrap();
        let got = cypher_proto::topic_card_decisions(
            &decisions,
            case["bot"].as_str().unwrap(),
            case["segmentId"].as_str().unwrap(),
        );
        let ids: Vec<&str> = got.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(json!(ids), case["expect"], "{name}");
    }
    // Markdown as card text: the lines an expanded card shows, and the
    // paragraph an abstract, a decision and the owner's words are drawn as.
    let plain = cases("plainText");
    assert!(plain.len() >= 15, "{}", plain.len());
    for case in plain {
        let name = case["name"].as_str().unwrap();
        let markdown = case["markdown"].as_str().unwrap();
        let text = cypher_proto::topic_plain_text(markdown);
        assert_eq!(text, case["text"].as_str().unwrap(), "{name}: text");
        let paragraph = cypher_proto::topic_plain_paragraph(markdown);
        assert_eq!(paragraph, case["paragraph"].as_str().unwrap(), "{name}");
        // Flattening twice changes nothing more where no mark is left.
        if !paragraph.contains(['*', '_', '`', '~', '[', '#', '|', '>']) {
            assert_eq!(
                cypher_proto::topic_plain_paragraph(&paragraph),
                paragraph,
                "{name}: twice"
            );
        }
    }
    for case in cases("cardLanguage") {
        let name = case["name"].as_str().unwrap();
        let got = cypher_proto::topic_text_is_chinese(case["text"].as_str().unwrap());
        assert_eq!(json!(got), case["expect"], "{name}");
    }
    for case in cases("countLine") {
        let got = cypher_proto::topic_card_count_line(
            case["decisions"].as_u64().unwrap() as usize,
            case["chinese"].as_bool().unwrap(),
        );
        assert_eq!(json!(got), case["expect"], "{case}");
    }
    // The whole resting shape, and the expanded card's decisions.
    let resting = cases("restingCard");
    let counts: Vec<usize> = resting
        .iter()
        .map(|case| case["decisions"].as_array().unwrap().len())
        .collect();
    assert!(counts.contains(&0) && counts.contains(&1) && counts.iter().any(|n| *n > 3));
    for case in resting {
        let name = case["name"].as_str().unwrap();
        let summary = case["summary"].as_str().unwrap();
        let decisions = case["decisions"].as_array().unwrap();
        let expect = &case["expect"];
        let cols = case["cols"].as_u64().unwrap() as usize;
        let (text, _) = cypher_proto::topic_summary_abstract(summary, 2, cols);
        assert_eq!(json!(text), expect["abstract"], "{name}: abstract");
        for mark in ["**", "`", "###"] {
            assert!(!text.contains(mark), "{name}: {mark} in the abstract");
        }
        let mut all = format!("{}\n{summary}", case["title"].as_str().unwrap());
        for d in decisions {
            all.push('\n');
            all.push_str(d["text"].as_str().unwrap());
        }
        let chinese = cypher_proto::topic_text_is_chinese(&all);
        assert_eq!(json!(chinese), expect["chinese"], "{name}: language");
        let line = cypher_proto::topic_card_count_line(decisions.len(), chinese);
        assert_eq!(json!(line), expect["countLine"], "{name}: count line");
        let shown: Vec<serde_json::Value> = decisions
            .iter()
            .map(|d| {
                json!({
                    "text": cypher_proto::topic_plain_paragraph(d["text"].as_str().unwrap()),
                    "words": cypher_proto::topic_plain_paragraph(d["words"].as_str().unwrap()),
                })
            })
            .collect();
        assert_eq!(json!(shown), expect["decisions"], "{name}: decisions");
    }
}

fn shipped_main() -> ShippedBotThread {
    ShippedBotThread::Main
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShippedBotChat {
    bot_id: String,
    #[serde(default)]
    origin: cypher_proto::BotOrigin,
    #[serde(default = "shipped_main")]
    thread: ShippedBotThread,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum ShippedBotPost {
    #[serde(rename_all = "camelCase")]
    Routine {
        routine_id: String,
        name: String,
        outcome: cypher_proto::RunOutcome,
        run_at: i64,
        #[serde(default)]
        thread_chat_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Work {
        work_id: String,
        title: String,
        outcome: cypher_proto::WorkState,
        #[serde(default)]
        started_at: Option<i64>,
        ended_at: i64,
    },
    #[serde(other)]
    Unknown,
}

/// The 0.4.10 `WatchBotRecords` frame: the ten kinds it knew.
#[allow(dead_code)]
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ShippedBotRecords {
    work: Vec<cypher_proto::BotWork>,
    notes: Vec<cypher_proto::BotNote>,
    routines: Vec<cypher_proto::BotRoutine>,
    activity: Vec<cypher_proto::BotActivity>,
    approvals: Vec<cypher_proto::BotApproval>,
    connections: Vec<cypher_proto::BotConnection>,
    invites: Vec<cypher_proto::BotInvite>,
    exchanges: Vec<cypher_proto::BotExchange>,
    memory_stores: Vec<cypher_proto::MemoryStore>,
    shortcuts: Vec<cypher_proto::BotShortcut>,
}

/// The 0.4.10 `bots` row and memory-pass marker.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShippedBot {
    id: String,
    name: String,
    host_device_id: String,
    chat_id: String,
    #[serde(default)]
    plans: cypher_proto::PlanSettings,
    #[serde(default)]
    session_choice: cypher_proto::SessionChoice,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShippedMemoryChat {
    store_id: String,
    scope: cypher_proto::MemoryScope,
    pass_id: String,
}

#[test]
fn shipped_decoders_read_every_new_shape() {
    let segments: Vec<BotSegment> = cases("rows")
        .into_iter()
        .filter(|c| c["kind"] == cypher_proto::KIND_BOT_SEGMENTS)
        .map(|c| serde_json::from_value(c["fields"].clone()).unwrap())
        .collect();
    let decisions: Vec<BotDecision> = cases("rows")
        .into_iter()
        .filter(|c| c["kind"] == cypher_proto::KIND_BOT_DECISIONS)
        .map(|c| serde_json::from_value(c["fields"].clone()).unwrap())
        .collect();
    let frame = wire(BotRecords {
        segments,
        decisions,
        ..Default::default()
    });
    assert!(frame["segments"].as_array().is_some_and(|s| !s.is_empty()));
    let shipped: ShippedBotRecords = serde_json::from_value(frame.clone()).unwrap();
    assert!(shipped.work.is_empty());
    // And this build reads a shipped frame (no topic kinds) as empty ones.
    let old: BotRecords = serde_json::from_value(json!({"work": [], "shortcuts": []})).unwrap();
    assert!(old.segments.is_empty() && old.decisions.is_empty());

    let mut bot: Bot = serde_json::from_value(json!({
        "id": "b", "name": "W", "hostDeviceId": "h", "chatId": "c",
        "createdAt": "2026-11-28T00:00:00Z",
    }))
    .unwrap();
    assert!(
        bot.topics.is_default(),
        "a shipped row reads the default settings"
    );
    assert!(
        wire(&bot).get("topics").is_none(),
        "default settings are not written"
    );
    bot.topics.idle_minutes = 120;
    let row = wire(&bot);
    assert_eq!(row["topics"], json!({"idleMinutes": 120}));
    let shipped: ShippedBot = serde_json::from_value(row.clone()).unwrap();
    assert_eq!(shipped.chat_id, "c");
    assert_eq!(serde_json::from_value::<Bot>(row).unwrap(), bot);

    let pass = cypher_proto::MemoryChat {
        store_id: "s".into(),
        scope: cypher_proto::MemoryScope::Workspace { bot_id: "b".into() },
        pass_id: "p".into(),
        topic: Some("c1".into()),
    };
    let marker = wire(&pass);
    assert_eq!(marker["topic"], "c1");
    serde_json::from_value::<ShippedMemoryChat>(marker.clone()).unwrap();
    assert_eq!(
        serde_json::from_value::<cypher_proto::MemoryChat>(marker).unwrap(),
        pass
    );
    let old_pass: cypher_proto::MemoryChat = serde_json::from_value(json!({
        "storeId": "s", "scope": {"kind": "you"}, "passId": "p"
    }))
    .unwrap();
    assert_eq!(old_pass.topic, None);
    assert!(wire(&old_pass).get("topic").is_none());
}

/// What a topic shows in place of a summary it doesn't have yet: the vector's
/// `summaryNote` (the iOS twin passes the same cases).
#[test]
fn summary_note_vectors() {
    let all = cases("summaryNote");
    assert!(all.len() >= 8);
    for case in all {
        let name = case["name"].as_str().unwrap();
        let segment: BotSegment = serde_json::from_value(case["segment"].clone())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            cypher_proto::topic_summary_note(&segment),
            case["expect"].as_str(),
            "{name}"
        );
    }
}
