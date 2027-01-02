//! Work v2 end-to-end engine integration tests (docs/design/work-v2.md):
//! - `delegate_work` full lifecycle (auto-dispatch, NO coordinator thread,
//!   linked worktree creation & `worktree: false`, failure recovery, completion
//!   result extraction + originating-topic-only notice, `Asking`, `stop_work`,
//!   `warn_before_deadline`, `apply_plan_level`, slot-limit queueing, and
//!   elevation/remote/paused/archived/taint guardrails).
//! - Live `SteerBotWork` across `Delegate` and `Orchestrate` (instant
//!   `wait_for_session` wakeup returning `owner_steered`, non-running
//!   rejection, zero plaintext steer prose on `BotWork` / `BotActivity`).
//! - `Orchestrate` context anchor (`context_entry_id`) & `read_history` on the
//!   originating open topic (preserving strict isolation for unrelated chats
//!   and `Delegate` worker sessions).
//! - `[Workspace now]` digest signals (topic context fullness >= 50% & sibling
//!   checkout write-leases) + once-per-turn non-blocking `direct_tool` hint.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;

use cypher_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandPayload, SessionMessageEntry,
};
use cypher_engine::EngineCore;
use cypher_proto::{
    self as p, ActivityKind, ApprovalState, Bot, BotChat, BotDecision, BotOrigin, BotScope,
    BotThread, BotWork, DoneStatus, HarnessId, PlanSettings, ProjectGrant, RunRequest,
    SandboxLevel, SessionStatus, StepState, UserInputQuestion, WorkKind, WorkState,
};

use crate::support::{self, wait_for, wait_for_some};

type RecordedRuns = Arc<Mutex<Vec<(String, RunRequest, Option<cypher_harness::BotRunEnv>)>>>;

fn init_git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git invocation");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "Test User"]);
    run(&["config", "user.email", "test@example.com"]);
    std::fs::write(dir.join("README.md"), "# repo\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-m", "initial"]);
}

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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&landstrip, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::create_dir_all(&paths.agent_dir).unwrap();
    std::fs::write(
        paths.agent_dir.join("permissions.json"),
        serde_json::json!({ "enabled": enabled }).to_string(),
    )
    .unwrap();
    paths
}

