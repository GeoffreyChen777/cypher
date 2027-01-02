//! Parallel Topics Workspace (Step 2) end-to-end integration tests:
//! 1. Equal first-class open topics with concurrent streaming, all workspace
//!    tools, workspace file roots / read-root grants, and per-topic model overrides.
//! 2. Strict notice routing for `BotWork` and topic-scoped `BotRoutine`s
//!    (never leaking to `Bot.chatId` or siblings; never reopening archived topics).
//! 3. Standing `BotRoutine` runs updating `last_run` / unread state without
//!    posting into any open topic chat, and `MarkBotRoutineSeen` clearing unread.
//! 4. `ArchiveWorkspaceTopic` promoting active topic-scoped routines to standing,
//!    logging activity, advancing `Bot.chatId`, opening a replacement when
//!    archiving the last open topic, and independent `tend_topics` idle closure.
//! 5. `OpenWorkspaceTopic(from_routine_id)` context seeding, soft-cap warning
//!    above `OPEN_TOPICS_SOFT_CAP` without blocking, and `FocusWorkspaceTopic`.
//! 6. Per-turn 1-line sibling awareness summary without transcript bloat.
//! 7. Per-workspace `/workspace` memory write mutex serialization across
//!    concurrent topics with zero lost updates.
//! 8. Direct-work checkout write-conflict guard: concurrent reads allowed,
//!    mutating conflict auto-provisions an isolated linked git worktree, records
//!    `BotSegment.worktree_path`, routes Topic 2 to its worktree, emits a clear
//!    notice, and releases leases on turn end / topic archive.

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use cypher_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandPayload, SessionMessageEntry,
};
use cypher_engine::EngineCore;
use cypher_proto::{
    self as p, ActivityKind, AgentEvent, Bot, BotPost, BotRoutine, BotScope, BotSegment, BotThread,
    BotWork, ChatFileRoot, HarnessId, ProjectGrant, ReasoningLevel, RunOutcome, RunRequest,
    SegmentState, SessionStatus, WorkState,
};
use cypher_rpc::{RpcClient, methods};

use support::{bot_tool, mutate, run_request, wait_for, wait_for_some};

const H: i64 = 3_600_000;

#[derive(Debug, Clone)]
struct SeenRun {
    chat_id: String,
    prompt: String,
    model: Option<String>,
    reasoning: Option<ReasoningLevel>,
    model_options: serde_json::Map<String, serde_json::Value>,
    system_prompt: Option<String>,
}

type HeldTurns = Arc<Mutex<Vec<(String, mpsc::UnboundedSender<AgentEvent>)>>>;

struct Rig {
    core: EngineCore,
    client: RpcClient,
    seen: Arc<Mutex<Vec<SeenRun>>>,
    held: HeldTurns,
    repo_path: PathBuf,
    extra_dir: PathBuf,
    _dir: tempfile::TempDir,
}

fn harness(seen: Arc<Mutex<Vec<SeenRun>>>, held: HeldTurns) -> support::TestHarness {
    support::TestHarness::new(HarnessId::Pi, "Parallel", move |request, controls| {
        if controls.host.one_shot || request.prompt.contains("concise 3-5 word title") {
            return support::reply(HarnessId::Pi, &request, "title", "Title");
        }
        let chat_id = controls.host.chat_id.clone().unwrap_or_default();
        let system_prompt = controls.host.profile.bot().map(|b| b.system_prompt.clone());
        seen.lock().unwrap().push(SeenRun {
            chat_id: chat_id.clone(),
            prompt: request.prompt.clone(),
            model: request.model.clone(),
            reasoning: request.reasoning,
            model_options: request.model_options.clone(),
            system_prompt,
        });
        let session = format!("sess-{chat_id}");
        let started = support::session_started(HarnessId::Pi, "m", &request.cwd, &session, "a-1");
        if request.prompt.contains("[hold]") {
            let (tx, rx) = mpsc::unbounded_channel();
            tx.send(started).unwrap();
            tx.send(support::text("holding")).unwrap();
            held.lock().unwrap().push((chat_id, tx));
            return Ok(support::channel_stream(rx));
        }
        if request.prompt.starts_with("Carry out this approved plan") {
            return support::reply(HarnessId::Pi, &request, &session, "Plan completed cleanly.");
        }
        if request.prompt.starts_with("Routine ") {
            let last_line = request.prompt.lines().last().unwrap_or("ok");
            return support::reply(
                HarnessId::Pi,
                &request,
                &session,
                &format!("Routine output: {last_line}"),
            );
        }
        support::reply(HarnessId::Pi, &request, &session, "ok")
    })
    .steering()
}

impl Rig {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let seen: Arc<Mutex<Vec<SeenRun>>> = Arc::default();
        let held: HeldTurns = Arc::default();
        let core = support::engine_at(&root.join("data"), harness(seen.clone(), held.clone()));
        core.repos.set_worktrees_root(root.join("worktrees"));
        core.memory.hold_nightly_passes(true);
        core.bots.hold_topics_host(true);

        let repo_path = root.join("repo");
        support::init_repo(&repo_path, "initial\n").await;
        core.workspace
            .create_space(
                "sp-repo",
                &core.device_id,
                repo_path.to_str().unwrap(),
                Some("Repo".to_string()),
                true,
            )
            .unwrap();

        let extra_dir = root.join("extra-notes");
        std::fs::create_dir_all(&extra_dir).unwrap();
        std::fs::write(extra_dir.join("note.txt"), "external note\n").unwrap();

        let client = cypher_rpc::memory_client(core.rpc_service());
        Self {
            core,
            client,
            seen,
            held,
            repo_path,
            extra_dir,
            _dir: dir,
        }
    }

    async fn create_bot(&self, work_directly: bool, coordinate: bool) -> Bot {
        let value = self
            .client
            .call(
                methods::CREATE_BOT,
                serde_json::json!({
                    "targetDeviceId": self.core.device_id,
                    "name": "Atlas",
                    "model": "pi/default-model",
                    "reasoning": "medium",
                    "scope": BotScope {
                        projects: ProjectGrant::Selected {
                            space_ids: vec!["sp-repo".into()],
                        },
                        ..Default::default()
                    },
                    "capabilities": {
                        "workDirectly": work_directly,
                        "coordinate": coordinate,
                    },
                }),
            )
            .await
            .expect("CreateBot");
        serde_json::from_value(value).expect("Bot")
    }

    async fn open_topic(&self, req: p::OpenWorkspaceTopicRequest) -> p::OpenWorkspaceTopicReply {
        let value = self
            .client
            .call(
                methods::OPEN_WORKSPACE_TOPIC,
                serde_json::to_value(req).unwrap(),
            )
            .await
            .expect("OpenWorkspaceTopic");
        serde_json::from_value(value).expect("OpenWorkspaceTopicReply")
    }

    async fn archive_topic(&self, bot_id: &str, chat_id: &str) -> p::ArchiveWorkspaceTopicReply {
        let value = self
            .client
            .call(
                methods::ARCHIVE_WORKSPACE_TOPIC,
                serde_json::to_value(p::ArchiveWorkspaceTopicRequest {
                    bot_id: bot_id.into(),
                    chat_id: chat_id.into(),
                })
                .unwrap(),
            )
            .await
            .expect("ArchiveWorkspaceTopic");
        serde_json::from_value(value).expect("ArchiveWorkspaceTopicReply")
    }

    async fn focus_topic(&self, bot_id: &str, chat_id: &str) -> p::FocusWorkspaceTopicReply {
        let value = self
            .client
            .call(
                methods::FOCUS_WORKSPACE_TOPIC,
                serde_json::to_value(p::FocusWorkspaceTopicRequest {
                    bot_id: bot_id.into(),
                    chat_id: chat_id.into(),
                })
                .unwrap(),
            )
            .await
            .expect("FocusWorkspaceTopic");
        serde_json::from_value(value).expect("FocusWorkspaceTopicReply")
    }

    fn send(&self, chat_id: &str, prompt: &str) {
        let chat = self
            .core
            .workspace
            .chat(chat_id)
            .unwrap()
            .expect("chat row");
        let config = chat.config.clone();
        let request = RunRequest {
            cwd: chat.cwd.clone().unwrap_or_else(|| "/tmp".into()),
            harness: config.as_ref().map(|c| c.harness),
            model: config.as_ref().and_then(|c| c.model.clone()),
            reasoning: config.as_ref().and_then(|c| c.reasoning),
            model_options: config
                .as_ref()
                .map(|c| c.model_options.clone())
                .unwrap_or_default(),
            ..run_request(prompt)
        };
        self.core
            .doc_host
            .queue_command(
                chat_id,
                SessionCommandPayload::Run {
                    request,
                    message_id: format!("msg-{}", p::now_ms()),
                    agent_prompt: None,
                },
            )
            .unwrap();
    }

    fn release_held(&self, chat_id: &str) {
        let mut held = self.held.lock().unwrap();
        let mut idx = 0;
        while idx < held.len() {
            if held[idx].0 == chat_id {
                let (_, tx) = held.remove(idx);
                let _ = tx.send(support::text("done"));
                let _ = tx.send(support::done(&format!("sess-{chat_id}")));
            } else {
                idx += 1;
            }
        }
    }

    fn posts(&self, chat_id: &str) -> Vec<(String, BotPost)> {
        support::entries(&self.core, chat_id)
            .into_iter()
            .flat_map(|e| e.parts)
            .filter_map(|part| match part {
                MessagePart::Post { text, from, .. } => Some((text, from)),
                _ => None,
            })
            .collect()
    }

    fn segments(&self, bot_id: &str) -> Vec<BotSegment> {
        let mut rows: Vec<BotSegment> = self
            .core
            .workspace
            .read_bot_records()
            .segments
            .into_iter()
            .filter(|s| s.bot_id == bot_id)
            .collect();
        rows.sort_by_key(|s| s.seq);
        rows
    }

    fn segment(&self, chat_id: &str) -> Option<BotSegment> {
        self.core
            .workspace
            .record::<BotSegment>(p::KIND_BOT_SEGMENTS, chat_id)
    }

    fn bot(&self, bot_id: &str) -> Bot {
        self.core.workspace.bot(bot_id).unwrap().unwrap()
    }

    fn routine(&self, routine_id: &str) -> BotRoutine {
        self.core
            .workspace
            .record::<BotRoutine>(p::KIND_BOT_ROUTINES, routine_id)
            .expect("routine")
    }

    async fn memory_call(&self, chat_id: &str, args: serde_json::Value) -> (String, bool) {
        let reply = self
            .client
            .call(
                methods::MEMORY_TOOL,
                serde_json::json!({ "chatId": chat_id, "tool": "memory", "args": args }),
            )
            .await
            .expect("MemoryTool");
        (
            reply["text"].as_str().unwrap_or_default().to_string(),
            reply["isError"].as_bool().unwrap_or(false),
        )
    }

    async fn list_file_roots(&self, chat_id: &str) -> Vec<ChatFileRoot> {
        let value = self
            .client
            .call(
                methods::LIST_CHAT_FILE_ROOTS,
                serde_json::json!({ "chatId": chat_id }),
            )
            .await
            .expect("ListChatFileRoots");
        serde_json::from_value(value).expect("Vec<ChatFileRoot>")
    }

    async fn grant_read_root(&self, chat_id: &str, path: &Path) -> Vec<ChatFileRoot> {
        let value = self
            .client
            .call(
                methods::GRANT_CHAT_READ_ROOT,
                serde_json::json!({ "chatId": chat_id, "path": path.to_str().unwrap() }),
            )
            .await
            .expect("GrantChatReadRoot");
        serde_json::from_value(value).expect("Vec<ChatFileRoot>")
    }
}

