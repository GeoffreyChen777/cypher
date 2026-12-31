//! The Rust half of `protocol/vectors/agent-events-v1.json`: every driver
//! line decodes to exactly the vector's AgentEvent, every driver frame to
//! its frame, and the control frames Rust writes are the vector's.
//! (`tool-kinds-v1.json`'s claude rows: `tool_kinds_vectors` in
//! crates/harness/src/pi/tests.rs.)

use serde_json::Value;

use super::wire::{self, DriverFrame};
use cypher_proto::{AgentEvent, SandboxLevel, UserInputAnswer};

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../../protocol/vectors/agent-events-v1.json"
    ))
    .unwrap()
}

#[test]
fn the_wire_major_is_the_vectors() {
    assert_eq!(vectors()["wire"]["major"], wire::WIRE_MAJOR);
}

#[test]
fn every_event_line_decodes_to_the_vectors_event() {
    let vectors = vectors();
    let mut lines = 0;
    for case in vectors["events"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        for line in case["lines"].as_array().unwrap() {
            // As the driver prints it: one JSON object on one line.
            let text = serde_json::to_string(line).unwrap();
            assert!(!text.contains('\n'), "{name}");
            let frame = wire::decode_line(&format!("{text}\r")).unwrap();
            let DriverFrame::Event(event) = frame else {
                panic!("{name}: not an event frame: {frame:?}");
            };
            let expected: AgentEvent = serde_json::from_value(line["event"].clone()).unwrap();
            assert_eq!(*event, expected, "{name}");
            assert_eq!(
                serde_json::to_value(&*event).unwrap(),
                line["event"],
                "{name}"
            );
            lines += 1;
        }
    }
    assert!(lines >= 20, "{lines}");
}