fn push_message(
    core: &EngineCore,
    chat_id: &str,
    id: &str,
    role: MessageRole,
    text: &str,
    at: i64,
) {
    let handle = core.doc_host.open(chat_id).unwrap();
    handle
        .doc()
        .push_message(&SessionMessageEntry {
            id: id.into(),
            role,
            parts: vec![MessagePart::Text {
                id: format!("t-{id}"),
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

/// Stand-in Pi harness driven by prompt markers so each test controls
/// completion, failure, asking, or holding-until-interrupt deterministically.
fn test_harness(runs: RecordedRuns) -> support::TestHarness {
    support::TestHarness::new(HarnessId::Pi, "WorkV2", move |request, controls| {
        let chat_id = controls.host.chat_id.clone().unwrap_or_default();
        runs.lock().unwrap().push((
            chat_id,
            request.clone(),
            controls.host.profile.bot().cloned(),
        ));
        let started =
            support::session_started(HarnessId::Pi, "mock-1", &request.cwd, "sess", "a-1");

        if request.prompt.contains("MODE:LONG_CJK_RESULT") {
            return support::reply(
                HarnessId::Pi,
                &request,
                "sess",
                &format!("已完成文档更新与回归验收🚀\n{}", "结".repeat(2_500)),
            );
        }

        // Orchestration brief or explicit hold markers run until interrupted.
        let hold = request.prompt.starts_with("Carry out this approved plan")
            || request.prompt.contains("MODE:HOLD")
            || request
                .prompt
                .contains("left before this delegated task's time limit")
            || request
                .prompt
                .contains("left before this plan's time limit");
        if hold {
            let interrupt = controls.interrupt.clone();
            let rest = futures::stream::once(async move {
                interrupt.cancelled().await;
                futures::stream::iter([Ok(support::done_with(
                    DoneStatus::Interrupted,
                    Some("sess"),
                ))])
            })
            .flatten();
            return Ok(
                futures::stream::iter([Ok(started), Ok(support::text("Working."))])
                    .chain(rest)
                    .boxed(),
            );
        }

        if request.prompt.contains("MODE:FAIL") {
            return Ok(futures::stream::iter([
                Ok(started),
                Ok(cypher_proto::AgentEvent::Error {
                    message: "simulated build failure in worker".into(),
                }),
                Ok(support::done_with(DoneStatus::Errored, Some("sess"))),
            ])
            .boxed());
        }

        if request.prompt.contains("MODE:EMPTY") {
            return Ok(futures::stream::iter([Ok(started), Ok(support::done("sess"))]).boxed());
        }

        if request.prompt.contains("MODE:ASK") {
            let answer = (controls.request_input)(vec![UserInputQuestion {
                id: "q1".into(),
                header: "Choice".into(),
                question: "Keep old API?".into(),
                options: vec!["Yes".into(), "No".into()],
                multi_select: false,
                permission: None,
                asked_by: None,
            }]);
            let rest = futures::stream::once(async move {
                let picked = answer
                    .await
                    .ok()
                    .and_then(|answers| answers.into_iter().next())
                    .map(|a| a.labels.join(","))
                    .unwrap_or_default();
                futures::stream::iter([
                    Ok(support::text(&format!("Completed after answer: {picked}."))),
                    Ok(support::done("sess")),
                ])
            })
            .flatten();
            return Ok(futures::stream::iter([Ok(started)]).chain(rest).boxed());
        }

        if request.prompt.starts_with("[Work \"") || request.prompt.starts_with("[Plan \"") {
            return support::reply(HarnessId::Pi, &request, "sess", "Noted the finished work.");
        }

        support::reply(
            HarnessId::Pi,
            &request,
            "sess",
            "Implemented fix and verified all unit tests pass.",
        )
    })
}

struct Rig {
    core: EngineCore,
    runs: RecordedRuns,
    repo_path: PathBuf,
    non_git_path: PathBuf,
    _root: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let runs = RecordedRuns::default();
        let core = support::engine_at(&root.path().join("data"), test_harness(runs.clone()));

        let repo_path = root.path().join("sp-repo");
        init_git_repo(&repo_path);
        core.workspace
            .create_space(
                "sp-repo",
                &core.device_id,
                repo_path.to_str().unwrap(),
                Some("billing".into()),
                true,
            )
            .unwrap();

        let non_git_path = root.path().join("sp-plain");
        std::fs::create_dir_all(&non_git_path).unwrap();
        core.workspace
            .create_space(
                "sp-plain",
                &core.device_id,
                non_git_path.to_str().unwrap(),
                Some("plain-dir".into()),
                false,
            )
            .unwrap();

        // A project hosted on a remote device to exercise the cross-device guardrail.
        core.workspace
            .create_space(
                "sp-remote",
                "remote-device-2",
                "/remote/app",
                Some("remote-app".into()),
                true,
            )
            .unwrap();

        // An unrelated project outside the default bot's scope.
        let private_path = root.path().join("sp-private");
        std::fs::create_dir_all(&private_path).unwrap();
        core.workspace
            .create_space(
                "sp-private",
                &core.device_id,
                private_path.to_str().unwrap(),
                Some("private".into()),
                false,
            )
            .unwrap();
        core.workspace
            .create_chat("chat-private", Some("sp-private"), None, None, None)
            .unwrap();
        push_message(
            &core,
            "chat-private",
            "priv-1",
            MessageRole::User,
            "TOP SECRET PRIVATE SESSION CONTENT",
            100,
        );

        Self {
            core,
            runs,
            repo_path,
            non_git_path,
            _root: root,
        }
    }

    fn client(&self) -> cypher_rpc::RpcClient {
        cypher_rpc::memory_client(self.core.rpc_service())
    }

    async fn a_pass(&self) {
        let (begun, _) = self.core.bots.work_passes();
        wait_for(
            || self.core.bots.work_passes().1 > begun,
            "work host pass after change",
        )
        .await;
    }

    async fn create_bot(&self, plans: PlanSettings) -> Bot {
        let value = self
            .client()
            .call(
                cypher_rpc::methods::CREATE_BOT,
                serde_json::json!({
                    "targetDeviceId": self.core.device_id,
                    "name": "WorkV2Bot",
                    "scope": BotScope {
                        projects: ProjectGrant::Selected {
                            space_ids: vec!["sp-repo".into(), "sp-plain".into(), "sp-remote".into()],
                        },
                        ..Default::default()
                    },
                    "capabilities": { "workDirectly": true, "coordinate": true, "steer": false },
                    "plans": plans,
                }),
            )
            .await
            .expect("CreateBot");
        serde_json::from_value(value).expect("Bot")
    }

    async fn call_bot_tool(
        &self,
        chat_id: &str,
        tool: &str,
        args: serde_json::Value,
        tool_call_id: Option<&str>,
    ) -> serde_json::Value {
        self.client()
            .call(
                cypher_rpc::methods::BOT_TOOL,
                serde_json::json!({
                    "chatId": chat_id,
                    "tool": tool,
                    "args": args,
                    "toolCallId": tool_call_id,
                }),
            )
            .await
            .expect("BotTool RPC")
    }

    fn works(&self, bot_id: &str) -> Vec<BotWork> {
        self.core
            .workspace
            .read_bot_records()
            .work_of(bot_id)
            .cloned()
            .collect()
    }

    fn work(&self, id: &str) -> BotWork {
        self.core
            .workspace
            .record::<BotWork>(p::KIND_BOT_WORK, id)
            .expect("work row")
    }

    fn queue_run(&self, chat_id: &str, prompt: &str, msg_id: &str) {
        let row = self.core.workspace.chat(chat_id).unwrap().unwrap();
        let config = row.config.unwrap();
        let request = RunRequest {
            harness: Some(config.harness),
            model: config.model,
            cwd: row.cwd.unwrap(),
            ..support::run_request(prompt)
        };
        self.core
            .doc_host
            .queue_command(
                chat_id,
                SessionCommandPayload::Run {
                    request,
                    message_id: msg_id.into(),
                    agent_prompt: None,
                },
            )
            .expect("queue run");
    }

    async fn say(&self, chat_id: &str, prompt: &str, msg_id: &str) -> String {
        let before = self
            .runs
            .lock()
            .unwrap()
            .iter()
            .filter(|(cid, _, _)| cid == chat_id)
            .count();
        self.queue_run(chat_id, prompt, msg_id);
        let seen = wait_for_some("turn prompt seen", || {
            let runs = self.runs.lock().unwrap();
            let matching: Vec<&RunRequest> = runs
                .iter()
                .filter(|(cid, _, _)| cid == chat_id)
                .map(|(_, req, _)| req)
                .collect();
            (matching.len() > before).then(|| matching.last().unwrap().prompt.clone())
        })
        .await;
        wait_for(
            || {
                support::status(&self.core, chat_id) != Some(SessionStatus::Working)
                    && support::command_statuses(&self.core, chat_id)
                        .iter()
                        .all(|(_, s, _)| *s != cypher_doc::SessionCommandStatus::Pending)
            },
            "turn settles",
        )
        .await;
        seen
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn delegate_work_full_lifecycle_worktree_completion_and_topic_notice() {
    let rig = Rig::new();
    let bot = rig.create_bot(PlanSettings::default()).await;
    let topic_1 = bot.chat_id.clone();

    // Open a sibling topic to verify notices ONLY wake the originating topic.
    let sibling = rig
        .client()
        .open_workspace_topic(
            &p::OpenWorkspaceTopicRequest {
                bot_id: bot.id.clone(),
                title: Some("Sibling topic".into()),
                ..Default::default()
            },
            Some(&rig.core.device_id),
        )
        .await
        .expect("open sibling topic");
    let topic_2 = sibling.chat_id;

    // Seed originating topic conversation + an active workspace decision.
    push_message(
        &rig.core,
        &topic_1,
        "m-1",
        MessageRole::User,
        "Please investigate why invoice totals fail rounding.",
        1_000,
    );
    push_message(
        &rig.core,
        &topic_1,
        "m-2",
        MessageRole::Assistant,
        "Found the bug in billing.rs: banker's rounding was skipped.",
        1_100,
    );
    push_message(
        &rig.core,
        &topic_1,
        "m-3",
        MessageRole::User,
        "Go ahead and implement the fix and tests in billing.",
        1_200,
    );
    let decision = BotDecision {
        id: "dec-1".into(),
        bot_id: bot.id.clone(),
        at: 1_200,
        recorded_at: 1_200,
        text: "Always use banker's rounding for invoice cents".into(),
        words: "use banker's rounding".into(),
        source: p::DecisionSource::Agent,
        segment_id: topic_1.clone(),
        chat_id: topic_1.clone(),
        entry_id: Some("m-3".into()),
        supersedes: Vec::new(),
        superseded_by: None,
        edit: None,
        undo: None,
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_DECISIONS,
            &decision.id,
            &decision,
            cypher_engine::RecordFields::All,
        )
        .unwrap();

    // Invoke `delegate_work` from topic_1 (default worktree: true).
    let reply = rig
        .call_bot_tool(
            &topic_1,
            "delegate_work",
            serde_json::json!({
                "title": "Fix invoice rounding",
                "project": "sp-repo",
                "prompt": "Apply banker's rounding in billing.rs and add unit tests.",
                "summary": "Fix rounding in billing",
            }),
            Some("tc-del-1"),
        )
        .await;
    assert_ne!(reply["isError"], true, "{reply}");
    let reply_text = reply["text"].as_str().unwrap();
    assert!(reply_text.contains("is starting now"), "{reply_text}");

    // Push a post-anchor message into topic_1 to verify context anchoring stops at `m-3`.
    push_message(
        &rig.core,
        &topic_1,
        "m-4-post-anchor",
        MessageRole::User,
        "UNRELATED POST ANCHOR MESSAGE",
        1_300,
    );

    let work = wait_for_some("delegated work finishes", || {
        rig.works(&bot.id)
            .into_iter()
            .find(|w| w.state == WorkState::Done)
    })
    .await;

    assert_eq!(work.kind, WorkKind::Delegate);
    assert_eq!(work.chat_id, topic_1);
    assert_eq!(work.tool_call_id.as_deref(), Some("tc-del-1"));
    assert_eq!(work.context_entry_id.as_deref(), Some("m-3"));
    assert_eq!(work.worktree, Some(true));
    assert_eq!(
        work.thread_chat_id, None,
        "Delegate MUST NOT create a Coordinator thread"
    );
    assert_eq!(work.time_limit_minutes, Some(60));
    assert_eq!(work.steps.len(), 1);
    assert_eq!(work.steps[0].state, StepState::Done);
    assert_eq!(work.steps[0].sessions.len(), 1);
    let worker_id = work.steps[0].sessions[0].clone();
    assert!(work.notify, "finished delegated work sets notify = true");
    assert_eq!(
        work.result.as_deref(),
        Some("Implemented fix and verified all unit tests pass.")
    );

    // Verify NO BotThread::Work chat was created for this bot.
    let chats = rig.core.workspace.read_chats().unwrap();
    assert!(
        !chats.iter().any(|c| {
            c.bot
                .as_ref()
                .is_some_and(|m| m.bot_id == bot.id && matches!(m.thread, BotThread::Work { .. }))
        }),
        "no orchestration thread chat should exist for Delegate work"
    );

    // Verify worker session isolation, stamping, and isolated linked worktree cwd.
    let worker_chat = rig.core.workspace.chat(&worker_id).unwrap().unwrap();
    assert!(
        worker_chat.bot.is_none(),
        "worker session must be a plain project session with NO workspace marker"
    );
    assert_eq!(
        worker_chat.started_by,
        Some(p::ChatStartedBy {
            bot_id: bot.id.clone(),
            work_id: Some(work.id.clone()),
        })
    );
    let worker_cwd = PathBuf::from(worker_chat.cwd.as_deref().unwrap());
    let dot_git = worker_cwd.join(".git");
    assert!(
        dot_git.is_file(),
        "worker cwd {} must be a linked git worktree (.git file)",
        worker_cwd.display()
    );
    let gitdir_text = std::fs::read_to_string(&dot_git).unwrap();
    let repo_canon = std::fs::canonicalize(&rig.repo_path).unwrap();
    let worktree_git_dir = repo_canon.join(".git").join("worktrees");
    assert!(
        gitdir_text.contains(&worktree_git_dir.to_string_lossy().to_string())
            || gitdir_text.contains("/.git/worktrees/"),
        "expected linked worktree gitdir pointing at {}: {gitdir_text}",
        worktree_git_dir.display()
    );
    assert_ne!(
        std::fs::canonicalize(&worker_cwd).unwrap(),
        repo_canon,
        "worker must run in a linked worktree, not the primary checkout"
    );

    // Verify the worker run received NO BotRunEnv (zero workspace tools) and its prompt
    // included (a) task brief and (b) bounded topic context up to m-3, without injecting
    // retired workspace Decisions.
    let (worker_req, worker_bot_env) = {
        let runs = rig.runs.lock().unwrap();
        runs.iter()
            .find(|(cid, _, _)| cid == &worker_id)
            .map(|(_, req, env)| (req.clone(), env.clone()))
            .expect("worker run recorded")
    };
    assert!(
        worker_bot_env.is_none(),
        "Delegate worker session must NOT receive BotRunEnv / workspace tools"
    );
    assert!(
        worker_req
            .prompt
            .contains("Apply banker's rounding in billing.rs"),
        "{}",
        worker_req.prompt
    );
    assert!(
        !worker_req
            .prompt
            .contains("Always use banker's rounding for invoice cents"),
        "retired workspace decisions must not be injected into delegate brief: {}",
        worker_req.prompt
    );
    assert!(
        !worker_req
            .prompt
            .contains("Relevant active workspace decisions"),
        "{}",
        worker_req.prompt
    );
    assert!(
        worker_req
            .prompt
            .contains("Found the bug in billing.rs: banker's rounding was skipped."),
        "{}",
        worker_req.prompt
    );
    assert!(
        !worker_req.prompt.contains("UNRELATED POST ANCHOR MESSAGE"),
        "context anchor must stop at m-3: {}",
        worker_req.prompt
    );

    // Verify Result Notice card landed in originating topic_1 AND woke topic_1 ONLY (not topic_2).
    let post_id = p::work_post_id(&work.id);
    wait_for(
        || {
            rig.core
                .doc_host
                .read_transcript(&topic_1)
                .ok()
                .flatten()
                .is_some_and(|entries| entries.iter().any(|e| e.id == post_id))
        },
        "result notice card posted in originating topic",
    )
    .await;
    wait_for(
        || {
            rig.runs
                .lock()
                .unwrap()
                .iter()
                .any(|(cid, req, _)| cid == &topic_1 && req.prompt.contains("Fix invoice rounding"))
        },
        "originating topic woken by result notice",
    )
    .await;
    let topic_2_entries = rig
        .core
        .doc_host
        .read_transcript(&topic_2)
        .unwrap()
        .unwrap_or_default();
    assert!(
        !topic_2_entries.iter().any(|e| e.id == post_id),
        "sibling topic must not receive originating topic's result card"
    );
    assert!(
        !rig.runs
            .lock()
            .unwrap()
            .iter()
            .any(|(cid, _, _)| cid == &topic_2),
        "sibling topic must not be woken by topic_1's delegated work"
    );

    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn delegate_work_without_worktree_and_worktree_failure_settle_cleanly() {
    let rig = Rig::new();
    let bot = rig.create_bot(PlanSettings::default()).await;

    // 1. `worktree: false` runs directly in the project's checkout.
    let ok = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Direct checkout run",
                "project": "sp-plain",
                "prompt": "Run checks directly.",
                "worktree": false,
            }),
            Some("tc-nowt"),
        )
        .await;
    assert_ne!(ok["isError"], true, "{ok}");
    let done = wait_for_some("worktree=false finishes", || {
        rig.works(&bot.id)
            .into_iter()
            .find(|w| w.title == "Direct checkout run" && w.state == WorkState::Done)
    })
    .await;
    assert_eq!(done.worktree, Some(false));
    let worker_chat = rig
        .core
        .workspace
        .chat(&done.steps[0].sessions[0])
        .unwrap()
        .unwrap();
    assert_eq!(
        worker_chat.cwd.as_deref(),
        Some(rig.non_git_path.to_str().unwrap())
    );

    // 2. Empty assistant output falls back sensibly rather than failing.
    let empty_ok = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Quiet worker",
                "project": "sp-plain",
                "prompt": "MODE:EMPTY finish quietly",
                "worktree": false,
            }),
            Some("tc-empty"),
        )
        .await;
    assert_ne!(empty_ok["isError"], true, "{empty_ok}");
    let empty_done = wait_for_some("quiet worker finishes", || {
        rig.works(&bot.id)
            .into_iter()
            .find(|w| w.title == "Quiet worker" && w.state == WorkState::Done)
    })
    .await;
    assert!(
        empty_done
            .result
            .as_deref()
            .is_some_and(|r| r.contains("cypher://session/")),
        "empty output should fall back with session link: {:?}",
        empty_done.result
    );

    // 3. `worktree: true` on a non-git folder fails cleanly (`Failed`, `notify = true`)
    // rather than leaving work wedged as `Running`.
    let fail_wt = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Broken worktree",
                "project": "sp-plain",
                "prompt": "This needs a worktree on a non-git dir.",
                "worktree": true,
            }),
            Some("tc-badwt"),
        )
        .await;
    assert_ne!(fail_wt["isError"], true, "{fail_wt}");
    let failed = wait_for_some("non-git worktree fails cleanly", || {
        rig.works(&bot.id)
            .into_iter()
            .find(|w| w.title == "Broken worktree" && w.state == WorkState::Failed)
    })
    .await;
    assert!(failed.notify, "worktree start failure sets notify = true");
    assert!(
        failed
            .result
            .as_deref()
            .is_some_and(|r| r.contains("git worktree")),
        "{:?}",
        failed.result
    );
    assert_eq!(failed.steps[0].state, StepState::Failed);

    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn delegate_work_controls_failure_asking_stop_deadline_warning_and_live_level() {
    let rig = Rig::new();
    let bot = rig
        .create_bot(PlanSettings {
            running_max: Some(4),
            ..Default::default()
        })
        .await;

    // 1. Worker session errors -> WorkState::Failed with error message & notify = true.
    let err_call = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Failing build",
                "project": "sp-plain",
                "prompt": "MODE:FAIL run broken build",
                "worktree": false,
            }),
            None,
        )
        .await;
    assert_ne!(err_call["isError"], true, "{err_call}");
    let failed = wait_for_some("errored worker settles Failed", || {
        rig.works(&bot.id)
            .into_iter()
            .find(|w| w.title == "Failing build" && w.state == WorkState::Failed)
    })
    .await;
    assert!(failed.notify);
    assert!(
        failed
            .result
            .as_deref()
            .is_some_and(|r| r.contains("simulated build failure")),
        "{:?}",
        failed.result
    );

    // 2. Worker session asks a question -> step becomes Asking (not settled early),
    // then finishes Done once answered.
    let ask_call = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Asking worker",
                "project": "sp-plain",
                "prompt": "MODE:ASK ask owner before finishing",
                "worktree": false,
            }),
            None,
        )
        .await;
    assert_ne!(ask_call["isError"], true, "{ask_call}");
    let asking_work = wait_for_some("delegate step transitions to Asking", || {
        rig.works(&bot.id).into_iter().find(|w| {
            w.title == "Asking worker"
                && w.state == WorkState::Running
                && w.steps
                    .first()
                    .is_some_and(|s| s.state == StepState::Asking)
        })
    })
    .await;
    let ask_worker_id = asking_work.steps[0].sessions[0].clone();
    let req_id = wait_for_some("open input request", || {
        rig.core
            .workspace
            .read_sessions()
            .ok()?
            .into_iter()
            .find(|s| s.chat_id == ask_worker_id)
            .and_then(|s| s.asking)
            .map(|a| a.request_id)
    })
    .await;
    rig.core
        .doc_host
        .queue_command(
            &ask_worker_id,
            SessionCommandPayload::RespondInput {
                request_id: req_id,
                answers: vec![p::UserInputAnswer {
                    question_id: "q1".into(),
                    labels: vec!["Yes".into()],
                }],
            },
        )
        .unwrap();
    let ask_done = wait_for_some("asking worker finishes Done", || {
        let w = rig.work(&asking_work.id);
        (w.state == WorkState::Done).then_some(w)
    })
    .await;
    assert_eq!(
        ask_done.result.as_deref(),
        Some("Completed after answer: Yes.")
    );

    // 3. Running worker: test `apply_plan_level`, `warn_before_deadline`, and `stop_work`.
    let hold_call = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Long running task",
                "project": "sp-plain",
                "prompt": "MODE:HOLD keep running until controlled",
                "worktree": false,
                "time_limit_minutes": 15,
            }),
            None,
        )
        .await;
    assert_ne!(hold_call["isError"], true, "{hold_call}");
    let running = wait_for_some("holding worker is Running with session", || {
        rig.works(&bot.id).into_iter().find(|w| {
            w.title == "Long running task"
                && w.state == WorkState::Running
                && !w.steps[0].sessions.is_empty()
        })
    })
    .await;
    let hold_worker_id = running.steps[0].sessions[0].clone();
    wait_for(
        || {
            rig.core
                .sessions
                .session_status(&hold_worker_id)
                .is_some_and(|s| s.status == SessionStatus::Working)
        },
        "worker session is Working",
    )
    .await;

    // 3a. Live level propagation (`Mutate setBotWorkLevel` -> worker ChatConfig.sandbox).
    rig.client()
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({
                "op": "setBotWorkLevel",
                "workId": running.id,
                "level": "danger-full-access",
            }),
        )
        .await
        .expect("setBotWorkLevel");
    wait_for(
        || {
            rig.core
                .workspace
                .chat_config(&hold_worker_id)
                .is_some_and(|c| c.sandbox == SandboxLevel::DangerFullAccess)
        },
        "apply_plan_level propagates to Delegate worker session",
    )
    .await;

    // 3b. Deadline warning (`warn_before_deadline` steers worker directly, without
    // mentioning workspace tools like `finish_work` / `update_step`).
    let near_deadline_started = p::now_ms() - 10 * 60_000; // 5m left of 15m limit (<= 15m warn window)
    let mut backdate = serde_json::Map::new();
    backdate.insert("startedAt".into(), near_deadline_started.into());
    rig.core
        .workspace
        .update_record(p::KIND_BOT_WORK, &running.id, backdate)
        .unwrap();
    wait_for(
        || rig.work(&running.id).warned_at.is_some(),
        "warn_before_deadline records warned_at for Delegate",
    )
    .await;
    let worker_cmds = rig
        .core
        .doc_host
        .open(&hold_worker_id)
        .unwrap()
        .doc()
        .read_commands()
        .unwrap();
    let warn_steer = worker_cmds
        .iter()
        .find_map(|c| match &c.payload {
            SessionCommandPayload::Steer {
                prompt,
                agent_prompt,
                ..
            } if prompt.contains("time limit") => Some((prompt.clone(), agent_prompt.clone())),
            _ => None,
        })
        .expect("deadline steer queued on Delegate worker session");
    let full_warn = warn_steer.1.unwrap_or(warn_steer.0);
    assert!(
        !full_warn.contains("finish_work") && !full_warn.contains("update_step"),
        "Delegate worker deadline steer must not mention workspace tools: {full_warn}"
    );

    // 3c. `stop_work` interrupts worker session directly and settles `Stopped`.
    let stop_reply = rig
        .call_bot_tool(
            &bot.chat_id,
            "stop_work",
            serde_json::json!({ "work_id": running.id }),
            None,
        )
        .await;
    assert_ne!(stop_reply["isError"], true, "{stop_reply}");
    wait_for(
        || rig.work(&running.id).state == WorkState::Stopped,
        "Delegate settles Stopped",
    )
    .await;
    wait_for(
        || {
            rig.core
                .sessions
                .session_status(&hold_worker_id)
                .is_some_and(|s| s.status == SessionStatus::Idle)
        },
        "Delegate worker session interrupted and settled Idle",
    )
    .await;

    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn delegate_work_slot_limit_queueing_and_policy_guardrails() {
    let rig = Rig::new();
    let bot = rig
        .create_bot(PlanSettings {
            running_max: Some(1),
            time_limit_minutes: Some(90),
            level: Some(SandboxLevel::WorkspaceWrite),
            ..Default::default()
        })
        .await;

    // Guardrail 1: Elevation above bot.plans.level() is refused directing to propose_plan + level_quote.
    let elevated = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Elevated attempt",
                "project": "sp-plain",
                "prompt": "Do privileged work.",
                "worktree": false,
                "level": "danger-full-access",
            }),
            None,
        )
        .await;
    assert_eq!(elevated["isError"], true, "{elevated}");
    let text = elevated["text"].as_str().unwrap();
    assert!(
        text.contains("propose_plan") && text.contains("level_quote"),
        "{text}"
    );

    // Guardrail 2: Passing level_quote is also refused.
    let quoted = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Quoted attempt",
                "project": "sp-plain",
                "prompt": "Do work.",
                "level_quote": "use full access",
            }),
            None,
        )
        .await;
    assert_eq!(quoted["isError"], true, "{quoted}");
    assert!(quoted["text"].as_str().unwrap().contains("propose_plan"));

    // Guardrail 3: Remote-device project is refused directing to propose_plan.
    let remote = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Remote attempt",
                "project": "sp-remote",
                "prompt": "Run on remote.",
            }),
            None,
        )
        .await;
    assert_eq!(remote["isError"], true, "{remote}");
    assert!(
        remote["text"].as_str().unwrap().contains("propose_plan"),
        "{remote}"
    );

    // Guardrail 4: Paused workspace refuses delegate_work.
    rig.core
        .workspace
        .update_bot(
            &bot.id,
            &cypher_doc::BotUpdate {
                paused: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    let paused = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "While paused",
                "project": "sp-plain",
                "prompt": "Work.",
                "worktree": false,
            }),
            None,
        )
        .await;
    assert_eq!(paused["isError"], true, "{paused}");
    assert!(paused["text"].as_str().unwrap().contains("paused"));
    rig.core
        .workspace
        .update_bot(
            &bot.id,
            &cypher_doc::BotUpdate {
                paused: Some(false),
                ..Default::default()
            },
        )
        .unwrap();

    // Guardrail 5: Tainted topic requires owner approval; declining prevents dispatch.
    rig.core.bots.set_approval_wait(Duration::from_secs(5));
    rig.core
        .bots
        .taint_thread(&bot.chat_id, "Peer workspace answered");
    let client = rig.client();
    let chat_id = bot.chat_id.clone();
    let tainted_call = tokio::spawn(async move {
        client
            .call(
                cypher_rpc::methods::BOT_TOOL,
                serde_json::json!({
                    "chatId": chat_id,
                    "tool": "delegate_work",
                    "args": {
                        "title": "Tainted delegate",
                        "project": "sp-plain",
                        "prompt": "Do work after peer answer",
                        "worktree": false,
                    },
                }),
            )
            .await
            .unwrap()
    });
    let approval = wait_for_some("taint approval created", || {
        rig.core
            .workspace
            .read_bot_records()
            .approvals
            .into_iter()
            .find(|a| a.bot_id == bot.id && a.state == ApprovalState::Pending)
    })
    .await;
    rig.client()
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({
                "op": "resolveBotApproval",
                "approvalId": approval.id,
                "approve": false,
            }),
        )
        .await
        .unwrap();
    let tainted_reply = tainted_call.await.unwrap();
    assert_eq!(tainted_reply["isError"], true, "{tainted_reply}");
    assert!(
        tainted_reply["text"].as_str().unwrap().contains("declined"),
        "{tainted_reply}"
    );
    assert!(
        rig.works(&bot.id).is_empty(),
        "declined tainted call created no work"
    );
    // Clear taint by starting a clean topic.
    let clean_topic = rig
        .client()
        .open_workspace_topic(
            &p::OpenWorkspaceTopicRequest {
                bot_id: bot.id.clone(),
                title: Some("Clean topic".into()),
                ..Default::default()
            },
            Some(&rig.core.device_id),
        )
        .await
        .unwrap()
        .chat_id;

    // Guardrail 6: Time limit clamping (workspace limit = 90 -> explicit 120 clamps to 90;
    // default is min(90, 60) = 60) + slot-limit queueing (running_max = 1).
    let first_call = rig
        .call_bot_tool(
            &clean_topic,
            "delegate_work",
            serde_json::json!({
                "title": "Slot holder",
                "project": "sp-plain",
                "prompt": "MODE:HOLD hold the single slot",
                "worktree": false,
                "time_limit_minutes": 120,
            }),
            None,
        )
        .await;
    assert_ne!(first_call["isError"], true, "{first_call}");
    let first = wait_for_some("first delegate starts", || {
        rig.works(&bot.id)
            .into_iter()
            .find(|w| w.title == "Slot holder" && w.state == WorkState::Running)
    })
    .await;
    assert_eq!(
        first.time_limit_minutes,
        Some(90),
        "explicit 120m clamped to workspace limit 90m"
    );

    let second_call = rig
        .call_bot_tool(
            &clean_topic,
            "delegate_work",
            serde_json::json!({
                "title": "Queued delegate",
                "project": "sp-plain",
                "prompt": "Run once slot frees",
                "worktree": false,
            }),
            None,
        )
        .await;
    assert_ne!(second_call["isError"], true, "{second_call}");
    assert!(
        second_call["text"].as_str().unwrap().contains("is queued"),
        "{second_call}"
    );
    rig.a_pass().await;
    let queued = rig
        .works(&bot.id)
        .into_iter()
        .find(|w| w.title == "Queued delegate")
        .unwrap();
    assert_eq!(
        queued.state,
        WorkState::Proposed,
        "must wait while running_max=1 slot is occupied"
    );
    assert_eq!(
        queued.time_limit_minutes,
        Some(60),
        "default time limit is min(workspace, 60)"
    );

    // Stop the slot holder -> queued delegate starts automatically and completes Done!
    rig.client()
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({ "op": "stopBotWork", "workId": first.id }),
        )
        .await
        .unwrap();
    wait_for(
        || rig.work(&queued.id).state == WorkState::Done,
        "queued delegate auto-starts and finishes once slot frees",
    )
    .await;

    // Guardrail 7: Archived topic refuses delegate_work.
    rig.client()
        .archive_workspace_topic(
            &p::ArchiveWorkspaceTopicRequest {
                bot_id: bot.id.clone(),
                chat_id: clean_topic.clone(),
            },
            Some(&rig.core.device_id),
        )
        .await
        .unwrap();
    let archived_call = rig
        .call_bot_tool(
            &clean_topic,
            "delegate_work",
            serde_json::json!({
                "title": "On archived topic",
                "project": "sp-plain",
                "prompt": "Should fail.",
                "worktree": false,
            }),
            None,
        )
        .await;
    assert_eq!(archived_call["isError"], true, "{archived_call}");

    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn steer_bot_work_across_delegate_and_orchestrate_with_instant_wait_wakeup_and_e2e_privacy() {
    let rig = Rig::new();
    let bot = rig
        .create_bot(PlanSettings {
            running_max: Some(4),
            ..Default::default()
        })
        .await;
    let client = rig.client();

    // ── A. SteerBotWork on running Delegate ────────────────────────────────
    let del_call = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Steerable delegate",
                "project": "sp-plain",
                "prompt": "MODE:HOLD wait for owner steer",
                "worktree": false,
            }),
            None,
        )
        .await;
    assert_ne!(del_call["isError"], true, "{del_call}");
    let del_work = wait_for_some("delegate running with worker", || {
        rig.works(&bot.id).into_iter().find(|w| {
            w.title == "Steerable delegate"
                && w.state == WorkState::Running
                && !w.steps[0].sessions.is_empty()
        })
    })
    .await;
    let del_worker = del_work.steps[0].sessions[0].clone();
    let secret_del_steer = "SECRET_DELEGATE_STEER_PROSE_918273";
    let del_steered = client
        .steer_bot_work(
            &p::SteerBotWorkRequest {
                work_id: del_work.id.clone(),
                prompt: secret_del_steer.into(),
                message_id: Some("steer-del-1".into()),
            },
            Some(&rig.core.device_id),
        )
        .await
        .expect("SteerBotWork on Delegate");
    assert_eq!(del_steered.work_id, del_work.id);
    assert_eq!(del_steered.target_chat_id, del_worker);
    assert!(!del_steered.command_id.is_empty());

    // Confirm command landed on worker SessionDoc (owner-authored, author == None).
    let del_cmds = rig
        .core
        .doc_host
        .open(&del_worker)
        .unwrap()
        .doc()
        .read_commands()
        .unwrap();
    assert!(
        del_cmds.iter().any(|c| {
            c.id == del_steered.command_id
                && c.author.is_none()
                && matches!(
                    &c.payload,
                    SessionCommandPayload::Steer { prompt, message_id, .. }
                        if prompt == secret_del_steer && message_id.as_deref() == Some("steer-del-1")
                )
        }),
        "owner Steer command must be queued on Delegate worker doc"
    );

    // ── B. SteerBotWork on running Orchestrate + instant wait_for_session wakeup ──
    let plan_call = rig
        .call_bot_tool(
            &bot.chat_id,
            "propose_plan",
            serde_json::json!({
                "title": "Steerable orchestration",
                "steps": [{ "title": "Run worker", "project": "sp-plain", "detail": "hold" }],
            }),
            None,
        )
        .await;
    assert_ne!(plan_call["isError"], true, "{plan_call}");
    let orch = rig
        .works(&bot.id)
        .into_iter()
        .find(|w| w.title == "Steerable orchestration")
        .unwrap();

    // Non-running rejection: Proposed work cannot be steered.
    let err_proposed = client
        .steer_bot_work(
            &p::SteerBotWorkRequest {
                work_id: orch.id.clone(),
                prompt: "too early".into(),
                message_id: None,
            },
            Some(&rig.core.device_id),
        )
        .await
        .unwrap_err();
    assert!(
        err_proposed.to_string().contains("Only running work"),
        "{err_proposed}"
    );

    // Approve orchestration and wait for coordinator thread.
    client
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({ "op": "resolveBotPlan", "workId": orch.id, "approve": true }),
        )
        .await
        .unwrap();
    let orch_running = wait_for_some("orchestration running with thread", || {
        let w = rig.work(&orch.id);
        (w.state == WorkState::Running && w.thread_chat_id.is_some()).then_some(w)
    })
    .await;
    let thread_id = orch_running.thread_chat_id.clone().unwrap();

    // Start a holding worker session inside the orchestration.
    let started_worker = rig
        .call_bot_tool(
            &thread_id,
            "start_session",
            serde_json::json!({
                "step": "1",
                "project": "sp-plain",
                "prompt": "MODE:HOLD worker runs long",
            }),
            None,
        )
        .await;
    assert_ne!(started_worker["isError"], true, "{started_worker}");
    let orch_worker = rig.work(&orch.id).steps[0].sessions[0].clone();
    wait_for(
        || {
            rig.core
                .sessions
                .session_status(&orch_worker)
                .is_some_and(|s| s.status == SessionStatus::Working)
        },
        "orchestration worker is Working",
    )
    .await;

    // Begin `wait_for_session` with a long 60s timeout on the holding worker.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let gate = Arc::new(Mutex::new(Some(entered_tx)));
    rig.core.bots.set_wait_read_hook(Arc::new(move || {
        let tx = gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some(tx) = tx {
                let _ = tx.send(());
            }
        })
    }));
    let wait_client = rig.client();
    let wait_thread = thread_id.clone();
    let wait_worker = orch_worker.clone();
    let t0 = Instant::now();
    let waiter = tokio::spawn(async move {
        wait_client
            .call(
                cypher_rpc::methods::BOT_TOOL,
                serde_json::json!({
                    "chatId": wait_thread,
                    "tool": "wait_for_session",
                    "args": { "session_id": wait_worker, "timeout_s": 60 },
                }),
            )
            .await
            .unwrap()
    });
    // Synchronize deterministically once wait_for_session has taken its initial
    // steer watermark and entered its loop (no sleep).
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .expect("wait_for_session entered its loop")
        .unwrap();

    let secret_orch_steer = "SECRET_ORCHESTRATE_STEER_PROSE_445566";
    let orch_steered = client
        .steer_bot_work(
            &p::SteerBotWorkRequest {
                work_id: orch.id.clone(),
                prompt: secret_orch_steer.into(),
                message_id: Some("steer-orch-1".into()),
            },
            Some(&rig.core.device_id),
        )
        .await
        .expect("SteerBotWork on Orchestrate");
    assert_eq!(orch_steered.target_chat_id, thread_id);

    // wait_for_session MUST wake immediately (<< 60s timeout) with `owner_steered`.
    let wait_reply = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .expect("wait_for_session woke promptly on owner steer")
        .unwrap();
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "expected instant wakeup, took {elapsed:?}"
    );
    assert_ne!(wait_reply["isError"], true, "{wait_reply}");
    let wait_text = wait_reply["text"].as_str().unwrap();
    assert!(
        wait_text.contains("owner_steered"),
        "wait_for_session must return owner_steered status: {wait_text}"
    );

    // ── C. E2E Privacy Invariant: ZERO plaintext steer prose on BotWork or BotActivity ──
    let records = rig.core.workspace.read_bot_records();
    let serialized_work = serde_json::to_string(&records.work).unwrap();
    let serialized_activity = serde_json::to_string(&records.activity).unwrap();
    for secret in [secret_del_steer, secret_orch_steer] {
        assert!(
            !serialized_work.contains(secret),
            "BotWork registry MUST NEVER contain steer prose"
        );
        assert!(
            !serialized_activity.contains(secret),
            "BotActivity registry MUST NEVER contain steer prose"
        );
    }
    assert!(
        records
            .activity
            .iter()
            .filter(|a| a.kind == ActivityKind::SessionSteered)
            .count()
            >= 2,
        "SteerBotWork logs redacted SessionSteered activity"
    );

    // ── D. Delegate worker finishes after steer + Non-running rejection (Done, Stopped, unknown) ──
    wait_for(
        || {
            rig.runs
                .lock()
                .unwrap()
                .iter()
                .any(|(cid, req, _)| cid == &del_worker && req.prompt.contains(secret_del_steer))
        },
        "delegate worker received live steer",
    )
    .await;
    wait_for(
        || rig.work(&del_work.id).state == WorkState::Done,
        "delegate completes after steer",
    )
    .await;
    // Done work cannot be steered.
    assert!(
        client
            .steer_bot_work(
                &p::SteerBotWorkRequest {
                    work_id: del_work.id.clone(),
                    prompt: "after done".into(),
                    message_id: None,
                },
                Some(&rig.core.device_id),
            )
            .await
            .is_err()
    );

    // Stop the still-running orchestration -> Stopped work cannot be steered.
    client
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({ "op": "stopBotWork", "workId": orch.id }),
        )
        .await
        .unwrap();
    wait_for(
        || rig.work(&orch.id).state == WorkState::Stopped,
        "orchestration stopped",
    )
    .await;
    assert!(
        client
            .steer_bot_work(
                &p::SteerBotWorkRequest {
                    work_id: orch.id.clone(),
                    prompt: "after stop".into(),
                    message_id: None,
                },
                Some(&rig.core.device_id),
            )
            .await
            .is_err()
    );
    assert!(
        client
            .steer_bot_work(
                &p::SteerBotWorkRequest {
                    work_id: "nonexistent-work-id".into(),
                    prompt: "hello".into(),
                    message_id: None,
                },
                Some(&rig.core.device_id),
            )
            .await
            .is_err()
    );

    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn orchestrate_context_anchor_and_read_history_isolation() {
    let rig = Rig::new();
    let bot = rig.create_bot(PlanSettings::default()).await;
    let other_bot = rig.create_bot(PlanSettings::default()).await;
    let topic = bot.chat_id.clone();

    push_message(
        &rig.core,
        &topic,
        "top-1",
        MessageRole::User,
        "Let's migrate the payment pipeline with zero downtime.",
        2_000,
    );
    push_message(
        &rig.core,
        &topic,
        "top-2",
        MessageRole::Assistant,
        "Checked schema: dual-write phase is needed first.",
        2_100,
    );
    push_message(
        &rig.core,
        &other_bot.chat_id,
        "other-1",
        MessageRole::User,
        "OTHER WORKSPACE SECRET DISCUSSION",
        2_000,
    );

    // Record an active workspace decision.
    let dec = BotDecision {
        id: "dec-orch-1".into(),
        bot_id: bot.id.clone(),
        at: 2_100,
        recorded_at: 2_100,
        text: "Keep dual-write enabled for 48 hours".into(),
        words: "dual-write for 48 hours".into(),
        source: p::DecisionSource::Agent,
        segment_id: topic.clone(),
        chat_id: topic.clone(),
        entry_id: Some("top-1".into()),
        supersedes: Vec::new(),
        superseded_by: None,
        edit: None,
        undo: None,
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_DECISIONS,
            &dec.id,
            &dec,
            cypher_engine::RecordFields::All,
        )
        .unwrap();

    // Create a peer thread under `bot` (must NOT be readable by Work thread).
    let peer_chat_id = "peer-thread-1";
    let peer_chat = p::Chat {
        id: peer_chat_id.into(),
        device_id: rig.core.device_id.clone(),
        title: Some("Peer ask".into()),
        archived: false,
        pinned: false,
        cwd: None,
        branch: None,
        checkout_id: None,
        config: None,
        last_message_preview: None,
        last_message_at: None,
        created_at: chrono::Utc::now(),
        harness_session_id: None,
        harness_session_cwd: None,
        space_id: None,
        last_seen_at: None,
        room_gen: Some(2),
        child: None,
        bot: Some(BotChat::thread(
            &bot.id,
            BotOrigin::Peer,
            BotThread::Peer {
                connection_id: "conn-1".into(),
            },
        )),
        memory: None,
        started_by: None,
        runtime: None,
        encryption: None,
    };
    rig.core.workspace.import_chat_row(&peer_chat).unwrap();
    push_message(
        &rig.core,
        peer_chat_id,
        "peer-m1",
        MessageRole::User,
        "PEER SECRET QUESTION",
        2_050,
    );

    // Propose plan -> verify `context_entry_id` recorded as latest entry `top-2`.
    let propose = rig
        .call_bot_tool(
            &topic,
            "propose_plan",
            serde_json::json!({
                "title": "Zero-downtime migration",
                "steps": [{ "title": "Add dual-write", "project": "sp-plain", "detail": "step 1" }],
            }),
            Some("tc-plan-1"),
        )
        .await;
    assert_ne!(propose["isError"], true, "{propose}");
    let work = rig.works(&bot.id).into_iter().next().unwrap();
    assert_eq!(work.context_entry_id.as_deref(), Some("top-2"));

    // Approve plan -> coordinator thread starts with brief carrying origin_topic_id + decisions + context.
    rig.client()
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({ "op": "resolveBotPlan", "workId": work.id, "approve": true }),
        )
        .await
        .unwrap();
    let running = wait_for_some("plan running with thread", || {
        let w = rig.work(&work.id);
        (w.state == WorkState::Running && w.thread_chat_id.is_some()).then_some(w)
    })
    .await;
    let thread_id = running.thread_chat_id.clone().unwrap();
    let brief_prompt = wait_for_some("coordinator brief dispatched", || {
        rig.runs
            .lock()
            .unwrap()
            .iter()
            .find(|(cid, _, _)| cid == &thread_id)
            .map(|(_, req, _)| req.prompt.clone())
    })
    .await;
    assert!(
        brief_prompt.contains(&format!("origin_topic_id={topic}")),
        "{brief_prompt}"
    );
    assert!(
        !brief_prompt.contains("Keep dual-write enabled for 48 hours"),
        "retired workspace decisions must not be injected into plan brief: {brief_prompt}"
    );
    assert!(
        !brief_prompt.contains("Active workspace decisions"),
        "{brief_prompt}"
    );
    assert!(
        brief_prompt.contains("Checked schema: dual-write phase is needed first."),
        "{brief_prompt}"
    );
    assert!(brief_prompt.contains("read_history"), "{brief_prompt}");

    // BotThread::Work CAN read its originating open topic via `read_history(session_id: work.chat_id)`.
    let history = rig
        .core
        .memory
        .tool(
            &thread_id,
            "read_history",
            serde_json::json!({ "session_id": topic }),
            None,
        )
        .await
        .expect("BotThread::Work can read originating topic via read_history");
    assert!(
        history.contains("migrate the payment pipeline with zero downtime"),
        "{history}"
    );
    assert!(
        history.contains("dual-write phase is needed first"),
        "{history}"
    );

    // Isolation: BotThread::Work CANNOT read another workspace's topic, a peer thread,
    // or an out-of-scope private project session.
    for forbidden in [other_bot.chat_id.as_str(), peer_chat_id, "chat-private"] {
        let denied = rig
            .core
            .memory
            .tool(
                &thread_id,
                "read_history",
                serde_json::json!({ "session_id": forbidden }),
                None,
            )
            .await;
        assert!(
            denied.is_err(),
            "BotThread::Work must NOT read unrelated chat {forbidden}: {denied:?}"
        );
    }

    // Isolation: a Delegate worker session (plain project session) CANNOT read its
    // originating workspace topic via `read_history`.
    let del_call = rig
        .call_bot_tool(
            &topic,
            "delegate_work",
            serde_json::json!({
                "title": "Isolated worker",
                "project": "sp-plain",
                "prompt": "Verify isolation",
                "worktree": false,
            }),
            None,
        )
        .await;
    assert_ne!(del_call["isError"], true, "{del_call}");
    let del_done = wait_for_some("isolated delegate finishes", || {
        rig.works(&bot.id)
            .into_iter()
            .find(|w| w.title == "Isolated worker" && w.state == WorkState::Done)
    })
    .await;
    let del_worker = &del_done.steps[0].sessions[0];
    let worker_denied = rig
        .core
        .memory
        .tool(
            del_worker,
            "read_history",
            serde_json::json!({ "session_id": topic }),
            None,
        )
        .await;
    assert!(
        worker_denied.is_err(),
        "Delegate worker session must NOT read workspace topic via read_history: {worker_denied:?}"
    );

    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn digest_signals_and_direct_tool_once_per_turn_escalation_hint() {
    let rig = Rig::new();
    let runtime_dir = tempfile::tempdir().unwrap();
    rig.core
        .bots
        .set_pi_runtime(fake_runtime(runtime_dir.path(), true));

    let bot = rig.create_bot(PlanSettings::default()).await;
    let topic_1 = bot.chat_id.clone();
    let topic_2 = rig
        .client()
        .open_workspace_topic(
            &p::OpenWorkspaceTopicRequest {
                bot_id: bot.id.clone(),
                title: Some("Refactor billing".into()),
                ..Default::default()
            },
            Some(&rig.core.device_id),
        )
        .await
        .unwrap()
        .chat_id;

    // 1. Sibling topic (`topic_2`) runs a turn and acquires a real write lease on `sp-repo`
    // via `direct_tool`; while it is working, `topic_1`'s real turn receives `[Workspace now]`
    // reporting BOTH topic context fullness >= 50% AND the sibling checkout write-lease.
    rig.queue_run(&topic_2, "MODE:HOLD hold lease", "hold-lease-1");
    wait_for(
        || support::status(&rig.core, &topic_2) == Some(SessionStatus::Working),
        "topic_2 working",
    )
    .await;
    let repo_file = rig.repo_path.join("billing.rs");
    let lease_reply = rig
        .call_bot_tool(
            &topic_2,
            "direct_tool",
            serde_json::json!({ "tool": "edit", "path": repo_file.to_str().unwrap() }),
            None,
        )
        .await;
    assert_eq!(lease_reply["text"], "allow", "{lease_reply}");

    // Push ~650 KiB of incompressible text into topic_1 so the Loro snapshot
    // exceeds 50% of SOFT_BYTES (1 MiB) and surfaces `Topic context: ~XX%`.
    let mut rng: u64 = 0x9e37_79b9_7f4a_7c15;
    for i in 0..3 {
        let mut chunk = String::with_capacity(230 * 1024);
        for _ in 0..(230 * 1024) {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let ch = (b'!' + (rng % 94) as u8) as char;
            chunk.push(ch);
        }
        push_message(
            &rig.core,
            &topic_1,
            &format!("big-{i}"),
            MessageRole::User,
            &chunk,
            3_000 + i,
        );
    }
    let prompt_1 = rig.say(&topic_1, "check status", "owner-msg-1").await;
    assert!(
        prompt_1.starts_with("[Workspace now, "),
        "expected [Workspace now] block: {prompt_1}"
    );
    assert!(
        prompt_1.contains("Topic context: ~"),
        "expected Topic context fullness >= 50%: {prompt_1}"
    );
    assert!(
        prompt_1.contains("Sibling checkout write-leases: billing (held by \"Refactor billing\")"),
        "expected sibling write-lease signal: {prompt_1}"
    );

    // Finish topic_2's turn -> automatic `release_write_leases` clears the lease;
    // topic_1's next turn refreshes `[Workspace now]` without the sibling write-lease line.
    rig.core
        .doc_host
        .queue_command(&topic_2, SessionCommandPayload::Interrupt {})
        .unwrap();
    wait_for(
        || support::status(&rig.core, &topic_2) != Some(SessionStatus::Working),
        "topic_2 settles after interrupt",
    )
    .await;
    let prompt_2 = rig.say(&topic_1, "check status again", "owner-msg-2").await;
    assert!(
        prompt_2.starts_with("[Workspace now, "),
        "expected refreshed [Workspace now] when lease clears: {prompt_2}"
    );
    assert!(
        !prompt_2.contains("Sibling checkout write-leases:"),
        "{prompt_2}"
    );

    // 2. Direct-work once-per-turn non-blocking escalation hint through BotTool("direct_tool"):
    // preserves exact `text == "allow"` and emits side-band `hint` ONCE on the 6th edited file,
    // then resets on turn settle (`release_write_leases`).
    let plain_str = rig.non_git_path.to_str().unwrap();
    for i in 1..=5 {
        let reply = rig
            .call_bot_tool(
                &topic_2,
                "direct_tool",
                serde_json::json!({ "tool": "edit", "path": format!("{plain_str}/file_{i}.rs") }),
                None,
            )
            .await;
        assert_eq!(reply["text"], "allow", "file {i} allowed: {reply}");
        assert!(
            reply.get("hint").is_none(),
            "no hint before 6 files: {reply}"
        );
    }
    let sixth = rig
        .call_bot_tool(
            &topic_2,
            "direct_tool",
            serde_json::json!({ "tool": "edit", "path": format!("{plain_str}/file_6.rs") }),
            None,
        )
        .await;
    assert_eq!(
        sixth["text"], "allow",
        "ALLOW contract must stay exact 'allow' even when hint is emitted"
    );
    assert!(sixth.get("isError").is_none());
    let hint = sixth["hint"]
        .as_str()
        .expect("hint emitted on 6th edited file");
    assert!(
        hint.contains("6 distinct files") && hint.contains("delegate_work"),
        "{hint}"
    );

    // 7th edited file in the same turn emits NO second hint.
    let seventh = rig
        .call_bot_tool(
            &topic_2,
            "direct_tool",
            serde_json::json!({ "tool": "edit", "path": format!("{plain_str}/file_7.rs") }),
            None,
        )
        .await;
    assert_eq!(seventh["text"], "allow");
    assert!(
        seventh.get("hint").is_none(),
        "at most one hint per turn: {seventh}"
    );

    // Turn settles -> tracker clears -> fresh turn counts from zero again.
    rig.core.bots.release_write_leases(&topic_2);
    let fresh_1 = rig
        .call_bot_tool(
            &topic_2,
            "direct_tool",
            serde_json::json!({ "tool": "edit", "path": format!("{plain_str}/fresh_1.rs") }),
            None,
        )
        .await;
    assert_eq!(fresh_1["text"], "allow");
    assert!(fresh_1.get("hint").is_none());

    rig.core.shutdown().await;
}