/// Fake Pi runtime with permission control enabled and passing `landstrip doctor`.
fn fake_runtime(dir: &Path, enabled: bool) -> cypher_engine::pi::runtime::PiRuntimePaths {
    let paths = cypher_engine::pi::runtime::PiRuntimePaths::for_data_dir(dir);
    let current = &paths.current;
    std::fs::create_dir_all(current.join("extensions")).unwrap();
    std::fs::write(current.join("extensions/cypher-permissions.ts"), "").unwrap();
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    let bin = current
        .join("npm/node_modules/@landstrip")
        .join(format!("landstrip-{os}-{arch}"))
        .join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let landstrip = bin.join("landstrip");
    std::fs::write(
        &landstrip,
        "#!/bin/sh\necho '{\"ok\":true,\"implementation\":\"test\"}'\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&landstrip, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(&paths.agent_dir).unwrap();
    std::fs::write(
        paths.agent_dir.join("permissions.json"),
        serde_json::json!({ "enabled": enabled }).to_string(),
    )
    .unwrap();
    paths
}

fn push_owner_message(core: &EngineCore, chat_id: &str, id: &str, text: &str, at: i64) {
    let handle = core.doc_host.open(chat_id).unwrap();
    handle
        .doc()
        .push_message(&SessionMessageEntry {
            id: id.into(),
            role: MessageRole::User,
            parts: vec![MessagePart::Text {
                id: format!("{id}-t"),
                text: text.into(),
                agent_text: None,
            }],
            created_at: at,
            device_id: core.device_id.clone(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            completed_at: Some(at),
            comments: Vec::new(),
            models: Vec::new(),
            turn_changes: None,
            recovery: None,
        })
        .unwrap();
}

// ── 1. Equal First-Class Open Topics + Tools + Grants + Per-Topic Models ────

#[tokio::test(flavor = "multi_thread")]
async fn two_open_topics_are_equal_first_class_owners_with_independent_models() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(true, true).await;
    let topic_1 = bot.chat_id.clone();

    // Open sibling Topic 2 with its own model/thinking/fast override.
    let opened = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Topic Two".into()),
            model: Some("pi/topic-two-model".into()),
            thinking: Some(ReasoningLevel::High),
            fast: Some(true),
            ..Default::default()
        })
        .await;
    let topic_2 = opened.chat_id.clone();
    assert_eq!(opened.open_topic_count, 2);
    assert!(opened.soft_cap_warning.is_none());
    assert_eq!(
        rig.bot(&bot.id).chat_id,
        topic_2,
        "Bot.chatId follows newly opened topic"
    );

    // Topic 1's model/config is untouched by Topic 2's override.
    let c1 = rig.core.workspace.chat(&topic_1).unwrap().unwrap();
    let c2 = rig.core.workspace.chat(&topic_2).unwrap().unwrap();
    assert_eq!(
        c1.config.as_ref().and_then(|c| c.model.as_deref()),
        Some("pi/default-model")
    );
    assert_eq!(
        c1.config.as_ref().and_then(|c| c.reasoning),
        Some(ReasoningLevel::Medium)
    );
    assert_eq!(
        c2.config.as_ref().and_then(|c| c.model.as_deref()),
        Some("pi/topic-two-model")
    );
    assert_eq!(
        c2.config.as_ref().and_then(|c| c.reasoning),
        Some(ReasoningLevel::High)
    );
    assert_eq!(
        c2.config
            .as_ref()
            .and_then(|c| p::SessionChoice::of_config(c).fast),
        Some(true)
    );

    // FocusWorkspaceTopic switches Bot.chatId back to Topic 1 and rejects invalid chats.
    let focused = rig.focus_topic(&bot.id, &topic_1).await;
    assert_eq!(focused.primary_chat_id, topic_1);
    assert_eq!(rig.bot(&bot.id).chat_id, topic_1);
    let bad_focus = rig
        .client
        .call(
            methods::FOCUS_WORKSPACE_TOPIC,
            serde_json::json!({ "botId": bot.id, "chatId": "no-such-topic" }),
        )
        .await;
    assert!(
        bad_focus.is_err(),
        "FocusWorkspaceTopic must reject non-open topics"
    );

    // Stream Topic 1 and Topic 2 concurrently (Topic 1 held mid-turn while Topic 2 finishes).
    rig.send(&topic_1, "working in one [hold]");
    wait_for(
        || support::status(&rig.core, &topic_1) == Some(SessionStatus::Working),
        "topic 1 working",
    )
    .await;
    rig.send(&topic_2, "hello from two");
    wait_for(
        || {
            rig.seen
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.chat_id == topic_2 && s.prompt.contains("hello from two"))
        },
        "topic 2 ran concurrently while topic 1 held",
    )
    .await;
    let run_2 = rig
        .seen
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.chat_id == topic_2)
        .unwrap()
        .clone();
    assert_eq!(run_2.model.as_deref(), Some("pi/topic-two-model"));
    assert_eq!(run_2.reasoning, Some(ReasoningLevel::High));
    assert_eq!(
        run_2
            .model_options
            .get(p::FAST_MODEL_OPTION)
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    rig.release_held(&topic_1);
    wait_for(
        || support::status(&rig.core, &topic_1) == Some(SessionStatus::Idle),
        "topic 1 idle",
    )
    .await;
    wait_for(
        || support::status(&rig.core, &topic_2) == Some(SessionStatus::Idle),
        "topic 2 idle",
    )
    .await;

    // Both topics can invoke ALL workspace tools as equal first-class owners.
    let tomorrow = (chrono::Local::now() + chrono::Duration::days(1))
        .format("%Y-%m-%dT09:00")
        .to_string();
    for (label, chat_id, quote) in [
        ("t1", topic_1.as_str(), "always keep tests deterministic"),
        ("t2", topic_2.as_str(), "ship small focused PRs"),
    ] {
        push_owner_message(
            &rig.core,
            chat_id,
            &format!("u-{label}"),
            quote,
            p::now_ms(),
        );

        let projects = bot_tool(&rig.core, chat_id, "list_projects", serde_json::json!({})).await;
        assert!(
            projects.contains("Repo"),
            "{label} list_projects: {projects}"
        );

        let proposed = bot_tool(
            &rig.core,
            chat_id,
            "propose_plan",
            serde_json::json!({
                "title": format!("Plan from {label}"),
                "steps": [{ "title": "Step 1", "project": "sp-repo" }],
            }),
        )
        .await;
        assert!(
            proposed.contains("waiting for your owner"),
            "{label} propose_plan: {proposed}"
        );

        let recorded = bot_tool(
            &rig.core,
            chat_id,
            "record_decision",
            serde_json::json!({
                "decision": format!("Rule from {label}"),
                "quote": quote,
            }),
        )
        .await;
        assert!(
            recorded.contains("Recorded"),
            "{label} record_decision: {recorded}"
        );

        let shortcut = bot_tool(
            &rig.core,
            chat_id,
            "save_shortcut",
            serde_json::json!({
                "label": format!("Check {label}"),
                "request": format!("Check status for {label}"),
            }),
        )
        .await;
        assert!(
            shortcut.contains("Added the shortcut"),
            "{label} save_shortcut: {shortcut}"
        );

        let activity = bot_tool(&rig.core, chat_id, "list_activity", serde_json::json!({})).await;
        assert!(
            !activity.contains("deleted"),
            "{label} list_activity: {activity}"
        );

        // One-off `once` routine defaults to the calling open topic.
        let once_saved = bot_tool(
            &rig.core,
            chat_id,
            "save_routine",
            serde_json::json!({
                "name": format!("Reminder {label}"),
                "prompt": "Check in",
                "schedule": { "kind": "once", "at": tomorrow },
            }),
        )
        .await;
        assert!(
            once_saved.contains("Saved routine"),
            "{label} once: {once_saved}"
        );

        // Recurring routine without scope defaults to standing (topic_chat_id == None).
        let daily_saved = bot_tool(
            &rig.core,
            chat_id,
            "save_routine",
            serde_json::json!({
                "name": format!("Standing {label}"),
                "prompt": "Daily sweep",
                "schedule": { "kind": "daily", "time": "09:00" },
            }),
        )
        .await;
        assert!(
            daily_saved.contains("standing workspace routine"),
            "{label} daily: {daily_saved}"
        );

        // Memory write + read in `/workspace` works from both topics.
        let (mem_res, is_err) = rig
            .memory_call(
                chat_id,
                serde_json::json!({
                    "command": "create",
                    "path": format!("/workspace/{label}.md"),
                    "file_text": format!("Note from {label}\n"),
                }),
            )
            .await;
        assert!(!is_err, "{label} memory create failed: {mem_res}");

        // Workspace project file roots + session read-root grant work in both topics.
        let roots = rig.list_file_roots(chat_id).await;
        assert!(
            roots
                .iter()
                .any(|r| r.space_id.as_deref() == Some("sp-repo")),
            "{label} missing granted project root: {roots:?}"
        );
        let with_grant = rig.grant_read_root(chat_id, &rig.extra_dir).await;
        assert!(
            with_grant
                .iter()
                .any(|r| r.read_only && r.grant_id.is_some()),
            "{label} missing read-only grant: {with_grant:?}"
        );
    }

    // Verify shared brain: Topic 1 reads Topic 2's memory file & decisions, and vice versa.
    let (mem_view, is_err) = rig
        .memory_call(
            &topic_1,
            serde_json::json!({ "command": "view", "path": "/workspace/t2.md" }),
        )
        .await;
    assert!(!is_err && mem_view.contains("Note from t2"), "{mem_view}");
    let decs = bot_tool(&rig.core, &topic_1, "list_decisions", serde_json::json!({})).await;
    assert!(
        decs.contains("Rule from t1") && decs.contains("Rule from t2"),
        "{decs}"
    );

    // Verify `save_routine` scope defaults persisted accurately.
    let routines = rig.core.workspace.read_bot_records().routines;
    let find_r = |name: &str| routines.iter().find(|r| r.name == name).unwrap();
    assert_eq!(
        find_r("Reminder t1").topic_chat_id.as_deref(),
        Some(topic_1.as_str())
    );
    assert_eq!(
        find_r("Reminder t2").topic_chat_id.as_deref(),
        Some(topic_2.as_str())
    );
    assert_eq!(find_r("Standing t1").topic_chat_id, None);
    assert_eq!(find_r("Standing t2").topic_chat_id, None);

    // Explicit `scope: "topic"` attaches calling topic; `scope: "workspace"` clears it back.
    let explicit = bot_tool(
        &rig.core,
        &topic_2,
        "save_routine",
        serde_json::json!({
            "name": "Scoped Manual",
            "prompt": "Check",
            "schedule": { "kind": "manual" },
            "scope": "topic",
        }),
    )
    .await;
    assert!(explicit.contains("posted in its topic"), "{explicit}");
    let scoped = rig
        .core
        .workspace
        .read_bot_records()
        .routines
        .into_iter()
        .find(|r| r.name == "Scoped Manual")
        .unwrap();
    assert_eq!(scoped.topic_chat_id.as_deref(), Some(topic_2.as_str()));
    let cleared = bot_tool(
        &rig.core,
        &topic_2,
        "save_routine",
        serde_json::json!({
            "id": scoped.id,
            "name": "Scoped Manual",
            "prompt": "Check",
            "schedule": { "kind": "manual" },
            "scope": "workspace",
        }),
    )
    .await;
    assert!(cleared.contains("standing workspace routine"), "{cleared}");
    assert_eq!(rig.routine(&scoped.id).topic_chat_id, None);

    // Verify work rows recorded their originating topic chat_id.
    let works = rig.core.workspace.read_bot_records().work;
    assert_eq!(
        works
            .iter()
            .find(|w| w.title == "Plan from t1")
            .unwrap()
            .chat_id,
        topic_1
    );
    assert_eq!(
        works
            .iter()
            .find(|w| w.title == "Plan from t2")
            .unwrap()
            .chat_id,
        topic_2
    );

    rig.core.shutdown().await;
}

// ── 2. Strict Work & Topic-Scoped Routine Notice Routing ────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn work_and_topic_routine_notices_route_strictly_to_originating_topic() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, true).await;
    let topic_1 = bot.chat_id.clone();

    // Open Topic 2 so `Bot.chatId` now points to Topic 2 (NOT Topic 1!).
    let topic_2 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Topic Two".into()),
            ..Default::default()
        })
        .await
        .chat_id;
    assert_eq!(rig.bot(&bot.id).chat_id, topic_2);

    // Propose Plan 1 from Topic 1 while Bot.chatId == topic_2.
    let proposed = bot_tool(
        &rig.core,
        &topic_1,
        "propose_plan",
        serde_json::json!({
            "title": "Topic 1 Plan",
            "steps": [{ "title": "Do work", "project": "sp-repo" }],
        }),
    )
    .await;
    assert!(proposed.contains("waiting for your owner"), "{proposed}");
    let work_1 = rig
        .core
        .workspace
        .read_bot_records()
        .work
        .into_iter()
        .find(|w| w.title == "Topic 1 Plan")
        .unwrap();
    assert_eq!(work_1.chat_id, topic_1);

    // Approve Plan 1 -> finishes -> notice MUST land in Topic 1 and NEVER in Topic 2 (Bot.chatId).
    mutate(
        &rig.core,
        serde_json::json!({ "op": "resolveBotPlan", "workId": work_1.id, "approve": true }),
    )
    .await;
    let work_post = p::work_post_id(&work_1.id);
    wait_for(
        || {
            support::entries(&rig.core, &topic_1)
                .iter()
                .any(|e| e.id == work_post)
        },
        "work notice posted in Topic 1",
    )
    .await;
    assert!(
        !support::entries(&rig.core, &topic_2)
            .iter()
            .any(|e| e.id == work_post),
        "work notice must NEVER leak into Bot.chatId / sibling Topic 2"
    );

    // Topic-scoped routine attached to Topic 1 runs while Bot.chatId == topic_2.
    let saved = bot_tool(
        &rig.core,
        &topic_1,
        "save_routine",
        serde_json::json!({
            "name": "Topic 1 Check",
            "prompt": "Check topic 1 status",
            "schedule": { "kind": "manual" },
            "scope": "topic",
        }),
    )
    .await;
    assert!(saved.contains("Saved routine"), "{saved}");
    let rout_1 = rig
        .core
        .workspace
        .read_bot_records()
        .routines
        .into_iter()
        .find(|r| r.name == "Topic 1 Check")
        .unwrap();
    assert_eq!(rout_1.topic_chat_id.as_deref(), Some(topic_1.as_str()));

    mutate(
        &rig.core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": rout_1.id }),
    )
    .await;
    rig.core.bots.schedule_now().await;
    wait_for(
        || {
            rig.posts(&topic_1).iter().any(|(_, from)| {
                matches!(from, BotPost::Routine { routine_id, .. } if *routine_id == rout_1.id)
            })
        },
        "topic-scoped routine notice posted in Topic 1",
    )
    .await;
    assert!(
        !rig.posts(&topic_2).iter().any(|(_, from)| {
            matches!(from, BotPost::Routine { routine_id, .. } if *routine_id == rout_1.id)
        }),
        "topic-scoped routine notice must NEVER post to sibling Topic 2"
    );

    // Archived originating topic: finished work for an archived topic does NOT
    // reopen the archived topic and does NOT leak into remaining Topic 1.
    let archived_work = BotWork {
        id: "work-archived-topic".into(),
        bot_id: bot.id.clone(),
        kind: cypher_proto::WorkKind::Orchestrate,
        context_entry_id: None,
        worktree: None,
        title: "Late Plan".into(),
        instruction: "Run".into(),
        summary: None,
        steps: Vec::new(),
        state: WorkState::Proposed,
        chat_id: topic_2.clone(),
        tool_call_id: None,
        thread_chat_id: None,
        created_at: p::now_ms() - 10_000,
        started_at: Some(p::now_ms() - 5_000),
        ended_at: None,
        result: None,
        decision: None,
        stop_requested_at: None,
        notify: false,
        time_limit_minutes: None,
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: None,
        result_rev: None,
        level: None,
        proposed_level: None,
        level_quote: None,
        applied_level: None,
        last_seen_at: None,
        steered: Vec::new(),
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &archived_work.id,
            &archived_work,
            cypher_engine::RecordFields::All,
        )
        .unwrap();

    // Archive Topic 2 cleanly first.
    let archived = rig.archive_topic(&bot.id, &topic_2).await;
    assert_eq!(archived.closed_chat_id, topic_2);
    assert_eq!(rig.segment(&topic_2).unwrap().state, SegmentState::Closed);

    // Now mark the work Done with notify=true and wait for a full work host pass.
    let mut finished = archived_work.clone();
    finished.state = WorkState::Done;
    finished.ended_at = Some(p::now_ms());
    finished.result = Some("Finished after archive".into());
    finished.notify = true;
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &finished.id,
            &finished,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    let (begun, _) = rig.core.bots.work_passes();
    wait_for(
        || rig.core.bots.work_passes().1 > begun,
        "work host pass after archived work finished",
    )
    .await;

    let late_post = p::work_post_id(&finished.id);
    assert_eq!(
        rig.segment(&topic_2).unwrap().state,
        SegmentState::Closed,
        "archived topic must not reopen"
    );
    assert!(
        !support::entries(&rig.core, &topic_2)
            .iter()
            .any(|e| e.id == late_post),
        "archived topic must not receive new notice posts"
    );
    assert!(
        !support::entries(&rig.core, &topic_1)
            .iter()
            .any(|e| e.id == late_post),
        "archived topic's work notice must not leak into sibling Topic 1"
    );

    rig.core.shutdown().await;
}

