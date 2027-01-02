//! AgyHarness against the scripted driver in
//! `tests/fixtures/fake-agy-driver.sh` (no Node, no agy): every driver line
//! of protocol/vectors/agy-acp-v1.json replayed through a run, the start
//! config's agy keys, the sign-in and plugin refusals, the probe driver
//! (`listModels`, `signIn`, `signOut`), and the entitlement guard (§Q8).

use crate::common;

use std::path::PathBuf;
use std::time::Duration;

use futures::StreamExt;
use serde_json::Value;

use common::{controls_answering, dones, request};
use cypher_harness::agy::probe::ProbeReply;
use cypher_harness::agy::{self, AgyHarness};
use cypher_harness::{BotRunEnv, Harness, HarnessError, RunHostContext, RunProfile};
use cypher_proto::{
    AgentEvent, BotOrigin, DoneStatus, HarnessId, NoticeLevel, ReasoningLevel, SandboxLevel,
};

struct Rig {
    dir: tempfile::TempDir,
    harness: AgyHarness,
}

fn vectors(name: &str) -> Value {
    let path = format!(
        "{}/../../protocol/vectors/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

/// The permission kinds the vector's `requests` rows use that
/// `cypher_proto::PermissionPromptKind` (`escalate|access|network|tool`) and
/// every shipped client reject: a file ask is `access`. Recorded in
/// docs/design/antigravity.md §7 for the driver; the replay maps them.
/// Every driver line of the vector's `requests` decodes, permission asks
/// included: their kinds are proto kinds (agy's file asks are `access`, as
/// the driver sends them). The same ask with a kind outside the proto's is a
/// protocol error, so wrong vector data can't pass unnoticed.
#[test]
fn every_vector_request_decodes_and_a_foreign_kind_is_refused() {
    let root = vectors("agy-acp-v1.json");
    let mut asks = 0;
    for case in root["requests"].as_array().unwrap() {
        for line in case["lines"].as_array().unwrap() {
            assert!(
                cypher_harness::claude::wire::decode_frame(line.clone()).is_ok(),
                "{line}"
            );
            if line.pointer("/questions/0/permission/kind").is_some() {
                asks += 1;
                for bad in ["write", "read", "edit"] {
                    let mut wrong = line.clone();
                    *wrong.pointer_mut("/questions/0/permission/kind").unwrap() =
                        Value::String(bad.into());
                    assert!(
                        cypher_harness::claude::wire::decode_frame(wrong).is_err(),
                        "{bad}"
                    );
                }
            }
        }
    }
    assert!(asks >= 2, "{asks}");
}

/// The driver lines one replayed turn prints, in the vector file's order:
/// the session start, every update and request case, then the plain
/// `end_turn` turn (its Done ends the turn).
fn replay_lines() -> Vec<Value> {
    let root = vectors("agy-acp-v1.json");
    let mut lines = Vec::new();
    for section in ["handshake", "updates", "requests"] {
        for case in root[section].as_array().unwrap() {
            lines.extend(case["lines"].as_array().unwrap().iter().cloned());
        }
    }
    lines.extend(
        root["turns"][0]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .cloned(),
    );
    lines
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("driver.log");
        let lines = dir.path().join("lines.jsonl");
        let text: String = replay_lines()
            .iter()
            .map(|line| format!("{line}\n"))
            .collect();
        std::fs::write(&lines, text).unwrap();
        // A stand-in agy binary (never run by the fake driver).
        let agy_bin = dir.path().join("agy");
        std::fs::write(&agy_bin, "#!/bin/sh\necho 1.5.25\n").unwrap();
        let harness = AgyHarness::new(dir.path().join("state"))
            .with_command(
                common::fixture("fake-agy-driver.sh"),
                vec![log.display().to_string(), lines.display().to_string()],
            )
            .with_agent_dir(dir.path().join("agent"))
            .with_agy(Some(agy_bin))
            .with_graces(
                Duration::from_millis(300),
                Duration::from_millis(300),
                Duration::from_millis(500),
            );
        Self { dir, harness }
    }

    fn frames_of(&self, kind: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("driver.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|frame| frame["type"] == kind)
            .collect()
    }
}

fn host(chat: &str) -> RunHostContext {
    RunHostContext {
        chat_id: Some(chat.into()),
        task_id: Some(format!("chat:{chat}")),
        ..Default::default()
    }
}

async fn collect(harness: &AgyHarness, prompt: &str, chat: &str) -> Vec<AgentEvent> {
    let (mut controls, steer, _token) = controls_answering("Allow once");
    controls.host = host(chat);
    drop(steer);
    let mut req = request(prompt, Some("antigravity/gemini-4-hydrogen"));
    req.reasoning = Some(ReasoningLevel::Minimal);
    let stream = harness.run(req, controls).await.expect("run starts");
    tokio::time::timeout(
        Duration::from_secs(15),
        stream.map(|r| r.expect("stream event")).collect::<Vec<_>>(),
    )
    .await
    .expect("run finished in time")
}

#[tokio::test]
async fn every_vector_line_replays_through_a_run() {
    let rig = Rig::new();
    let (mut controls, steer, _token) = controls_answering("Allow once");
    controls.host = host("chat-agy");
    let stream = rig
        .harness
        .run(request("scenario:replay", None), controls)
        .await
        .expect("run starts");
    let mut stream = Box::pin(stream);
    let mut events = Vec::new();
    while let Some(event) = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("an event in time")
    {
        let event = event.expect("stream event");
        let done = matches!(event, AgentEvent::Done { .. });
        events.push(event);
        if done {
            break;
        }
    }
    let expected: Vec<AgentEvent> = replay_lines()
        .iter()
        .filter(|line| line["type"] == "event")
        .map(|line| serde_json::from_value(line["event"].clone()).unwrap())
        .collect();
    assert!(expected.len() >= 15, "{}", expected.len());
    assert_eq!(events, expected);
    assert!(matches!(
        events.first(),
        Some(AgentEvent::SessionStarted {
            harness: HarnessId::Antigravity,
            ..
        })
    ));
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
    // Each owner dialog (`policyAsk`) is answered by its request id while
    // the driver stays parked.
    let mut answered: Vec<String> = Vec::new();
    for _ in 0..100 {
        answered = rig
            .frames_of("answer")
            .iter()
            .map(|frame| frame["requestId"].as_str().unwrap().to_owned())
            .collect();
        if answered.len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    answered.sort();
    assert_eq!(answered, vec!["ask-1", "ask-2", "ask-3"]);
    drop(steer);
    while stream.next().await.is_some() {}
    assert_eq!(rig.frames_of("close").len(), 1);
}

#[tokio::test]
async fn the_start_frame_carries_the_agy_keys() {
    let rig = Rig::new();
    let events = collect(&rig.harness, "scenario:none", "chat-start").await;
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
    let start = rig.frames_of("start").remove(0);
    let config = &start["config"];
    assert_eq!(config["model"], "gemini-4-hydrogen");
    // Cypher's Minimal forwards `"minimal"` (mapped by the 1.6.7+ driver to
    // `"none"` when offered, else `"low"`, and `"low"` on older drivers).
    assert_eq!(config["reasoning"], "minimal");
    assert_eq!(config["sandbox"], "workspace-write");
    assert_eq!(config["peerRun"], false);
    assert_eq!(config["forkFrom"], Value::Null);
    assert_eq!(
        config["nativeCommands"],
        serde_json::json!(["compact", "usage"])
    );
    assert!(config["agyPath"].as_str().unwrap().ends_with("/agy"));
    // Claude-only keys are not sent.
    for key in [
        "fastMode",
        "configDir",
        "resumeSessionAt",
        "forkSession",
        "forkAt",
    ] {
        assert!(config.get(key).is_none(), "{key}");
    }
    let send = rig.frames_of("send").remove(0);
    assert_eq!(send["text"], "scenario:none");
}

#[test]
fn a_fork_sends_fork_from_instead_of_resume() {
    let rig = Rig::new();
    let mut req = request("hi", None);
    req.resume = Some("parent-session".into());
    let fork = RunHostContext {
        native_fork: Some(cypher_harness::NativeFork::default()),
        ..host("chat-fork")
    };
    let frame = rig.harness.start_frame(&req, &fork).unwrap();
    assert_eq!(frame["config"]["forkFrom"], "parent-session");
    assert_eq!(frame["config"]["resume"], Value::Null);
    assert!(frame["config"].get("forkAt").is_none());

    // Per-turn fork (agy 1.5.28+): forwards `resume_session_at` as `forkAt`.
    let cut_fork = RunHostContext {
        native_fork: Some(cypher_harness::NativeFork {
            resume_session_at: Some("step-5".into()),
        }),
        ..host("chat-fork-cut")
    };
    let cut_frame = rig.harness.start_frame(&req, &cut_fork).unwrap();
    assert_eq!(cut_frame["config"]["forkFrom"], "parent-session");
    assert_eq!(cut_frame["config"]["forkAt"], "step-5");
    assert_eq!(cut_frame["config"]["resume"], Value::Null);

    let frame = rig.harness.start_frame(&req, &host("chat-resume")).unwrap();
    assert_eq!(frame["config"]["resume"], "parent-session");
    assert_eq!(frame["config"]["forkFrom"], Value::Null);
    assert!(frame["config"].get("forkAt").is_none());
}

#[test]
fn effort_maps_onto_agys_thought_levels() {
    use ReasoningLevel::*;
    let cases = [
        (Minimal, "minimal"),
        (Low, "low"),
        (Medium, "medium"),
        (High, "high"),
        (XHigh, "xhigh"),
        (Max, "max"),
        (Ultra, "max"),
        (Ultracode, "max"),
        (Ultrathink, "max"),
    ];
    for (level, want) in cases {
        assert_eq!(agy::agy_level(level), want, "{level:?}");
    }
    assert_eq!(agy::wire::cypher_level("none"), Some(Minimal));
    assert_eq!(agy::wire::cypher_level("minimal"), Some(Minimal));
    assert_eq!(agy::wire::cypher_level("low"), Some(Low));
    assert_eq!(agy::wire::cypher_level("medium"), Some(Medium));
    assert_eq!(agy::wire::cypher_level("high"), Some(High));
    assert_eq!(agy::wire::cypher_level("xhigh"), Some(XHigh));
    assert_eq!(agy::wire::cypher_level("max"), Some(Max));
    assert_eq!(agy::wire::cypher_level("unknown"), None);
    let models = agy::models_from_frame(&serde_json::json!({
        "models": [{
            "id": "gemini-4-neon",
            "name": "Gemini 4 Neon",
            "levels": ["none", "low", "medium", "high", "xhigh", "max"]
        }]
    }));
    assert_eq!(
        models[0].reasoning_levels,
        vec![Minimal, Low, Medium, High, XHigh, Max]
    );
    assert_eq!(agy::agy_model(Some("antigravity/x")).as_deref(), Some("x"));
    assert_eq!(agy::agy_model(Some("x")).as_deref(), Some("x"));
    assert_eq!(agy::agy_model(Some("  ")), None);
}

#[test]
fn fork_fallback_frame_decodes_cleanly() {
    let frame = cypher_harness::claude::wire::decode_line(
        r#"{"type":"forkFallback","reason":"unknown messageId step-99"}"#,
    )
    .unwrap();
    assert!(matches!(
        frame,
        cypher_harness::claude::wire::DriverFrame::ForkFallback { reason }
            if reason == "unknown messageId step-99"
    ));
}

#[tokio::test]
async fn signed_out_and_a_stale_plugin_end_the_turn_with_fixed_texts() {
    let rig = Rig::new();
    for (scenario, text) in [
        ("scenario:signedout", agy::AGY_NEEDS_SIGN_IN),
        ("scenario:plugin", agy::AGY_RECONNECT),
    ] {
        let events = collect(&rig.harness, scenario, "chat-refused").await;
        assert_eq!(
            events,
            vec![
                AgentEvent::Notice {
                    level: NoticeLevel::Warning,
                    text: text.to_owned()
                },
                AgentEvent::Done {
                    status: DoneStatus::Errored,
                    result: None,
                    error: Some(text.to_owned()),
                    session_id: None,
                }
            ],
            "{scenario}"
        );
    }
}

#[tokio::test]
async fn a_crash_mid_turn_is_an_error_with_the_stderr_tail() {
    let rig = Rig::new();
    let events = collect(&rig.harness, "scenario:crash", "chat-crash").await;
    let done = dones(&events);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].0, DoneStatus::Errored);
    assert!(
        done[0].1.as_deref().unwrap().contains("agy exited: boom"),
        "{done:?}"
    );
}

#[tokio::test]
async fn the_probe_driver_lists_models_and_signs_in_and_out() {
    let rig = Rig::new();
    let models = rig.harness.models().await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "gemini-4-hydrogen");
    assert_eq!(models[0].label, "Gemini 4 Hydrogen");
    assert_eq!(
        models[0].reasoning_levels,
        vec![
            ReasoningLevel::Low,
            ReasoningLevel::Medium,
            ReasoningLevel::High,
            ReasoningLevel::XHigh
        ]
    );
    // The fake agy sends a bare tier id: no name, so no tier in the group
    // header, and never one on the row (A16c, round 7).
    assert_eq!(models[0].description, None);
    assert_eq!(models[0].group_detail, None);
    let probe = rig.frames_of("listModels").remove(0);
    assert!(probe["agyPath"].as_str().unwrap().ends_with("/agy"));
    // Cached: no second probe.
    rig.harness.models().await.unwrap();
    assert_eq!(rig.frames_of("listModels").len(), 1);

    let reply = rig.harness.sign_in("oauth-personal").await.unwrap();
    assert_eq!(reply.signed_in(), Some(true));
    assert_eq!(rig.frames_of("signIn")[0]["method"], "oauth-personal");
    let reply = rig.harness.sign_out().await.unwrap();
    assert!(matches!(
        reply,
        ProbeReply::Auth {
            signed_in: false,
            ..
        }
    ));
    // Signing in or out drops the cached list.
    rig.harness.models().await.unwrap();
    assert_eq!(rig.frames_of("listModels").len(), 2);
}

