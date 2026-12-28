//! Phase 4b (docs/design/runtimes.md §15.14): a Claude-subscription model
//! (`claude-bridge/<id>`, the wire name every shipped client picks) runs on
//! the Claude runtime on every path, not only an ordinary send: the answer
//! to a question whose run is gone, a temporary Side Chat (and its
//! promotion), and a one-shot run on a configured helper model (the title
//! model here; Context recovery's and the handoff summary take the same
//! `registry::one_shot_route`). With no bridge left, the Pi side of any of
//! them would fail.
//!
//! The rig is phase 3's (recording harnesses, a temp CC store).

use std::time::Duration;

use cypher_doc::{MessagePart, MessageRole, MessageStatus, SessionCommandPayload};
use cypher_proto::{HarnessId, UserInputAnswer, UserInputQuestion};
use cypher_rpc::methods;

use super::claude_native_phase3::rig;
use crate::support;

const HAIKU: &str = "claude-bridge/claude-haiku-5-5";

/// A legacy Claude chat (a row 0.4.10 wrote: Pi on a Claude-subscription
/// model) whose run was lost while it asked: the answer is delivered as the
/// next turn, routed like a send, so it runs natively and the chat is marked;
/// it used to go wherever the row said (Pi).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_to_a_question_whose_run_is_gone_runs_on_the_claude_runtime() {
    let rig = rig();
    rig.create_chat("asked", "pi", HAIKU, None).await;
    let handle = rig.core.doc_host.open("asked").unwrap();
    let device = rig.core.device_id.clone();
    handle
        .doc()
        .push_message(&support::message_entry(
            "asked-m1",
            MessageRole::User,
            "ask first",
            &device,
            Some(MessageStatus::Complete),
        ))
        .unwrap();
    let mut asking = support::message_entry(
        "asked-a1",
        MessageRole::Assistant,
        "checking…",
        &device,
        Some(MessageStatus::Streaming),
    );
    asking.created_at = 2;
    asking.parts.push(MessagePart::Input {
        id: "in-1".into(),
        request_id: "req-1".into(),
        questions: vec![UserInputQuestion {
            id: "q1".into(),
            header: "Proceed?".into(),
            question: "Proceed with the change?".into(),
            options: vec!["Yes".into(), "No".into()],
            multi_select: false,
            permission: None,
            asked_by: None,
        }],
        resolved: false,
        answers: None,
    });
    handle.doc().push_message(&asking).unwrap();
    assert!(!rig.core.sessions.has_run("asked"));

    rig.core
        .doc_host
        .queue_command(
            "asked",
            SessionCommandPayload::RespondInput {
                request_id: "req-1".into(),
                answers: vec![UserInputAnswer {
                    question_id: "q1".into(),
                    labels: vec!["Yes".into()],
                }],
            },
        )
        .expect("queue answer");
    let run = rig.nth_run(0).await;
    assert_eq!(run.chat, "asked");
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert_eq!(run.request.model.as_deref(), Some("claude-haiku-5-5"));
    assert!(run.request.prompt.contains("Yes"), "{}", run.request.prompt);
    assert!(rig.chat("asked").is_claude_native());
}

/// A temporary Side Chat on a Claude-subscription pick runs on the Claude
/// runtime (it has no row to mark, so each send is routed by its pick), and
/// promoting it leaves a native chat that resumes the same session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_side_chat_on_a_claude_model_runs_natively_and_promotes_to_a_native_chat() {
    let rig = rig();
    rig.create_chat("parent", "pi", HAIKU, None).await;
    let started = rig
        .client
        .call(
            methods::START_SIDE_CHAT,
            serde_json::json!({
                "parentChatId": "parent",
                "source": { "kind": "transcript", "anchorMessageId": "none" },
                "selectedText": "the selected words",
            }),
        )
        .await
        .expect("StartSideChat");
    let side = started["sideChatId"].as_str().unwrap().to_owned();
    for (n, message) in ["side-1", "side-2"].into_iter().enumerate() {
        rig.client
            .call(
                methods::SEND_SIDE_CHAT,
                serde_json::json!({
                    "sideChatId": side,
                    "messageId": message,
                    "request": {
                        "prompt": message,
                        "harness": "pi",
                        "model": HAIKU,
                        "cwd": "/tmp",
                        "sandbox": "workspace-write",
                    },
                }),
            )
            .await
            .expect("SendSideChat");
        let run = rig.nth_run(n).await;
        assert_eq!(run.chat, side);
        assert_eq!(run.harness, HarnessId::ClaudeCode, "send {n}");
        assert_eq!(run.request.model.as_deref(), Some("claude-haiku-5-5"));
        support::wait_for_within(
            || !rig.core.sessions.has_run(&side),
            "the side run to settle",
            Duration::from_secs(20),
        )
        .await;
    }
    assert_eq!(
        rig.nth_run(1).await.request.resume.as_deref(),
        Some(format!("cc-{side}").as_str()),
        "the second send resumes the first's session"
    );

    rig.client
        .call(
            methods::PROMOTE_SIDE_CHAT,
            serde_json::json!({ "sideChatId": side }),
        )
        .await
        .expect("PromoteSideChat");
    let row = rig.chat(&side);
    assert!(row.is_claude_native(), "{row:?}");
    let config = row.config.unwrap();
    assert_eq!(config.harness, HarnessId::ClaudeCode);
    assert_eq!(config.model.as_deref(), Some("claude-haiku-5-5"));
    rig.send(&side, "after-promote", HarnessId::Pi, HAIKU);
    let run = rig.nth_run(2).await;
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert_eq!(
        run.request.resume.as_deref(),
        Some(format!("cc-{side}").as_str())
    );
}