// ── 3. Standing Routine Quiet Unread State (No Topic Posts) ─────────────────

#[tokio::test(flavor = "multi_thread")]
async fn standing_routine_updates_unread_without_posting_to_any_topic() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, false).await;
    let topic_1 = bot.chat_id.clone();
    let topic_2 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Active Discussion".into()),
            ..Default::default()
        })
        .await
        .chat_id;

    // Default for manual/recurring `save_routine` is standing (`topic_chat_id == None`).
    let saved = bot_tool(
        &rig.core,
        &topic_2,
        "save_routine",
        serde_json::json!({
            "name": "Morning Digest",
            "prompt": "Summarize overnight CI",
            "schedule": { "kind": "manual" },
        }),
    )
    .await;
    assert!(saved.contains("standing workspace routine"), "{saved}");
    let rout = rig
        .core
        .workspace
        .read_bot_records()
        .routines
        .into_iter()
        .find(|r| r.name == "Morning Digest")
        .unwrap();
    assert_eq!(rout.topic_chat_id, None);
    assert!(!rout.has_unread_run());

    mutate(
        &rig.core,
        serde_json::json!({ "op": "runBotRoutine", "routineId": rout.id }),
    )
    .await;
    rig.core.bots.schedule_now().await;
    wait_for(
        || {
            rig.routine(&rout.id)
                .last_run
                .as_ref()
                .is_some_and(|r| r.outcome == RunOutcome::Done)
        },
        "standing routine finished",
    )
    .await;
    // Extra scheduler pass to prove it stays quiet.
    rig.core.bots.schedule_now().await;

    let updated = rig.routine(&rout.id);
    assert!(
        updated.has_unread_run(),
        "standing routine should be unread"
    );
    assert!(p::standing_routine_is_unread(&updated));
    assert!(
        updated
            .last_run
            .as_ref()
            .and_then(|r| r.summary.as_deref())
            .is_some_and(|s| s.contains("Summarize overnight CI"))
    );

    // Neither active topic received a routine post.
    for chat_id in [&topic_1, &topic_2] {
        assert!(
            !rig.posts(chat_id)
                .iter()
                .any(|(_, from)| matches!(from, BotPost::Routine { .. })),
            "standing routine must NEVER post into open topic {chat_id}"
        );
    }

    // Owner opening the routine marks it seen and clears unread state.
    mutate(
        &rig.core,
        serde_json::json!({ "op": "markBotRoutineSeen", "routineId": rout.id }),
    )
    .await;
    let seen = rig.routine(&rout.id);
    assert!(seen.last_seen_run_at.is_some());
    assert!(!seen.has_unread_run());
    assert!(!p::standing_routine_is_unread(&seen));

    rig.core.shutdown().await;
}

// ── 4. Archive Promotion + Primary Advance + Last Replacement + Independent Tend ──

#[tokio::test(flavor = "multi_thread")]
async fn archive_topic_promotes_routines_advances_primary_and_tends_independently() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, false).await;
    let topic_1 = bot.chat_id.clone();
    let topic_2 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Release Prep".into()),
            ..Default::default()
        })
        .await
        .chat_id;
    assert_eq!(rig.bot(&bot.id).chat_id, topic_2);

    // Attach:
    // - enabled topic-scoped routine on Topic 2 -> MUST be promoted on archive
    // - disabled topic-scoped routine on Topic 2 -> stays unpromoted
    // - enabled topic-scoped routine on Topic 1 -> untouched while archiving Topic 2
    let make_routine = |id: &str, name: &str, topic: &str, enabled: bool| BotRoutine {
        id: id.into(),
        bot_id: bot.id.clone(),
        name: name.into(),
        prompt: "Check".into(),
        target: p::RoutineTarget::Workspace,
        model: None,
        thinking: None,
        fast: None,
        schedule: p::Schedule::Interval { minutes: 60 },
        enabled,
        write_notes: false,
        work_directly: false,
        topic_chat_id: Some(topic.into()),
        created_at: 1,
        updated_at: 1,
        run_requested_at: None,
        run_note: None,
        last_seen_run_at: None,
        thread_chat_id: None,
        manual_chat_id: None,
        worktree_path: None,
        last_run: None,
        next_run_at: None,
    };
    for r in [
        make_routine("r-t2-active", "Release Watcher", &topic_2, true),
        make_routine("r-t2-off", "Paused Watcher", &topic_2, false),
        make_routine("r-t1-active", "Sibling Watcher", &topic_1, true),
    ] {
        mutate(
            &rig.core,
            serde_json::json!({ "op": "saveBotRoutine", "routine": r }),
        )
        .await;
    }

    // Archive Topic 2 (the primary): promotes `r-t2-active`, logs activity, advances Bot.chatId -> topic_1.
    let res = rig.archive_topic(&bot.id, &topic_2).await;
    assert_eq!(res.closed_chat_id, topic_2);
    assert_eq!(res.promoted_routine_ids, vec!["r-t2-active".to_string()]);
    assert_eq!(res.primary_chat_id.as_deref(), Some(topic_1.as_str()));
    assert_eq!(rig.bot(&bot.id).chat_id, topic_1);
    assert_eq!(rig.segment(&topic_2).unwrap().state, SegmentState::Closed);
    assert_eq!(rig.segment(&topic_1).unwrap().state, SegmentState::Open);
    assert_eq!(
        rig.core
            .workspace
            .chat(&topic_2)
            .unwrap()
            .unwrap()
            .bot
            .unwrap()
            .thread,
        BotThread::Segment
    );

    assert_eq!(rig.routine("r-t2-active").topic_chat_id, None);
    assert_eq!(
        rig.routine("r-t2-off").topic_chat_id.as_deref(),
        Some(topic_2.as_str())
    );
    assert_eq!(
        rig.routine("r-t1-active").topic_chat_id.as_deref(),
        Some(topic_1.as_str())
    );
    let activity = rig.core.workspace.read_bot_records().activity;
    assert!(
        activity.iter().any(|a| a.bot_id == bot.id
            && a.text.contains("Release Watcher")
            && a.text.contains("standing")),
        "expected routine promotion activity entry: {activity:?}"
    );

    // Archive Topic 1 (the LAST open topic): promotes `r-t1-active` AND opens a fresh replacement Topic 3.
    let last_res = rig.archive_topic(&bot.id, &topic_1).await;
    assert_eq!(last_res.closed_chat_id, topic_1);
    assert_eq!(
        last_res.promoted_routine_ids,
        vec!["r-t1-active".to_string()]
    );
    let topic_3 = last_res
        .primary_chat_id
        .clone()
        .expect("archiving last open topic opens a fresh replacement topic");
    assert_ne!(topic_3, topic_1);
    assert_eq!(rig.bot(&bot.id).chat_id, topic_3);
    assert_eq!(rig.segment(&topic_3).unwrap().state, SegmentState::Open);
    assert_eq!(rig.routine("r-t1-active").topic_chat_id, None);

    // Independent `tend_topics`: open Topic 4 alongside Topic 3; verify default
    // (`idle_minutes == 0`) NEVER auto-archives idle topics, opt-in idle
    // exempts topics with live/unread work or active topic-scoped routines, and
    // once those settle an idle topic closes cleanly without replacement.
    let topic_4 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Fresh Topic".into()),
            ..Default::default()
        })
        .await
        .chat_id;
    let t0 = p::now_ms();
    let three_days_ms: i64 = 3 * 24 * H;
    for i in 0..p::IDLE_MIN_OWNER_MESSAGES {
        push_owner_message(
            &rig.core,
            &topic_3,
            &format!("u-old-{i}"),
            &format!("old question {i}"),
            t0 + i64::from(i) * 1_000,
        );
        push_owner_message(
            &rig.core,
            &topic_4,
            &format!("u-fresh-{i}"),
            &format!("recent question {i}"),
            t0 + three_days_ms + i64::from(i) * 1_000,
        );
    }

    // 1. Default setting (`idle_minutes == 0`): stepping away for 14 days keeps
    // both Topic 3 and Topic 4 open.
    assert_eq!(rig.bot(&bot.id).topics.idle_minutes, 0);
    rig.core.bots.topics_tick_at(t0 + 14 * 24 * H).await;
    assert_eq!(
        p::all_open_topics(&rig.segments(&bot.id), &bot.id).len(),
        2,
        "default idle-off must never auto-archive open parallel topics"
    );

    // 2. Opt into 3-day idle auto-archive, but attach an unread finished Work
    // and an enabled topic-scoped Routine to Topic 3: Topic 3 must be exempt!
    rig.core
        .workspace
        .update_bot(
            &bot.id,
            &cypher_doc::BotUpdate {
                topics: Some(p::TopicSettings { idle_minutes: 4320 }),
                ..Default::default()
            },
        )
        .unwrap();
    let unread_work = BotWork {
        id: "w-t3-unread".into(),
        bot_id: bot.id.clone(),
        kind: cypher_proto::WorkKind::Orchestrate,
        context_entry_id: None,
        worktree: None,
        title: "Finished unread check".into(),
        instruction: "check".into(),
        summary: None,
        steps: Vec::new(),
        state: WorkState::Done,
        chat_id: topic_3.clone(),
        tool_call_id: None,
        thread_chat_id: None,
        created_at: t0,
        started_at: Some(t0),
        ended_at: Some(t0 + 1_000),
        result: Some("ok".into()),
        decision: None,
        stop_requested_at: None,
        notify: false,
        time_limit_minutes: None,
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: None,
        result_rev: None,
        level: None,
        proposed_level: None,
        level_quote: None,
        applied_level: None,
        last_seen_at: None,
        steered: Vec::new(),
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &unread_work.id,
            &unread_work,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    let scoped_routine = BotRoutine {
        id: "r-t3-active".into(),
        bot_id: bot.id.clone(),
        name: "Topic 3 watcher".into(),
        prompt: "watch".into(),
        target: p::RoutineTarget::Workspace,
        model: None,
        thinking: None,
        fast: None,
        schedule: p::Schedule::Manual,
        enabled: true,
        write_notes: false,
        work_directly: false,
        worktree_path: None,
        topic_chat_id: Some(topic_3.clone()),
        created_at: t0,
        updated_at: t0,
        run_requested_at: None,
        run_note: None,
        thread_chat_id: None,
        manual_chat_id: None,
        last_run: None,
        last_seen_run_at: None,
        next_run_at: None,
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &scoped_routine.id,
            &scoped_routine,
            cypher_engine::RecordFields::All,
        )
        .unwrap();

    rig.core.bots.topics_tick_at(t0 + three_days_ms + H).await;
    assert_eq!(
        rig.segment(&topic_3).unwrap().state,
        SegmentState::Open,
        "topic with unread work + enabled scoped routine is exempt from idle auto-archive"
    );

    // Clear unread work (mark seen): still exempt while enabled scoped routine exists.
    let mut seen_work = unread_work;
    seen_work.last_seen_at = Some(t0 + 2_000);
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &seen_work.id,
            &seen_work,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    rig.core.bots.topics_tick_at(t0 + three_days_ms + H).await;
    assert_eq!(
        rig.segment(&topic_3).unwrap().state,
        SegmentState::Open,
        "topic with enabled scoped routine remains exempt from idle auto-archive"
    );

    // Disable the scoped routine: now Topic 3 has no protected children, so
    // `tend_topics` auto-archives Topic 3 WITHOUT opening an empty replacement.
    let mut disabled_routine = scoped_routine;
    disabled_routine.enabled = false;
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &disabled_routine.id,
            &disabled_routine,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    rig.core.bots.topics_tick_at(t0 + three_days_ms + H).await;
    let rows = rig.segments(&bot.id);
    let open: Vec<&BotSegment> = p::all_open_topics(&rows, &bot.id);
    assert_eq!(
        open.iter().map(|s| s.chat_id.as_str()).collect::<Vec<_>>(),
        vec![topic_4.as_str()],
        "only idle Topic 3 should close; active Topic 4 stays open without forcing an empty replacement"
    );
    assert_eq!(rig.segment(&topic_3).unwrap().state, SegmentState::Closed);

    rig.core.shutdown().await;
}