#[tokio::test]
async fn a_signed_out_agy_lists_no_models_and_says_so() {
    let rig = Rig::new();
    // The fake driver answers a probe from a `signed-out` cwd as agy does
    // when no one is signed in.
    let reply = rig.harness.list_models("/tmp/signed-out").await.unwrap();
    assert_eq!(
        reply,
        ProbeReply::Auth {
            signed_in: false,
            methods: vec![
                "oauth-personal".into(),
                "oauth-business".into(),
                "gemini-api-key".into(),
                "agent-platform".into()
            ]
        }
    );
}

#[tokio::test]
async fn a_peer_question_never_reaches_agy() {
    let rig = Rig::new();
    let (mut controls, _steer, _token) = controls_answering("x");
    controls.host = RunHostContext {
        profile: RunProfile::Bot(BotRunEnv {
            bot_id: "bot-1".into(),
            bot_name: Some("cypher".into()),
            origin: BotOrigin::Peer,
            tools: vec!["read".into()],
            system_prompt: "answer".into(),
            workspace_roots: Vec::new(),
        }),
        ..host("chat-peer")
    };
    let Err(err) = rig.harness.run(request("hi", None), controls).await else {
        panic!("a peer run started");
    };
    assert!(matches!(err, HarnessError::Unsupported(ref text) if text == agy::PEER_REFUSED));
    // Nothing was spawned.
    assert!(rig.frames_of("start").is_empty());
    // The owner's own bot thread is the owner's entitlement.
    let owner = RunHostContext {
        profile: RunProfile::Bot(BotRunEnv {
            bot_id: "bot-1".into(),
            bot_name: Some("cypher".into()),
            origin: BotOrigin::Owner,
            tools: vec!["read".into()],
            system_prompt: "work".into(),
            workspace_roots: Vec::new(),
        }),
        ..host("chat-owner")
    };
    assert!(!agy::is_peer_run(&owner));
    let frame = rig
        .harness
        .start_frame(&request("hi", None), &owner)
        .unwrap();
    assert_eq!(frame["config"]["peerRun"], false);
    let env_of = |cmd: &tokio::process::Command, key: &str| {
        cmd.as_std()
            .get_envs()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    };
    let bot_cmd = rig
        .harness
        .spawn_command("", cypher_proto::SandboxLevel::WorkspaceWrite, Some(&owner))
        .unwrap();
    assert_eq!(
        env_of(&bot_cmd, "CYPHER_BOT_ID"),
        Some(Some("bot-1".into()))
    );
    assert_eq!(
        env_of(&bot_cmd, "CYPHER_BOT_NAME"),
        Some(Some("cypher".into()))
    );
    let plain_cmd = rig
        .harness
        .spawn_command(
            "",
            cypher_proto::SandboxLevel::WorkspaceWrite,
            Some(&host("chat-plain")),
        )
        .unwrap();
    assert_eq!(env_of(&plain_cmd, "CYPHER_BOT_ID"), Some(None));
    assert_eq!(env_of(&plain_cmd, "CYPHER_BOT_NAME"), Some(None));
    let probe_cmd = rig
        .harness
        .spawn_command("", cypher_proto::SandboxLevel::ReadOnly, None)
        .unwrap();
    assert_eq!(env_of(&probe_cmd, "CYPHER_BOT_ID"), Some(None));
    assert_eq!(env_of(&probe_cmd, "CYPHER_BOT_NAME"), Some(None));
}

