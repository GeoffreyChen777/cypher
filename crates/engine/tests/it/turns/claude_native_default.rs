//! Phase 4a (docs/design/runtimes.md §13, §15.13): the native Claude runtime
//! is on by default. A device that never touched Settings → Agents → "Run
//! Claude models natively" runs Claude-subscription chats natively: a new
//! one from its first run, a `claude-bridge/*` chat that ran on Pi before
//! the upgrade and an unmarked `claude-code` chat on their next send, each
//! with its history briefed (the phase 3 handoff, §8). The switch stays as
//! the escape hatch: off, new and unmoved Claude chats run on Pi, an unmarked
//! `claude-code` chat goes to Pi's bridge, and a chat that already moved
//! stays native (§15.8, §15.11 item 9).
//!
//! The rig is phase 3's (recording harnesses, a temp CC store).

use std::time::Duration;

use cypher_proto::HarnessId;

use super::claude_native_phase3::{Rig, rig};
use crate::support;

const OPUS: &str = "claude-bridge/claude-opus-5-5";

impl Rig {
    fn data_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("data")
    }

    /// What an upgrade from a release without the flag (0.4.10) leaves: a
    /// `harness-prefs.json` with no `claudeNative` key, read at boot.
    fn upgrade_to_the_default(&self) {
        let prefs = self.data_dir().join("harness-prefs.json");
        if prefs.exists() {
            let mut file: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&prefs).unwrap()).unwrap();
            file.as_object_mut().unwrap().remove("claudeNative");
            std::fs::write(&prefs, file.to_string()).unwrap();
        }
        self.core.registry.load_prefs(&self.data_dir());
    }

    async fn setting(&self) -> serde_json::Value {
        self.client
            .call(
                cypher_rpc::methods::GET_CLAUDE_NATIVE,
                serde_json::json!({}),
            )
            .await
            .expect("GetClaudeNative")
    }

    fn pi_session(&self, chat: &str) -> String {
        self.dir
            .path()
            .join(format!("pi-sessions/pi-{chat}.jsonl"))
            .display()
            .to_string()
    }
}

/// A device that never touched the switch reports it on, and a new
/// Claude-subscription chat runs natively from its first run: the host
/// stamps the marker and the row's config (`claude-code`, the CC id) when it
/// first dispatches the chat, before any harness session exists. A chat
/// created with no config (a client whose catalog had not loaded) gets the
/// same from its first send's pick. A Pi model's chat stays on Pi.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_claude_chat_is_native_by_default() {
    let rig = rig();
    let setting = rig.setting().await;
    assert_eq!(setting["overridden"], false, "no CYPHER_CLAUDE_NATIVE here");
    assert_eq!(setting["enabled"], true, "never touched = on");
    assert_eq!(setting["effective"], true);
    assert_eq!(setting["available"], true);
    assert!(
        !rig.data_dir().join("harness-prefs.json").exists(),
        "the default is not written"
    );

    rig.create_chat("new", "pi", OPUS, Some("high")).await;
    let row = rig.chat("new");
    assert_eq!(row.runtime, None, "a client writes no marker");
    rig.send("new", "new-m1", HarnessId::Pi, OPUS);
    let run = rig.nth_run(0).await;
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert_eq!(run.request.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(run.request.resume, None);
    assert_eq!(run.request.prompt, "new-m1", "nothing to brief");
    let row = rig.chat("new");
    assert!(row.is_claude_native());
    let config = row.config.unwrap();
    assert_eq!(config.harness, HarnessId::ClaudeCode);
    assert_eq!(config.model.as_deref(), Some("claude-opus-5-5"));
    rig.settled_with_session("new", "cc-new").await;
    assert_eq!(rig.notice("new"), None, "a new chat hands nothing off");

    // No config on the row: the first send's pick decides, natively.
    rig.client
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({ "op": "createChat", "chatId": "bare", "deviceId": rig.core.device_id }),
        )
        .await
        .expect("createChat");
    rig.core.workspace.rename_chat("bare", "Titled").unwrap();
    rig.send("bare", "bare-m1", HarnessId::Pi, OPUS);
    let run = rig.nth_run(1).await;
    assert_eq!(run.chat, "bare");
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    let row = rig.chat("bare");
    assert!(row.is_claude_native());
    assert_eq!(row.config.unwrap().harness, HarnessId::ClaudeCode);

    rig.create_chat("plain", "pi", "openai/gpt-5", None).await;
    rig.send("plain", "plain-m1", HarnessId::Pi, "openai/gpt-5");
    let run = rig.nth_run(2).await;
    assert_eq!(run.harness, HarnessId::Pi);
    assert_eq!(rig.chat("plain").runtime, None);
}