// ── 5. OpenWorkspaceTopic(from_routine_id) + Soft Cap Warning ───────────────

#[tokio::test(flavor = "multi_thread")]
async fn open_topic_from_routine_seeds_context_and_soft_cap_warns_without_blocking() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, false).await;

    // Seed a standing routine with a finished run result.
    let now = p::now_ms();
    let routine = BotRoutine {
        id: "r-digest".into(),
        bot_id: bot.id.clone(),
        name: "Daily Digest".into(),
        prompt: "Check CI".into(),
        target: p::RoutineTarget::Workspace,
        model: None,
        thinking: None,
        fast: None,
        schedule: p::Schedule::Daily {
            time: "09:00".into(),
            days: vec![],
        },
        enabled: true,
        write_notes: false,
        work_directly: false,
        topic_chat_id: None,
        created_at: now - 10_000,
        updated_at: now - 5_000,
        run_requested_at: None,
        run_note: None,
        last_seen_run_at: None,
        thread_chat_id: None,
        manual_chat_id: None,
        worktree_path: None,
        last_run: Some(p::RunRecord {
            at: now - 3_000,
            ended_at: Some(now - 1_000),
            outcome: RunOutcome::Done,
            summary: Some("Found 3 failing checks in billing.".into()),
            chat_id: None,
            manual: false,
        }),
        next_run_at: None,
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &routine.id,
            &routine,
            cypher_engine::RecordFields::All,
        )
        .unwrap();

    // Open a new topic from that standing routine without an explicit title, with an initial prompt.
    let seeded = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            from_routine_id: Some("r-digest".into()),
            prompt: Some("Let's fix check #1".into()),
            ..Default::default()
        })
        .await;
    assert_eq!(seeded.open_topic_count, 2);
    assert!(
        seeded
            .segment
            .title
            .as_deref()
            .is_some_and(|t| t.contains("Daily Digest")),
        "derived title should reference routine name: {:?}",
        seeded.segment.title
    );
    let posts = rig.posts(&seeded.chat_id);
    assert!(
        posts.iter().any(|(text, from)| {
            text.contains("Found 3 failing checks in billing.")
                && matches!(from, BotPost::Routine { routine_id, .. } if routine_id == "r-digest")
        }),
        "routine report post should seed the new topic: {posts:?}"
    );
    wait_for(
        || {
            rig.seen
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.chat_id == seeded.chat_id && s.prompt.contains("Let's fix check #1"))
        },
        "initial prompt dispatched in seeded topic",
    )
    .await;

    // Open additional topics up to and past OPEN_TOPICS_SOFT_CAP (5): soft warning, no hard block.
    for expected in 3..=p::OPEN_TOPICS_SOFT_CAP {
        let reply = rig
            .open_topic(p::OpenWorkspaceTopicRequest {
                bot_id: bot.id.clone(),
                title: Some(format!("Topic {expected}")),
                ..Default::default()
            })
            .await;
        assert_eq!(reply.open_topic_count, expected);
        assert!(
            reply.soft_cap_warning.is_none(),
            "at count {expected} <= cap, no warning"
        );
    }
    let over = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Topic Over Cap".into()),
            ..Default::default()
        })
        .await;
    assert_eq!(over.open_topic_count, p::OPEN_TOPICS_SOFT_CAP + 1);
    assert!(
        over.soft_cap_warning.is_some(),
        "exceeding soft cap should return warning without blocking creation"
    );

    rig.core.shutdown().await;
}

// ── 6. Per-Turn 1-Line Sibling Awareness Without Transcript Bloat ───────────

#[tokio::test(flavor = "multi_thread")]
async fn per_turn_sibling_awareness_injects_one_line_status_without_transcript_bloat() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, false).await;
    let topic_1 = bot.chat_id.clone();

    let topic_2 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Billing Fix".into()),
            ..Default::default()
        })
        .await
        .chat_id;

    // Hold a turn running in Topic 2 with secret transcript text that MUST NOT leak to Topic 1.
    let secret = "SECRET_SIBLING_TRANSCRIPT_PAYLOAD_XYZ";
    rig.send(&topic_2, &format!("{secret} [hold]"));
    wait_for(
        || support::status(&rig.core, &topic_2) == Some(SessionStatus::Working),
        "topic 2 working",
    )
    .await;

    // Send a turn in Topic 1 -> per-turn block should list `"Billing Fix" (Working)` on one line.
    rig.send(&topic_1, "check sibling status");
    let first_run = wait_for_some("topic 1 first run", || {
        rig.seen
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.chat_id == topic_1 && s.prompt.contains("check sibling status"))
            .cloned()
    })
    .await;
    let sibling_line = first_run
        .prompt
        .lines()
        .find(|line| line.starts_with("Open sibling topics:"))
        .unwrap_or_else(|| panic!("missing sibling awareness line in:\n{}", first_run.prompt));
    assert!(
        sibling_line.contains("\"Billing Fix\" (Working)"),
        "expected Working status in sibling line: {sibling_line}"
    );
    assert!(
        !first_run.prompt.contains(secret)
            && !first_run
                .system_prompt
                .as_deref()
                .unwrap_or_default()
                .contains(secret),
        "sibling transcript must NEVER leak into Topic 1"
    );

    // Wait for Topic 1 to finish, then release Topic 2 so it settles to Idle.
    wait_for(
        || support::status(&rig.core, &topic_1) == Some(SessionStatus::Idle),
        "topic 1 idle",
    )
    .await;
    rig.release_held(&topic_2);
    wait_for(
        || support::status(&rig.core, &topic_2) == Some(SessionStatus::Idle),
        "topic 2 idle",
    )
    .await;

    // Next turn in Topic 1 reflects the status transition `"Billing Fix" (Idle)`.
    rig.send(&topic_1, "check sibling after idle");
    let second_run = wait_for_some("topic 1 second run", || {
        rig.seen
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.chat_id == topic_1 && s.prompt.contains("check sibling after idle"))
            .cloned()
    })
    .await;
    let updated_line = second_run
        .prompt
        .lines()
        .find(|line| line.starts_with("Open sibling topics:"))
        .unwrap_or_else(|| panic!("missing updated sibling line in:\n{}", second_run.prompt));
    assert!(
        updated_line.contains("\"Billing Fix\" (Idle)"),
        "expected Idle status in sibling line: {updated_line}"
    );

    rig.core.shutdown().await;
}

// ── 7. Serialized `/workspace` Memory Write Mutex Across Concurrent Topics ──

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_workspace_memory_writes_serialize_without_lost_updates() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, false).await;
    let topic_1 = bot.chat_id.clone();
    let topic_2 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Memory Writer B".into()),
            ..Default::default()
        })
        .await
        .chat_id;

    let (init_res, init_err) = rig
        .memory_call(
            &topic_1,
            serde_json::json!({
                "command": "create",
                "path": "/workspace/MEMORY.md",
                "file_text": "# Shared Workspace Memory\n",
            }),
        )
        .await;
    assert!(!init_err, "seed MEMORY.md failed: {init_res}");

    // Launch 12 concurrent `/workspace/MEMORY.md` inserts from Topic 1 and Topic 2 simultaneously.
    let mut futs = Vec::new();
    for i in 0..6 {
        let client_a = cypher_rpc::memory_client(rig.core.rpc_service());
        let chat_a = topic_1.clone();
        futs.push(tokio::spawn(async move {
            client_a
                .call(
                    methods::MEMORY_TOOL,
                    serde_json::json!({
                        "chatId": chat_a,
                        "tool": "memory",
                        "args": {
                            "command": "insert",
                            "path": "/workspace/MEMORY.md",
                            "insert_line": 1,
                            "insert_text": format!("- topic1-entry-{i}"),
                        }
                    }),
                )
                .await
                .expect("topic 1 insert")
        }));
        let client_b = cypher_rpc::memory_client(rig.core.rpc_service());
        let chat_b = topic_2.clone();
        futs.push(tokio::spawn(async move {
            client_b
                .call(
                    methods::MEMORY_TOOL,
                    serde_json::json!({
                        "chatId": chat_b,
                        "tool": "memory",
                        "args": {
                            "command": "insert",
                            "path": "/workspace/MEMORY.md",
                            "insert_line": 1,
                            "insert_text": format!("- topic2-entry-{i}"),
                        }
                    }),
                )
                .await
                .expect("topic 2 insert")
        }));
    }
    for fut in futs {
        let reply = fut.await.unwrap();
        assert_ne!(
            reply["isError"].as_bool(),
            Some(true),
            "concurrent memory insert failed: {reply}"
        );
    }

    let (contents, is_err) = rig
        .memory_call(
            &topic_1,
            serde_json::json!({ "command": "view", "path": "/workspace/MEMORY.md" }),
        )
        .await;
    assert!(!is_err, "{contents}");
    for i in 0..6 {
        assert!(
            contents.contains(&format!("- topic1-entry-{i}")),
            "lost topic1-entry-{i} in:\n{contents}"
        );
        assert!(
            contents.contains(&format!("- topic2-entry-{i}")),
            "lost topic2-entry-{i} in:\n{contents}"
        );
    }

    rig.core.shutdown().await;
}

// ── 8. Direct-Work Checkout Write-Conflict Guard + Isolated Worktree ────────