#[test]
fn the_harness_names_itself_and_its_commands() {
    let rig = Rig::new();
    assert_eq!(rig.harness.id(), HarnessId::Antigravity);
    assert_eq!(rig.harness.display_name(), "Antigravity");
    assert!(rig.harness.installed());
    assert_eq!(rig.harness.reasoning_levels(), &agy::AGY_LEVELS);
    let commands = futures::executor::block_on(rig.harness.commands()).unwrap();
    assert_eq!(
        commands.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        vec![
            "compact",
            "usage",
            "explain",
            "scripts",
            "orchestrate",
            "subagents",
            "subagent-retry",
            "subagent-status",
        ]
    );
    // Without a driver in the Runtime the harness is not installed.
    let bare = AgyHarness::new(PathBuf::from("/nonexistent")).with_runtime(
        PathBuf::from("/nonexistent/rt"),
        PathBuf::from("/nonexistent/a"),
    );
    assert!(!bare.installed());
    assert!(bare.plugin_bundle().unwrap().ends_with("rt/agy-plugin"));
    let _ = SandboxLevel::ReadOnly;
}

/// A fork's first run (the engine's `native_fork`): the live start frame
/// asks the driver to `session/fork` the parent instead of resuming it.
#[tokio::test]
async fn a_fork_run_starts_the_driver_with_fork_from() {
    let rig = Rig::new();
    let (mut controls, steer, _token) = controls_answering("x");
    controls.host = RunHostContext {
        native_fork: Some(cypher_harness::NativeFork::default()),
        ..host("chat-forked")
    };
    drop(steer);
    let mut req = request("scenario:none", None);
    req.resume = Some("a9e1c2d3-0001-4000-8000-000000000001".into());
    let stream = rig.harness.run(req, controls).await.expect("run starts");
    let events = tokio::time::timeout(
        Duration::from_secs(15),
        stream.map(|r| r.expect("stream event")).collect::<Vec<_>>(),
    )
    .await
    .expect("run finished in time");
    assert_eq!(dones(&events), vec![(DoneStatus::Completed, None)]);
    let config = rig.frames_of("start").remove(0)["config"].clone();
    assert_eq!(config["forkFrom"], "a9e1c2d3-0001-4000-8000-000000000001");
    assert_eq!(config["resume"], Value::Null);
}