#[test]
fn driver_frames_decode() {
    let vectors = vectors();
    let mut seen = std::collections::BTreeSet::new();
    for frame in vectors["driverFrames"].as_array().unwrap() {
        let name = frame["name"].as_str().unwrap();
        let line = &frame["line"];
        let decoded = wire::decode_frame(line.clone()).unwrap();
        match decoded {
            DriverFrame::Ready { major, minor, .. } => {
                assert_eq!((major, minor), (Some(1), Some(0)), "{name}");
                seen.insert("ready");
            }
            DriverFrame::PolicyAsk {
                request_id,
                questions,
                timeout_ms,
            } => {
                assert_eq!(request_id, line["requestId"].as_str().unwrap(), "{name}");
                assert_eq!(
                    serde_json::to_value(&questions).unwrap(),
                    line["questions"],
                    "{name}"
                );
                assert_eq!(timeout_ms, None);
                seen.insert("policyAsk");
            }
            DriverFrame::AskWithdrawn { request_id } => {
                assert_eq!(request_id, "ask-3");
                seen.insert("askWithdrawn");
            }
            DriverFrame::Reaped(groups) => {
                assert_eq!(groups[0]["pgid"], 48211);
                seen.insert("reaped");
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    assert_eq!(seen.len(), 4, "{seen:?}");
}

#[test]
fn unknown_frames_and_bad_lines() {
    assert!(matches!(
        wire::decode_line(r#"{"type":"futureThing","x":1}"#),
        Ok(DriverFrame::Unknown(kind)) if kind == "futureThing"
    ));
    // An event that is no AgentEvent, a line that is no JSON, a frame
    // without a type: protocol errors, never panics.
    for line in [
        r#"{"type":"event","event":{"type":"noSuchEvent"}}"#,
        r#"{"type":"event"}"#,
        "not json at all",
        r#"{"no":"type"}"#,
        r#"{"type":"policyAsk","requestId":"a","questions":"x"}"#,
    ] {
        assert!(wire::decode_line(line).is_err(), "{line}");
    }
    // U+2028 inside a string is data, not a separator.
    let line = "{\"type\":\"event\",\"event\":{\"type\":\"textDelta\",\"text\":\"a\u{2028}b\"}}";
    let Ok(DriverFrame::Event(event)) = wire::decode_line(line) else {
        panic!()
    };
    assert_eq!(
        *event,
        AgentEvent::TextDelta {
            text: "a\u{2028}b".into()
        }
    );
}

/// docs/design/permission-card.md §2: the Claude driver's `policyAsk` carries
/// the mark line's JSON as each question's `permission`, card included
/// (claude-host.ts `permissionPrompt`). Every vector row's card decodes; a card
/// that doesn't still leaves the frame, its questions and their kind and call.
#[test]
fn a_policy_asks_permission_card_decodes_and_a_bad_one_costs_only_itself() {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/permission-card-v1.json"
    ))
    .unwrap();
    let question = |row: &Value, permission: Value| {
        serde_json::json!({
            "id": "",
            "header": row["question"].as_str().unwrap().lines().next().unwrap(),
            "question": row["question"],
            "options": row["options"],
            "multiSelect": false,
            "permission": permission,
        })
    };
    for row in vectors["cases"].as_array().unwrap() {
        let name = row["name"].as_str().unwrap();
        let line = serde_json::json!({ "type": "policyAsk", "requestId": "ask-1", "questions": [question(row, row["permission"].clone())] });
        let Ok(DriverFrame::PolicyAsk { questions, .. }) = wire::decode_line(&line.to_string())
        else {
            panic!("{name}: no policyAsk");
        };
        assert_eq!(
            questions[0].question,
            row["question"].as_str().unwrap(),
            "{name}"
        );
        assert_eq!(
            serde_json::to_value(&questions[0].options).unwrap(),
            row["options"],
            "{name}"
        );
        let permission = questions[0].permission.as_ref().expect("permission");
        assert_eq!(
            serde_json::to_value(permission).unwrap(),
            row["permission"],
            "{name}"
        );
    }
    let row = &vectors["cases"][0];
    let bad = serde_json::json!({ "kind": "tool", "toolCallId": "toolu_1", "card": { "version": 1, "targets": "nope" } });
    let line = serde_json::json!({ "type": "policyAsk", "requestId": "ask-2", "questions": [question(row, bad)] });
    let Ok(DriverFrame::PolicyAsk {
        request_id,
        questions,
        ..
    }) = wire::decode_line(&line.to_string())
    else {
        panic!("a bad card failed the whole policyAsk");
    };
    assert_eq!(request_id, "ask-2");
    let permission = questions[0].permission.as_ref().expect("permission");
    assert_eq!(permission.kind, cypher_proto::PermissionPromptKind::Tool);
    assert_eq!(permission.tool_call_id.as_deref(), Some("toolu_1"));
    assert!(permission.card.is_none());
}

#[test]
fn control_frames_are_the_vectors() {
    let vectors = vectors();
    let control = vectors["control"].as_array().unwrap();
    let line = |kind: &str| -> Value {
        control
            .iter()
            .find(|frame| frame["line"]["type"] == kind)
            .unwrap()["line"]
            .clone()
    };
    let send = line("send");
    let attachments: Vec<String> = serde_json::from_value(send["attachments"].clone()).unwrap();
    assert_eq!(
        wire::send_frame(
            send["uuid"].as_str().unwrap(),
            send["text"].as_str().unwrap(),
            &attachments
        ),
        send
    );
    for frame in control.iter().filter(|f| f["line"]["type"] == "answer") {
        let answer = &frame["line"];
        let answers: Vec<UserInputAnswer> =
            serde_json::from_value(answer["answers"].clone()).unwrap();
        assert_eq!(
            wire::answer_frame(answer["requestId"].as_str().unwrap(), &answers),
            *answer
        );
    }
    assert_eq!(wire::interrupt_frame(), line("interrupt"));
    assert_eq!(wire::close_frame(), line("close"));
    let level = wire::level_frame(SandboxLevel::ReadOnly);
    assert_eq!(level["type"], "level");
    assert_eq!(level["sandbox"], line("level")["sandbox"]);
    // `start` carries every key of the vector's config, in its types.
    let start = line("start");
    let config = super::wire::StartConfig {
        cwd: "/Users/owner/src/app".into(),
        model: Some("claude-opus-5-5".into()),
        reasoning: Some(cypher_proto::ReasoningLevel::High),
        fast_mode: Some(false),
        sandbox: SandboxLevel::WorkspaceWrite,
        resume: None,
        fork_session: false,
        resume_session_at: None,
        tools: None,
        persist_session: true,
        append_system_prompt: Some("x".into()),
        mcp_servers: start["config"]["mcpServers"].as_object().unwrap().clone(),
        bot_tools_module: None,
        memory_tools_module: Some("/tmp/cypher-pi-ext-123/memory.ts".into()),
        desktop_tools_module: None,
        desktop_mode: None,
        desktop_image_window: None,
        chat_rendering_module: Some("/tmp/cypher-pi-ext-123/cypher-chat-rendering.ts".into()),
        explain_module: Some("/tmp/cypher-pi-ext-123/cypher-explain.ts".into()),
    };
    let ours = config.frame();
    assert_eq!(ours["type"], "start");
    let theirs = start["config"].as_object().unwrap();
    let mine = ours["config"].as_object().unwrap();
    assert_eq!(
        mine.keys().collect::<Vec<_>>().len(),
        theirs.keys().collect::<Vec<_>>().len()
    );
    for (key, value) in theirs {
        let got = &mine[key];
        if key == "appendSystemPrompt" {
            continue;
        }
        assert_eq!(got, value, "start.config.{key}");
    }
}

/// Translation's side-band lines (`sideBand`): the driver's form of the Pi
/// harness's `status_event`, decoded to exactly the vector's AgentEvent.
#[test]
fn side_band_lines_decode_to_the_vectors_event() {
    let vectors = vectors();
    let rows = vectors["sideBand"].as_array().unwrap();
    assert!(rows.len() >= 3);
    for row in rows {
        let name = row["name"].as_str().unwrap();
        let line = &row["line"];
        let DriverFrame::Event(event) = wire::decode_frame(line.clone()).unwrap() else {
            panic!("{name}: not an event frame");
        };
        assert!(
            matches!(
                *event,
                AgentEvent::Translation { .. } | AgentEvent::InputTranslation { .. }
            ),
            "{name}"
        );
        assert_eq!(
            serde_json::to_value(&*event).unwrap(),
            line["event"],
            "{name}"
        );
    }
}

#[test]
fn picker_ids_become_cc_model_ids() {
    assert_eq!(
        super::cc_model(Some("claude-bridge/claude-opus-5-5")).as_deref(),
        Some("claude-opus-5-5")
    );
    assert_eq!(
        super::cc_model(Some("claude-haiku-5-5")).as_deref(),
        Some("claude-haiku-5-5")
    );
    assert_eq!(super::cc_model(Some("claude-bridge/")), None);
    assert_eq!(super::cc_model(None), None);
}

/// A native chat's host lists Claude Code's pass-through built-ins
/// (`ListCommands` for `claude-code`), the vector's `nativeCommands`, which
/// both clients' `/` menus show (docs/design/runtimes.md §15.12), and the
/// subagents' commands the driver answers, with Pi's descriptions and no
/// hint (§15.16; claude-driver/subagents.test.mjs checks the same rows
/// against the shared module's `SUBAGENT_COMMANDS`).
#[tokio::test]
async fn a_native_chat_lists_the_vectors_commands() {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/chat-controls-v1.json"
    ))
    .unwrap();
    let expected: Vec<cypher_proto::SlashCommand> =
        serde_json::from_value(vectors["nativeCommands"].clone()).unwrap();
    let harness = super::ClaudeHarness::new(std::env::temp_dir());
    let listed = crate::Harness::commands(&harness).await.unwrap();
    assert_eq!(listed, expected);
    assert!(listed.iter().any(|command| command.name == "compact"));
    // `/explain` and `/scripts`, which the driver runs as Pi does, with the
    // table's descriptions (docs/design/commands.md §1.2).
    let table: Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/commands-v1.json"
    ))
    .unwrap();
    for name in ["explain", "scripts"] {
        let row = listed.iter().find(|command| command.name == name).unwrap();
        let def = table["table"]
            .as_array()
            .unwrap()
            .iter()
            .find(|def| def["name"] == name)
            .unwrap();
        assert_eq!(row.description, def["description"], "{name}");
        assert_eq!(def["runtimes"]["claude"]["class"], 1, "{name}");
    }
    let subagents: Vec<_> = listed
        .iter()
        .filter(|command| command.input_hint.is_none())
        .filter(|command| !["explain", "scripts"].contains(&command.name.as_str()))
        .map(|command| command.name.as_str())
        .collect();
    assert_eq!(
        subagents,
        [
            "orchestrate",
            "subagents",
            "subagent-retry",
            "subagent-status"
        ]
    );
}

/// The Claude driver's board (`subagentStatusEvent` in
/// pi-runtime/tools/subagent-status.ts): each snapshot of
/// `protocol/vectors/subagent-status-v1.json`, as the driver's event line,
/// decodes to the `SubagentStatus` the Pi harness makes of the same
/// snapshot, so the engine mirrors both runtimes' boards alike.
#[test]
fn a_subagent_status_line_decodes_as_the_pi_harness_reads_it() {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/subagent-status-v1.json"
    ))
    .unwrap();
    let mut checked = 0;
    for row in vectors["snapshots"].as_array().unwrap() {
        if row["runs"].is_null() {
            continue;
        }
        let name = row["name"].as_str().unwrap();
        let line = serde_json::json!({
            "type": "event",
            "event": { "type": "subagentStatus", "runs": row["runs"] },
        });
        let DriverFrame::Event(event) = wire::decode_line(&line.to_string()).unwrap() else {
            panic!("{name}: not an event");
        };
        let AgentEvent::SubagentStatus { runs } = *event else {
            panic!("{name}: not a subagentStatus");
        };
        assert_eq!(serde_json::to_value(&runs).unwrap(), row["runs"], "{name}");
        checked += 1;
    }
    assert!(checked >= 8, "{checked}");
}