#[tokio::test(flavor = "multi_thread")]
async fn direct_work_checkout_write_conflict_guard_provisions_isolated_worktree() {
    let rig = Rig::new().await;
    let runtime_dir = tempfile::tempdir().unwrap();
    rig.core
        .bots
        .set_pi_runtime(fake_runtime(runtime_dir.path(), true));

    let bot = rig.create_bot(true, false).await;
    let topic_1 = bot.chat_id.clone();
    let topic_2 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Topic Two".into()),
            ..Default::default()
        })
        .await
        .chat_id;

    let repo_canon = std::fs::canonicalize(&rig.repo_path).unwrap();
    let repo_str = repo_canon.to_string_lossy().to_string();

    // Topic 1 acquires a write lease on `repo` with a mutating write call.
    let t1_write = bot_tool(
        &rig.core,
        &topic_1,
        "direct_tool",
        serde_json::json!({ "tool": "write", "path": format!("{repo_str}/a.txt") }),
    )
    .await;
    assert_eq!(t1_write, "allow");

    // Read-only operations in Topic 2 on the same repo do NOT conflict.
    let t2_read = bot_tool(
        &rig.core,
        &topic_2,
        "direct_tool",
        serde_json::json!({ "tool": "read", "path": format!("{repo_str}/README.md") }),
    )
    .await;
    assert_eq!(t2_read, "allow", "read must not conflict with write lease");

    let t2_git_status = bot_tool(
        &rig.core,
        &topic_2,
        "direct_tool",
        serde_json::json!({ "tool": "bash", "command": format!("git -C {repo_str} status") }),
    )
    .await;
    assert_eq!(
        t2_git_status, "allow",
        "read-only git status must not conflict"
    );

    // Topic 2 attempts a mutating write to `repo` while Topic 1 holds the lease ->
    // conflict guard auto-provisions an isolated linked worktree for Topic 2!
    let t2_conflict = bot_tool(
        &rig.core,
        &topic_2,
        "direct_tool",
        serde_json::json!({ "tool": "write", "path": format!("{repo_str}/b.txt") }),
    )
    .await;
    assert_ne!(
        t2_conflict, "allow",
        "conflicting write to main checkout must redirect"
    );
    assert!(
        t2_conflict.contains("isolated git worktree"),
        "redirect message should explain isolated worktree: {t2_conflict}"
    );

    // Verify `BotSegment.worktree_path` was recorded and is a real linked git worktree of `repo`.
    let seg_2 = rig.segment(&topic_2).expect("topic 2 segment");
    let wt_path = seg_2
        .worktree_path
        .as_deref()
        .expect("BotSegment.worktree_path should be recorded on conflict");
    assert_ne!(Path::new(wt_path), repo_canon.as_path());
    assert!(
        Path::new(wt_path).is_dir(),
        "worktree dir must exist on disk"
    );
    assert!(
        Path::new(wt_path).join(".git").is_file(),
        "linked worktree must have a .git pointer file"
    );
    assert!(
        t2_conflict.contains(wt_path),
        "redirect names worktree path"
    );

    // Topic 2 received a clear notice in its transcript explaining the isolated worktree.
    let entries_2 = support::entries(&rig.core, &topic_2);
    assert!(
        entries_2.iter().any(|e| {
            e.parts.iter().any(|part| match part {
                MessagePart::Text { text, .. } => {
                    text.contains("isolated git worktree") && text.contains(wt_path)
                }
                _ => false,
            })
        }),
        "expected isolated worktree notice in Topic 2 transcript: {entries_2:?}"
    );

    // Activity log recorded `WorktreeCreated`.
    assert!(
        rig.core
            .workspace
            .read_bot_records()
            .activity
            .iter()
            .any(|a| a.bot_id == bot.id
                && a.kind == ActivityKind::WorktreeCreated
                && a.chat_id.as_deref() == Some(topic_2.as_str())),
        "expected WorktreeCreated activity for Topic 2"
    );

    // Topic 2's workspace roots (`bot_env` and `ListChatFileRoots`) now route `sp-repo` to `wt_path`,
    // while Topic 1 still routes `sp-repo` to `repo_canon`.
    let chat_1 = rig.core.workspace.chat(&topic_1).unwrap().unwrap();
    let chat_2 = rig.core.workspace.chat(&topic_2).unwrap().unwrap();
    let env_1 = cypher_engine::bots::profile::bot_env(&rig.core.workspace, &chat_1).unwrap();
    let env_2 = cypher_engine::bots::profile::bot_env(&rig.core.workspace, &chat_2).unwrap();
    assert_eq!(env_1.workspace_roots, vec![repo_str.clone()]);
    assert_eq!(env_2.workspace_roots, vec![wt_path.to_string()]);

    let roots_2 = rig.list_file_roots(&topic_2).await;
    let sp_root_2 = roots_2
        .iter()
        .find(|r| r.space_id.as_deref() == Some("sp-repo"))
        .expect("sp-repo root for topic 2");
    assert_eq!(sp_root_2.path, wt_path);

    // Retrying Topic 2's write in its assigned isolated worktree succeeds (`allow`)!
    let t2_wt_write = bot_tool(
        &rig.core,
        &topic_2,
        "direct_tool",
        serde_json::json!({ "tool": "write", "path": format!("{wt_path}/b.txt") }),
    )
    .await;
    assert_eq!(t2_wt_write, "allow");

    // Releasing Topic 1's lease (by archiving Topic 1) lets a new Topic 3 write to `repo` directly
    // without provisioning another worktree!
    rig.archive_topic(&bot.id, &topic_1).await;
    let topic_3 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Topic Three".into()),
            ..Default::default()
        })
        .await
        .chat_id;
    let t3_write = bot_tool(
        &rig.core,
        &topic_3,
        "direct_tool",
        serde_json::json!({ "tool": "write", "path": format!("{repo_str}/c.txt") }),
    )
    .await;
    assert_eq!(
        t3_write, "allow",
        "archived topic 1 should have released its lease"
    );
    assert_eq!(rig.segment(&topic_3).unwrap().worktree_path, None);

    // Also verify `release_write_leases` (triggered on TurnEvent::End) frees the lease for Topic 4.
    let topic_4 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Topic Four".into()),
            ..Default::default()
        })
        .await
        .chat_id;
    rig.core.bots.release_write_leases(&topic_3);
    let t4_write = bot_tool(
        &rig.core,
        &topic_4,
        "direct_tool",
        serde_json::json!({ "tool": "write", "path": format!("{repo_str}/d.txt") }),
    )
    .await;
    assert_eq!(
        t4_write, "allow",
        "turn-end lease release lets Topic 4 write without conflict"
    );

    rig.core.shutdown().await;
}

// ── 8. Size rollover continues a parallel topic in-place ────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn size_rollover_continues_parallel_topic_in_place_without_hijacking_focus() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, false).await;
    let topic_1 = bot.chat_id.clone();

    let topic_2 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Billing latency".into()),
            ..Default::default()
        })
        .await
        .chat_id;

    // Keep Topic 1 as the focused primary topic while Topic 2 grows past HARD_BYTES.
    rig.focus_topic(&bot.id, &topic_1).await;
    assert_eq!(rig.bot(&bot.id).chat_id, topic_1);

    let now = p::now_ms();
    // Attach a live Work (with a backing Working thread row so background
    // `work_host` keeps it genuinely Running) and an enabled topic-scoped
    // Routine to Topic 2.
    let work_thread = "thread-w-t2-size";
    rig.core
        .workspace
        .import_chat_row(&p::Chat {
            id: work_thread.into(),
            device_id: rig.core.device_id.clone(),
            title: Some("Work thread".into()),
            archived: false,
            pinned: false,
            cwd: Some("/tmp".into()),
            branch: None,
            checkout_id: None,
            config: None,
            last_message_preview: None,
            last_message_at: None,
            created_at: chrono::Utc::now(),
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            last_seen_at: Some(chrono::Utc::now()),
            room_gen: Some(2),
            child: None,
            bot: Some(p::BotChat::thread(
                &bot.id,
                p::BotOrigin::Owner,
                BotThread::Work {
                    work_id: "w-t2-size".into(),
                },
            )),
            memory: None,
            started_by: None,
            runtime: None,
            encryption: None,
        })
        .unwrap();
    rig.core.workspace.record_session(&p::Session {
        chat_id: work_thread.into(),
        device_id: rig.core.device_id.clone(),
        status: SessionStatus::Working,
        started_at: Some(chrono::Utc::now()),
        updated_at: chrono::Utc::now(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: None,
    });
    let live_work = BotWork {
        id: "w-t2-size".into(),
        bot_id: bot.id.clone(),
        kind: cypher_proto::WorkKind::Orchestrate,
        context_entry_id: None,
        worktree: None,
        title: "Add Redis read-through cache".into(),
        instruction: "cache".into(),
        summary: None,
        steps: Vec::new(),
        state: WorkState::Running,
        chat_id: topic_2.clone(),
        tool_call_id: None,
        thread_chat_id: Some(work_thread.into()),
        created_at: now,
        started_at: Some(now),
        ended_at: None,
        result: None,
        decision: None,
        stop_requested_at: None,
        notify: false,
        time_limit_minutes: None,
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: None,
        result_rev: None,
        level: None,
        proposed_level: None,
        level_quote: None,
        applied_level: None,
        last_seen_at: None,
        steered: Vec::new(),
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &live_work.id,
            &live_work,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    let scoped_routine = BotRoutine {
        id: "r-t2-size".into(),
        bot_id: bot.id.clone(),
        name: "Watch billing p99".into(),
        prompt: "watch".into(),
        target: p::RoutineTarget::Workspace,
        model: None,
        thinking: None,
        fast: None,
        schedule: p::Schedule::Manual,
        enabled: true,
        write_notes: false,
        work_directly: false,
        worktree_path: None,
        topic_chat_id: Some(topic_2.clone()),
        created_at: now,
        updated_at: now,
        run_requested_at: None,
        run_note: None,
        thread_chat_id: None,
        manual_chat_id: None,
        last_run: None,
        last_seen_run_at: None,
        next_run_at: None,
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &scoped_routine.id,
            &scoped_routine,
            cypher_engine::RecordFields::All,
        )
        .unwrap();

    // Push incompressible payload into Topic 2 to exceed SOFT_BYTES (1 MiB) +
    // a recognizable final turn for the tail handoff check.
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut chunk = String::with_capacity(256 * 1024);
    for _ in 0..(256 * 1024) {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        chunk.push((b'!' + ((state >> 56) as u8 % 94)) as char);
    }
    for i in 0..6 {
        push_owner_message(
            &rig.core,
            &topic_2,
            &format!("u-big-{i}"),
            &chunk,
            now + i * 100,
        );
    }
    push_owner_message(
        &rig.core,
        &topic_2,
        "u-tail-marker-soft",
        "KEEP_BILLING_TAIL_MARKER",
        now + 1_000,
    );

    // 1. While `live_work` is `WorkState::Running`, SOFT cap must NOT auto-close Topic 2.
    rig.core
        .bots
        .topics_tick_at(now + 1_000 + p::SOFT_QUIET_MS + 60_000)
        .await;
    assert_eq!(
        rig.segment(&topic_2).unwrap().state,
        SegmentState::Open,
        "running Work must block Size (soft cap) rollover"
    );
    assert_eq!(rig.segment(&topic_2).unwrap().next, None);

    // 2. Push past HARD_BYTES (4 MiB) too: while `live_work` is still Running,
    //    HARD cap must ALSO NOT auto-close Topic 2.
    for i in 6..20 {
        push_owner_message(
            &rig.core,
            &topic_2,
            &format!("u-big-{i}"),
            &chunk,
            now + 1_100 + i * 10,
        );
    }
    push_owner_message(
        &rig.core,
        &topic_2,
        "u-tail-marker",
        "KEEP_BILLING_TAIL_MARKER",
        now + 2_000,
    );
    rig.core.bots.topics_tick_at(now + 2_000).await;
    assert_eq!(
        rig.segment(&topic_2).unwrap().state,
        SegmentState::Open,
        "running Work must block Size (hard cap) rollover"
    );
    assert_eq!(rig.segment(&topic_2).unwrap().next, None);

    // 3. Once the Work and its thread finish, the idle `enabled` routine does
    //    NOT block Size rollover: ticking rolls Topic 2 in-place, carrying
    //    forward its title, idle enabled routine, and tail context without
    //    hijacking focus.
    rig.core.workspace.record_session(&p::Session {
        chat_id: work_thread.into(),
        device_id: rig.core.device_id.clone(),
        status: SessionStatus::Idle,
        started_at: None,
        updated_at: chrono::Utc::now(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: None,
    });
    let mut finished_work = live_work.clone();
    finished_work.state = WorkState::Done;
    finished_work.ended_at = Some(now + 2_500);
    finished_work.result = Some("Cache deployed".into());
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &finished_work.id,
            &finished_work,
            cypher_engine::RecordFields::All,
        )
        .unwrap();

    rig.core
        .bots
        .topics_tick_at(now + 2_500 + p::SOFT_QUIET_MS + 60_000)
        .await;

    let old_seg = rig.segment(&topic_2).expect("old topic 2 segment");
    assert_eq!(old_seg.state, SegmentState::Closed);
    let topic_2_next = old_seg
        .next
        .clone()
        .expect("Size rollover must open a continuation segment instead of dropping the topic");
    let next_seg = rig
        .segment(&topic_2_next)
        .expect("continuation segment exists");
    assert_eq!(next_seg.state, SegmentState::Open);
    assert_eq!(next_seg.reason, p::SegmentReason::Size);
    assert_eq!(
        next_seg.title.as_deref(),
        Some("Billing latency"),
        "Size rollover carries the topic title forward"
    );

    // Topic 1 stays primary (no focus hijacking) and both Topic 1 and Topic 2's
    // continuation remain open.
    assert_eq!(rig.bot(&bot.id).chat_id, topic_1);
    let open_ids: Vec<String> = p::all_open_topics(&rig.segments(&bot.id), &bot.id)
        .into_iter()
        .map(|s| s.chat_id.clone())
        .collect();
    assert!(open_ids.contains(&topic_1));
    assert!(open_ids.contains(&topic_2_next));
    assert_eq!(open_ids.len(), 2);

    // Finished Work stays on its original topic while the idle `enabled`
    // topic-scoped Routine carried forward to the continuation (NOT promoted
    // away to standing).
    let work_after: BotWork = rig
        .core
        .workspace
        .record(p::KIND_BOT_WORK, &live_work.id)
        .unwrap();
    assert_eq!(work_after.chat_id, topic_2);
    assert_eq!(
        rig.routine(&scoped_routine.id).topic_chat_id.as_deref(),
        Some(topic_2_next.as_str()),
        "Size rollover keeps topic-scoped routines attached to the continuing topic"
    );

    // Tail handoff carried recent turns into the continuation's first turn prompt.
    rig.send(&topic_2_next, "continue billing");
    let first = wait_for_some("continuation first turn", || {
        rig.seen
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.chat_id == topic_2_next && s.prompt.contains("continue billing"))
            .cloned()
    })
    .await;
    assert!(
        first.prompt.contains("KEEP_BILLING_TAIL_MARKER"),
        "expected recent turn tail in continuation first turn prompt: {}",
        first.prompt
    );

    rig.core.shutdown().await;
}

fn push_incompressible(core: &EngineCore, chat_id: &str, prefix: &str, chunks: i64, start_at: i64) {
    let mut state: u64 = 0x517c_c1b7_2722_0a95;
    let mut chunk = String::with_capacity(256 * 1024);
    for _ in 0..(256 * 1024) {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        chunk.push((b'!' + ((state >> 56) as u8 % 94)) as char);
    }
    for i in 0..chunks {
        push_owner_message(
            core,
            chat_id,
            &format!("{prefix}-{i}"),
            &chunk,
            start_at + i * 10,
        );
    }
}