/// Checklist 15: agy gone (uninstalled after Settings found it) is a clear
/// "not installed" error before any driver starts, never a spawn failure.
#[tokio::test]
async fn a_vanished_agy_is_not_installed_before_any_driver_starts() {
    let rig = Rig::new();
    let gone = rig.dir.path().join("uninstalled/agy");
    let harness = AgyHarness::new(rig.dir.path().join("state2"))
        .with_command(
            common::fixture("fake-agy-driver.sh"),
            vec![rig.dir.path().join("driver2.log").display().to_string()],
        )
        .with_agy(Some(gone));
    assert_eq!(harness.agy_path(), None);
    let (mut controls, steer, _token) = controls_answering("Allow once");
    controls.host = host("chat-gone");
    drop(steer);
    let Err(err) = harness
        .run(request("hi", Some("gemini-4-hydrogen")), controls)
        .await
    else {
        panic!("a run started without agy");
    };
    assert!(err.to_string().contains(agy::AGY_NOT_INSTALLED), "{err}");
    assert!(!rig.dir.path().join("driver2.log").exists());
}

/// agy's account tier, as agy really sends it: `session/new`'s
/// `_meta.antigravity.tier` is an object (`{name, id, upgradeUri}`), which
/// the driver forwards as the `agyModels` frame's `tier`. The vector's
/// `agyModels` row carries exactly that object, and the model rows name the
/// tier's id (a plain string from an older driver reads the same).
#[test]
fn the_tier_agy_sends_reaches_the_model_rows() {
    let root = vectors("agy-acp-v1.json");
    let recorded = root["handshake"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"].as_str().unwrap().starts_with("session/new"))
        .unwrap()["acp"][1]["result"]["_meta"]["antigravity"]["tier"]
        .clone();
    assert_eq!(recorded["id"], "free-tier", "{recorded}");
    let row = root["wireAdditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["line"]["type"] == "agyModels")
        .unwrap()["line"]
        .clone();
    assert_eq!(
        row["tier"], recorded,
        "the vector shows what the driver forwards"
    );
    let models = cypher_harness::agy::models_from_frame(&row);
    assert!(!models.is_empty());
    for model in &models {
        // agy's own name for the tier, never its id, said once in the
        // group header and not on the rows (audit A16c, round 7).
        assert_eq!(model.description, None);
        assert_eq!(
            model.group_detail.as_deref(),
            Some("Antigravity Starter Quota")
        );
    }
    // The wire field the clients read for the header.
    let wire = serde_json::to_value(&models[0]).unwrap();
    assert_eq!(wire["groupDetail"], "Antigravity Starter Quota");
    let tier = cypher_harness::agy::agy_tier(&row).unwrap();
    assert_eq!(tier.id, "free-tier");
    assert_eq!(tier.name.as_deref(), Some("Antigravity Starter Quota"));
    // An older driver's (or a fake agy's) plain string.
    let plain = serde_json::json!({ "models": row["models"].clone(), "tier": "free-tier" });
    assert_eq!(
        cypher_harness::agy::agy_tier(&plain).unwrap().id,
        "free-tier"
    );
    assert!(cypher_harness::agy::agy_tier(&serde_json::json!({ "tier": null })).is_none());
}

/// agy-fixes-3: a child run's start frame carries its profile's tool list
/// in Pi's names, as Pi's `--tools` and the Claude driver's `tools` get it
/// (`crate::pi::child_tools`): the messaging tools, `request_permission`
/// beside file tools. The agy driver holds agy to it. A run with no list
/// (an ordinary chat) sends none.
#[test]
fn a_childs_start_frame_carries_its_profile_tools() {
    let rig = Rig::new();
    let planner = RunHostContext {
        profile: RunProfile::Child(cypher_harness::ChildRunEnv {
            read_only: true,
            system_prompt: "You plan.".into(),
            tools: vec!["read".into(), "bash".into(), "grep".into()],
            model: None,
            thinking: Some("xhigh".into()),
            channel_root: None,
            run_id: "run-1".into(),
            agent: "planner".into(),
            child_index: 0,
        }),
        ..host("chat-child")
    };
    let mut req = request("hi", None);
    req.reasoning = Some(ReasoningLevel::Max);
    let frame = rig.harness.start_frame(&req, &planner).unwrap();
    assert_eq!(
        frame["config"]["tools"],
        serde_json::json!([
            "read",
            "bash",
            "grep",
            "send_message",
            "read_inbox",
            "reply_message",
            "request_permission"
        ])
    );
    // The actor profile's `max` forwards `"max"` (agy 1.6.7+ driver maps to
    // `"max"` when offered, else `"xhigh"`; older drivers map `"max"` to `"xhigh"`).
    assert_eq!(frame["config"]["reasoning"], "max");
    // A read-only profile: the driver's policy holds bash to a read-only sandbox.
    let cmd = rig
        .harness
        .spawn_command("", SandboxLevel::DangerFullAccess, Some(&planner))
        .unwrap();
    let access = cmd
        .as_std()
        .get_envs()
        .find(|(key, _)| *key == "CYPHER_SUBAGENT_ACCESS")
        .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()));
    assert_eq!(access.as_deref(), Some("read-only"));
    let frame = rig
        .harness
        .start_frame(&request("hi", None), &host("chat-plain"))
        .unwrap();
    assert_eq!(frame["config"]["tools"], Value::Null);
}