/// The upgrade: a `claude-bridge` chat that ran on Pi before (0.4.10 had no
/// flag, i.e. off) and an unmarked `claude-code` chat both run natively on
/// their next send once the engine reads the default, each with a fresh CC
/// session briefed with its history and the handoff notice; later sends
/// resume that session without a brief. A Pi chat on another model is not
/// touched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_claude_chats_move_to_native_on_their_next_send_after_the_upgrade() {
    let rig = rig();
    rig.set_flag(false).await; // what 0.4.10 does
    rig.create_chat("bridge", "pi", OPUS, None).await;
    rig.send("bridge", "bridge-m1", HarnessId::Pi, OPUS);
    assert_eq!(rig.nth_run(0).await.harness, HarnessId::Pi);
    rig.settled_with_session("bridge", &rig.pi_session("bridge"))
        .await;
    rig.send("bridge", "bridge-m2", HarnessId::Pi, OPUS);
    assert_eq!(rig.nth_run(1).await.harness, HarnessId::Pi);
    rig.settled_with_session("bridge", &rig.pi_session("bridge"))
        .await;
    rig.create_chat("gpt", "pi", "openai/gpt-5", None).await;
    rig.send("gpt", "gpt-m1", HarnessId::Pi, "openai/gpt-5");
    assert_eq!(rig.nth_run(2).await.harness, HarnessId::Pi);
    rig.settled_with_session("gpt", &rig.pi_session("gpt"))
        .await;
    // A chat of the retired Claude Code CLI harness: its doc, an old CLI
    // session id neither runtime resumes, no marker.
    rig.create_chat("legacy", "claude-code", "claude-opus-4-6", None)
        .await;
    rig.core
        .doc_host
        .open("legacy")
        .unwrap()
        .write_user_prompt("legacy-m0", "what the old CLI chat said", &[], 1)
        .unwrap();
    rig.core
        .sessions
        .rebind_harness_session("legacy", Some("cli-session-1"), "/tmp");

    rig.upgrade_to_the_default();
    assert_eq!(rig.setting().await["enabled"], true);

    rig.send("bridge", "bridge-m3", HarnessId::Pi, OPUS);
    let run = rig.nth_run(3).await;
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert_eq!(run.request.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(run.request.resume, None, "a fresh CC session");
    let prompt = &run.request.prompt;
    assert!(prompt.starts_with("<cypher-handoff>\n"), "{prompt}");
    assert!(
        prompt.contains("User:\nbridge-m1")
            && prompt.contains("User:\nbridge-m2")
            && prompt.contains("Assistant:\nok"),
        "both Pi turns, verbatim: {prompt}"
    );
    assert!(
        prompt.ends_with("</cypher-handoff>\n\nbridge-m3"),
        "{prompt}"
    );
    assert!(rig.chat("bridge").is_claude_native());
    assert_eq!(
        rig.notice("bridge").as_deref(),
        Some("Continued on Claude Code from the earlier conversation")
    );
    rig.settled_with_session("bridge", "cc-bridge").await;
    // The client still sends the old pick: the chat stays native, no brief.
    rig.send("bridge", "bridge-m4", HarnessId::Pi, OPUS);
    let run = rig.nth_run(4).await;
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert_eq!(run.request.resume.as_deref(), Some("cc-bridge"));
    assert_eq!(run.request.prompt, "bridge-m4");
    rig.settled_with_session("bridge", "cc-bridge").await;

    rig.send(
        "legacy",
        "legacy-m1",
        HarnessId::ClaudeCode,
        "claude-opus-4-6",
    );
    let run = rig.nth_run(5).await;
    assert_eq!(run.chat, "legacy");
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert_eq!(run.request.resume, None, "the CLI's session is not resumed");
    assert!(
        run.request
            .prompt
            .contains("User:\nwhat the old CLI chat said"),
        "{}",
        run.request.prompt
    );
    assert!(run.request.prompt.ends_with("legacy-m1"));
    assert!(rig.chat("legacy").is_claude_native());

    rig.send("gpt", "gpt-m2", HarnessId::Pi, "openai/gpt-5");
    let run = rig.nth_run(6).await;
    assert_eq!(run.chat, "gpt");
    assert_eq!(run.harness, HarnessId::Pi);
    assert_eq!(run.request.prompt, "gpt-m2");
    assert_eq!(rig.chat("gpt").runtime, None);
}