fn make_work(
    id: &str,
    bot_id: &str,
    chat_id: &str,
    kind: p::WorkKind,
    state: WorkState,
    now: i64,
) -> BotWork {
    BotWork {
        id: id.into(),
        bot_id: bot_id.into(),
        kind,
        context_entry_id: None,
        worktree: None,
        title: format!("Work {id}"),
        instruction: "run".into(),
        summary: None,
        steps: Vec::new(),
        state,
        chat_id: chat_id.into(),
        tool_call_id: None,
        thread_chat_id: None,
        created_at: now,
        started_at: (state != WorkState::Proposed).then_some(now),
        ended_at: None,
        result: None,
        decision: None,
        stop_requested_at: None,
        notify: false,
        time_limit_minutes: None,
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: None,
        result_rev: None,
        level: None,
        proposed_level: None,
        level_quote: None,
        applied_level: None,
        last_seen_at: None,
        steered: Vec::new(),
    }
}

fn make_topic_routine(
    id: &str,
    bot_id: &str,
    topic_chat_id: &str,
    enabled: bool,
    now: i64,
) -> BotRoutine {
    BotRoutine {
        id: id.into(),
        bot_id: bot_id.into(),
        name: format!("Routine {id}"),
        prompt: "check".into(),
        target: p::RoutineTarget::Workspace,
        model: None,
        thinking: None,
        fast: None,
        schedule: p::Schedule::Manual,
        enabled,
        write_notes: false,
        work_directly: false,
        worktree_path: None,
        topic_chat_id: Some(topic_chat_id.into()),
        created_at: now,
        updated_at: now,
        run_requested_at: None,
        run_note: None,
        thread_chat_id: None,
        manual_chat_id: None,
        last_run: None,
        last_seen_run_at: None,
        next_run_at: None,
    }
}

// ── 9. Active Work / Routine / Approval Auto-Close Protection ───────────────