/// Agy round 8: a helper's one-shot run on agy (a title or a progress
/// reading on Gemini 4 Hydrogen) is text only: held to no tools, so the
/// driver's hook denies every call, with no MCP servers, and nothing kept.
#[test]
fn a_one_shot_helper_run_is_held_to_no_tools() {
    let rig = Rig::new();
    let helper = RunHostContext {
        one_shot: true,
        ..Default::default()
    };
    let frame = rig
        .harness
        .start_frame(&request("title this", Some("gemini-4-hydrogen")), &helper)
        .unwrap();
    assert_eq!(frame["config"]["tools"], serde_json::json!([]));
    assert_eq!(frame["config"]["mcpServers"], serde_json::json!({}));
    assert_eq!(frame["config"]["persistSession"], false);
    assert_eq!(frame["config"]["model"], "gemini-4-hydrogen");
}

/// Round 7 (owner decision A16b): a new agy chat starts on the free quota's
/// model on a free tier and on the flagship on a paid one. Every client
/// takes the catalogue's first row as the default, so that row leads; a
/// tier whose pick agy doesn't list keeps agy's order, and so does no tier.
#[test]
fn the_tiers_default_model_leads_the_catalogue() {
    use cypher_harness::agy::{AGY_DEFAULT_MODELS, AgyTierClass, models_from_frame};
    let rows = serde_json::json!([
        {"id": "gemini-4-neon", "name": "Gemini 4 Neon", "levels": ["high"]},
        {"id": "gemini-4-hydrogen", "name": "Gemini 4 Hydrogen", "levels": ["low"]},
        {"id": "claude-opus-5-5", "name": "Claude Opus 5.5", "levels": []},
    ]);
    let first = |tier: serde_json::Value| {
        let frame = serde_json::json!({"models": rows.clone(), "tier": tier});
        let models = models_from_frame(&frame);
        assert_eq!(models.len(), 3, "no row is lost: {models:?}");
        models[0].id.clone()
    };
    let pick = |class| {
        AGY_DEFAULT_MODELS
            .iter()
            .find(|(c, _)| *c == class)
            .unwrap()
            .1
    };
    assert_eq!(pick(AgyTierClass::Free), "gemini-4-hydrogen");
    assert_eq!(pick(AgyTierClass::Paid), "gemini-4-neon");
    // Free quota: Hydrogen first, though agy listed Neon first.
    assert_eq!(
        first(serde_json::json!({"id": "free-tier", "name": "Antigravity Starter Quota"})),
        "gemini-4-hydrogen"
    );
    assert_eq!(first(serde_json::json!("free-tier")), "gemini-4-hydrogen");
    // The owner's account (a paid plan): Neon.
    assert_eq!(
        first(serde_json::json!({"id": "g1-ultra-tier", "name": "Google AI Ultra"})),
        "gemini-4-neon"
    );
    // No tier: agy's own order.
    assert_eq!(first(serde_json::Value::Null), "gemini-4-neon");
    // A paid tier whose flagship agy doesn't list keeps agy's order.
    let frame = serde_json::json!({
        "models": [{"id": "gemini-4-hydrogen"}, {"id": "other"}],
        "tier": {"id": "g1-ultra-tier"},
    });
    assert_eq!(models_from_frame(&frame)[0].id, "gemini-4-hydrogen");
}