/// Start a full E2E-enabled single-device rig backed by an in-process
/// `MockEdge`, real `DeviceTrust` and real `Keyring`, with `test_harness`.
async fn start_e2e_rig() -> (Rig, support::e2e_edge::MockEdge) {
    let edge = support::e2e_edge::MockEdge::start().await;
    edge.set_switch(cypher_e2e::Switch::Manual);
    let dev_id = "dev-e2e-work";
    let keys = cypher_trust::DeviceKeys::generate(dev_id);
    let chain = cypher_trust::TrustChain::genesis(&keys, dev_id, 1).unwrap();
    *edge.trust.entries.lock().unwrap() = chain.entries().to_vec();

    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("device-id"), dev_id).unwrap();
    cypher_secrets::Secret::new(data.join("device-keys.json"))
        .write(&keys.to_bytes())
        .unwrap();

    let runs = RecordedRuns::default();
    let registry = cypher_engine::HarnessRegistry::new();
    registry.register(Arc::new(test_harness(runs.clone())));
    let config = cypher_engine::EdgeConfig::with_static_token(edge.url(), "user-e2e@org-e2e");
    let core = support::test_engine(|| {
        EngineCore::assemble_with_identity(
            &data,
            Arc::new(registry),
            HarnessId::Pi,
            Some(config),
            "org-e2e",
            "user-e2e",
        )
    });

    let trust = cypher_engine::device_trust::DeviceTrust::open(
        &data,
        "user-e2e",
        dev_id,
        dev_id,
        edge.trust.clone(),
    )
    .unwrap();
    trust.sync().await.unwrap();
    core.set_trust(trust.clone());
    let routes = edge.e2e_routes();
    let keyring =
        cypher_engine::e2e::Keyring::open(&data, "user-e2e", Arc::new(trust), routes.clone())
            .unwrap();
    keyring.set_kdf_for_tests(cypher_e2e::recovery::KdfParams {
        m: 19_456,
        t: 1,
        ..cypher_e2e::recovery::KdfParams::with_salt([0; 16])
    });
    core.set_e2e(cypher_engine::e2e::E2e {
        keyring: keyring.clone(),
        edge: routes,
        convert: Default::default(),
    });
    wait_for(|| core.workspace.registry_synced(), "e2e registry joined").await;
    keyring
        .set_up("correct horse battery staple")
        .await
        .expect("e2e keyring setup");
    keyring
        .set_new_chats(true)
        .await
        .expect("encrypt new chats/workspaces");

    let repo_path = root.path().join("sp-repo");
    init_git_repo(&repo_path);
    core.workspace
        .create_space(
            "sp-repo",
            &core.device_id,
            repo_path.to_str().unwrap(),
            Some("billing".into()),
            true,
        )
        .unwrap();
    let non_git_path = root.path().join("sp-plain");
    std::fs::create_dir_all(&non_git_path).unwrap();
    core.workspace
        .create_space(
            "sp-plain",
            &core.device_id,
            non_git_path.to_str().unwrap(),
            Some("plain-dir".into()),
            false,
        )
        .unwrap();
    core.workspace
        .create_space(
            "sp-remote",
            "remote-device-2",
            "/remote/app",
            Some("remote-app".into()),
            true,
        )
        .unwrap();

    (
        Rig {
            core,
            runs,
            repo_path,
            non_git_path,
            _root: root,
        },
        edge,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn e2e_delegated_and_orchestrated_long_cjk_work_settles_with_delta_writes() {
    let (rig, edge) = start_e2e_rig().await;

    let bot = rig.create_bot(PlanSettings::default()).await;
    assert!(
        rig.core.workspace.row_e2e("bots", &bot.id).is_some(),
        "workspace is E2E-encrypted"
    );

    // Owner message in CJK (~800 chars) + 4,000-char CJK delegate prompt +
    // worker returning 2,500-char CJK result.
    let owner_msg = format!("请更新示例文档并补充回归验收：{}", "指".repeat(800));
    push_message(
        &rig.core,
        &bot.chat_id,
        "owner-cjk-1",
        MessageRole::User,
        &owner_msg,
        1_000,
    );
    let long_detail = format!("MODE:LONG_CJK_RESULT {}", "官".repeat(3_950));
    let expected_result = format!("已完成文档更新与回归验收🚀\n{}", "结".repeat(2_500));

    // 1. E2E Delegated work with long CJK detail + long CJK result settles cleanly.
    let del_reply = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "更新示例文档并补充回归验证",
                "project": "sp-repo",
                "prompt": long_detail,
                "summary": "更新示例文档页面与交互验证。",
                "worktree": false,
            }),
            Some("tc-e2e-del"),
        )
        .await;
    assert!(
        del_reply.get("isError").is_none(),
        "delegate_work must succeed under E2E: {del_reply}"
    );
    let del_id = rig
        .works(&bot.id)
        .into_iter()
        .find(|w| w.is_delegate())
        .expect("delegated work created")
        .id;

    // Wait for delegated worker to finish and settle to Done.
    wait_for(
        || rig.work(&del_id).state == WorkState::Done,
        "E2E delegated work with long CJK detail+result settles to Done",
    )
    .await;
    let del_work = rig.work(&del_id);
    assert!(
        del_work.body_rev.is_some(),
        "long CJK detail backed by PlanBody"
    );
    assert!(
        del_work.result_rev.is_some(),
        "long CJK result backed by PlanResult"
    );
    assert!(del_work.sealed_row_units() <= p::WORK_ROW_MAX);
    let del_raw = rig
        .core
        .workspace
        .raw_row(p::KIND_BOT_WORK, &del_id)
        .expect("raw delegated row");
    assert!(del_raw.fields.contains_key("stepsSealed"));
    assert!(del_raw.fields.contains_key("resultSealed"));
    let del_wire = serde_json::to_string(&del_raw).unwrap();
    assert!(
        !del_wire.contains("官官官") && !del_wire.contains("结结结"),
        "E2E wire row leaks no CJK plaintext"
    );
    let del_bodies = rig
        .core
        .doc_host
        .open(&bot.chat_id)
        .unwrap()
        .doc()
        .plan_body(&del_id)
        .expect("planBodies for delegated work");
    let del_text = p::PlanText::of(&del_work, Some(&del_bodies));
    assert_eq!(del_text.detail(0), Some(long_detail.as_str()));
    assert_eq!(del_text.result.as_deref(), Some(expected_result.as_str()));

    // 2. E2E Orchestrated work: propose_plan with long CJK detail -> approve ->
    //    delta `edit_work` (`apply_plan_level` & `finish_work`) leaves unchanged
    //    sealed fields' clocks and ciphertexts untouched -> `finish_work` with
    //    long CJK result settles cleanly.
    let orch_detail = format!("编排步骤详情：{}", "设".repeat(3_900));
    let prop_reply = rig
        .call_bot_tool(
            &bot.chat_id,
            "propose_plan",
            serde_json::json!({
                "title": "多步骤文档更新验证计划",
                "summary": "先改结构再补示例与验证。",
                "steps": [
                    { "title": "重做页面", "project": "sp-repo", "detail": orch_detail },
                ],
            }),
            Some("tc-e2e-orch"),
        )
        .await;
    assert!(
        prop_reply.get("isError").is_none(),
        "propose_plan must succeed under E2E: {prop_reply}"
    );
    let orch_id = rig
        .works(&bot.id)
        .into_iter()
        .find(|w| !w.is_delegate())
        .expect("orchestrated work created")
        .id;

    // Approve plan via Mutate so reconcile_work starts its coordinator thread.
    rig.client()
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({
                "op": "resolveBotPlan",
                "workId": orch_id,
                "approve": true,
            }),
        )
        .await
        .expect("approve plan");
    let thread_id = wait_for_some("orchestration thread started", || {
        let w = rig.work(&orch_id);
        (w.state == WorkState::Running)
            .then_some(w.thread_chat_id)
            .flatten()
    })
    .await;

    // Snapshot raw sealed fields & clocks BEFORE delta edits (`setBotWorkLevel`
    // -> `apply_plan_level` and `finish_work`).
    let raw_before = rig
        .core
        .workspace
        .raw_row(p::KIND_BOT_WORK, &orch_id)
        .expect("raw running orchestrated row");
    let title_clock_before = raw_before.clocks.get("titleSealed").cloned();
    let title_cipher_before = raw_before.fields.get("titleSealed").cloned();
    let instr_clock_before = raw_before.clocks.get("instructionSealed").cloned();
    let instr_cipher_before = raw_before.fields.get("instructionSealed").cloned();
    let summary_clock_before = raw_before.clocks.get("summarySealed").cloned();
    let summary_cipher_before = raw_before.fields.get("summarySealed").cloned();
    assert!(title_clock_before.is_some());
    assert!(instr_clock_before.is_some());
    assert!(summary_clock_before.is_some());

    // Owner changes permission level -> host `apply_plan_level` runs `edit_work`
    // touching only `appliedLevel`.
    rig.client()
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({
                "op": "setBotWorkLevel",
                "workId": orch_id,
                "level": "read-only",
            }),
        )
        .await
        .expect("setBotWorkLevel");
    wait_for(
        || rig.work(&orch_id).applied_level == Some(SandboxLevel::ReadOnly),
        "appliedLevel updated via delta edit_work",
    )
    .await;
    let raw_after_level = rig
        .core
        .workspace
        .raw_row(p::KIND_BOT_WORK, &orch_id)
        .unwrap();
    assert_eq!(
        raw_after_level.clocks.get("titleSealed").cloned(),
        title_clock_before,
        "apply_plan_level delta write must not touch titleSealed"
    );
    assert_eq!(
        raw_after_level.fields.get("titleSealed").cloned(),
        title_cipher_before
    );
    assert_eq!(
        raw_after_level.clocks.get("instructionSealed").cloned(),
        instr_clock_before,
        "apply_plan_level delta write must not touch instructionSealed"
    );
    assert_eq!(
        raw_after_level.fields.get("instructionSealed").cloned(),
        instr_cipher_before
    );
    assert_eq!(
        raw_after_level.clocks.get("summarySealed").cloned(),
        summary_clock_before,
        "apply_plan_level delta write must not touch summarySealed"
    );
    assert_eq!(
        raw_after_level.fields.get("summarySealed").cloned(),
        summary_cipher_before
    );

    // Finish the orchestration with a long CJK result via `finish_work`.
    let orch_result = format!("编排全部完成✅\n{}", "果".repeat(2_800));
    let finish_reply = rig
        .call_bot_tool(
            &thread_id,
            "finish_work",
            serde_json::json!({
                "outcome": "done",
                "result": orch_result,
            }),
            None,
        )
        .await;
    assert!(
        finish_reply.get("isError").is_none(),
        "finish_work must succeed under E2E: {finish_reply}"
    );
    let orch_done = rig.work(&orch_id);
    assert_eq!(orch_done.state, WorkState::Done);
    assert!(orch_done.result_rev.is_some());
    assert!(orch_done.sealed_row_units() <= p::WORK_ROW_MAX);
    let raw_after_finish = rig
        .core
        .workspace
        .raw_row(p::KIND_BOT_WORK, &orch_id)
        .unwrap();
    // Unchanged sealed fields STILL kept their exact original clocks and ciphertexts.
    assert_eq!(
        raw_after_finish.clocks.get("titleSealed").cloned(),
        title_clock_before,
        "finish_work delta write must not re-encrypt unchanged titleSealed"
    );
    assert_eq!(
        raw_after_finish.fields.get("titleSealed").cloned(),
        title_cipher_before
    );
    assert_eq!(
        raw_after_finish.clocks.get("instructionSealed").cloned(),
        instr_clock_before,
        "finish_work delta write must not re-encrypt unchanged instructionSealed"
    );
    assert_eq!(
        raw_after_finish.clocks.get("summarySealed").cloned(),
        summary_clock_before,
        "finish_work delta write must not re-encrypt unchanged summarySealed"
    );
    let orch_bodies = rig
        .core
        .doc_host
        .open(&bot.chat_id)
        .unwrap()
        .doc()
        .plan_body(&orch_id)
        .expect("planBodies for orchestrated work");
    let orch_text = p::PlanText::of(&orch_done, Some(&orch_bodies));
    assert_eq!(orch_text.detail(0), Some(orch_detail.as_str()));
    assert_eq!(orch_text.result.as_deref(), Some(orch_result.as_str()));

    // 3. E2E Orchestrated auto-settle (coordinator ends without calling `finish_work`).
    let auto_detail = format!("MODE:LONG_CJK_RESULT {}", "编".repeat(3_500));
    let auto_prop = rig
        .call_bot_tool(
            &bot.chat_id,
            "propose_plan",
            serde_json::json!({
                "title": "自动结算长中文编排",
                "steps": [
                    { "title": "自动结算", "project": "sp-repo", "detail": auto_detail },
                ],
            }),
            Some("tc-e2e-auto"),
        )
        .await;
    assert!(auto_prop.get("isError").is_none(), "{auto_prop}");
    let auto_id = rig
        .works(&bot.id)
        .into_iter()
        .find(|w| w.title == "自动结算长中文编排")
        .expect("auto-settle plan")
        .id;
    rig.client()
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({
                "op": "resolveBotPlan",
                "workId": auto_id,
                "approve": true,
            }),
        )
        .await
        .expect("approve auto-settle plan");
    wait_for(
        || rig.work(&auto_id).state == WorkState::Done,
        "E2E orchestrated work auto-settles with long CJK detail+result",
    )
    .await;
    let auto_done = rig.work(&auto_id);
    assert!(auto_done.result_rev.is_some());
    assert!(auto_done.sealed_row_units() <= p::WORK_ROW_MAX);
    let auto_bodies = rig
        .core
        .doc_host
        .open(&bot.chat_id)
        .unwrap()
        .doc()
        .plan_body(&auto_id)
        .expect("planBodies for auto-settled work");
    let auto_text = p::PlanText::of(&auto_done, Some(&auto_bodies));
    assert_eq!(auto_text.detail(0), Some(auto_detail.as_str()));
    assert_eq!(auto_text.result.as_deref(), Some(expected_result.as_str()));

    // 4. Legacy near-cap running row (without `body_rev`) settles cleanly via
    //    `follow_delegate_work` -> `settle_work` when its worker finishes with
    //    a long CJK answer, without getting stuck in `running`.
    let now_ms = p::now_ms();
    let worker_id = "legacy-worker-chat";
    rig.core
        .workspace
        .create_chat(
            worker_id,
            Some("sp-repo"),
            None,
            None,
            Some(rig.repo_path.to_str().unwrap().into()),
        )
        .unwrap();
    let legacy_answer = format!("旧任务最终汇报：{}", "汇".repeat(2_200));
    push_message(
        &rig.core,
        worker_id,
        "legacy-ans-1",
        MessageRole::Assistant,
        &legacy_answer,
        now_ms - 1_000,
    );
    rig.core.workspace.record_session(&p::Session {
        chat_id: worker_id.into(),
        device_id: rig.core.device_id.clone(),
        status: SessionStatus::Idle,
        started_at: Some(chrono::DateTime::from_timestamp_millis(now_ms - 5_000).unwrap()),
        updated_at: chrono::DateTime::from_timestamp_millis(now_ms - 1_000).unwrap(),
        subagents: vec![],
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: None,
    });
    // 3,200 CJK chars in `steps[0].detail` without `body_rev` (~13,600 sealed
    // units before `result`, which previously blew past 14,336 on settle).
    let legacy_work = BotWork {
        steered: Vec::new(),
        id: "w-legacy-stuck".into(),
        bot_id: bot.id.clone(),
        kind: WorkKind::Delegate,
        context_entry_id: None,
        worktree: Some(false),
        title: "历史超长中文任务".into(),
        instruction: "历史指令".into(),
        summary: None,
        steps: vec![p::WorkStep {
            id: "1".into(),
            title: "执行".into(),
            project: Some("sp-repo".into()),
            detail: Some("旧".repeat(3_200)),
            state: StepState::Running,
            sessions: vec![worker_id.into()],
            note: None,
            started_at: Some(now_ms - 5_000),
            ended_at: None,
            session_choice: Default::default(),
        }],
        state: WorkState::Running,
        chat_id: bot.chat_id.clone(),
        tool_call_id: None,
        thread_chat_id: None,
        created_at: now_ms - 10_000,
        started_at: Some(now_ms - 5_000),
        ended_at: None,
        result: None,
        decision: Some(p::PlanDecision {
            approve: true,
            at: now_ms - 10_000,
        }),
        stop_requested_at: None,
        notify: false,
        time_limit_minutes: Some(60),
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: None,
        result_rev: None,
        level: None,
        proposed_level: Some(SandboxLevel::WorkspaceWrite),
        level_quote: None,
        applied_level: Some(SandboxLevel::WorkspaceWrite),
        last_seen_at: None,
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &legacy_work.id,
            &legacy_work,
            cypher_engine::RecordFields::All,
        )
        .expect("insert legacy near-cap running row");

    wait_for(
        || rig.work("w-legacy-stuck").state == WorkState::Done,
        "legacy near-cap E2E running row settles cleanly instead of sticking",
    )
    .await;
    let settled_legacy = rig.work("w-legacy-stuck");
    assert!(settled_legacy.result_rev.is_some());
    assert!(settled_legacy.sealed_row_units() <= p::WORK_ROW_MAX);
    let legacy_bodies = rig
        .core
        .doc_host
        .open(&bot.chat_id)
        .unwrap()
        .doc()
        .plan_body("w-legacy-stuck")
        .expect("planBodies for legacy settled work");
    let legacy_text = p::PlanText::of(&settled_legacy, Some(&legacy_bodies));
    assert_eq!(legacy_text.result.as_deref(), Some(legacy_answer.as_str()));

    // Wait for every settled botWork row to reach MockEdge's registry room and
    // verify zero CJK plaintext leaked anywhere on the Edge.
    for id in [
        del_id.as_str(),
        orch_id.as_str(),
        auto_id.as_str(),
        "w-legacy-stuck",
    ] {
        wait_for(
            || {
                edge.registry
                    .row(p::KIND_BOT_WORK, id)
                    .and_then(|r| r.fields.get("state").cloned())
                    == Some(serde_json::json!("done"))
            },
            "settled E2E botWork row synced to MockEdge",
        )
        .await;
    }
    for canary in ["官官官", "结结结", "设设设", "果果果", "汇汇汇"] {
        assert!(
            edge.find(canary).is_empty(),
            "E2E canary {canary} leaked to MockEdge"
        );
    }

    rig.core.shutdown().await;
}

