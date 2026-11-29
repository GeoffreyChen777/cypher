//! Phase 4b (docs/design/runtimes.md §15.14): every Claude-subscription chat
//! runs natively, with no switch (phase 4a's "Run Claude models natively"
//! went with Pi's bridge). A new one from its first run; a `claude-bridge/*`
//! chat that ran on Pi before the upgrade and an unmarked `claude-code` chat
//! on their next send, each with its history briefed (the phase 3 handoff,
//! §8), even on a device whose owner had switched 4a's flag off (its prefs
//! key is ignored).
//!
//! The rig is phase 3's (recording harnesses, a temp CC store).

use cypher_proto::HarnessId;

use super::claude_native_phase3::{Rig, rig};

const OPUS: &str = "claude-bridge/claude-opus-5-5";

impl Rig {
    fn data_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("data")
    }

    /// What an upgrade from a 4a desktop whose owner had switched the native
    /// runtime off leaves: a `harness-prefs.json` saying so, read at boot.
    fn upgrade_from_a_switched_off_4a(&self) {
        std::fs::create_dir_all(self.data_dir()).unwrap();
        std::fs::write(
            self.data_dir().join("harness-prefs.json"),
            r#"{ "claudeNative": false }"#,
        )
        .unwrap();
        self.core.registry.load_prefs(&self.data_dir());
    }

    fn pi_session(&self, chat: &str) -> String {
        self.dir
            .path()
            .join(format!("pi-sessions/pi-{chat}.jsonl"))
            .display()
            .to_string()
    }
}

/// A new Claude-subscription chat runs natively from its first run: the
/// host stamps the marker and the row's config (`claude-code`, the CC id)
/// when it first dispatches the chat, before any harness session exists. A
/// chat created with no config (a client whose catalog had not loaded) gets
/// the same from its first send's pick. A Pi model's chat stays on Pi.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_claude_chat_is_native_from_its_first_run() {
    let rig = rig();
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

/// The upgrade: a `claude-bridge` chat that ran on Pi before (its two turns
/// bypass routing, as 0.4.10's host ran them on Pi's bridge) and an unmarked
/// `claude-code` chat both run natively on their next send, each with a
/// fresh CC session briefed with its history and the handoff notice; later
/// sends resume that session without a brief. A Pi chat on another model is
/// not touched. The owner had switched 4a's flag off: that is ignored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_claude_chats_move_to_native_on_their_next_send_after_the_upgrade() {
    let rig = rig();
    rig.create_chat("bridge", "pi", OPUS, None).await;
    rig.pi_turn("bridge", "bridge-m1", OPUS).await;
    assert_eq!(rig.nth_run(0).await.harness, HarnessId::Pi);
    rig.settled_with_session("bridge", &rig.pi_session("bridge"))
        .await;
    rig.pi_turn("bridge", "bridge-m2", OPUS).await;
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

    rig.upgrade_from_a_switched_off_4a();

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