#[test]
fn call_mcp_tool_drops_inner_tool_summary_label() {
    use cypher_harness::agy::agy_typed_call;
    let cypher = agy_typed_call(
        "call_mcp_tool",
        &serde_json::json!({
            "ServerName": "cypher",
            "ToolName": "list_projects",
            "Arguments": { "toolSummary": "List projects" },
            "toolSummary": "Call MCP"
        }),
        &[],
    );
    assert_eq!(
        cypher,
        cypher_proto::ToolCall::Unknown {
            name: "list_projects".into(),
            input: Some(serde_json::json!({})),
        }
    );
    let mcp = agy_typed_call(
        "call_mcp_tool",
        &serde_json::json!({
            "ServerName": "github",
            "ToolName": "create_issue",
            "Arguments": { "title": "bug", "toolSummary": "Create" }
        }),
        &["github".into()],
    );
    assert_eq!(
        mcp,
        cypher_proto::ToolCall::Mcp {
            server: "github".into(),
            tool: "create_issue".into(),
            input: Some(serde_json::json!({ "title": "bug" })),
        }
    );
    let plugin_wait = agy_typed_call(
        "mcp_cypher-antigravity_cypher_wait",
        &serde_json::json!({
            "label": "PR #186 CI",
            "command": "gh pr checks 186",
            "toolSummary": "Wait for CI"
        }),
        &[],
    );
    assert_eq!(
        plugin_wait,
        cypher_proto::ToolCall::Unknown {
            name: "wait".into(),
            input: Some(serde_json::json!({
                "label": "PR #186 CI",
                "command": "gh pr checks 186"
            })),
        }
    );
    let plugin_lazy = agy_typed_call(
        "call_mcp_tool",
        &serde_json::json!({
            "ServerName": "cypher-antigravity_cypher",
            "ToolName": "bash",
            "Arguments": { "command": "pwd", "toolSummary": "cwd" },
            "toolSummary": "Call MCP"
        }),
        &[],
    );
    assert_eq!(
        plugin_lazy,
        cypher_proto::ToolCall::Exec {
            command: "pwd".into()
        }
    );
}

#[test]
fn persistent_spawn_sets_sidecar_and_explain_module_while_one_shot_skips_sidecar() {
    let rig = Rig::new();
    let persistent = host("chat-sidecar");
    let frame = rig
        .harness
        .start_frame(&request("hi", None), &persistent)
        .unwrap();
    assert!(
        frame["config"]["explainModule"]
            .as_str()
            .is_some_and(|p| p.ends_with("cypher-explain.ts")),
        "{frame}"
    );
    let cmd = rig
        .harness
        .spawn_command("/tmp", SandboxLevel::WorkspaceWrite, Some(&persistent))
        .unwrap();
    let envs: std::collections::HashMap<_, _> = cmd
        .as_std()
        .get_envs()
        .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v?.to_str()?.to_owned())))
        .collect();
    assert_eq!(
        envs.get(agy::ENV_SIDECAR_FILE).map(PathBuf::from),
        Some(rig.harness.sidecar_file("chat-sidecar")),
    );

    // One-shot helper runs must NOT receive CYPHER_AGY_SIDECAR_FILE.
    let mut one_shot = host("chat-sidecar");
    one_shot.one_shot = true;
    let one_shot_cmd = rig
        .harness
        .spawn_command("/tmp", SandboxLevel::ReadOnly, Some(&one_shot))
        .unwrap();
    let has_sidecar = one_shot_cmd
        .as_std()
        .get_envs()
        .any(|(k, v)| k == agy::ENV_SIDECAR_FILE && v.is_some());
    assert!(!has_sidecar, "one-shot run must not receive sidecar env");
}

