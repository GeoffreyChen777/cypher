//! Native in-place workspace host migration (`MigrateBot`) and its four
//! handoff safeguards:
//! - Online idle migration (all assets preserved, `MemoryStore.hostDeviceId`
//!   updated, topic rollover/digest/tail, opening handoff post, `HostMoved`
//!   activity, selected-project warning, optional scope override, self/missing
//!   refusals).
//! - Busy rejection (active main-chat turn, running `botWork` plan, running
//!   workspace routine; running project routine does NOT block).
//! - Offline-host refusal + `forceOffline: true` takeover with warning.
//! - Notice watermark (`migratedAt`): pre-migration finished work/routine
//!   results are suppressed on the destination host's empty notice ledger,
//!   while post-migration results are announced.
//! - Routine thread `device_id` guard & peer thread `device_id` guard.
//! - `BotRoom` backfill & takeover (`POST /publish` with new host via fake
//!   `BotEdge`, old host stops publishing/polling/revoking, round-trip A→B→A
//!   re-publishes).
//! - Encrypted workspace migration (locked destination fails closed, converting
//!   workspace fails closed, unlocked destination succeeds and creates an
//!   encrypted new main topic chat while keeping sealed fields sealed).
//! - Uncached closed topic summary retry/fallback without summarizing 0
//!   messages.

use std::sync::{Arc, Mutex};

use chrono::Utc;
use cypher_doc::{MessagePart, MessageRole, MessageStatus, RowKeys, Sealer, SessionMessageEntry};
use cypher_e2e::fields::WORKSPACE_NAME;
use cypher_e2e::{AccountKey, KeyRing, RowE2e, RowState};
use cypher_engine::{EngineCore, HarnessRegistry, RecordFields as Fields};
use cypher_proto::{
    self as p, ActivityKind, Bot, BotChat, BotConnection, BotOrigin, BotPost, BotRoutine, BotScope,
    BotSegment, BotThread, BotWork, Chat, ChatConfig, HarnessId, MemoryScope, MigrateBotReply,
    ProjectGrant, ReasoningLevel, ReplyMode, RoutineTarget, RunOutcome, RunRecord, SandboxLevel,
    Schedule, SegmentReason, SegmentState, Session, SessionStatus, SummaryState, WorkState,
    WorkStep,
};
use cypher_rpc::methods;

use crate::support;
use crate::support::bot_edge::FakeHub;
use support::wait_for;

type Runs = Arc<Mutex<Vec<p::RunRequest>>>;

struct Node {
    core: EngineCore,
    runs: Runs,
    data: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

fn node(device_id: &str) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("device-id"), device_id).unwrap();
    let runs = Runs::default();
    let runs_hook = runs.clone();
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(support::TestHarness::new(
        HarnessId::Pi,
        "Bot",
        move |request, _controls| {
            runs_hook.lock().unwrap().push(request.clone());
            support::reply(HarnessId::Pi, &request, "sess", "Noted.")
        },
    )));
    let core = support::test_engine(|| {
        EngineCore::assemble(&data, Arc::new(registry), HarnessId::Pi, None)
    });
    Node {
        core,
        runs,
        data,
        _dir: dir,
    }
}