fn synthetic_chat_config() -> p::ChatConfig {
    p::ChatConfig {
        harness: HarnessId::Pi,
        model: None,
        reasoning: None,
        model_options: Default::default(),
        sandbox: SandboxLevel::WorkspaceWrite,
        computer_use: None,
    }
}

fn insert_orchestrate_thread(rig: &Rig, bot: &Bot, work_id: &str, thread_id: &str, title: &str) {
    let now = chrono::Utc::now();
    rig.core
        .workspace
        .import_chat_row(&p::Chat {
            id: thread_id.into(),
            device_id: rig.core.device_id.clone(),
            title: Some(title.into()),
            archived: false,
            pinned: false,
            cwd: Some(rig.non_git_path.to_str().unwrap().into()),
            branch: None,
            checkout_id: None,
            config: Some(synthetic_chat_config()),
            last_message_preview: None,
            last_message_at: None,
            created_at: now,
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            last_seen_at: Some(now),
            room_gen: Some(2),
            child: None,
            memory: None,
            started_by: None,
            bot: Some(BotChat::thread(
                &bot.id,
                BotOrigin::Owner,
                BotThread::Work {
                    work_id: work_id.into(),
                },
            )),
            runtime: None,
            encryption: None,
        })
        .unwrap();
}

fn insert_delegate_worker(rig: &Rig, bot: &Bot, work_id: &str, worker_id: &str) {
    rig.core
        .workspace
        .create_chat(
            worker_id,
            Some("sp-plain"),
            None,
            Some(synthetic_chat_config()),
            Some(rig.non_git_path.to_str().unwrap().into()),
        )
        .unwrap();
    rig.core
        .workspace
        .set_chat_started_by(
            worker_id,
            &p::ChatStartedBy {
                bot_id: bot.id.clone(),
                work_id: Some(work_id.into()),
            },
        )
        .unwrap();
}