#[test]
fn background_activity_wire_frame_decodes_and_rejects_non_bool() {
    use cypher_harness::claude::wire::{DriverFrame, decode_frame};
    assert!(matches!(
        decode_frame(serde_json::json!({ "type": "backgroundActivity", "active": true })),
        Ok(DriverFrame::BackgroundActivity { active: true })
    ));
    assert!(matches!(
        decode_frame(serde_json::json!({ "type": "backgroundActivity", "active": false })),
        Ok(DriverFrame::BackgroundActivity { active: false })
    ));
    assert!(decode_frame(serde_json::json!({ "type": "backgroundActivity" })).is_err());
    assert!(
        decode_frame(serde_json::json!({ "type": "backgroundActivity", "active": "yes" })).is_err()
    );
}

#[tokio::test]
async fn background_activity_wire_frame_toggles_run_controls_and_clears_on_settle_and_exit() {
    use std::sync::atomic::Ordering;

    let rig = Rig::new();
    let (mut controls, steer, _token) = controls_answering("Allow once");
    let flag = controls.background_activity.clone();
    controls.host = host("chat-bg-wire");
    assert!(!flag.load(Ordering::Acquire));
    assert!(!rig.harness.has_background_activity("chat-bg-wire"));

    let mut stream = Box::pin(
        rig.harness
            .run(request("scenario:bg-outbox", None), controls)
            .await
            .expect("run starts"),
    );
    // Wait for first turn Done (session is now parked with pending background outbox).
    let mut got_done = false;
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("event in time")
    {
        if matches!(ev.expect("stream event"), AgentEvent::Done { .. }) {
            got_done = true;
            break;
        }
    }
    assert!(got_done);
    assert!(
        flag.load(Ordering::Acquire),
        "RunControls::background_activity must be true while parked with pending outbox"
    );
    assert!(
        rig.harness.has_background_activity("chat-bg-wire"),
        "AgyHarness::has_background_activity must reflect pending outbox while parked"
    );

    // Send settle turn: driver emits backgroundActivity active:false and completes.
    steer
        .send(cypher_harness::SteerMessage {
            prompt: "settle-bg".into(),
            message_id: None,
            attachments: Vec::new(),
        })
        .await
        .expect("steer sent");
    let mut got_settle_done = false;
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("settle event in time")
    {
        if matches!(ev.expect("stream event"), AgentEvent::Done { .. }) {
            got_settle_done = true;
            break;
        }
    }
    assert!(got_settle_done);
    assert!(
        !flag.load(Ordering::Acquire),
        "RunControls::background_activity must clear to false once settled"
    );
    assert!(
        !rig.harness.has_background_activity("chat-bg-wire"),
        "AgyHarness::has_background_activity must clear to false once settled"
    );

    drop(steer);
    while stream.next().await.is_some() {}

    // Crash while backgroundActivity=true must still clear the flag on session end.
    let (mut crash_controls, crash_steer, _crash_token) = controls_answering("Allow once");
    let crash_flag = crash_controls.background_activity.clone();
    crash_controls.host = host("chat-bg-crash");
    drop(crash_steer);
    let crash_stream = rig
        .harness
        .run(request("scenario:bg-crash", None), crash_controls)
        .await
        .expect("crash run starts");
    let crash_events: Vec<_> = tokio::time::timeout(
        Duration::from_secs(15),
        crash_stream
            .map(|r| r.expect("stream event"))
            .collect::<Vec<_>>(),
    )
    .await
    .expect("crash finished");
    assert_eq!(dones(&crash_events).len(), 1);
    assert_eq!(dones(&crash_events)[0].0, DoneStatus::Errored);
    assert!(
        !crash_flag.load(Ordering::Acquire),
        "RunControls::background_activity must clear on session crash/exit"
    );
    assert!(
        !rig.harness.has_background_activity("chat-bg-crash"),
        "AgyHarness::has_background_activity must clear on session crash/exit"
    );
}