/// The title model set to a Claude-subscription model titles every chat
/// (a GPT one here) through the Claude runtime, as its CC id; any other
/// title model runs on Pi.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claude_title_model_runs_on_the_claude_runtime() {
    let rig = rig();
    std::fs::write(
        rig.dir.path().join("data/title-settings.json"),
        serde_json::json!({ "model": HAIKU }).to_string(),
    )
    .unwrap();
    rig.create_chat("gpt", "pi", "openai/gpt-5", None).await;
    rig.core.workspace.rename_chat("gpt", "").unwrap();
    rig.send("gpt", "gpt-m1", HarnessId::Pi, "openai/gpt-5");
    assert_eq!(rig.nth_run(0).await.harness, HarnessId::Pi);
    support::wait_for_within(
        || !rig.one_shot_runs().is_empty(),
        "the title run",
        Duration::from_secs(20),
    )
    .await;
    let (harness, prompt, model) = rig.one_shot_runs()[0].clone();
    assert!(prompt.contains("concise 3-5 word title"), "{prompt}");
    assert_eq!(harness, HarnessId::ClaudeCode);
    assert_eq!(model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(
        cypher_engine::registry::one_shot_route("openai/gpt-5-mini"),
        (HarnessId::Pi, "openai/gpt-5-mini".to_owned())
    );
}

/// A child chat stays on its runtime (§6.4), except a Claude-subscription
/// one with history on Pi (a pre-4a host's): Pi cannot run it any more, so
/// its next turn hands it off to the Claude runtime like any chat.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_child_on_a_claude_model_moves_to_the_claude_runtime() {
    let rig = rig();
    rig.create_chat("parent", "pi", "openai/gpt-5", None).await;
    let reply = rig
        .client
        .call(
            methods::START_SUBAGENT,
            serde_json::json!({
                "parentChatId": "parent",
                "runId": "run-1",
                "agent": "actor",
                "task": "child-m1",
                "mode": "async",
                "model": "openai/gpt-5",
                "systemPrompt": "You act.",
                "tools": [],
                "messageRoot": "/tmp/pi-subagents-messages/z",
                "childIndex": 0,
            }),
        )
        .await
        .expect("StartSubagent");
    let child = reply["childChatId"].as_str().unwrap().to_owned();
    let first = rig.nth_run(0).await;
    assert_eq!(
        (first.chat.as_str(), first.harness),
        (child.as_str(), HarnessId::Pi)
    );
    support::wait_for_within(
        || rig.chat(&child).harness_session_id.is_some() && !rig.core.sessions.has_run(&child),
        "the child's Pi turn to settle",
        Duration::from_secs(20),
    )
    .await;
    // As 0.4.10 left such a child: Pi, on the Claude subscription.
    let mut config = rig.chat(&child).config.unwrap();
    config.model = Some(HAIKU.into());
    rig.core.workspace.set_chat_config(&child, &config).unwrap();
    rig.send(&child, "child-m2", HarnessId::Pi, HAIKU);
    let run = rig.nth_run(1).await;
    assert_eq!(run.chat, child);
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert_eq!(run.request.model.as_deref(), Some("claude-haiku-5-5"));
    assert!(
        run.request.prompt.contains("<cypher-handoff>"),
        "{}",
        run.request.prompt
    );
    assert!(rig.chat(&child).is_claude_native());
}