#[tokio::test(flavor = "multi_thread")]
async fn running_delegate_and_orchestrate_work_block_size_and_idle_auto_close() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, true).await;
    let topic_1 = bot.chat_id.clone();
    rig.core
        .workspace
        .update_bot(
            &bot.id,
            &cypher_doc::BotUpdate {
                topics: Some(p::TopicSettings { idle_minutes: 360 }),
                ..Default::default()
            },
        )
        .unwrap();

    for (label, kind) in [
        ("delegate", p::WorkKind::Delegate),
        ("orchestrate", p::WorkKind::Orchestrate),
    ] {
        let topic = rig
            .open_topic(p::OpenWorkspaceTopicRequest {
                bot_id: bot.id.clone(),
                title: Some(format!("Work {label}")),
                ..Default::default()
            })
            .await
            .chat_id;
        rig.focus_topic(&bot.id, &topic_1).await;

        let now = p::now_ms();
        // Enough owner messages for Idle AND > SOFT_BYTES for Size soft cap.
        push_incompressible(&rig.core, &topic, &format!("soft-{label}"), 6, now);

        let worker_chat = format!("worker-{label}");
        let thread_chat = format!("thread-{label}");
        let import_child_chat = |cid: &str, bot_marker: Option<p::BotChat>| {
            rig.core
                .workspace
                .import_chat_row(&p::Chat {
                    id: cid.into(),
                    device_id: rig.core.device_id.clone(),
                    title: Some(format!("Session {cid}")),
                    archived: false,
                    pinned: false,
                    cwd: Some("/tmp".into()),
                    branch: None,
                    checkout_id: None,
                    config: None,
                    last_message_preview: None,
                    last_message_at: None,
                    created_at: chrono::Utc::now(),
                    harness_session_id: None,
                    harness_session_cwd: None,
                    space_id: Some("sp-repo".into()),
                    last_seen_at: Some(chrono::Utc::now()),
                    room_gen: Some(2),
                    child: None,
                    bot: bot_marker,
                    memory: None,
                    started_by: None,
                    runtime: None,
                    encryption: None,
                })
                .unwrap();
        };
        let set_session_status = |cid: &str, status: SessionStatus| {
            rig.core.workspace.record_session(&p::Session {
                chat_id: cid.into(),
                device_id: rig.core.device_id.clone(),
                status,
                started_at: (status == SessionStatus::Working).then_some(chrono::Utc::now()),
                updated_at: chrono::Utc::now(),
                subagents: Vec::new(),
                context_usage: None,
                throughput: None,
                recovery: None,
                progress: None,
                notice: None,
                asking: None,
            });
        };

        import_child_chat(&worker_chat, None);
        set_session_status(&worker_chat, SessionStatus::Working);
        if kind == p::WorkKind::Orchestrate {
            import_child_chat(
                &thread_chat,
                Some(p::BotChat::thread(
                    &bot.id,
                    p::BotOrigin::Owner,
                    BotThread::Work {
                        work_id: format!("w-{label}"),
                    },
                )),
            );
            set_session_status(&thread_chat, SessionStatus::Working);
        }

        let mut work = make_work(
            &format!("w-{label}"),
            &bot.id,
            &topic,
            kind,
            WorkState::Running,
            now,
        );
        if kind == p::WorkKind::Orchestrate {
            work.thread_chat_id = Some(thread_chat.clone());
        }
        work.steps = vec![p::WorkStep {
            id: format!("step-{label}"),
            title: "Run".into(),
            project: None,
            detail: None,
            state: p::StepState::Running,
            sessions: vec![worker_chat.clone()],
            note: None,
            started_at: Some(now),
            ended_at: None,
            session_choice: Default::default(),
        }];
        rig.core
            .workspace
            .put_record(
                p::KIND_BOT_WORK,
                &work.id,
                &work,
                cypher_engine::RecordFields::All,
            )
            .unwrap();

        // Soft Size cap + Idle window (7 h > 6 h): must stay Open.
        rig.core
            .bots
            .topics_tick_at(now + p::SOFT_QUIET_MS + 60_000)
            .await;
        assert_eq!(
            rig.segment(&topic).unwrap().state,
            SegmentState::Open,
            "{label} Running work must block Size soft cap"
        );
        rig.core.bots.topics_tick_at(now + 7 * H).await;
        assert_eq!(
            rig.segment(&topic).unwrap().state,
            SegmentState::Open,
            "{label} Running work must block Idle archive"
        );

        // Push past HARD_BYTES (4 MiB): hard cap must ALSO stay blocked.
        push_incompressible(&rig.core, &topic, &format!("hard-{label}"), 14, now + 1_000);
        rig.core.bots.topics_tick_at(now + 2_000).await;
        assert_eq!(
            rig.segment(&topic).unwrap().state,
            SegmentState::Open,
            "{label} Running work must block Size hard cap"
        );

        // Mark work Done+seen (and coordinator thread idle), but keep its worker
        // session in `plan_chat_ids()` Working -> still blocked!
        if kind == p::WorkKind::Orchestrate {
            set_session_status(&thread_chat, SessionStatus::Idle);
        }
        work.state = WorkState::Done;
        work.ended_at = Some(now + 2_100);
        work.last_seen_at = Some(now + 2_200);
        work.steps[0].state = p::StepState::Done;
        rig.core
            .workspace
            .put_record(
                p::KIND_BOT_WORK,
                &work.id,
                &work,
                cypher_engine::RecordFields::All,
            )
            .unwrap();
        rig.core.bots.topics_tick_at(now + 7 * H).await;
        assert_eq!(
            rig.segment(&topic).unwrap().state,
            SegmentState::Open,
            "{label} working child session must still block auto-close"
        );

        // Once the worker session settles to Idle, Size rollover proceeds.
        set_session_status(&worker_chat, SessionStatus::Idle);
        rig.core.bots.topics_tick_at(now + 2_500).await;
        assert_eq!(
            rig.segment(&topic).unwrap().state,
            SegmentState::Closed,
            "{label} topic should roll over once Work and worker session finish"
        );
        // Archive the continuation so the next loop starts cleanly.
        let cont = rig.segment(&topic).unwrap().next.unwrap();
        rig.archive_topic(&bot.id, &cont).await;
    }

    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn proposed_work_and_pending_approval_block_size_auto_close() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, true).await;
    let topic_1 = bot.chat_id.clone();

    let topic_2 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Approvals Guard".into()),
            ..Default::default()
        })
        .await
        .chat_id;
    rig.focus_topic(&bot.id, &topic_1).await;

    let now = p::now_ms();
    // Exceed HARD_BYTES (covers both soft and hard Size thresholds).
    push_incompressible(&rig.core, &topic_2, "ap-big", 20, now);

    // 1. Proposed Work awaiting approval blocks Size (both soft & hard).
    let mut proposed = make_work(
        "w-proposed",
        &bot.id,
        &topic_2,
        p::WorkKind::Orchestrate,
        WorkState::Proposed,
        now,
    );
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &proposed.id,
            &proposed,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    rig.core
        .bots
        .topics_tick_at(now + p::SOFT_QUIET_MS + 60_000)
        .await;
    assert_eq!(
        rig.segment(&topic_2).unwrap().state,
        SegmentState::Open,
        "Proposed work awaiting approval must block Size auto-close"
    );

    // Cancel the proposed work and attach a pending BotApproval instead.
    proposed.state = WorkState::Cancelled;
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &proposed.id,
            &proposed,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    let mut approval = p::BotApproval {
        id: "ap-topic-2".into(),
        bot_id: bot.id.clone(),
        thread_chat_id: topic_2.clone(),
        work_id: None,
        action: "Publish release".into(),
        reason: "Needs owner confirmation".into(),
        created_at: now,
        state: p::ApprovalState::Pending,
        decision: None,
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_APPROVALS,
            &approval.id,
            &approval,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    rig.core
        .bots
        .topics_tick_at(now + p::SOFT_QUIET_MS + 120_000)
        .await;
    assert_eq!(
        rig.segment(&topic_2).unwrap().state,
        SegmentState::Open,
        "Pending BotApproval on topic must block Size auto-close"
    );

    // Resolve the approval -> Size rollover now fires cleanly.
    approval.state = p::ApprovalState::Approved;
    approval.decision = Some(p::PlanDecision {
        approve: true,
        at: now + 5_000,
    });
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_APPROVALS,
            &approval.id,
            &approval,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    rig.core
        .bots
        .topics_tick_at(now + p::SOFT_QUIET_MS + 180_000)
        .await;
    assert_eq!(
        rig.segment(&topic_2).unwrap().state,
        SegmentState::Closed,
        "Size rollover must resume once pending approval resolves"
    );
    assert!(rig.segment(&topic_2).unwrap().next.is_some());

    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn running_and_requested_topic_routine_block_size_and_idle_auto_close() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, false).await;
    let topic_1 = bot.chat_id.clone();
    rig.core
        .workspace
        .update_bot(
            &bot.id,
            &cypher_doc::BotUpdate {
                topics: Some(p::TopicSettings { idle_minutes: 360 }),
                ..Default::default()
            },
        )
        .unwrap();

    // Part A: Idle auto-archive blocked by Running and run_requested_at, then recovers.
    let topic_idle = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Idle Routine Guard".into()),
            ..Default::default()
        })
        .await
        .chat_id;
    rig.focus_topic(&bot.id, &topic_1).await;

    let t0 = p::now_ms();
    for i in 0..p::IDLE_MIN_OWNER_MESSAGES {
        push_owner_message(
            &rig.core,
            &topic_idle,
            &format!("idle-u-{i}"),
            &format!("msg {i}"),
            t0 + i64::from(i) * 100,
        );
    }

    // Disabled routine (so idle `enabled` alone wouldn't protect it) with `RunOutcome::Running`.
    let r_idle_chat = "r-idle-thread";
    rig.core
        .workspace
        .import_chat_row(&p::Chat {
            id: r_idle_chat.into(),
            device_id: rig.core.device_id.clone(),
            title: Some("Idle routine thread".into()),
            archived: false,
            pinned: false,
            cwd: Some("/tmp".into()),
            branch: None,
            checkout_id: None,
            config: None,
            last_message_preview: None,
            last_message_at: None,
            created_at: chrono::Utc::now(),
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            last_seen_at: Some(chrono::Utc::now()),
            room_gen: Some(2),
            child: None,
            bot: Some(p::BotChat::thread(
                &bot.id,
                p::BotOrigin::Routine,
                BotThread::Routine {
                    routine_id: "r-idle-guard".into(),
                },
            )),
            memory: None,
            started_by: None,
            runtime: None,
            encryption: None,
        })
        .unwrap();
    rig.core.workspace.record_session(&p::Session {
        chat_id: r_idle_chat.into(),
        device_id: rig.core.device_id.clone(),
        status: SessionStatus::Working,
        started_at: Some(chrono::Utc::now()),
        updated_at: chrono::Utc::now(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: None,
    });
    let mut r_idle = make_topic_routine("r-idle-guard", &bot.id, &topic_idle, false, t0);
    r_idle.prompt = "check [hold]".into();
    r_idle.thread_chat_id = Some(r_idle_chat.into());
    r_idle.last_run = Some(p::RunRecord {
        at: t0,
        ended_at: None,
        outcome: RunOutcome::Running,
        summary: None,
        chat_id: Some(r_idle_chat.into()),
        manual: true,
    });
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &r_idle.id,
            &r_idle,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    rig.core.bots.topics_tick_at(t0 + 7 * H).await;
    assert_eq!(
        rig.segment(&topic_idle).unwrap().state,
        SegmentState::Open,
        "Running topic routine must block Idle archive"
    );

    // Finish that run and idle its thread, then set an unconsumed
    // `run_requested_at` -> still blocks Idle.
    rig.core.workspace.record_session(&p::Session {
        chat_id: r_idle_chat.into(),
        device_id: rig.core.device_id.clone(),
        status: SessionStatus::Idle,
        started_at: None,
        updated_at: chrono::Utc::now(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: None,
    });
    r_idle.last_run = Some(p::RunRecord {
        at: t0,
        ended_at: Some(t0 + 2_000),
        outcome: RunOutcome::Done,
        summary: Some("ok".into()),
        chat_id: Some(r_idle_chat.into()),
        manual: true,
    });
    r_idle.run_requested_at = Some(t0 + 3_000);
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &r_idle.id,
            &r_idle,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    rig.core.bots.topics_tick_at(t0 + 7 * H).await;
    assert_eq!(
        rig.segment(&topic_idle).unwrap().state,
        SegmentState::Open,
        "Unconsumed run_requested_at must block Idle archive"
    );

    // Consume `run_requested_at` with a finished run -> Idle archive now closes topic_idle!
    r_idle.last_run = Some(p::RunRecord {
        at: t0 + 3_500,
        ended_at: Some(t0 + 4_000),
        outcome: RunOutcome::Done,
        summary: Some("done".into()),
        chat_id: Some(r_idle_chat.into()),
        manual: true,
    });
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &r_idle.id,
            &r_idle,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    // Release any manual run if the scheduler happened to pick it up before our overwrite.
    if let Some(manual_id) = rig.routine(&r_idle.id).manual_chat_id {
        rig.release_held(&manual_id);
        wait_for(
            || support::status(&rig.core, &manual_id) != Some(SessionStatus::Working),
            "manual routine run settled",
        )
        .await;
    }
    rig.core.bots.topics_tick_at(t0 + 7 * H).await;
    assert_eq!(
        rig.segment(&topic_idle).unwrap().state,
        SegmentState::Closed,
        "Idle archive must resume once routine run completes"
    );

    // Part B: Size (soft & hard) blocked by Running and run_requested_at, then recovers
    // while carrying an enabled idle routine forward.
    let topic_size = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Size Routine Guard".into()),
            ..Default::default()
        })
        .await
        .chat_id;
    rig.focus_topic(&bot.id, &topic_1).await;

    let t1 = p::now_ms();
    push_incompressible(&rig.core, &topic_size, "r-size-big", 20, t1);

    let r_size_chat = "r-size-thread";
    rig.core
        .workspace
        .import_chat_row(&p::Chat {
            id: r_size_chat.into(),
            device_id: rig.core.device_id.clone(),
            title: Some("Size routine thread".into()),
            archived: false,
            pinned: false,
            cwd: Some("/tmp".into()),
            branch: None,
            checkout_id: None,
            config: None,
            last_message_preview: None,
            last_message_at: None,
            created_at: chrono::Utc::now(),
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            last_seen_at: Some(chrono::Utc::now()),
            room_gen: Some(2),
            child: None,
            bot: Some(p::BotChat::thread(
                &bot.id,
                p::BotOrigin::Routine,
                BotThread::Routine {
                    routine_id: "r-size-guard".into(),
                },
            )),
            memory: None,
            started_by: None,
            runtime: None,
            encryption: None,
        })
        .unwrap();

    let mut r_size = make_topic_routine("r-size-guard", &bot.id, &topic_size, true, t1);
    r_size.prompt = "check [hold]".into();
    r_size.thread_chat_id = Some(r_size_chat.into());
    r_size.run_requested_at = Some(t1 + 1_000);
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &r_size.id,
            &r_size,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    rig.core
        .bots
        .topics_tick_at(t1 + p::SOFT_QUIET_MS + 60_000)
        .await;
    assert_eq!(
        rig.segment(&topic_size).unwrap().state,
        SegmentState::Open,
        "Pending run_requested_at must block Size auto-close"
    );

    // Start the run (`RunOutcome::Running`): still blocks Size!
    rig.core.workspace.record_session(&p::Session {
        chat_id: r_size_chat.into(),
        device_id: rig.core.device_id.clone(),
        status: SessionStatus::Working,
        started_at: Some(chrono::Utc::now()),
        updated_at: chrono::Utc::now(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: None,
    });
    r_size.last_run = Some(p::RunRecord {
        at: t1 + 1_500,
        ended_at: None,
        outcome: RunOutcome::Running,
        summary: None,
        chat_id: Some(r_size_chat.into()),
        manual: true,
    });
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &r_size.id,
            &r_size,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    rig.core
        .bots
        .topics_tick_at(t1 + p::SOFT_QUIET_MS + 120_000)
        .await;
    assert_eq!(
        rig.segment(&topic_size).unwrap().state,
        SegmentState::Open,
        "Running topic routine must block Size auto-close"
    );

    // Finish the run (still enabled, now idle): Size rollover proceeds and
    // keeps the enabled routine attached to the continuation segment.
    rig.core.workspace.record_session(&p::Session {
        chat_id: r_size_chat.into(),
        device_id: rig.core.device_id.clone(),
        status: SessionStatus::Idle,
        started_at: None,
        updated_at: chrono::Utc::now(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: None,
    });
    r_size.last_run = Some(p::RunRecord {
        at: t1 + 1_500,
        ended_at: Some(t1 + 2_000),
        outcome: RunOutcome::Done,
        summary: Some("ok".into()),
        chat_id: Some(r_size_chat.into()),
        manual: true,
    });
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &r_size.id,
            &r_size,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    if let Some(manual_id) = rig.routine(&r_size.id).manual_chat_id {
        rig.release_held(&manual_id);
        wait_for(
            || support::status(&rig.core, &manual_id) != Some(SessionStatus::Working),
            "manual size routine run settled",
        )
        .await;
    }
    rig.core
        .bots
        .topics_tick_at(t1 + p::SOFT_QUIET_MS + 180_000)
        .await;
    let old_seg = rig.segment(&topic_size).unwrap();
    assert_eq!(
        old_seg.state,
        SegmentState::Closed,
        "Size rollover must resume once topic routine finishes"
    );
    let cont = old_seg.next.expect("continuation topic");
    assert_eq!(
        rig.routine(&r_size.id).topic_chat_id.as_deref(),
        Some(cont.as_str()),
        "Enabled idle routine carries forward to Size continuation"
    );

    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn owner_topic_command_still_rolls_and_migrates_running_work() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, true).await;
    let topic_1 = bot.chat_id.clone();

    // Give Topic 1 a real owner turn so `/topic` has content to close.
    rig.send(&topic_1, "working on migration");
    wait_for(
        || support::status(&rig.core, &topic_1) == Some(SessionStatus::Idle),
        "initial turn settled",
    )
    .await;

    // Attach a genuinely running Work (with a Working coordinator thread row so
    // background `work_host` does not settle it early) + plan body to Topic 1.
    let now = p::now_ms();
    let work_thread = "thread-w-owner-roll";
    rig.core
        .workspace
        .import_chat_row(&p::Chat {
            id: work_thread.into(),
            device_id: rig.core.device_id.clone(),
            title: Some("Owner roll work thread".into()),
            archived: false,
            pinned: false,
            cwd: Some("/tmp".into()),
            branch: None,
            checkout_id: None,
            config: None,
            last_message_preview: None,
            last_message_at: None,
            created_at: chrono::Utc::now(),
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            last_seen_at: Some(chrono::Utc::now()),
            room_gen: Some(2),
            child: None,
            bot: Some(p::BotChat::thread(
                &bot.id,
                p::BotOrigin::Owner,
                BotThread::Work {
                    work_id: "w-owner-roll".into(),
                },
            )),
            memory: None,
            started_by: None,
            runtime: None,
            encryption: None,
        })
        .unwrap();
    rig.core.workspace.record_session(&p::Session {
        chat_id: work_thread.into(),
        device_id: rig.core.device_id.clone(),
        status: SessionStatus::Working,
        started_at: Some(chrono::Utc::now()),
        updated_at: chrono::Utc::now(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: None,
    });
    let mut running_work = make_work(
        "w-owner-roll",
        &bot.id,
        &topic_1,
        p::WorkKind::Orchestrate,
        WorkState::Running,
        now,
    );
    running_work.thread_chat_id = Some(work_thread.into());
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &running_work.id,
            &running_work,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    let plan_body = p::PlanBody::new("Detailed running plan body".into(), Default::default(), now);
    rig.core
        .doc_host
        .open(&topic_1)
        .unwrap()
        .doc()
        .put_plan_body(&running_work.id, &plan_body)
        .unwrap();

    // Explicit `/topic` (`SegmentReason::Owner`) is NOT blocked by running Work.
    rig.core.bots.hold_topics_host(false);
    rig.send(&topic_1, "/topic");
    wait_for(
        || rig.bot(&bot.id).chat_id != topic_1,
        "explicit /topic rolls over even with running Work",
    )
    .await;
    let new_topic = rig.bot(&bot.id).chat_id;
    assert_eq!(rig.segment(&topic_1).unwrap().state, SegmentState::Closed);
    let new_seg = rig.segment(&new_topic).unwrap();
    assert_eq!(new_seg.state, SegmentState::Open);
    assert_eq!(new_seg.reason, p::SegmentReason::Owner);

    // Running Work and its plan body migrated to the new topic.
    let moved: BotWork = rig
        .core
        .workspace
        .record(p::KIND_BOT_WORK, &running_work.id)
        .unwrap();
    assert_eq!(moved.state, WorkState::Running);
    assert_eq!(moved.chat_id, new_topic);
    let body = rig
        .core
        .doc_host
        .open(&new_topic)
        .unwrap()
        .doc()
        .plan_body(&running_work.id);
    assert_eq!(
        body.and_then(|b| b.plan).map(|p| p.instruction).as_deref(),
        Some("Detailed running plan body")
    );

    rig.core.shutdown().await;
}

/// Opening a parallel topic with an explicit GPT (or Claude subscription) model
/// while the primary topic runs on Antigravity clears the copied `runtime`
/// marker and dispatches the new topic's initial prompt onto Pi (or ClaudeCode),
/// while omitting `model` continues to inherit Antigravity.
#[tokio::test(flavor = "multi_thread")]
async fn open_workspace_topic_routes_cross_runtime_from_antigravity_primary() {
    type MultiTopicRuns = Arc<Mutex<Vec<(HarnessId, String, RunRequest)>>>;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let data = root.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let runs: MultiTopicRuns = Arc::default();
    let registry = cypher_engine::HarnessRegistry::new();
    for id in [HarnessId::Pi, HarnessId::ClaudeCode, HarnessId::Antigravity] {
        let seen = runs.clone();
        registry.register(Arc::new(support::TestHarness::new(
            id,
            "TopicMulti",
            move |request, controls| {
                if controls.host.one_shot || request.prompt.contains("concise 3-5 word title") {
                    return support::reply(id, &request, "title", "Title");
                }
                let chat_id = controls.host.chat_id.clone().unwrap_or_default();
                seen.lock()
                    .unwrap()
                    .push((id, chat_id.clone(), request.clone()));
                support::reply(id, &request, &format!("sess-{id:?}-{chat_id}"), "ok")
            },
        )));
    }
    let core = support::test_engine(|| {
        EngineCore::assemble(&data, Arc::new(registry), HarnessId::Pi, None)
    });
    core.memory.hold_nightly_passes(true);
    core.bots.hold_topics_host(true);
    let client = cypher_rpc::memory_client(core.rpc_service());

    // CreateBot with `antigravity/gemini-4-neon` normalizes config.harness to Antigravity.
    let bot: Bot = serde_json::from_value(
        client
            .call(
                methods::CREATE_BOT,
                serde_json::json!({
                    "targetDeviceId": core.device_id,
                    "name": "AgyAtlas",
                    "model": "antigravity/gemini-4-neon",
                    "reasoning": "medium",
                    "scope": BotScope::default(),
                }),
            )
            .await
            .expect("CreateBot"),
    )
    .expect("Bot");
    let primary_chat = core.workspace.chat(&bot.chat_id).unwrap().unwrap();
    let primary_cfg = primary_chat.config.unwrap();
    assert_eq!(primary_cfg.harness, HarnessId::Antigravity);
    assert_eq!(primary_cfg.model.as_deref(), Some("gemini-4-neon"));
    core.workspace
        .set_chat_runtime(&bot.chat_id, "antigravity")
        .unwrap();

    let runs_for = |chat_id: &str| -> Vec<(HarnessId, RunRequest)> {
        runs.lock()
            .unwrap()
            .iter()
            .filter(|(_, cid, _)| cid == chat_id)
            .map(|(h, _, req)| (*h, req.clone()))
            .collect()
    };

    // 1. OpenWorkspaceTopic overriding to GPT -> config.harness == Pi, runtime == None, dispatched on Pi.
    let gpt_reply: p::OpenWorkspaceTopicReply = serde_json::from_value(
        client
            .call(
                methods::OPEN_WORKSPACE_TOPIC,
                serde_json::to_value(p::OpenWorkspaceTopicRequest {
                    bot_id: bot.id.clone(),
                    title: Some("GPT Topic".into()),
                    prompt: Some("Start on GPT".into()),
                    model: Some("openai-codex/gpt-6.3-astra".into()),
                    thinking: Some(ReasoningLevel::High),
                    fast: Some(true),
                    from_routine_id: None,
                })
                .unwrap(),
            )
            .await
            .expect("OpenWorkspaceTopic GPT"),
    )
    .expect("OpenWorkspaceTopicReply");

    let gpt_chat = core.workspace.chat(&gpt_reply.chat_id).unwrap().unwrap();
    let gpt_cfg = gpt_chat.config.as_ref().expect("config");
    assert_eq!(gpt_cfg.harness, HarnessId::Pi);
    assert_eq!(gpt_cfg.model.as_deref(), Some("openai-codex/gpt-6.3-astra"));
    assert_eq!(
        gpt_chat.runtime, None,
        "copied Antigravity runtime must be cleared"
    );

    let first_gpt = wait_for_some("GPT topic initial prompt dispatched", || {
        runs_for(&gpt_reply.chat_id).into_iter().next()
    })
    .await;
    assert_eq!(first_gpt.0, HarnessId::Pi);
    assert_eq!(
        first_gpt.1.model.as_deref(),
        Some("openai-codex/gpt-6.3-astra")
    );
    assert_eq!(first_gpt.1.reasoning, Some(ReasoningLevel::High));
    assert_eq!(
        first_gpt.1.model_options.get(p::FAST_MODEL_OPTION),
        Some(&serde_json::json!(true))
    );
    assert!(
        !runs_for(&gpt_reply.chat_id)
            .iter()
            .any(|(h, _)| *h == HarnessId::Antigravity)
    );

    // Focus back to the Antigravity primary topic so subsequent opens inherit from it.
    client
        .call(
            methods::FOCUS_WORKSPACE_TOPIC,
            serde_json::to_value(p::FocusWorkspaceTopicRequest {
                bot_id: bot.id.clone(),
                chat_id: bot.chat_id.clone(),
            })
            .unwrap(),
        )
        .await
        .expect("FocusWorkspaceTopic");

    // 2. OpenWorkspaceTopic overriding to Claude subscription -> routed to ClaudeCode + runtime = "claude-sdk".
    let claude_reply: p::OpenWorkspaceTopicReply = serde_json::from_value(
        client
            .call(
                methods::OPEN_WORKSPACE_TOPIC,
                serde_json::to_value(p::OpenWorkspaceTopicRequest {
                    bot_id: bot.id.clone(),
                    title: Some("Claude Topic".into()),
                    prompt: Some("Start on Claude".into()),
                    model: Some("claude-bridge/claude-opus-5-5".into()),
                    thinking: None,
                    fast: None,
                    from_routine_id: None,
                })
                .unwrap(),
            )
            .await
            .expect("OpenWorkspaceTopic Claude"),
    )
    .expect("OpenWorkspaceTopicReply");
    let first_claude = wait_for_some("Claude topic initial prompt dispatched", || {
        runs_for(&claude_reply.chat_id).into_iter().next()
    })
    .await;
    assert_eq!(first_claude.0, HarnessId::ClaudeCode);
    assert_eq!(first_claude.1.model.as_deref(), Some("claude-opus-5-5"));
    let claude_chat = core.workspace.chat(&claude_reply.chat_id).unwrap().unwrap();
    assert_eq!(claude_chat.runtime.as_deref(), Some(p::CLAUDE_SDK_RUNTIME));
    assert!(
        !runs_for(&claude_reply.chat_id)
            .iter()
            .any(|(h, _)| *h == HarnessId::Antigravity)
    );

    // Focus back to the Antigravity primary topic and open a topic with no model override -> inherits Antigravity.
    client
        .call(
            methods::FOCUS_WORKSPACE_TOPIC,
            serde_json::to_value(p::FocusWorkspaceTopicRequest {
                bot_id: bot.id.clone(),
                chat_id: bot.chat_id.clone(),
            })
            .unwrap(),
        )
        .await
        .expect("FocusWorkspaceTopic");
    let agy_reply: p::OpenWorkspaceTopicReply = serde_json::from_value(
        client
            .call(
                methods::OPEN_WORKSPACE_TOPIC,
                serde_json::to_value(p::OpenWorkspaceTopicRequest {
                    bot_id: bot.id.clone(),
                    title: Some("Inherit Agy Topic".into()),
                    prompt: Some("Stay on Antigravity".into()),
                    model: None,
                    thinking: None,
                    fast: None,
                    from_routine_id: None,
                })
                .unwrap(),
            )
            .await
            .expect("OpenWorkspaceTopic inherit"),
    )
    .expect("OpenWorkspaceTopicReply");
    let first_agy = wait_for_some("inherited Antigravity topic dispatched", || {
        runs_for(&agy_reply.chat_id).into_iter().next()
    })
    .await;
    assert_eq!(first_agy.0, HarnessId::Antigravity);
    assert_eq!(first_agy.1.model.as_deref(), Some("gemini-4-neon"));
    let agy_chat = core.workspace.chat(&agy_reply.chat_id).unwrap().unwrap();
    assert_eq!(agy_chat.runtime.as_deref(), Some("antigravity"));

    core.shutdown().await;
}

// ── 9. Archive Topic Hot-Path Decoupling & Lock Granularity ──────────────────

#[tokio::test(flavor = "multi_thread")]
async fn archive_topic_returns_immediately_while_seal_and_held_turn_settle_in_background() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(true, false).await;
    let topic_1 = bot.chat_id.clone();
    let topic_2 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Slow Teardown Topic".into()),
            ..Default::default()
        })
        .await
        .chat_id;

    // Attach an active topic-scoped routine on Topic 2 to verify immediate promotion.
    let routine = BotRoutine {
        id: "r-hotpath-promo".into(),
        bot_id: bot.id.clone(),
        name: "Hotpath Watcher".into(),
        prompt: "Check".into(),
        target: p::RoutineTarget::Workspace,
        model: None,
        thinking: None,
        fast: None,
        schedule: p::Schedule::Interval { minutes: 60 },
        enabled: true,
        write_notes: false,
        work_directly: false,
        topic_chat_id: Some(topic_2.clone()),
        created_at: 1,
        updated_at: 1,
        run_requested_at: None,
        run_note: None,
        last_seen_run_at: None,
        thread_chat_id: None,
        manual_chat_id: None,
        worktree_path: None,
        last_run: None,
        next_run_at: None,
    };
    mutate(
        &rig.core,
        serde_json::json!({ "op": "saveBotRoutine", "routine": routine }),
    )
    .await;

    // Start a live held turn in Topic 2 so `archive_workspace_topic` must issue
    // a non-blocking cancel signal rather than stalling synchronously.
    rig.send(&topic_2, "slow turn in topic 2 [hold]");
    wait_for(
        || support::status(&rig.core, &topic_2) == Some(SessionStatus::Working),
        "topic 2 working",
    )
    .await;

    // Install a seal_checkpoint hook that stays blocked until explicitly released.
    let seal_started = Arc::new(tokio::sync::Notify::new());
    let seal_release = Arc::new(tokio::sync::Notify::new());
    let seal_started_hook = seal_started.clone();
    let seal_release_hook = seal_release.clone();
    let expected_topic_2 = topic_2.clone();
    rig.core
        .bots
        .set_seal_checkpoint_hook(Some(Arc::new(move |chat_id| {
            let seal_started = seal_started_hook.clone();
            let seal_release = seal_release_hook.clone();
            let expected = expected_topic_2.clone();
            Box::pin(async move {
                if chat_id == expected {
                    seal_started.notify_one();
                    seal_release.notified().await;
                    Some(77)
                } else {
                    None
                }
            })
        })));

    // Archive Topic 2: MUST return promptly while seal_checkpoint is still blocked.
    let t0 = std::time::Instant::now();
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        rig.archive_topic(&bot.id, &topic_2),
    )
    .await
    .expect("ArchiveWorkspaceTopic must not block on slow seal_checkpoint or held teardown");
    let elapsed = t0.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "expected fast ArchiveWorkspaceTopic hot path, took {elapsed:?}"
    );

    // Immediate invariants on RPC return: Closed state, Bot.chatId updated,
    // routine promoted, and checkpoint_seq still None until background seal lands.
    assert_eq!(reply.closed_chat_id, topic_2);
    assert_eq!(reply.primary_chat_id.as_deref(), Some(topic_1.as_str()));
    assert_eq!(
        reply.promoted_routine_ids,
        vec!["r-hotpath-promo".to_string()]
    );
    assert_eq!(rig.bot(&bot.id).chat_id, topic_1);
    assert_eq!(rig.routine("r-hotpath-promo").topic_chat_id, None);
    let seg_now = rig.segment(&topic_2).expect("closed segment");
    assert_eq!(seg_now.state, SegmentState::Closed);
    assert_eq!(
        seg_now.seal.as_ref().and_then(|s| s.checkpoint_seq),
        None,
        "checkpoint_seq should remain None while background seal is still in flight"
    );

    // A message sent to the archived topic right after RPC return must forward
    // immediately to the new primary (`topic_1`).
    rig.send(&topic_2, "follow-up after instant archive");
    wait_for(
        || {
            rig.seen.lock().unwrap().iter().any(|s| {
                s.chat_id == topic_1 && s.prompt.contains("follow-up after instant archive")
            })
        },
        "message sent to archived topic forwarded to new primary",
    )
    .await;

    // Wait for the held turn to finish cancelling and background seal to start,
    // then release the seal hook and verify `checkpoint_seq` converges to Some(77).
    rig.release_held(&topic_2);
    tokio::time::timeout(std::time::Duration::from_secs(3), seal_started.notified())
        .await
        .expect("background finisher should invoke seal_checkpoint after quiesce");
    seal_release.notify_one();

    wait_for(
        || {
            rig.segment(&topic_2)
                .and_then(|s| s.seal)
                .and_then(|seal| seal.checkpoint_seq)
                == Some(77)
        },
        "background seal recorded checkpoint_seq = 77",
    )
    .await;

    rig.core.bots.set_seal_checkpoint_hook(None);
    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn topics_tick_slow_retry_seal_does_not_block_manual_archive_topic() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false, false).await;
    let topic_1 = bot.chat_id.clone();
    let topic_2 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Manual Archive Target".into()),
            ..Default::default()
        })
        .await
        .chat_id;
    let topic_3 = rig
        .open_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Previously Closed Unsealed".into()),
            ..Default::default()
        })
        .await
        .chat_id;

    // Seed an already-closed unsealed segment (`topic_3`) directly so
    // `topics_tick_at` will pick it up in `retry_seals_unlocked`.
    let mut closed_3 = rig.segment(&topic_3).expect("topic_3 segment");
    closed_3.state = SegmentState::Closed;
    closed_3.closed_at = Some(p::now_ms());
    closed_3.summary_state = p::SummaryState::Done;
    closed_3.seal = Some(p::SegmentSeal {
        version: "v3".into(),
        checkpoint_seq: None,
        bytes: 10,
        at: p::now_ms(),
    });
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_SEGMENTS,
            &closed_3.id,
            &closed_3,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    rig.focus_topic(&bot.id, &topic_2).await;

    let tick_seal_started = Arc::new(tokio::sync::Notify::new());
    let tick_seal_release = Arc::new(tokio::sync::Notify::new());
    let t_started = tick_seal_started.clone();
    let t_release = tick_seal_release.clone();
    let topic_3_id = topic_3.clone();
    let topic_2_id = topic_2.clone();
    rig.core
        .bots
        .set_seal_checkpoint_hook(Some(Arc::new(move |chat_id| {
            let started = t_started.clone();
            let release = t_release.clone();
            let t3 = topic_3_id.clone();
            let t2 = topic_2_id.clone();
            Box::pin(async move {
                if chat_id == t3 {
                    started.notify_one();
                    release.notified().await;
                    Some(33)
                } else if chat_id == t2 {
                    Some(22)
                } else {
                    None
                }
            })
        })));

    // Launch `topics_tick_at` in the background; it will block in `retry_seals_unlocked` for topic_3.
    let bots_for_tick = rig.core.bots.clone();
    let tick_handle = tokio::spawn(async move {
        bots_for_tick.topics_tick_at(p::now_ms()).await;
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tick_seal_started.notified(),
    )
    .await
    .expect("topics_tick_at should enter retry_seals_unlocked for topic_3");

    // While `topics_tick_at` is blocked in network `seal_checkpoint`, manual
    // `ArchiveWorkspaceTopic` for `topic_2` MUST NOT block on `topics.run`!
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        rig.archive_topic(&bot.id, &topic_2),
    )
    .await
    .expect("manual ArchiveWorkspaceTopic must not wait on topics_tick_at network seal");
    assert_eq!(reply.closed_chat_id, topic_2);
    assert_eq!(reply.primary_chat_id.as_deref(), Some(topic_1.as_str()));
    assert_eq!(rig.bot(&bot.id).chat_id, topic_1);

    // Release the tick's blocked seal and verify both seals land cleanly.
    tick_seal_release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(3), tick_handle)
        .await
        .expect("topics_tick_at finishes cleanly")
        .unwrap();

    wait_for(
        || {
            rig.segment(&topic_3)
                .and_then(|s| s.seal)
                .and_then(|seal| seal.checkpoint_seq)
                == Some(33)
                && rig
                    .segment(&topic_2)
                    .and_then(|s| s.seal)
                    .and_then(|seal| seal.checkpoint_seq)
                    == Some(22)
        },
        "both topic_3 and topic_2 seals converged",
    )
    .await;

    rig.core.bots.set_seal_checkpoint_hook(None);
    rig.core.shutdown().await;
}