/// Computer Use v1 (Milestone M2b): `AgyHarness` injects `desktopToolsModule`,
/// `CYPHER_DESKTOP_CONTROL`, and `<computer_use>` prompt guidance ONLY for normal
/// local interactive Root runs with `desktop_prompt` set.
#[test]
fn desktop_control_injection_gating_on_agy_harness() {
    use cypher_harness::{
        BotRunEnv, ChildRunEnv, DESKTOP_CONTROL_PROMPT, MemoryRunEnv, RunProfile,
    };
    use cypher_proto::BotOrigin;

    let rig = Rig::new();
    let req = request("hi", None);
    let env_of = |cmd: &tokio::process::Command, key: &str| {
        cmd.as_std()
            .get_envs()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.map(|s| s.to_string_lossy().into_owned()))
    };

    // Enabled local interactive root run.
    let enabled = RunHostContext {
        desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
        ..host("chat-local")
    };
    let frame = rig.harness.start_frame(&req, &enabled).unwrap();
    let module = frame["config"]["desktopToolsModule"]
        .as_str()
        .expect("desktopToolsModule string");
    assert!(module.ends_with("cypher-desktop-tools.ts"), "{module}");
    assert!(std::path::Path::new(module).is_file(), "{module} staged");
    assert!(
        frame["config"]["appendSystemPrompt"]
            .as_str()
            .is_some_and(|s| s.contains("<computer_use>")),
        "{frame}"
    );
    let cmd = rig
        .harness
        .spawn_command("", SandboxLevel::WorkspaceWrite, Some(&enabled))
        .unwrap();
    assert_eq!(
        env_of(&cmd, "CYPHER_DESKTOP_CONTROL"),
        Some(Some("1".into()))
    );

    // Every ineligible run keeps `desktopToolsModule: null`, omits `<computer_use>`,
    // and clears `CYPHER_DESKTOP_CONTROL`.
    let blocked: Vec<(&str, RunHostContext)> = vec![
        ("disabled", host("chat-off")),
        (
            "one_shot",
            RunHostContext {
                one_shot: true,
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                ..host("chat-oneshot")
            },
        ),
        (
            "no chat_id",
            RunHostContext {
                chat_id: None,
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                ..Default::default()
            },
        ),
        (
            "bot",
            RunHostContext {
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                profile: RunProfile::Bot(BotRunEnv {
                    bot_id: "b1".into(),
                    bot_name: None,
                    origin: BotOrigin::Routine,
                    tools: vec!["list_projects".into()],
                    system_prompt: "Routine.".into(),
                    workspace_roots: Vec::new(),
                }),
                ..host("chat-bot")
            },
        ),
        (
            "child",
            RunHostContext {
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                profile: RunProfile::Child(ChildRunEnv {
                    system_prompt: "Child.".into(),
                    tools: vec!["read".into()],
                    model: None,
                    thinking: None,
                    channel_root: None,
                    run_id: "r1".into(),
                    agent: "reviewer".into(),
                    child_index: 0,
                    read_only: true,
                }),
                ..host("chat-child")
            },
        ),
        (
            "memory pass",
            RunHostContext {
                desktop_prompt: Some(DESKTOP_CONTROL_PROMPT.into()),
                profile: RunProfile::Memory(MemoryRunEnv {
                    tools: vec!["memory".into()],
                    system_prompt: "Consolidate.".into(),
                }),
                ..host("chat-mem")
            },
        ),
    ];

    for (label, ctx) in &blocked {
        let frame = rig.harness.start_frame(&req, ctx).unwrap();
        assert_eq!(
            frame["config"]["desktopToolsModule"],
            Value::Null,
            "{label}: desktopToolsModule must be null"
        );
        assert!(
            !frame["config"]["appendSystemPrompt"]
                .as_str()
                .unwrap_or_default()
                .contains("<computer_use>"),
            "{label}: appendSystemPrompt must not include <computer_use>"
        );
        let cmd = rig
            .harness
            .spawn_command("", SandboxLevel::WorkspaceWrite, Some(ctx))
            .unwrap();
        assert_eq!(
            env_of(&cmd, "CYPHER_DESKTOP_CONTROL"),
            Some(None),
            "{label}: must clear CYPHER_DESKTOP_CONTROL"
        );
    }

    // Mode B (DelegatedRun) passes desktopMode: "run" and CYPHER_DESKTOP_CONTROL=run.
    let delegated = RunHostContext {
        desktop_prompt: Some(cypher_harness::DESKTOP_RUN_PROMPT.into()),
        desktop_mode: cypher_harness::DesktopControlMode::DelegatedRun,
        ..host("chat-delegated")
    };
    let delegated_frame = rig.harness.start_frame(&req, &delegated).unwrap();
    assert_eq!(delegated_frame["config"]["desktopMode"], "run");
    assert!(
        delegated_frame["config"]
            .get("desktopImageWindow")
            .is_none()
    );
    let delegated_cmd = rig
        .harness
        .spawn_command("", SandboxLevel::WorkspaceWrite, Some(&delegated))
        .unwrap();
    assert_eq!(
        env_of(&delegated_cmd, "CYPHER_DESKTOP_CONTROL"),
        Some(Some("run".into()))
    );

    // DesktopSubRunner: locked to the 4 desktop_* tools, persistSession: false, desktopMode: "direct",
    // desktopImageWindow: 2, no sidecar/level/chatRendering/explain modules.
    let sub = RunHostContext {
        profile: RunProfile::DesktopSubRunner(cypher_harness::DesktopSubRunnerEnv {
            sub_run_id: "sub-agy-1".into(),
            system_prompt: "Execute desktop task.".into(),
            image_window: 2,
        }),
        ..host("chat-parent")
    };
    let sub_frame = rig.harness.start_frame(&req, &sub).unwrap();
    assert_eq!(sub_frame["config"]["persistSession"], false);
    assert_eq!(sub_frame["config"]["desktopMode"], "direct");
    assert_eq!(sub_frame["config"]["desktopImageWindow"], 2);
    assert_eq!(sub_frame["config"]["chatRenderingModule"], Value::Null);
    assert_eq!(sub_frame["config"]["explainModule"], Value::Null);
    assert_eq!(sub_frame["config"]["mcpServers"], serde_json::json!({}));
    assert_eq!(
        sub_frame["config"]["tools"],
        serde_json::json!([
            "desktop_windows",
            "desktop_inspect_ui",
            "desktop_screenshot",
            "desktop_act"
        ])
    );
    let sub_cmd = rig
        .harness
        .spawn_command("", SandboxLevel::WorkspaceWrite, Some(&sub))
        .unwrap();
    assert_eq!(
        env_of(&sub_cmd, "CYPHER_CHAT_ID"),
        Some(Some("chat-parent".into()))
    );
    assert_eq!(
        env_of(&sub_cmd, "CYPHER_DESKTOP_IMAGE_WINDOW"),
        Some(Some("2".into()))
    );
    assert_eq!(
        env_of(&sub_cmd, cypher_harness::agy::ENV_SIDECAR_FILE),
        Some(None)
    );
}