async fn call_raw(
    core: &EngineCore,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, cypher_rpc::RpcError> {
    cypher_rpc::memory_client(core.rpc_service())
        .call(method, params)
        .await
}

async fn call(core: &EngineCore, method: &str, params: serde_json::Value) -> serde_json::Value {
    call_raw(core, method, params)
        .await
        .unwrap_or_else(|err| panic!("{method}: {err}"))
}

async fn create_bot_on(core: &EngineCore, name: &str, scope: BotScope) -> Bot {
    serde_json::from_value(
        call(
            core,
            methods::CREATE_BOT,
            serde_json::json!({
                "targetDeviceId": core.device_id,
                "name": name,
                "instructions": "Keep deploys boring.",
                "scope": scope,
                "model": "claude-sonnet",
                "reasoning": "high",
            }),
        )
        .await,
    )
    .unwrap()
}

fn push_text(core: &EngineCore, chat_id: &str, id: &str, role: MessageRole, text: &str, at: i64) {
    let handle = core.doc_host.open(chat_id).unwrap();
    handle
        .doc()
        .push_message(&SessionMessageEntry {
            id: id.into(),
            role,
            parts: vec![MessagePart::Text {
                id: format!("{id}-p0"),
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

fn seed_memory_store(core: &EngineCore, bot_id: &str, host_device_id: &str) -> String {
    let store_id = MemoryScope::Workspace {
        bot_id: bot_id.to_string(),
    }
    .store_id("");
    let store = serde_json::json!({
        "id": store_id,
        "scope": MemoryScope::Workspace { bot_id: bot_id.to_string() },
        "hostDeviceId": host_device_id,
        "createdAt": 1_000,
    });
    core.workspace
        .put_record(p::KIND_MEMORY_STORES, &store_id, &store, Fields::All)
        .unwrap();
    store_id
}

fn seed_segment(core: &EngineCore, bot_id: &str, chat_id: &str, seq: u32, opened_at: i64) {
    let seg = BotSegment {
        id: chat_id.to_string(),
        bot_id: bot_id.to_string(),
        chat_id: chat_id.to_string(),
        seq,
        state: SegmentState::Open,
        reason: SegmentReason::First,
        opened_at,
        closed_at: None,
        range: None,
        first_at: None,
        last_at: None,
        entries: 0,
        owner_messages: 0,
        bytes: 0,
        title: None,
        summary: None,
        summary_state: SummaryState::None,
        pass: None,
        seal: None,
        prev: None,
        next: None,
        worktree_path: None,
    };
    core.workspace
        .put_record(p::KIND_BOT_SEGMENTS, &seg.id, &seg, Fields::All)
        .unwrap();
}

fn seed_remote_workspace(dest: &Node, src_id: &str, space_id: Option<&str>) -> (Bot, String) {
    if let Some(sp) = space_id {
        dest.core
            .workspace
            .create_space(sp, src_id, "/src/api", Some("API".into()), true)
            .unwrap();
    }
    let now = Utc::now();
    let bot_id = "bot-ops".to_string();
    let chat_id = "chat-src-1".to_string();
    let scope = match space_id {
        Some(sp) => BotScope {
            projects: ProjectGrant::Selected {
                space_ids: vec![sp.to_string()],
            },
            ..Default::default()
        },
        None => BotScope::default(),
    };
    let bot = Bot {
        id: bot_id.clone(),
        name: "Ops".into(),
        icon: Some("rocket".into()),
        color: Some("blue".into()),
        host_device_id: src_id.into(),
        chat_id: chat_id.clone(),
        instructions: Some("Watch production releases.".into()),
        scope,
        capabilities: p::BotCapabilities::new_bot(),
        paused: false,
        created_at: now,
        plans: p::PlanSettings::default(),
        session_choice: p::SessionChoice::default(),
        topics: p::TopicSettings::default(),
        bot_room_id: None,
        migrated_at: None,
    };
    let chat = Chat {
        id: chat_id.clone(),
        device_id: src_id.into(),
        title: Some("Ops".into()),
        archived: false,
        pinned: true,
        cwd: Some(format!("/remote/bots/{bot_id}")),
        branch: None,
        checkout_id: None,
        config: Some(ChatConfig {
            harness: HarnessId::Pi,
            model: Some("claude-sonnet".into()),
            reasoning: Some(ReasoningLevel::High),
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        }),
        last_message_preview: Some("Deployed v1".into()),
        last_message_at: Some(now),
        created_at: now,
        harness_session_id: None,
        harness_session_cwd: None,
        space_id: None,
        last_seen_at: Some(now),
        room_gen: Some(2),
        child: None,
        bot: Some(BotChat::owner(&bot_id)),
        memory: None,
        started_by: None,
        runtime: Some("claude-sdk".into()),
        encryption: None,
    };
    dest.core.workspace.create_bot(&bot, &chat).unwrap();
    let store_id = seed_memory_store(&dest.core, &bot_id, src_id);
    seed_segment(
        &dest.core,
        &bot_id,
        &chat_id,
        1,
        now.timestamp_millis() - 60_000,
    );
    (bot, store_id)
}

/// Simple test sealer wrapping an in-memory `KeyRing` that can also mint keys
/// for new encrypted rows when unlocked.
struct RingSealer {
    ring: KeyRing,
}

impl RingSealer {
    fn unlocked(ak: AccountKey) -> Arc<Self> {
        let mut ring = KeyRing::default();
        ring.insert(ak);
        Arc::new(Self { ring })
    }

    fn locked() -> Arc<Self> {
        Arc::new(Self {
            ring: KeyRing::default(),
        })
    }
}

impl Sealer for RingSealer {
    fn keys(&self, kind: &str, id: &str, e2e: &RowE2e) -> RowKeys {
        let (read, _) = RowE2e::open_keys(&e2e.keys, &self.ring, kind, id);
        let write = e2e
            .keys
            .last()
            .and_then(|last| read.iter().find(|k| k.id() == last.id).cloned());
        RowKeys { read, write }
    }

    fn new_row(
        &self,
        kind: &str,
        id: &str,
        inherited: bool,
        requested: Option<bool>,
    ) -> Option<RowE2e> {
        let encrypt = requested.unwrap_or(inherited);
        if !encrypt {
            return None;
        }
        let ak = self.ring.newest()?;
        let (e2e, _) = RowE2e::mint(ak, kind, id, RowState::On, Some(1));
        Some(e2e)
    }
}

#[tokio::test]
async fn online_idle_migration_preserves_assets_updates_memory_store_and_rolls_topic() {
    let dest = node("dev-dest");
    let (bot, store_id) = seed_remote_workspace(&dest, "dev-src", Some("sp-api"));
    dest.core
        .workspace
        .set_device_presence_for_tests("dev-src", Some(p::now_ms()));

    // Seed transcript turns in the closing topic + a proposed plan with body.
    let t0 = p::now_ms() - 30_000;
    push_text(
        &dest.core,
        &bot.chat_id,
        "m1",
        MessageRole::User,
        "Please ship release 0.4.17 tonight.",
        t0,
    );
    push_text(
        &dest.core,
        &bot.chat_id,
        "m2",
        MessageRole::Assistant,
        "Release checklist prepared and waiting on green CI.",
        t0 + 1_000,
    );
    let proposed = BotWork {
        id: "work-proposed".into(),
        bot_id: bot.id.clone(),
        kind: cypher_proto::WorkKind::Orchestrate,
        context_entry_id: None,
        worktree: None,
        title: "Ship 0.4.17".into(),
        instruction: "Tag and monitor release.".into(),
        summary: None,
        steps: vec![WorkStep {
            id: "s1".into(),
            title: "Tag".into(),
            project: Some("sp-api".into()),
            detail: None,
            state: p::StepState::Pending,
            sessions: Vec::new(),
            note: None,
            started_at: None,
            ended_at: None,
            session_choice: Default::default(),
        }],
        state: WorkState::Proposed,
        chat_id: bot.chat_id.clone(),
        tool_call_id: None,
        thread_chat_id: None,
        created_at: t0,
        started_at: None,
        ended_at: None,
        stop_requested_at: None,
        result: None,
        notify: true,
        decision: None,
        time_limit_minutes: None,
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: None,
        result_rev: None,
        steered: Vec::new(),
        level: None,
        proposed_level: None,
        level_quote: None,
        applied_level: None,
        last_seen_at: None,
    };
    let plan_body = p::PlanBody::new(
        "# Full release plan".into(),
        std::collections::BTreeMap::new(),
        t0,
    );
    dest.core
        .workspace
        .put_record(p::KIND_BOT_WORK, &proposed.id, &proposed, Fields::All)
        .unwrap();
    dest.core
        .doc_host
        .open(&bot.chat_id)
        .unwrap()
        .doc()
        .put_plan_body(&proposed.id, &plan_body)
        .unwrap();

    // Missing bot and already-hosted refusals.
    let err = call_raw(
        &dest.core,
        methods::MIGRATE_BOT,
        serde_json::json!({ "targetDeviceId": "dev-dest", "botId": "missing" }),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains(p::MIGRATE_BOT_NOT_FOUND),
        "unexpected error: {err}"
    );

    // Perform online idle migration via MigrateBot RPC.
    let reply: MigrateBotReply = serde_json::from_value(
        call(
            &dest.core,
            methods::MIGRATE_BOT,
            serde_json::json!({
                "targetDeviceId": "dev-dest",
                "botId": bot.id,
            }),
        )
        .await,
    )
    .unwrap();

    assert_eq!(reply.previous_host_device_id, "dev-src");
    assert_eq!(reply.previous_chat_id, bot.chat_id);
    assert_ne!(reply.new_chat_id, bot.chat_id);
    assert_eq!(reply.bot.host_device_id, "dev-dest");
    assert_eq!(reply.bot.chat_id, reply.new_chat_id);
    assert!(reply.bot.migrated_at.is_some());
    assert_eq!(reply.bot.name, "Ops");
    assert_eq!(
        reply.bot.instructions.as_deref(),
        Some("Watch production releases.")
    );
    assert_eq!(
        reply.warnings.len(),
        1,
        "selected project on old host should emit warning: {:?}",
        reply.warnings
    );
    assert!(
        reply.warnings[0].contains("API") && reply.warnings[0].contains("Work directly"),
        "warning should name remote project and Work directly: {:?}",
        reply.warnings
    );

    // Private destination folder created (0o700 on Unix).
    let new_chat = dest
        .core
        .workspace
        .chat(&reply.new_chat_id)
        .unwrap()
        .unwrap();
    let dest_folder = std::path::PathBuf::from(new_chat.cwd.as_deref().expect("cwd set"));
    assert!(
        dest_folder.ends_with(std::path::Path::new("bots").join(&bot.id)),
        "cwd should point at destination bots/<id> folder: {}",
        dest_folder.display()
    );
    assert!(dest_folder.is_dir(), "destination bot folder must exist");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dest_folder)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }

    // New main chat preserves config, runtime, pinned, and sets bot/roomGen/cwd.
    assert_eq!(new_chat.device_id, "dev-dest");
    assert_eq!(new_chat.bot, Some(BotChat::owner(&bot.id)));
    assert_eq!(new_chat.room_gen, Some(2));
    assert!(new_chat.last_seen_at.is_some());
    assert!(new_chat.pinned);
    assert_eq!(new_chat.runtime.as_deref(), Some("claude-sdk"));
    assert_eq!(
        new_chat.cwd.as_deref(),
        Some(dest_folder.to_string_lossy().as_ref())
    );
    let cfg = new_chat.config.expect("config preserved");
    assert_eq!(cfg.harness, HarnessId::Pi);
    assert_eq!(cfg.model.as_deref(), Some("claude-sonnet"));
    assert_eq!(cfg.reasoning, Some(ReasoningLevel::High));
    assert_eq!(cfg.sandbox, SandboxLevel::WorkspaceWrite);

    // Old chat marked as closed Segment.
    let old_chat = dest.core.workspace.chat(&bot.chat_id).unwrap().unwrap();
    assert_eq!(
        old_chat.bot,
        Some(BotChat::thread(
            &bot.id,
            BotOrigin::Owner,
            BotThread::Segment
        ))
    );

    // Workspace MemoryStore hostDeviceId moved to dev-dest.
    let moved_store: p::MemoryStore = dest
        .core
        .workspace
        .record(p::KIND_MEMORY_STORES, &store_id)
        .unwrap();
    assert_eq!(moved_store.host_device_id, "dev-dest");

    // Segments: old closed & pending summary, new open with HostTransfer.
    let old_seg: BotSegment = dest
        .core
        .workspace
        .record(p::KIND_BOT_SEGMENTS, &bot.chat_id)
        .unwrap();
    assert_eq!(old_seg.state, SegmentState::Closed);
    assert!(old_seg.closed_at.is_some());
    assert_eq!(old_seg.next.as_deref(), Some(reply.new_chat_id.as_str()));
    assert_eq!(old_seg.entries, 2);
    assert_eq!(old_seg.owner_messages, 1);
    assert_eq!(old_seg.summary_state, SummaryState::Pending);

    let new_seg: BotSegment = dest
        .core
        .workspace
        .record(p::KIND_BOT_SEGMENTS, &reply.new_chat_id)
        .unwrap();
    assert_eq!(new_seg.state, SegmentState::Open);
    assert_eq!(new_seg.seq, 2);
    assert_eq!(new_seg.reason, SegmentReason::HostTransfer);
    assert_eq!(new_seg.prev.as_deref(), Some(bot.chat_id.as_str()));

    // Opening handoff BotPost::Topic in new chat + copied live plan body.
    let new_doc = dest.core.doc_host.open(&reply.new_chat_id).unwrap();
    let entries = new_doc.doc().read_entries().unwrap();
    assert!(
        entries.iter().any(|e| {
            e.id == p::topic_post_id(&reply.new_chat_id)
                && e.parts.iter().any(|part| {
                    matches!(
                        part,
                        MessagePart::Post {
                            from: BotPost::Topic {
                                segment_id,
                                prev_segment_id,
                                reason: SegmentReason::HostTransfer,
                            },
                            ..
                        } if segment_id == &reply.new_chat_id
                            && prev_segment_id.as_deref() == Some(bot.chat_id.as_str())
                    )
                })
        }),
        "new topic should carry HostTransfer opening post: {entries:?}"
    );
    let moved_work: BotWork = dest
        .core
        .workspace
        .record(p::KIND_BOT_WORK, &proposed.id)
        .unwrap();
    assert_eq!(moved_work.chat_id, reply.new_chat_id);
    assert_eq!(
        new_doc
            .doc()
            .plan_body(&proposed.id)
            .and_then(|b| b.plan)
            .map(|b| b.instruction)
            .as_deref(),
        Some("# Full release plan")
    );

    // Digest + tail turns preserved for first turn on new host.
    let digest = dest.core.bots.topic_digest(&reply.new_chat_id).unwrap();
    assert!(
        digest
            .text
            .as_deref()
            .is_some_and(|t| t.contains("Topic 1")),
        "digest should reference previous topic: {digest:?}"
    );
    let first_turn = dest
        .core
        .bots
        .topics_link()
        .turn_block(&reply.new_chat_id, None, None)
        .expect("first turn block should include tail turns");
    assert!(
        first_turn.contains("Please ship release 0.4.17 tonight."),
        "tail turns should carry over: {first_turn}"
    );

    // Activity recorded as HostMoved.
    let records = dest.core.workspace.read_bot_records();
    assert!(
        records.activity.iter().any(|a| {
            a.bot_id == bot.id
                && a.kind == ActivityKind::HostMoved
                && a.chat_id.as_deref() == Some(reply.new_chat_id.as_str())
        }),
        "HostMoved activity should be recorded: {:?}",
        records.activity
    );

    // Calling MigrateBot again on the same host refuses as already hosted.
    let again = call_raw(
        &dest.core,
        methods::MIGRATE_BOT,
        serde_json::json!({ "targetDeviceId": "dev-dest", "botId": bot.id }),
    )
    .await
    .unwrap_err();
    assert!(
        again.to_string().contains(p::MIGRATE_BOT_ALREADY_HOST),
        "unexpected error: {again}"
    );

    dest.core.shutdown().await;
}

#[tokio::test]
async fn busy_gate_rejects_active_turn_running_plan_and_running_workspace_routine() {
    let dest = node("dev-dest");
    let (bot, _) = seed_remote_workspace(&dest, "dev-src", Some("sp-api"));
    dest.core
        .workspace
        .set_device_presence_for_tests("dev-src", Some(p::now_ms()));

    // 1. Active main-chat turn (SessionStatus::Working).
    dest.core.workspace.record_session(&Session {
        chat_id: bot.chat_id.clone(),
        device_id: "dev-src".into(),
        status: SessionStatus::Working,
        started_at: Some(Utc::now()),
        updated_at: Utc::now(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        progress: None,
        notice: None,
        recovery: None,
        asking: None,
    });
    let err = call_raw(
        &dest.core,
        methods::MIGRATE_BOT,
        serde_json::json!({ "targetDeviceId": "dev-dest", "botId": bot.id }),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains(p::MIGRATE_BOT_BUSY), "{err}");
    assert_eq!(
        dest.core
            .workspace
            .bot(&bot.id)
            .unwrap()
            .unwrap()
            .host_device_id,
        "dev-src"
    );

    // Clear active turn -> Idle.
    dest.core.workspace.record_session(&Session {
        chat_id: bot.chat_id.clone(),
        device_id: "dev-src".into(),
        status: SessionStatus::Idle,
        started_at: None,
        updated_at: Utc::now(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        progress: None,
        notice: None,
        recovery: None,
        asking: None,
    });

    // 2. Running botWork plan.
    let mut running_work = BotWork {
        id: "work-run".into(),
        bot_id: bot.id.clone(),
        kind: cypher_proto::WorkKind::Orchestrate,
        context_entry_id: None,
        worktree: None,
        title: "Running plan".into(),
        instruction: "Do work".into(),
        summary: None,
        steps: Vec::new(),
        state: WorkState::Running,
        chat_id: bot.chat_id.clone(),
        tool_call_id: None,
        thread_chat_id: None,
        created_at: p::now_ms(),
        started_at: Some(p::now_ms()),
        ended_at: None,
        stop_requested_at: None,
        result: None,
        notify: true,
        decision: None,
        time_limit_minutes: None,
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: None,
        result_rev: None,
        steered: Vec::new(),
        level: None,
        proposed_level: None,
        level_quote: None,
        applied_level: None,
        last_seen_at: None,
    };
    dest.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &running_work.id,
            &running_work,
            Fields::All,
        )
        .unwrap();
    let err = call_raw(
        &dest.core,
        methods::MIGRATE_BOT,
        serde_json::json!({ "targetDeviceId": "dev-dest", "botId": bot.id }),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains(p::MIGRATE_BOT_BUSY), "{err}");

    // Mark plan Done.
    running_work.state = WorkState::Done;
    running_work.ended_at = Some(p::now_ms());
    dest.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &running_work.id,
            &running_work,
            Fields::All,
        )
        .unwrap();

    // 3. Running workspace routine blocks; running project routine does NOT block.
    let mut ws_routine = BotRoutine {
        id: "rout-ws".into(),
        bot_id: bot.id.clone(),
        name: "Daily sweep".into(),
        prompt: "Check status".into(),
        target: RoutineTarget::Workspace,
        model: None,
        thinking: None,
        fast: None,
        schedule: Schedule::Interval { minutes: 60 },
        enabled: true,
        write_notes: false,
        work_directly: false,
        topic_chat_id: None,
        created_at: p::now_ms(),
        updated_at: p::now_ms(),
        run_requested_at: None,
        run_note: None,
        last_seen_run_at: None,
        thread_chat_id: None,
        manual_chat_id: None,
        worktree_path: None,
        last_run: Some(RunRecord {
            at: p::now_ms(),
            ended_at: None,
            outcome: RunOutcome::Running,
            summary: None,
            chat_id: Some("rout-chat-1".into()),
            manual: false,
        }),
        next_run_at: None,
    };
    dest.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &ws_routine.id,
            &ws_routine,
            Fields::All,
        )
        .unwrap();
    let err = call_raw(
        &dest.core,
        methods::MIGRATE_BOT,
        serde_json::json!({ "targetDeviceId": "dev-dest", "botId": bot.id }),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains(p::MIGRATE_BOT_BUSY), "{err}");

    // Set workspace routine Done, add running Project routine -> migration succeeds!
    ws_routine.last_run.as_mut().unwrap().outcome = RunOutcome::Done;
    ws_routine.last_run.as_mut().unwrap().ended_at = Some(p::now_ms());
    dest.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &ws_routine.id,
            &ws_routine,
            Fields::All,
        )
        .unwrap();

    let proj_routine = BotRoutine {
        id: "rout-proj".into(),
        target: RoutineTarget::Project {
            space_id: "sp-api".into(),
            model: None,
            worktree: false,
        },
        last_run: Some(RunRecord {
            at: p::now_ms(),
            ended_at: None,
            outcome: RunOutcome::Running,
            summary: None,
            chat_id: Some("rout-proj-chat".into()),
            manual: false,
        }),
        ..ws_routine
    };
    dest.core
        .workspace
        .put_record(
            p::KIND_BOT_ROUTINES,
            &proj_routine.id,
            &proj_routine,
            Fields::All,
        )
        .unwrap();

    let reply: MigrateBotReply = serde_json::from_value(
        call(
            &dest.core,
            methods::MIGRATE_BOT,
            serde_json::json!({
                "targetDeviceId": "dev-dest",
                "botId": bot.id,
                "scope": BotScope { projects: ProjectGrant::All, ..Default::default() },
            }),
        )
        .await,
    )
    .unwrap();
    assert_eq!(reply.bot.host_device_id, "dev-dest");
    assert_eq!(reply.bot.scope.projects, ProjectGrant::All);
    assert!(
        reply.warnings.is_empty(),
        "scope updated to All: {:?}",
        reply.warnings
    );

    dest.core.shutdown().await;
}

#[tokio::test]
async fn offline_host_requires_force_offline_and_emits_warning() {
    let dest = node("dev-dest");
    let (bot, _) = seed_remote_workspace(&dest, "dev-offline", None);
    // Presence intentionally NOT stamped -> dev-offline is offline.

    let err = call_raw(
        &dest.core,
        methods::MIGRATE_BOT,
        serde_json::json!({
            "targetDeviceId": "dev-dest",
            "botId": bot.id,
        }),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains(p::MIGRATE_BOT_OFFLINE_HOST),
        "expected offline refusal: {err}"
    );
    assert_eq!(
        dest.core
            .workspace
            .bot(&bot.id)
            .unwrap()
            .unwrap()
            .host_device_id,
        "dev-offline"
    );

    let reply: MigrateBotReply = serde_json::from_value(
        call(
            &dest.core,
            methods::MIGRATE_BOT,
            serde_json::json!({
                "targetDeviceId": "dev-dest",
                "botId": bot.id,
                "forceOffline": true,
            }),
        )
        .await,
    )
    .unwrap();
    assert_eq!(reply.bot.host_device_id, "dev-dest");
    assert!(
        reply
            .warnings
            .iter()
            .any(|w| w.contains("offline") && w.contains("local files")),
        "expected offline takeover warning: {:?}",
        reply.warnings
    );

    dest.core.shutdown().await;
}

#[tokio::test]
async fn notice_watermark_suppresses_pre_migration_jobs_and_announces_post_migration_jobs() {
    let dest = node("dev-dest");
    let (bot, _) = seed_remote_workspace(&dest, "dev-src", None);
    dest.core
        .workspace
        .set_device_presence_for_tests("dev-src", Some(p::now_ms()));

    let reply: MigrateBotReply = serde_json::from_value(
        call(
            &dest.core,
            methods::MIGRATE_BOT,
            serde_json::json!({ "targetDeviceId": "dev-dest", "botId": bot.id }),
        )
        .await,
    )
    .unwrap();
    let watermark = reply.bot.migrated_at.expect("migratedAt set");

    let mk_work = |id: &str, ended_at: i64| BotWork {
        id: id.into(),
        bot_id: bot.id.clone(),
        kind: cypher_proto::WorkKind::Orchestrate,
        context_entry_id: None,
        worktree: None,
        title: format!("Plan {id}"),
        instruction: "Run".into(),
        summary: None,
        steps: Vec::new(),
        state: WorkState::Done,
        chat_id: reply.new_chat_id.clone(),
        tool_call_id: None,
        thread_chat_id: None,
        created_at: ended_at - 10_000,
        started_at: Some(ended_at - 5_000),
        ended_at: Some(ended_at),
        stop_requested_at: None,
        result: Some(format!("Result for {id}")),
        notify: true,
        decision: None,
        time_limit_minutes: None,
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: None,
        result_rev: None,
        steered: Vec::new(),
        level: None,
        proposed_level: None,
        level_quote: None,
        applied_level: None,
        last_seen_at: None,
    };

    // Pre-migration work (ended <= watermark) and post-migration work (ended > watermark).
    let old_work = mk_work("work-before", watermark - 2_000);
    let exact_work = mk_work("work-exact", watermark);
    let new_work = mk_work("work-after", watermark + 1_000);
    for w in [&old_work, &exact_work, &new_work] {
        dest.core
            .workspace
            .put_record(p::KIND_BOT_WORK, &w.id, w, Fields::All)
            .unwrap();
    }

    // Pre-migration routine run and post-migration routine run (both disabled so they don't re-run).
    let mk_routine = |id: &str, ended_at: i64| BotRoutine {
        id: id.into(),
        bot_id: bot.id.clone(),
        name: format!("Routine {id}"),
        prompt: "Check".into(),
        target: RoutineTarget::Workspace,
        model: None,
        thinking: None,
        fast: None,
        schedule: Schedule::Interval { minutes: 60 },
        enabled: false,
        write_notes: false,
        work_directly: false,
        topic_chat_id: Some(reply.new_chat_id.clone()),
        created_at: ended_at - 10_000,
        updated_at: ended_at,
        run_requested_at: None,
        run_note: None,
        last_seen_run_at: None,
        thread_chat_id: None,
        manual_chat_id: None,
        worktree_path: None,
        last_run: Some(RunRecord {
            at: ended_at - 5_000,
            ended_at: Some(ended_at),
            outcome: RunOutcome::Done,
            summary: Some(format!("Output {id}")),
            chat_id: None,
            manual: false,
        }),
        next_run_at: None,
    };
    let old_rout = mk_routine("rout-before", watermark - 2_000);
    let new_rout = mk_routine("rout-after", watermark + 1_000);
    for r in [&old_rout, &new_rout] {
        dest.core
            .workspace
            .put_record(p::KIND_BOT_ROUTINES, &r.id, r, Fields::All)
            .unwrap();
    }

    // Run scheduler pass immediately and wait for work host loop to post the new work notice.
    dest.core.bots.schedule_now().await;
    let new_chat = reply.new_chat_id.clone();
    let new_work_post = p::work_post_id(&new_work.id);
    wait_for(
        || {
            dest.core
                .doc_host
                .read_transcript(&new_chat)
                .ok()
                .flatten()
                .is_some_and(|entries| {
                    entries.iter().any(|e| e.id == new_work_post)
                        && entries
                            .iter()
                            .any(|e| e.id.starts_with("routine-rout-after-"))
                })
        },
        "post-migration notices posted",
    )
    .await;

    let entries = dest
        .core
        .doc_host
        .read_transcript(&new_chat)
        .unwrap()
        .unwrap();
    let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    assert!(
        !ids.contains(&p::work_post_id(&old_work.id).as_str()),
        "pre-migration work notice must be suppressed: {ids:?}"
    );
    assert!(
        !ids.contains(&p::work_post_id(&exact_work.id).as_str()),
        "watermark-equal work notice must be suppressed: {ids:?}"
    );
    assert!(
        !ids.iter().any(|id| id.starts_with("routine-rout-before-")),
        "pre-migration routine notice must be suppressed: {ids:?}"
    );

    dest.core.shutdown().await;
}

#[tokio::test]
async fn routine_thread_device_id_guard_starts_fresh_thread_on_new_host() {
    let dest = node("dev-dest");
    let (bot, _) = seed_remote_workspace(&dest, "dev-src", None);
    dest.core
        .workspace
        .set_device_presence_for_tests("dev-src", Some(p::now_ms()));

    let reply: MigrateBotReply = serde_json::from_value(
        call(
            &dest.core,
            methods::MIGRATE_BOT,
            serde_json::json!({ "targetDeviceId": "dev-dest", "botId": bot.id }),
        )
        .await,
    )
    .unwrap();

    // Seed a standing routine thread hosted on the OLD device.
    let old_thread_id = "rout-thread-old".to_string();
    let routine_id = "rout-daily".to_string();
    let now = Utc::now();
    dest.core
        .workspace
        .import_chat_row(&Chat {
            id: old_thread_id.clone(),
            device_id: "dev-src".into(),
            title: Some("Daily".into()),
            archived: false,
            pinned: false,
            cwd: Some("/remote/bots/bot-ops".into()),
            branch: None,
            checkout_id: None,
            config: None,
            last_message_preview: None,
            last_message_at: None,
            created_at: now,
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            last_seen_at: Some(now),
            room_gen: Some(2),
            child: None,
            bot: Some(BotChat::thread(
                &bot.id,
                BotOrigin::Routine,
                BotThread::Routine {
                    routine_id: routine_id.clone(),
                },
            )),
            memory: None,
            started_by: None,
            runtime: None,
            encryption: None,
        })
        .unwrap();

    // Due scheduled routine pointing at the old host's thread.
    let routine = BotRoutine {
        id: routine_id.clone(),
        bot_id: reply.bot.id.clone(),
        name: "Daily".into(),
        prompt: "Check health".into(),
        target: RoutineTarget::Workspace,
        model: None,
        thinking: None,
        fast: None,
        schedule: Schedule::Interval { minutes: 60 },
        enabled: true,
        write_notes: false,
        work_directly: false,
        topic_chat_id: None,
        created_at: p::now_ms() - 120_000,
        updated_at: p::now_ms() - 120_000,
        run_requested_at: None,
        run_note: None,
        last_seen_run_at: None,
        thread_chat_id: Some(old_thread_id.clone()),
        manual_chat_id: None,
        worktree_path: None,
        last_run: None,
        next_run_at: Some(p::now_ms() - 1_000),
    };
    dest.core
        .workspace
        .put_record(p::KIND_BOT_ROUTINES, &routine.id, &routine, Fields::All)
        .unwrap();

    dest.core.bots.schedule_now().await;

    let updated: BotRoutine = dest
        .core
        .workspace
        .record(p::KIND_BOT_ROUTINES, &routine_id)
        .unwrap();
    let new_thread_id = updated
        .thread_chat_id
        .expect("routine should record fresh thread id");
    assert_ne!(
        new_thread_id, old_thread_id,
        "routine must not reuse old host's standing thread"
    );
    let new_thread = dest.core.workspace.chat(&new_thread_id).unwrap().unwrap();
    assert_eq!(new_thread.device_id, "dev-dest");

    dest.core.shutdown().await;
}

#[tokio::test]
async fn bot_room_backfill_takeover_peer_thread_guard_and_old_host_stops() {
    let hub = FakeHub::new();

    // Source host, destination host (same user "alice"), and peer user "bob".
    let src = node("dev-src");
    let dest = node("dev-dest");
    let peer = node("dev-bob");

    for (n, user, owner_name) in [
        (&src, "alice", "Alice"),
        (&dest, "alice", "Alice"),
        (&peer, "bob", "Bob"),
    ] {
        let label = owner_name.to_string();
        n.core.bots.set_owner(Arc::new(move || {
            Some(cypher_engine::bots::Owner {
                name: label.clone(),
                avatar_url: None,
            })
        }));
        n.core.bots.attach_network(hub.client(user));
        hub.register_device(&n.core.device_id, user, n.core.bots.clone());
    }

    // Create bot on src and publish its room via CreateBotInvite.
    let src_bot = create_bot_on(&src.core, "Alice Ops", BotScope::default()).await;
    let invite = call(
        &src.core,
        methods::CREATE_BOT_INVITE,
        serde_json::json!({ "targetDeviceId": "dev-src", "botId": src_bot.id }),
    )
    .await;
    let code = invite["code"].as_str().unwrap().to_string();

    // Verify botRoomId was backfilled into the synced bots row on src!
    let src_bot = src.core.workspace.bot(&src_bot.id).unwrap().unwrap();
    let room_id = src_bot
        .bot_room_id
        .clone()
        .expect("ensure_room must backfill botRoomId into bots row");
    assert_eq!(hub.profile(&room_id).unwrap().host_device_id, "dev-src");

    // Also verify legacy backfill: clear botRoomId on a second bot that has a local room file.
    let legacy_bot = create_bot_on(&src.core, "Legacy Ops", BotScope::default()).await;
    let legacy_chat = src
        .core
        .workspace
        .chat(&legacy_bot.chat_id)
        .unwrap()
        .unwrap();
    let src_store_root = std::path::PathBuf::from(legacy_chat.cwd.as_deref().unwrap())
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let legacy_room = "legacy-room-42";
    let legacy_file = src_store_root
        .join("bots-network")
        .join(format!("{}.json", legacy_bot.id));
    std::fs::create_dir_all(legacy_file.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy_file,
        serde_json::to_vec(&serde_json::json!({ "roomId": legacy_room })).unwrap(),
    )
    .unwrap();
    src.core.bots.sync_network().await;
    assert_eq!(
        src.core
            .workspace
            .bot(&legacy_bot.id)
            .unwrap()
            .unwrap()
            .bot_room_id
            .as_deref(),
        Some(legacy_room),
        "network_pass should backfill botRoomId from existing local room file"
    );

    // Connect peer bot "Bob" to Alice's bot while still on src.
    let peer_bot = create_bot_on(&peer.core, "Bob Bot", BotScope::default()).await;
    let peer_conn: BotConnection = serde_json::from_value(
        call(
            &peer.core,
            methods::REDEEM_BOT_INVITE,
            serde_json::json!({
                "targetDeviceId": "dev-bob",
                "botId": peer_bot.id,
                "code": code,
            }),
        )
        .await,
    )
    .unwrap();
    src.core.bots.sync_network().await;

    // Seed a peer thread on dev-src in the connection record so we can verify
    // the peer_thread device_id guard after migration!
    let alice_conn = src
        .core
        .workspace
        .read_bot_records()
        .connections
        .into_iter()
        .find(|c| c.bot_id == src_bot.id)
        .expect("alice received connection link");
    let old_peer_thread_id = "peer-thread-old".to_string();
    let now = Utc::now();
    src.core
        .workspace
        .import_chat_row(&Chat {
            id: old_peer_thread_id.clone(),
            device_id: "dev-src".into(),
            title: Some("Alice Ops · Bob Bot".into()),
            archived: false,
            pinned: false,
            cwd: Some(
                src.data
                    .join("bots")
                    .join(&src_bot.id)
                    .to_string_lossy()
                    .into_owned(),
            ),
            branch: None,
            checkout_id: None,
            config: None,
            last_message_preview: None,
            last_message_at: None,
            created_at: now,
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            last_seen_at: Some(now),
            room_gen: Some(2),
            child: None,
            bot: Some(BotChat::thread(
                &src_bot.id,
                BotOrigin::Peer,
                BotThread::Peer {
                    connection_id: alice_conn.id.clone(),
                },
            )),
            memory: None,
            started_by: None,
            runtime: None,
            encryption: None,
        })
        .unwrap();
    let mut conn_with_old_thread = alice_conn.clone();
    conn_with_old_thread.thread_chat_id = Some(old_peer_thread_id.clone());
    conn_with_old_thread.reply_mode = ReplyMode::Auto;
    src.core
        .workspace
        .put_record(
            p::KIND_BOT_CONNECTIONS,
            &conn_with_old_thread.id,
            &conn_with_old_thread,
            Fields::All,
        )
        .unwrap();

    // Sync src's bot, chat, connection, and old peer thread rows onto dest.
    dest.core
        .workspace
        .sync_raw_row_from_for_tests(&src.core.workspace, "bots", &src_bot.id);
    dest.core
        .workspace
        .sync_raw_row_from_for_tests(&src.core.workspace, "chats", &src_bot.chat_id);
    dest.core.workspace.sync_raw_row_from_for_tests(
        &src.core.workspace,
        p::KIND_BOT_CONNECTIONS,
        &alice_conn.id,
    );
    dest.core.workspace.sync_raw_row_from_for_tests(
        &src.core.workspace,
        "chats",
        &old_peer_thread_id,
    );
    dest.core
        .workspace
        .set_device_presence_for_tests("dev-src", Some(p::now_ms()));

    // Confirm dest has NO local room file before migration.
    let dest_probe = create_bot_on(&dest.core, "Dest Probe", BotScope::default()).await;
    let dest_probe_chat = dest
        .core
        .workspace
        .chat(&dest_probe.chat_id)
        .unwrap()
        .unwrap();
    let dest_store_root = std::path::PathBuf::from(dest_probe_chat.cwd.as_deref().unwrap())
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let dest_room_file = dest_store_root
        .join("bots-network")
        .join(format!("{}.json", src_bot.id));
    assert!(!dest_room_file.exists());

    // Migrate onto dest!
    let reply: MigrateBotReply = serde_json::from_value(
        call(
            &dest.core,
            methods::MIGRATE_BOT,
            serde_json::json!({ "targetDeviceId": "dev-dest", "botId": src_bot.id }),
        )
        .await,
    )
    .unwrap();
    assert_eq!(reply.bot.bot_room_id.as_deref(), Some(room_id.as_str()));
    assert!(
        dest_room_file.exists(),
        "migration materialized room file on dest"
    );

    // Destination host takes over the BotRoom via POST /publish with hostDeviceId = dev-dest.
    dest.core.bots.sync_network().await;
    assert_eq!(
        hub.profile(&room_id).unwrap().host_device_id,
        "dev-dest",
        "destination host must take over BotRoom with new hostDeviceId"
    );

    // Sync migrated bot row back to src -> old host MUST stop publishing/polling/revoking.
    src.core
        .workspace
        .sync_raw_row_from_for_tests(&dest.core.workspace, "bots", &src_bot.id);
    // Even if a connection carries a pending revoke_requested_at on the old host,
    // the old host must ignore it once bot.host_device_id != me.
    let mut revoke_probe = conn_with_old_thread.clone();
    revoke_probe.revoke_requested_at = Some(p::now_ms());
    src.core
        .workspace
        .put_record(
            p::KIND_BOT_CONNECTIONS,
            &revoke_probe.id,
            &revoke_probe,
            Fields::All,
        )
        .unwrap();
    let calls_before = hub.calls().len();
    src.core.bots.sync_network().await;
    let src_calls: Vec<String> = hub
        .calls()
        .into_iter()
        .skip(calls_before)
        .filter(|c| c.ends_with(&format!(" {room_id}")))
        .collect();
    assert!(
        src_calls.is_empty(),
        "old host must not publish, poll, or revoke migrated room: {src_calls:?}"
    );
    // Restore connection row on src so round-trip migration keeps it clean.
    src.core
        .workspace
        .put_record(
            p::KIND_BOT_CONNECTIONS,
            &conn_with_old_thread.id,
            &conn_with_old_thread,
            Fields::All,
        )
        .unwrap();

    // Peer asks a question -> destination host rejects old peer thread (device_id = dev-src),
    // creates a fresh peer thread on dev-dest, updates connection.thread_chat_id, and answers!
    let ask_future = call(
        &peer.core,
        methods::BOT_TOOL,
        serde_json::json!({
            "chatId": peer_bot.chat_id,
            "tool": "ask_bot",
            "args": {
                "bot": peer_conn.id,
                "question": "Are builds green?",
                "wait_s": 10,
            }
        }),
    );
    let poll_dest = async {
        wait_for(
            || {
                let conn: Option<BotConnection> = dest
                    .core
                    .workspace
                    .record(p::KIND_BOT_CONNECTIONS, &alice_conn.id);
                conn.and_then(|c| c.thread_chat_id)
                    .is_some_and(|id| id != old_peer_thread_id)
            },
            "dest creates fresh peer thread",
        )
        .await;
    };
    let (answer, ()) = tokio::join!(ask_future, poll_dest);
    assert!(
        answer["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Noted."),
        "peer question should be answered by new host: {answer}"
    );
    let updated_conn: BotConnection = dest
        .core
        .workspace
        .record(p::KIND_BOT_CONNECTIONS, &alice_conn.id)
        .unwrap();
    let fresh_peer_thread_id = updated_conn.thread_chat_id.expect("thread_chat_id set");
    assert_ne!(fresh_peer_thread_id, old_peer_thread_id);
    let fresh_peer_thread = dest
        .core
        .workspace
        .chat(&fresh_peer_thread_id)
        .unwrap()
        .unwrap();
    assert_eq!(fresh_peer_thread.device_id, "dev-dest");

    // Round-trip migration BACK to dev-src (which still has its old local room file!):
    // prepare_room_takeover resets `published: None` so dev-src re-publishes hostDeviceId = dev-src.
    src.core.workspace.sync_raw_row_from_for_tests(
        &dest.core.workspace,
        "chats",
        &reply.new_chat_id,
    );
    src.core
        .workspace
        .set_device_presence_for_tests("dev-dest", Some(p::now_ms()));
    let back: MigrateBotReply = serde_json::from_value(
        call(
            &src.core,
            methods::MIGRATE_BOT,
            serde_json::json!({ "targetDeviceId": "dev-src", "botId": src_bot.id }),
        )
        .await,
    )
    .unwrap();
    assert_eq!(back.bot.host_device_id, "dev-src");
    src.core.bots.sync_network().await;
    assert_eq!(
        hub.profile(&room_id).unwrap().host_device_id,
        "dev-src",
        "round-trip migration must re-publish BotRoom back to original host"
    );

    src.core.shutdown().await;
    dest.core.shutdown().await;
    peer.core.shutdown().await;
}

#[tokio::test]
async fn encrypted_workspace_fails_closed_when_locked_or_converting_and_succeeds_when_unlocked() {
    let ak = AccountKey::from_bytes(1, [7u8; 32]);
    let unlocked = RingSealer::unlocked(ak.clone());
    let locked = RingSealer::locked();

    let dest = node("dev-dest");
    dest.core.workspace.set_sealer(unlocked.clone());
    let (bot, store_id) = seed_remote_workspace(&dest, "dev-src", None);
    dest.core
        .workspace
        .set_device_presence_for_tests("dev-src", Some(p::now_ms()));

    // Encrypt the bot, its main chat, and its memory store under AK v1.
    let (bot_e2e, _) = RowE2e::mint(&ak, "bots", &bot.id, RowState::On, Some(1));
    let (chat_e2e, _) = RowE2e::mint(&ak, "chats", &bot.chat_id, RowState::On, Some(1));
    let (store_e2e, _) = RowE2e::mint(&ak, p::KIND_MEMORY_STORES, &store_id, RowState::On, Some(1));
    assert!(dest.core.workspace.set_row_e2e("bots", &bot.id, &bot_e2e));
    assert!(
        dest.core
            .workspace
            .set_row_e2e("chats", &bot.chat_id, &chat_e2e)
    );
    assert!(
        dest.core
            .workspace
            .set_row_e2e(p::KIND_MEMORY_STORES, &store_id, &store_e2e)
    );
    // Re-write sensitive fields so they are sealed on the wire.
    dest.core
        .workspace
        .update_bot(
            &bot.id,
            &cypher_doc::BotUpdate {
                name: Some("Secret Ops".into()),
                instructions: Some(Some("Top secret instructions".into())),
                ..Default::default()
            },
        )
        .unwrap();

    // 1. Locked destination (no account key) -> fails closed!
    dest.core.workspace.set_sealer(locked.clone());
    let err = call_raw(
        &dest.core,
        methods::MIGRATE_BOT,
        serde_json::json!({ "targetDeviceId": "dev-dest", "botId": bot.id }),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains(p::MIGRATE_BOT_E2E_LOCKED),
        "locked destination must fail closed: {err}"
    );
    assert_eq!(
        dest.core
            .workspace
            .bot(&bot.id)
            .unwrap()
            .unwrap()
            .host_device_id,
        "dev-src"
    );

    // 2. Mid-conversion row (RowState::Converting) -> fails closed even when unlocked!
    dest.core.workspace.set_sealer(unlocked.clone());
    let (converting, _) = RowE2e::mint(&ak, "bots", &bot.id, RowState::Converting, None);
    assert!(
        dest.core
            .workspace
            .set_row_e2e("bots", &bot.id, &converting)
    );
    let err = call_raw(
        &dest.core,
        methods::MIGRATE_BOT,
        serde_json::json!({ "targetDeviceId": "dev-dest", "botId": bot.id }),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains(p::MIGRATE_BOT_E2E_CONVERTING),
        "converting workspace must fail closed: {err}"
    );

    // Restore RowState::On and migrate with unlocked sealer -> succeeds!
    assert!(dest.core.workspace.set_row_e2e("bots", &bot.id, &bot_e2e));
    let reply: MigrateBotReply = serde_json::from_value(
        call(
            &dest.core,
            methods::MIGRATE_BOT,
            serde_json::json!({ "targetDeviceId": "dev-dest", "botId": bot.id }),
        )
        .await,
    )
    .unwrap();
    assert_eq!(reply.bot.host_device_id, "dev-dest");
    assert_eq!(reply.bot.name, "Secret Ops");
    assert_eq!(
        reply.bot.instructions.as_deref(),
        Some("Top secret instructions")
    );

    // New chat row MUST be encrypted (RowState::On), not plaintext!
    let new_chat_e2e = dest
        .core
        .workspace
        .row_e2e("chats", &reply.new_chat_id)
        .expect("new chat of encrypted workspace must carry e2e");
    assert_eq!(new_chat_e2e.state, RowState::On);

    // Wire row of bots/<id> keeps name/instructions sealed and hostDeviceId/migratedAt plain.
    let wire_bot = dest
        .core
        .workspace
        .raw_row_for_tests("bots", &bot.id)
        .unwrap();
    let wire_json = serde_json::Value::Object(wire_bot.fields.into_iter().collect());
    assert_eq!(wire_json["name"], WORKSPACE_NAME);
    assert_eq!(wire_json["instructions"], serde_json::Value::Null);
    assert_eq!(wire_json["hostDeviceId"], "dev-dest");
    assert_eq!(wire_json["chatId"], reply.new_chat_id);
    assert!(wire_json["migratedAt"].is_i64());

    // MemoryStore keeps its e2e and moved hostDeviceId to dev-dest.
    let moved_store: p::MemoryStore = dest
        .core
        .workspace
        .record(p::KIND_MEMORY_STORES, &store_id)
        .unwrap();
    assert_eq!(moved_store.host_device_id, "dev-dest");
    assert_eq!(
        dest.core
            .workspace
            .row_e2e(p::KIND_MEMORY_STORES, &store_id)
            .unwrap()
            .state,
        RowState::On
    );

    dest.core.shutdown().await;
}

#[tokio::test]
async fn uncached_closed_topic_does_not_summarize_zero_messages_and_falls_back_gracefully() {
    let dest = node("dev-dest");
    dest.core.bots.hold_topics_host(true);
    let (bot, _) = seed_remote_workspace(&dest, "dev-src", None);
    dest.core
        .workspace
        .set_device_presence_for_tests("dev-src", Some(p::now_ms()));

    // Note: old_chat_id is NOT cached locally on dest, yet old_chat has
    // `last_message_at: Some(...)` from seed_remote_workspace!
    let reply: MigrateBotReply = serde_json::from_value(
        call(
            &dest.core,
            methods::MIGRATE_BOT,
            serde_json::json!({ "targetDeviceId": "dev-dest", "botId": bot.id }),
        )
        .await,
    )
    .unwrap();
    let old_seg: BotSegment = dest
        .core
        .workspace
        .record(p::KIND_BOT_SEGMENTS, &reply.previous_chat_id)
        .unwrap();
    assert_eq!(old_seg.summary_state, SummaryState::Pending);

    // Attempt 1..3 without the doc locally: summary.rs must NOT start a model
    // run with 0 messages; after 3 failed attempts it writes a clean Fallback summary.
    let base = p::now_ms() + 1_000;
    dest.core.bots.topics_tick_at(base).await;
    let after1: BotSegment = dest
        .core
        .workspace
        .record(p::KIND_BOT_SEGMENTS, &reply.previous_chat_id)
        .unwrap();
    assert_eq!(after1.summary_state, SummaryState::Pending);
    assert_eq!(after1.pass.as_ref().map(|p| p.attempts), Some(1));
    assert!(
        dest.runs.lock().unwrap().is_empty(),
        "must not invoke summary model on empty uncached transcript"
    );

    // Attempt 2 (after 15 min) and Attempt 3 (after 1 h more).
    dest.core.bots.topics_tick_at(base + 20 * 60_000).await;
    let after2: BotSegment = dest
        .core
        .workspace
        .record(p::KIND_BOT_SEGMENTS, &reply.previous_chat_id)
        .unwrap();
    assert_eq!(after2.pass.as_ref().map(|p| p.attempts), Some(2));

    dest.core.bots.topics_tick_at(base + 90 * 60_000).await;
    let after3: BotSegment = dest
        .core
        .workspace
        .record(p::KIND_BOT_SEGMENTS, &reply.previous_chat_id)
        .unwrap();
    assert_eq!(after3.summary_state, SummaryState::Fallback);
    assert!(after3.summary.is_some());
    assert!(dest.runs.lock().unwrap().is_empty());

    dest.core.shutdown().await;
}