fn record_session_row(
    rig: &Rig,
    chat_id: &str,
    status: SessionStatus,
    started_ms: i64,
    updated_ms: i64,
    asking: Option<p::SessionAsk>,
) {
    rig.core.workspace.record_session(&p::Session {
        chat_id: chat_id.into(),
        device_id: rig.core.device_id.clone(),
        status,
        started_at: Some(chrono::DateTime::from_timestamp_millis(started_ms).unwrap()),
        updated_at: chrono::DateTime::from_timestamp_millis(updated_ms).unwrap(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking,
    });
}

struct SyntheticWork<'a> {
    id: &'a str,
    kind: WorkKind,
    title: &'a str,
    started_at: i64,
    time_limit_minutes: u32,
    thread_chat_id: Option<&'a str>,
    worker_id: Option<&'a str>,
    stop_requested_at: Option<i64>,
}

fn synthetic_running_work(bot: &Bot, spec: SyntheticWork<'_>) -> BotWork {
    BotWork {
        steered: Vec::new(),
        id: spec.id.into(),
        bot_id: bot.id.clone(),
        kind: spec.kind,
        context_entry_id: None,
        worktree: spec.kind.is_delegate().then_some(false),
        title: spec.title.into(),
        instruction: spec.title.into(),
        summary: None,
        steps: vec![p::WorkStep {
            id: "1".into(),
            title: "Execute".into(),
            project: Some("sp-plain".into()),
            detail: Some("Run task".into()),
            state: StepState::Running,
            sessions: spec.worker_id.into_iter().map(String::from).collect(),
            note: None,
            started_at: Some(spec.started_at),
            ended_at: None,
            session_choice: Default::default(),
        }],
        state: WorkState::Running,
        chat_id: bot.chat_id.clone(),
        tool_call_id: None,
        thread_chat_id: spec.thread_chat_id.map(String::from),
        created_at: spec.started_at - 1_000,
        started_at: Some(spec.started_at),
        ended_at: None,
        result: None,
        decision: Some(p::PlanDecision {
            approve: true,
            at: spec.started_at - 1_000,
        }),
        stop_requested_at: spec.stop_requested_at,
        notify: false,
        time_limit_minutes: Some(spec.time_limit_minutes),
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: None,
        result_rev: None,
        level: None,
        proposed_level: Some(SandboxLevel::WorkspaceWrite),
        level_quote: None,
        applied_level: Some(SandboxLevel::WorkspaceWrite),
        last_seen_at: None,
    }
}