/// The escape hatch: with the switch off, a new Claude chat and a bridge
/// chat that has not moved run on Pi (no handoff), an unmarked `claude-code`
/// chat goes to Pi's bridge with its history, and a chat that already moved
/// stays native. Switched on again, the unmoved bridge chat moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switched_off_claude_chats_stay_on_or_return_to_pi() {
    let rig = rig();
    // Moved while the default was on.
    rig.create_chat("moved", "pi", OPUS, None).await;
    rig.send("moved", "moved-m1", HarnessId::Pi, OPUS);
    assert_eq!(rig.nth_run(0).await.harness, HarnessId::ClaudeCode);
    rig.settled_with_session("moved", "cc-moved").await;

    let setting = rig
        .client
        .call(
            cypher_rpc::methods::SET_CLAUDE_NATIVE,
            serde_json::json!({ "enabled": false }),
        )
        .await
        .unwrap();
    assert_eq!(setting["enabled"], false);
    assert_eq!(setting["effective"], false);
    let prefs = std::fs::read_to_string(rig.data_dir().join("harness-prefs.json")).unwrap();
    assert!(prefs.contains("\"claudeNative\": false"), "{prefs}");

    rig.create_chat("new", "pi", OPUS, None).await;
    rig.send("new", "new-m1", HarnessId::Pi, OPUS);
    let run = rig.nth_run(1).await;
    assert_eq!(run.harness, HarnessId::Pi);
    assert_eq!(run.request.model.as_deref(), Some(OPUS));
    assert_eq!(rig.chat("new").runtime, None);
    rig.settled_with_session("new", &rig.pi_session("new"))
        .await;
    rig.send("new", "new-m2", HarnessId::Pi, OPUS);
    let run = rig.nth_run(2).await;
    assert_eq!(run.harness, HarnessId::Pi, "it stays on Pi");
    assert_eq!(run.request.prompt, "new-m2", "no handoff");
    rig.settled_with_session("new", &rig.pi_session("new"))
        .await;

    rig.create_chat("legacy", "claude-code", "claude-opus-4-6", None)
        .await;
    rig.core
        .doc_host
        .open("legacy")
        .unwrap()
        .write_user_prompt("legacy-m0", "what the old CLI chat said", &[], 1)
        .unwrap();
    rig.send(
        "legacy",
        "legacy-m1",
        HarnessId::ClaudeCode,
        "claude-opus-4-6",
    );
    let run = rig.nth_run(3).await;
    assert_eq!(run.harness, HarnessId::Pi, "returns to Pi");
    assert_eq!(
        run.request.model.as_deref(),
        Some("claude-bridge/claude-opus-4-6")
    );
    assert!(
        run.request
            .prompt
            .contains("User:\nwhat the old CLI chat said")
    );
    let row = rig.chat("legacy");
    assert!(!row.is_claude_native());
    assert_eq!(row.config.unwrap().harness, HarnessId::Pi);

    rig.send("moved", "moved-m2", HarnessId::Pi, OPUS);
    let run = rig.nth_run(4).await;
    assert_eq!(run.chat, "moved");
    assert_eq!(run.harness, HarnessId::ClaudeCode, "a moved chat stays");
    assert_eq!(run.request.resume.as_deref(), Some("cc-moved"));
    rig.settled_with_session("moved", "cc-moved").await;

    // On again: the bridge chat that stayed on Pi moves on its next send.
    rig.set_flag(true).await;
    rig.send("new", "new-m3", HarnessId::Pi, OPUS);
    let run = rig.nth_run(5).await;
    assert_eq!(run.chat, "new");
    assert_eq!(run.harness, HarnessId::ClaudeCode);
    assert!(run.request.prompt.contains("User:\nnew-m2"));
    assert!(rig.chat("new").is_claude_native());
    support::wait_for_within(
        || !rig.core.sessions.has_run("new"),
        "the run to settle",
        Duration::from_secs(20),
    )
    .await;
}