fn put_work(rig: &Rig, work: &BotWork) {
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &work.id,
            work,
            cypher_engine::RecordFields::All,
        )
        .expect("insert botWork row");
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_work_settles_idle_work_before_deadline_warning_and_budget_stop() {
    let rig = Rig::new();
    let bot = rig.create_bot(PlanSettings::default()).await;
    let now_ms = p::now_ms();

    let time_limit_steers = |chat_id: &str| {
        rig.core
            .doc_host
            .open(chat_id)
            .unwrap()
            .doc()
            .read_commands()
            .unwrap()
            .into_iter()
            .filter(|c| {
                matches!(
                    &c.payload,
                    SessionCommandPayload::Steer { prompt, .. } if prompt.contains("time limit")
                )
            })
            .count()
    };
    let target_runs = |chat_id: &str| {
        rig.runs
            .lock()
            .unwrap()
            .iter()
            .filter(|(cid, _, _)| cid == chat_id)
            .count()
    };

    // 1a. Warning-window settlement race (Delegate):
    // Worker is already Idle with a final answer while started_at is inside the
    // deadline warning window (50m elapsed of 60m limit, warned_at == None).
    // reconcile_work must settle Done without queueing a deadline Steer or
    // waking the worker for a second turn.
    let warn_del_id = "w-warn-race-delegate";
    let warn_del_worker = "chat-warn-race-delegate";
    let warn_del_started = now_ms - 50 * 60_000;
    let warn_del_answer = "Delegate completed inside warning window.";
    insert_delegate_worker(&rig, &bot, warn_del_id, warn_del_worker);
    push_message(
        &rig.core,
        warn_del_worker,
        "wd-ans",
        MessageRole::Assistant,
        warn_del_answer,
        now_ms - 1_000,
    );
    record_session_row(
        &rig,
        warn_del_worker,
        SessionStatus::Idle,
        warn_del_started,
        now_ms - 1_000,
        None,
    );
    put_work(
        &rig,
        &synthetic_running_work(
            &bot,
            SyntheticWork {
                id: warn_del_id,
                kind: WorkKind::Delegate,
                title: "Delegate warning race",
                started_at: warn_del_started,
                time_limit_minutes: 60,
                thread_chat_id: None,
                worker_id: Some(warn_del_worker),
                stop_requested_at: None,
            },
        ),
    );
    wait_for(
        || rig.work(warn_del_id).state == WorkState::Done,
        "Delegate settles Done inside warning window",
    )
    .await;
    rig.a_pass().await;
    let settled = rig.work(warn_del_id);
    assert_eq!(settled.state, WorkState::Done);
    assert_eq!(settled.result.as_deref(), Some(warn_del_answer));
    assert_eq!(
        settled.warned_at, None,
        "must not record a deadline warning"
    );
    assert_eq!(
        time_limit_steers(warn_del_worker),
        0,
        "must not queue a time-limit Steer onto an Idle Delegate worker"
    );
    assert_eq!(
        target_runs(warn_del_worker),
        0,
        "must not wake Idle Delegate worker for a second turn"
    );

    // 1b. Warning-window settlement race (Orchestrate):
    // Coordinator thread is already Idle with a final answer inside the
    // deadline warning window. Must settle Done with no Steer and no rerun.
    let warn_orch_id = "w-warn-race-orchestrate";
    let warn_orch_thread = "chat-warn-race-orchestrate";
    let warn_orch_started = now_ms - 50 * 60_000;
    let warn_orch_answer = "Orchestrate completed inside warning window.";
    insert_orchestrate_thread(
        &rig,
        &bot,
        warn_orch_id,
        warn_orch_thread,
        "Orchestrate warning race",
    );
    push_message(
        &rig.core,
        warn_orch_thread,
        "wo-ans",
        MessageRole::Assistant,
        warn_orch_answer,
        now_ms - 1_000,
    );
    record_session_row(
        &rig,
        warn_orch_thread,
        SessionStatus::Idle,
        warn_orch_started,
        now_ms - 1_000,
        None,
    );
    put_work(
        &rig,
        &synthetic_running_work(
            &bot,
            SyntheticWork {
                id: warn_orch_id,
                kind: WorkKind::Orchestrate,
                title: "Orchestrate warning race",
                started_at: warn_orch_started,
                time_limit_minutes: 60,
                thread_chat_id: Some(warn_orch_thread),
                worker_id: None,
                stop_requested_at: None,
            },
        ),
    );
    wait_for(
        || rig.work(warn_orch_id).state == WorkState::Done,
        "Orchestrate settles Done inside warning window",
    )
    .await;
    rig.a_pass().await;
    let settled = rig.work(warn_orch_id);
    assert_eq!(settled.state, WorkState::Done);
    assert_eq!(settled.result.as_deref(), Some(warn_orch_answer));
    assert_eq!(
        settled.warned_at, None,
        "must not record a deadline warning"
    );
    assert_eq!(
        time_limit_steers(warn_orch_thread),
        0,
        "must not queue a time-limit Steer onto an Idle coordinator thread"
    );
    assert_eq!(
        target_runs(warn_orch_thread),
        0,
        "must not wake Idle coordinator thread for a second turn"
    );

    // 1c. Terminal-session guard inside warn_before_deadline:
    // A dead Idle Delegate worker with an open question stays Running/Asking
    // (does not settle), yet warn_before_deadline must NOT steer it and wake
    // the Idle session.
    let dead_ask_id = "w-warn-dead-asking";
    let dead_ask_worker = "chat-warn-dead-asking";
    let dead_ask_started = now_ms - 50 * 60_000;
    insert_delegate_worker(&rig, &bot, dead_ask_id, dead_ask_worker);
    record_session_row(
        &rig,
        dead_ask_worker,
        SessionStatus::Idle,
        dead_ask_started,
        now_ms - 1_000,
        Some(p::SessionAsk {
            request_id: "req-dead-ask".into(),
            asked_at: now_ms - 2_000,
            permission: None,
            tone: None,
            asked_by: None,
            from_chat_id: None,
            goal: None,
        }),
    );
    put_work(
        &rig,
        &synthetic_running_work(
            &bot,
            SyntheticWork {
                id: dead_ask_id,
                kind: WorkKind::Delegate,
                title: "Dead asking session in warn window",
                started_at: dead_ask_started,
                time_limit_minutes: 60,
                thread_chat_id: None,
                worker_id: Some(dead_ask_worker),
                stop_requested_at: None,
            },
        ),
    );
    wait_for(
        || rig.work(dead_ask_id).steps[0].state == StepState::Asking,
        "dead-asking worker moves step to Asking",
    )
    .await;
    rig.a_pass().await;
    let asking_work = rig.work(dead_ask_id);
    assert_eq!(asking_work.state, WorkState::Running);
    assert_eq!(asking_work.warned_at, None);
    assert_eq!(
        time_limit_steers(dead_ask_worker),
        0,
        "warn_before_deadline must skip Idle sessions even when work stays Running"
    );
    assert_eq!(target_runs(dead_ask_worker), 0);

    // 2a. Over-budget settlement race (Delegate):
    // Worker finished and is Idle with its real result, but reconcile_work runs
    // after the 60m deadline. Must settle Done and preserve the result instead
    // of stopping for time limit.
    let over_del_id = "w-over-budget-race-delegate";
    let over_del_worker = "chat-over-budget-race-delegate";
    let over_del_started = now_ms - 65 * 60_000;
    let over_del_answer = "Delegate finished just before time limit.";
    insert_delegate_worker(&rig, &bot, over_del_id, over_del_worker);
    push_message(
        &rig.core,
        over_del_worker,
        "od-ans",
        MessageRole::Assistant,
        over_del_answer,
        now_ms - 1_000,
    );
    record_session_row(
        &rig,
        over_del_worker,
        SessionStatus::Idle,
        over_del_started,
        now_ms - 1_000,
        None,
    );
    put_work(
        &rig,
        &synthetic_running_work(
            &bot,
            SyntheticWork {
                id: over_del_id,
                kind: WorkKind::Delegate,
                title: "Delegate over-budget race",
                started_at: over_del_started,
                time_limit_minutes: 60,
                thread_chat_id: None,
                worker_id: Some(over_del_worker),
                stop_requested_at: None,
            },
        ),
    );
    wait_for(
        || rig.work(over_del_id).state == WorkState::Done,
        "Delegate settles Done even when reconcile_work runs past deadline",
    )
    .await;
    rig.a_pass().await;
    let settled = rig.work(over_del_id);
    assert_eq!(settled.state, WorkState::Done);
    assert_eq!(settled.result.as_deref(), Some(over_del_answer));

    // 2b. Over-budget settlement race (Orchestrate):
    // Coordinator thread finished and is Idle with its real result, but
    // reconcile_work runs after the 60m deadline. Must settle Done and preserve
    // the result instead of stopping for time limit.
    let over_orch_id = "w-over-budget-race-orchestrate";
    let over_orch_thread = "chat-over-budget-race-orchestrate";
    let over_orch_started = now_ms - 65 * 60_000;
    let over_orch_answer = "Orchestrate finished just before time limit.";
    insert_orchestrate_thread(
        &rig,
        &bot,
        over_orch_id,
        over_orch_thread,
        "Orchestrate over-budget race",
    );
    push_message(
        &rig.core,
        over_orch_thread,
        "oo-ans",
        MessageRole::Assistant,
        over_orch_answer,
        now_ms - 1_000,
    );
    record_session_row(
        &rig,
        over_orch_thread,
        SessionStatus::Idle,
        over_orch_started,
        now_ms - 1_000,
        None,
    );
    put_work(
        &rig,
        &synthetic_running_work(
            &bot,
            SyntheticWork {
                id: over_orch_id,
                kind: WorkKind::Orchestrate,
                title: "Orchestrate over-budget race",
                started_at: over_orch_started,
                time_limit_minutes: 60,
                thread_chat_id: Some(over_orch_thread),
                worker_id: None,
                stop_requested_at: None,
            },
        ),
    );
    wait_for(
        || rig.work(over_orch_id).state == WorkState::Done,
        "Orchestrate settles Done even when reconcile_work runs past deadline",
    )
    .await;
    rig.a_pass().await;
    let settled = rig.work(over_orch_id);
    assert_eq!(settled.state, WorkState::Done);
    assert_eq!(settled.result.as_deref(), Some(over_orch_answer));

    rig.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_work_over_budget_guards_and_manual_stop_priority() {
    let rig = Rig::new();
    let bot = rig.create_bot(PlanSettings::default()).await;
    let expected_timeout = "It ran past its time limit of 1 hour, so it was stopped.";

    let run_commands = |chat_id: &str| {
        rig.core
            .doc_host
            .open(chat_id)
            .unwrap()
            .doc()
            .read_commands()
            .unwrap()
            .into_iter()
            .filter(|c| matches!(&c.payload, SessionCommandPayload::Run { .. }))
            .count()
    };
    let target_runs = |chat_id: &str| {
        rig.runs
            .lock()
            .unwrap()
            .iter()
            .filter(|(cid, _, _)| cid == chat_id)
            .count()
    };

    // 3a. Still Working past deadline -> Stopped with timeout reason (Delegate).
    let hold_del = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Over-budget working Delegate",
                "project": "sp-plain",
                "prompt": "MODE:HOLD stay working",
                "worktree": false,
                "time_limit_minutes": 60,
            }),
            None,
        )
        .await;
    assert_ne!(hold_del["isError"], true, "{hold_del}");
    let working_del = wait_for_some("holding Delegate is Running", || {
        rig.works(&bot.id).into_iter().find(|w| {
            w.title == "Over-budget working Delegate"
                && w.state == WorkState::Running
                && !w.steps[0].sessions.is_empty()
        })
    })
    .await;
    let working_del_worker = working_del.steps[0].sessions[0].clone();
    wait_for(
        || {
            rig.core
                .sessions
                .session_status(&working_del_worker)
                .is_some_and(|s| s.status == SessionStatus::Working)
        },
        "Delegate worker is Working",
    )
    .await;
    let mut over = serde_json::Map::new();
    over.insert("startedAt".into(), (p::now_ms() - 65 * 60_000).into());
    rig.core
        .workspace
        .update_record(p::KIND_BOT_WORK, &working_del.id, over)
        .unwrap();
    wait_for(
        || rig.work(&working_del.id).state == WorkState::Stopped,
        "working Delegate stops past budget",
    )
    .await;
    assert_eq!(
        rig.work(&working_del.id).result.as_deref(),
        Some(expected_timeout)
    );
    wait_for(
        || {
            rig.core
                .sessions
                .session_status(&working_del_worker)
                .is_some_and(|s| s.status == SessionStatus::Idle)
        },
        "over-budget Delegate worker interrupted to Idle",
    )
    .await;

    // 3a (cont). Still Working past deadline -> Stopped with timeout reason (Orchestrate).
    push_message(
        &rig.core,
        &bot.chat_id,
        "owner-orch-budget",
        MessageRole::User,
        "Run an orchestration plan",
        p::now_ms(),
    );
    let prop = rig
        .call_bot_tool(
            &bot.chat_id,
            "propose_plan",
            serde_json::json!({
                "title": "Over-budget working Orchestrate",
                "time_limit_minutes": 60,
                "steps": [
                    { "title": "Step 1", "project": "sp-plain" },
                ],
            }),
            Some("tc-over-budget-orch"),
        )
        .await;
    assert!(prop.get("isError").is_none(), "{prop}");
    let working_orch_id = rig
        .works(&bot.id)
        .into_iter()
        .find(|w| w.title == "Over-budget working Orchestrate")
        .expect("proposed plan")
        .id;
    rig.client()
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({
                "op": "resolveBotPlan",
                "workId": working_orch_id,
                "approve": true,
            }),
        )
        .await
        .expect("approve plan");
    let working_orch_thread = wait_for_some("Orchestrate thread created", || {
        let w = rig.work(&working_orch_id);
        (w.state == WorkState::Running)
            .then_some(w.thread_chat_id)
            .flatten()
    })
    .await;
    wait_for(
        || {
            rig.core
                .sessions
                .session_status(&working_orch_thread)
                .is_some_and(|s| s.status == SessionStatus::Working)
        },
        "Orchestrate thread is Working",
    )
    .await;
    let mut over = serde_json::Map::new();
    over.insert("startedAt".into(), (p::now_ms() - 65 * 60_000).into());
    rig.core
        .workspace
        .update_record(p::KIND_BOT_WORK, &working_orch_id, over)
        .unwrap();
    wait_for(
        || rig.work(&working_orch_id).state == WorkState::Stopped,
        "working Orchestrate stops past budget",
    )
    .await;
    assert_eq!(
        rig.work(&working_orch_id).result.as_deref(),
        Some(expected_timeout)
    );
    wait_for(
        || {
            rig.core
                .sessions
                .session_status(&working_orch_thread)
                .is_some_and(|s| s.status == SessionStatus::Idle)
        },
        "over-budget Orchestrate thread interrupted to Idle",
    )
    .await;

    // 3b. Still Asking past deadline -> Stopped with timeout reason (live AwaitingInput + dead Idle asking).
    let ask_del = rig
        .call_bot_tool(
            &bot.chat_id,
            "delegate_work",
            serde_json::json!({
                "title": "Over-budget asking Delegate",
                "project": "sp-plain",
                "prompt": "MODE:ASK ask owner before finishing",
                "worktree": false,
                "time_limit_minutes": 60,
            }),
            None,
        )
        .await;
    assert_ne!(ask_del["isError"], true, "{ask_del}");
    let asking_del = wait_for_some("asking Delegate reaches Asking", || {
        rig.works(&bot.id).into_iter().find(|w| {
            w.title == "Over-budget asking Delegate"
                && w.state == WorkState::Running
                && w.steps[0].state == StepState::Asking
        })
    })
    .await;
    let mut over = serde_json::Map::new();
    over.insert("startedAt".into(), (p::now_ms() - 65 * 60_000).into());
    rig.core
        .workspace
        .update_record(p::KIND_BOT_WORK, &asking_del.id, over)
        .unwrap();
    wait_for(
        || rig.work(&asking_del.id).state == WorkState::Stopped,
        "live Asking Delegate stops past budget",
    )
    .await;
    assert_eq!(
        rig.work(&asking_del.id).result.as_deref(),
        Some(expected_timeout)
    );

    let now_ms = p::now_ms();
    let dead_ask_over_id = "w-over-budget-dead-asking";
    let dead_ask_over_worker = "chat-over-budget-dead-asking";
    insert_delegate_worker(&rig, &bot, dead_ask_over_id, dead_ask_over_worker);
    push_message(
        &rig.core,
        dead_ask_over_worker,
        "dao-ans",
        MessageRole::Assistant,
        "Waiting on your choice.",
        now_ms - 1_000,
    );
    record_session_row(
        &rig,
        dead_ask_over_worker,
        SessionStatus::Idle,
        now_ms - 65 * 60_000,
        now_ms - 1_000,
        Some(p::SessionAsk {
            request_id: "req-dead-over".into(),
            asked_at: now_ms - 2_000,
            permission: None,
            tone: None,
            asked_by: None,
            from_chat_id: None,
            goal: None,
        }),
    );
    put_work(
        &rig,
        &synthetic_running_work(
            &bot,
            SyntheticWork {
                id: dead_ask_over_id,
                kind: WorkKind::Delegate,
                title: "Dead asking Delegate past budget",
                started_at: now_ms - 65 * 60_000,
                time_limit_minutes: 60,
                thread_chat_id: None,
                worker_id: Some(dead_ask_over_worker),
                stop_requested_at: None,
            },
        ),
    );
    wait_for(
        || rig.work(dead_ask_over_id).state == WorkState::Stopped,
        "dead-asking Delegate stops past budget instead of settling Done",
    )
    .await;
    assert_eq!(
        rig.work(dead_ask_over_id).result.as_deref(),
        Some(expected_timeout)
    );

    // 3c. Over-budget and never dispatched (`allow_repair = false`):
    // - Orchestrate missing thread_chat_id must stop without creating a thread.
    let no_thread_id = "w-over-budget-no-thread";
    put_work(
        &rig,
        &synthetic_running_work(
            &bot,
            SyntheticWork {
                id: no_thread_id,
                kind: WorkKind::Orchestrate,
                title: "Over-budget missing thread",
                started_at: now_ms - 65 * 60_000,
                time_limit_minutes: 60,
                thread_chat_id: None,
                worker_id: None,
                stop_requested_at: None,
            },
        ),
    );
    wait_for(
        || rig.work(no_thread_id).state == WorkState::Stopped,
        "over-budget Orchestrate without thread stops directly",
    )
    .await;
    rig.a_pass().await;
    let stopped_no_thread = rig.work(no_thread_id);
    assert_eq!(stopped_no_thread.result.as_deref(), Some(expected_timeout));
    assert_eq!(
        stopped_no_thread.thread_chat_id, None,
        "must not allocate or create a thread past budget"
    );
    let created_threads = rig
        .core
        .workspace
        .read_chats()
        .unwrap()
        .into_iter()
        .filter(|c| {
            matches!(
                c.bot.as_ref().map(|b| &b.thread),
                Some(BotThread::Work { work_id }) if work_id == no_thread_id
            )
        })
        .count();
    assert_eq!(created_threads, 0, "no orchestration thread created");

    // - Orchestrate with existing thread but row.is_none() && !commands.any
    //   must stop without queueing a brief Run command.
    let undisp_orch_id = "w-over-budget-undispatched-orch";
    let undisp_orch_thread = "chat-over-budget-undispatched-orch";
    insert_orchestrate_thread(
        &rig,
        &bot,
        undisp_orch_id,
        undisp_orch_thread,
        "Over-budget undispatched Orchestrate",
    );
    put_work(
        &rig,
        &synthetic_running_work(
            &bot,
            SyntheticWork {
                id: undisp_orch_id,
                kind: WorkKind::Orchestrate,
                title: "Over-budget undispatched Orchestrate",
                started_at: now_ms - 65 * 60_000,
                time_limit_minutes: 60,
                thread_chat_id: Some(undisp_orch_thread),
                worker_id: None,
                stop_requested_at: None,
            },
        ),
    );
    wait_for(
        || rig.work(undisp_orch_id).state == WorkState::Stopped,
        "over-budget undispatched Orchestrate stops directly",
    )
    .await;
    rig.a_pass().await;
    assert_eq!(
        rig.work(undisp_orch_id).result.as_deref(),
        Some(expected_timeout)
    );
    assert_eq!(
        run_commands(undisp_orch_thread),
        0,
        "must not dispatch brief Run past budget"
    );
    assert_eq!(target_runs(undisp_orch_thread), 0);

    // - Delegate with existing worker chat but row.is_none() && !commands.any
    //   must stop without queueing a delegate Run command.
    let undisp_del_id = "w-over-budget-undispatched-del";
    let undisp_del_worker = "chat-over-budget-undispatched-del";
    insert_delegate_worker(&rig, &bot, undisp_del_id, undisp_del_worker);
    put_work(
        &rig,
        &synthetic_running_work(
            &bot,
            SyntheticWork {
                id: undisp_del_id,
                kind: WorkKind::Delegate,
                title: "Over-budget undispatched Delegate",
                started_at: now_ms - 65 * 60_000,
                time_limit_minutes: 60,
                thread_chat_id: None,
                worker_id: Some(undisp_del_worker),
                stop_requested_at: None,
            },
        ),
    );
    wait_for(
        || rig.work(undisp_del_id).state == WorkState::Stopped,
        "over-budget undispatched Delegate stops directly",
    )
    .await;
    rig.a_pass().await;
    assert_eq!(
        rig.work(undisp_del_id).result.as_deref(),
        Some(expected_timeout)
    );
    assert_eq!(
        run_commands(undisp_del_worker),
        0,
        "must not dispatch delegate Run past budget"
    );
    assert_eq!(target_runs(undisp_del_worker), 0);

    // 4. Manual Stop priority does not regress (Delegate + Orchestrate):
    // stop_requested_at.is_some() still wins over both Idle settlement and
    // over-budget timeout stop.
    let manual_del_id = "w-manual-stop-priority-del";
    let manual_del_worker = "chat-manual-stop-priority-del";
    insert_delegate_worker(&rig, &bot, manual_del_id, manual_del_worker);
    push_message(
        &rig.core,
        manual_del_worker,
        "msd-ans",
        MessageRole::Assistant,
        "Delegate finished right as owner stopped.",
        now_ms - 1_000,
    );
    record_session_row(
        &rig,
        manual_del_worker,
        SessionStatus::Idle,
        now_ms - 65 * 60_000,
        now_ms - 1_000,
        None,
    );
    put_work(
        &rig,
        &synthetic_running_work(
            &bot,
            SyntheticWork {
                id: manual_del_id,
                kind: WorkKind::Delegate,
                title: "Manual stop Delegate",
                started_at: now_ms - 65 * 60_000,
                time_limit_minutes: 60,
                thread_chat_id: None,
                worker_id: Some(manual_del_worker),
                stop_requested_at: Some(now_ms),
            },
        ),
    );
    wait_for(
        || rig.work(manual_del_id).state == WorkState::Stopped,
        "manual Stop wins for Delegate",
    )
    .await;
    assert_eq!(
        rig.work(manual_del_id).result,
        None,
        "manual Stop does not write timeout reason or settled result"
    );

    let manual_orch_id = "w-manual-stop-priority-orch";
    let manual_orch_thread = "chat-manual-stop-priority-orch";
    insert_orchestrate_thread(
        &rig,
        &bot,
        manual_orch_id,
        manual_orch_thread,
        "Manual stop Orchestrate",
    );
    push_message(
        &rig.core,
        manual_orch_thread,
        "mso-ans",
        MessageRole::Assistant,
        "Orchestrate finished right as owner stopped.",
        now_ms - 1_000,
    );
    record_session_row(
        &rig,
        manual_orch_thread,
        SessionStatus::Idle,
        now_ms - 65 * 60_000,
        now_ms - 1_000,
        None,
    );
    put_work(
        &rig,
        &synthetic_running_work(
            &bot,
            SyntheticWork {
                id: manual_orch_id,
                kind: WorkKind::Orchestrate,
                title: "Manual stop Orchestrate",
                started_at: now_ms - 65 * 60_000,
                time_limit_minutes: 60,
                thread_chat_id: Some(manual_orch_thread),
                worker_id: None,
                stop_requested_at: Some(now_ms),
            },
        ),
    );
    wait_for(
        || rig.work(manual_orch_id).state == WorkState::Stopped,
        "manual Stop wins for Orchestrate",
    )
    .await;
    assert_eq!(
        rig.work(manual_orch_id).result,
        None,
        "manual Stop does not write timeout reason or settled result"
    );

    rig.core.shutdown().await;
}
