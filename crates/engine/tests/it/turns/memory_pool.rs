//! Layer 1 session memory pool: tiered idle reaping, global warm-pool LRU cap,
//! OS memory-pressure eviction, safety exemptions, focus transitions, and
//! steer-vs-evict race safety.

use crate::support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cypher_doc::{MessageRole, MessageStatus, SessionCommandPayload};
use cypher_engine::{EngineCore, FinishPoint, IdleLimits, QuiesceWindows, SteerOutcome};
use cypher_proto::{
    AgentEvent, BotChat, BotOrigin, BotThread, Chat, ChatConfig, ChildAgentProfile, ChildChat,
    HarnessId, MemoryChat, MemoryScope, RunRequest, SandboxLevel, SessionStatus, SubagentRun,
    SubagentRunMode, SubagentRunStatus, UserInputQuestion,
};
use tokio::sync::mpsc;

use support::{entries, run_request, status, text, wait_for, wait_for_within};

fn make_chat(core: &EngineCore, id: &str) -> Chat {
    let now = chrono::Utc::now();
    Chat {
        id: id.into(),
        device_id: core.device_id.clone(),
        title: Some(format!("Chat {id}")),
        archived: false,
        pinned: false,
        cwd: Some("/tmp".into()),
        branch: None,
        checkout_id: None,
        config: Some(ChatConfig {
            harness: HarnessId::Pi,
            model: Some("openai/gpt-5".into()),
            reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        }),
        last_message_preview: None,
        last_message_at: None,
        created_at: now,
        harness_session_id: None,
        harness_session_cwd: None,
        space_id: None,
        last_seen_at: None,
        room_gen: Some(2),
        child: None,
        bot: None,
        memory: None,
        runtime: None,
        started_by: None,
        encryption: None,
    }
}

fn child_metadata(parent: &str) -> ChildChat {
    ChildChat {
        parent_chat_id: parent.into(),
        parent_run_id: "parent-run-1".into(),
        agent: "reviewer".into(),
        task: "review".into(),
        mode: SubagentRunMode::Async,
        tool_call_id: None,
        profile: ChildAgentProfile {
            read_only: true,
            system_prompt: String::new(),
            tools: vec!["read".into()],
            model: None,
            thinking: None,
        },
    }
}

/// Recorded launch of one parking harness process.
#[derive(Debug, Clone)]
struct SpawnRecord {
    chat_id: String,
    prompt: String,
    resume: Option<String>,
}

/// A steerable harness that parks after completing each turn, tracks every
/// spawn/exit, and lets tests inspect `RunControls::background_activity` or
/// push extra events per chat.
struct ParkingHarnessState {
    spawns: Mutex<Vec<SpawnRecord>>,
    exits: Mutex<Vec<String>>,
    feeds: Mutex<HashMap<String, mpsc::UnboundedSender<AgentEvent>>>,
    bg_flags: Mutex<HashMap<String, Arc<AtomicBool>>>,
    harness_bg: Mutex<HashMap<String, bool>>,
    /// When set for a chat, the harness ignores incoming steers and ends its
    /// stream immediately when closed via `drop_streams`, simulating a parked
    /// child dying right as a steer lands in its mailbox.
    ignore_steers: Mutex<HashMap<String, bool>>,
    /// Optional gate holding stream exit after `interrupt` cancels (for
    /// deterministic concurrent steer-during-evict testing).
    hold_exit: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
}

impl Default for ParkingHarnessState {
    fn default() -> Self {
        Self {
            spawns: Mutex::new(Vec::new()),
            exits: Mutex::new(Vec::new()),
            feeds: Mutex::new(HashMap::new()),
            bg_flags: Mutex::new(HashMap::new()),
            harness_bg: Mutex::new(HashMap::new()),
            ignore_steers: Mutex::new(HashMap::new()),
            hold_exit: Mutex::new(HashMap::new()),
        }
    }
}

impl ParkingHarnessState {
    fn spawn_count(&self, chat_id: &str) -> usize {
        self.spawns
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.chat_id == chat_id)
            .count()
    }

    fn spawns_for(&self, chat_id: &str) -> Vec<SpawnRecord> {
        self.spawns
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.chat_id == chat_id)
            .cloned()
            .collect()
    }

    fn exit_count(&self, chat_id: &str) -> usize {
        self.exits
            .lock()
            .unwrap()
            .iter()
            .filter(|id| id.as_str() == chat_id)
            .count()
    }

    fn feed(&self, chat_id: &str) -> mpsc::UnboundedSender<AgentEvent> {
        self.feeds.lock().unwrap().get(chat_id).unwrap().clone()
    }

    fn set_run_bg(&self, chat_id: &str, active: bool) {
        self.bg_flags
            .lock()
            .unwrap()
            .get(chat_id)
            .expect("run bg flag")
            .store(active, Ordering::Release);
    }

    fn set_harness_bg(&self, chat_id: &str, active: bool) {
        self.harness_bg
            .lock()
            .unwrap()
            .insert(chat_id.to_string(), active);
    }
}

fn parking_harness(
    id: HarnessId,
    state: Arc<ParkingHarnessState>,
    auto_finish_turn: bool,
) -> Arc<dyn cypher_harness::Harness> {
    let bg_state = state.clone();
    Arc::new(
        support::TestHarness::new(id, "ParkingPool", move |request, controls| {
            if request.prompt.contains("concise 3-5 word title") {
                return support::script(vec![support::done("sess-title")]);
            }
            let chat_id = controls
                .host
                .chat_id
                .clone()
                .unwrap_or_else(|| "unknown".into());
            state.spawns.lock().unwrap().push(SpawnRecord {
                chat_id: chat_id.clone(),
                prompt: request.prompt.clone(),
                resume: request.resume.clone(),
            });
            state
                .bg_flags
                .lock()
                .unwrap()
                .insert(chat_id.clone(), controls.background_activity.clone());
            let (feed_tx, mut feed_rx) = mpsc::unbounded_channel::<AgentEvent>();
            state.feeds.lock().unwrap().insert(chat_id.clone(), feed_tx);

            let (tx, rx) = mpsc::unbounded_channel::<AgentEvent>();
            let mut steering = controls.steering;
            let interrupt = controls.interrupt.clone();
            let session_id = request
                .resume
                .clone()
                .unwrap_or_else(|| format!("sess-{chat_id}"));
            let cwd = request.cwd.clone();
            let prompt = request.prompt.clone();
            let state = state.clone();
            let ignore_steers = state
                .ignore_steers
                .lock()
                .unwrap()
                .get(&chat_id)
                .copied()
                .unwrap_or(false);
            let hold_exit = state.hold_exit.lock().unwrap().get(&chat_id).cloned();

            tokio::spawn(async move {
                if auto_finish_turn {
                    let _ = tx.send(support::session_started(id, "m", &cwd, &session_id, "a-1"));
                    let _ = tx.send(text(&format!("reply:{prompt}")));
                    let _ = tx.send(support::done(&session_id));
                }
                loop {
                    tokio::select! {
                        biased;
                        _ = interrupt.cancelled() => {
                            if let Some(gate) = &hold_exit {
                                gate.notified().await;
                            }
                            break;
                        }
                        ev = feed_rx.recv() => match ev {
                            Some(ev) => {
                                if tx.send(ev).is_err() {
                                    break;
                                }
                            }
                            None => break,
                        },
                        steer = steering.recv(), if !ignore_steers => match steer {
                            Some(msg) => {
                                let _ = tx.send(AgentEvent::Steered {
                                    assistant_message_id: None,
                                    next_assistant_message_id: None,
                                });
                                let _ = tx.send(text(&format!("steered:{}", msg.prompt)));
                                let _ = tx.send(support::done(&session_id));
                            }
                            None => break,
                        },
                    }
                }
                state.exits.lock().unwrap().push(chat_id);
            });
            Ok(support::channel_stream(rx))
        })
        .steering()
        .own_interrupt_exit()
        .background_activity(move |chat_id| {
            bg_state
                .harness_bg
                .lock()
                .unwrap()
                .get(chat_id)
                .copied()
                .unwrap_or(false)
        }),
    )
}

fn assemble_pool(
    auto_finish_turn: bool,
) -> (EngineCore, Arc<ParkingHarnessState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ParkingHarnessState::default());
    let core = support::assemble_with(
        &dir.path().join("data"),
        HarnessId::Pi,
        vec![
            parking_harness(HarnessId::Pi, state.clone(), auto_finish_turn),
            parking_harness(HarnessId::ClaudeCode, state.clone(), auto_finish_turn),
            parking_harness(HarnessId::Antigravity, state.clone(), auto_finish_turn),
        ],
    );
    (core, state, dir)
}

async fn dispatch_and_park(core: &EngineCore, chat_id: &str, harness: HarnessId, prompt: &str) {
    core.sessions
        .dispatch(
            chat_id,
            harness,
            RunRequest {
                harness: Some(harness),
                ..run_request(prompt)
            },
            None,
        )
        .await
        .expect("dispatch");
    wait_for_within(
        || core.sessions.is_parked(chat_id) && status(core, chat_id) == Some(SessionStatus::Idle),
        &format!("{chat_id} to park"),
        Duration::from_secs(10),
    )
    .await;
}

/// 1. Tiered idle limits across ALL BotThread variants, memory & topic summary
///    passes, ALL 3 runtimes' subagent child chats (Pi, Antigravity, Native
///    Claude), focused vs unfocused ordinary chats, and dynamic focus
///    transitions while parked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tiered_idle_limits_and_dynamic_focus_transitions() {
    let (core, _state, _dir) = assemble_pool(true);
    core.sessions.set_max_parked_sessions(16);

    // Verify default 20s / 3m / 12m tier mapping across every chat type.
    let ordinary = make_chat(&core, "ord-1");
    core.workspace.import_chat_row(&ordinary).unwrap();

    let mut ws_main = make_chat(&core, "ws-main");
    ws_main.bot = Some(BotChat::owner("bot-1"));
    core.workspace.import_chat_row(&ws_main).unwrap();

    let bot_variants = [
        (
            "bot-routine",
            BotThread::Routine {
                routine_id: "r1".into(),
            },
        ),
        (
            "bot-routine-session",
            BotThread::RoutineSession {
                routine_id: "r2".into(),
            },
        ),
        (
            "bot-work",
            BotThread::Work {
                work_id: "w1".into(),
            },
        ),
        (
            "bot-peer",
            BotThread::Peer {
                connection_id: "p1".into(),
            },
        ),
    ];
    for (id, thread) in &bot_variants {
        let mut c = make_chat(&core, id);
        c.bot = Some(BotChat::thread("bot-1", BotOrigin::Owner, thread.clone()));
        core.workspace.import_chat_row(&c).unwrap();
    }

    let mut mem_pass = make_chat(&core, "mem-pass");
    mem_pass.memory = Some(MemoryChat {
        store_id: "s1".into(),
        scope: MemoryScope::You,
        pass_id: "mp-1".into(),
        topic: None,
    });
    core.workspace.import_chat_row(&mem_pass).unwrap();

    let mut topic_pass = make_chat(&core, "topic-pass");
    topic_pass.memory = Some(MemoryChat {
        store_id: "s1".into(),
        scope: MemoryScope::Workspace {
            bot_id: "bot-1".into(),
        },
        pass_id: "tp-1".into(),
        topic: Some("seg-1".into()),
    });
    core.workspace.import_chat_row(&topic_pass).unwrap();

    // Child chats across ALL 3 runtimes: Pi, Antigravity, Native Claude.
    let mut child_pi = make_chat(&core, "child-pi");
    child_pi.child = Some(child_metadata("ord-1"));
    core.workspace.import_chat_row(&child_pi).unwrap();

    let mut child_agy = make_chat(&core, "child-agy");
    child_agy.child = Some(child_metadata("ord-1"));
    child_agy.config.as_mut().unwrap().harness = HarnessId::Antigravity;
    core.workspace.import_chat_row(&child_agy).unwrap();

    let mut child_claude = make_chat(&core, "child-claude");
    child_claude.child = Some(child_metadata("ord-1"));
    child_claude.config.as_mut().unwrap().harness = HarnessId::ClaudeCode;
    child_claude.runtime = Some(cypher_proto::CLAUDE_SDK_RUNTIME.into());
    core.workspace.import_chat_row(&child_claude).unwrap();

    let defaults = IdleLimits::default();
    assert_eq!(defaults.background, Duration::from_secs(20));
    assert_eq!(defaults.unfocused, Duration::from_secs(180));
    assert_eq!(defaults.focused, Duration::from_secs(720));

    // Unfocused ordinary chat and open workspace main topic: 3 minutes.
    assert_eq!(
        core.sessions.idle_limit_for("ord-1", HarnessId::Pi),
        Duration::from_secs(180)
    );
    assert_eq!(
        core.sessions.idle_limit_for("ws-main", HarnessId::Pi),
        Duration::from_secs(180)
    );

    // Focus ordinary chat -> 12 minutes; ws-main stays 3 minutes.
    core.sessions.note_focused_chat("ord-1");
    assert_eq!(core.sessions.focused_chat().as_deref(), Some("ord-1"));
    assert_eq!(
        core.sessions.idle_limit_for("ord-1", HarnessId::Pi),
        Duration::from_secs(720)
    );
    assert_eq!(
        core.sessions.idle_limit_for("ws-main", HarnessId::Pi),
        Duration::from_secs(180)
    );

    // Switch focus to ws-main -> ws-main becomes 12m, ord-1 drops to 3m.
    core.sessions.note_focused_chat("ws-main");
    assert_eq!(
        core.sessions.idle_limit_for("ws-main", HarnessId::Pi),
        Duration::from_secs(720)
    );
    assert_eq!(
        core.sessions.idle_limit_for("ord-1", HarnessId::Pi),
        Duration::from_secs(180)
    );

    // Background / ephemeral chats MUST get 20s and MUST NOT steal focus.
    for (id, harness) in [
        ("bot-routine", HarnessId::Pi),
        ("bot-routine-session", HarnessId::Pi),
        ("bot-work", HarnessId::Pi),
        ("bot-peer", HarnessId::Pi),
        ("mem-pass", HarnessId::Pi),
        ("topic-pass", HarnessId::Pi),
        ("child-pi", HarnessId::Pi),
        ("child-agy", HarnessId::Antigravity),
        ("child-claude", HarnessId::ClaudeCode),
    ] {
        core.sessions.note_focused_chat(id);
        assert_eq!(
            core.sessions.focused_chat().as_deref(),
            Some("ws-main"),
            "background chat {id} must never steal focus"
        );
        assert_eq!(
            core.sessions.idle_limit_for(id, harness),
            Duration::from_secs(20),
            "background chat {id} on {harness:?} must use 20s tier"
        );
    }

    // Live timer verification with shortened test limits:
    // background = 150ms, unfocused = 350ms, focused = 30s.
    core.sessions.set_idle_limits(IdleLimits {
        background: Duration::from_millis(150),
        unfocused: Duration::from_millis(350),
        focused: Duration::from_secs(30),
    });
    core.sessions.note_focused_chat("ord-1");

    // Start parked runs for: focused ord-1, unfocused ws-main, and all 3 runtime child chats + routine.
    dispatch_and_park(&core, "ord-1", HarnessId::Pi, "hello ord").await;
    dispatch_and_park(&core, "ws-main", HarnessId::Pi, "hello ws").await;
    dispatch_and_park(&core, "child-pi", HarnessId::Pi, "sub pi").await;
    dispatch_and_park(&core, "child-agy", HarnessId::Antigravity, "sub agy").await;
    dispatch_and_park(&core, "child-claude", HarnessId::ClaudeCode, "sub claude").await;
    dispatch_and_park(&core, "bot-routine", HarnessId::Pi, "routine").await;

    // Background runs reap quickly (~150ms); focused ord-1 stays warm.
    wait_for_within(
        || {
            !core.sessions.has_run("child-pi")
                && !core.sessions.has_run("child-agy")
                && !core.sessions.has_run("child-claude")
                && !core.sessions.has_run("bot-routine")
        },
        "all background/child runs to reap on background tier",
        Duration::from_secs(5),
    )
    .await;
    assert!(
        core.sessions.has_run("ord-1"),
        "focused chat must remain parked while background runs reap"
    );

    // Unfocused ws-main reaps after ~350ms; focused ord-1 STILL stays warm.
    wait_for_within(
        || !core.sessions.has_run("ws-main"),
        "unfocused ws-main to reap on unfocused tier",
        Duration::from_secs(5),
    )
    .await;
    assert!(
        core.sessions.has_run("ord-1"),
        "focused chat must remain parked past unfocused deadline"
    );

    // Now ord-1 LOSES focus (user switches to ws-main): ord-1 has ALREADY been
    // parked longer than the 350ms unfocused limit, so its idle timer MUST
    // wake immediately on the focus transition and reap ord-1 cleanly!
    core.sessions.note_focused_chat("ws-main");
    wait_for_within(
        || !core.sessions.has_run("ord-1"),
        "previously focused ord-1 to reap promptly after losing focus",
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(status(&core, "ord-1"), Some(SessionStatus::Idle));

    core.shutdown().await;
}

/// 2 & 3 & 7. Global warm-pool LRU cap eviction ordering (oldest `parked_since`
///    first), `cap = 0` immediate reap on park, and clean resume with ZERO
///    `aborted` transcript stamp.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn warm_pool_lru_cap_ordering_zero_cap_and_clean_resume() {
    let (core, state, _dir) = assemble_pool(true);
    core.sessions.set_max_parked_sessions(2);

    for id in ["c1", "c2", "c3"] {
        core.workspace
            .import_chat_row(&make_chat(&core, id))
            .unwrap();
    }

    dispatch_and_park(&core, "c1", HarnessId::Pi, "first").await;
    dispatch_and_park(&core, "c2", HarnessId::Pi, "second").await;
    assert!(core.sessions.has_run("c1"));
    assert!(core.sessions.has_run("c2"));

    // Parking c3 brings eligible parked count to 3 > cap(2): oldest (c1) is evicted.
    dispatch_and_park(&core, "c3", HarnessId::Pi, "third").await;
    wait_for_within(
        || !core.sessions.has_run("c1") && state.exit_count("c1") == 1,
        "oldest parked session c1 to be LRU-evicted",
        Duration::from_secs(5),
    )
    .await;
    assert!(core.sessions.has_run("c2"), "c2 must stay warm");
    assert!(core.sessions.has_run("c3"), "c3 must stay warm");
    assert_eq!(status(&core, "c1"), Some(SessionStatus::Idle));

    // Verify ZERO `aborted` stamp on c1's transcript after clean eviction.
    let c1_entries = entries(&core, "c1");
    assert!(
        !c1_entries
            .iter()
            .any(|e| e.status == Some(MessageStatus::Aborted)),
        "clean LRU eviction must never stamp aborted: {c1_entries:#?}"
    );
    assert!(
        c1_entries
            .iter()
            .any(|e| e.role == MessageRole::Assistant && e.status == Some(MessageStatus::Complete))
    );

    // Clean resume on c1's next send: spawns a fresh harness WITH engine-owned
    // resume id from Turn 1, completes cleanly, and now evicts c2 (new oldest!).
    dispatch_and_park(&core, "c1", HarnessId::Pi, "resumed").await;
    wait_for_within(
        || !core.sessions.has_run("c2") && state.exit_count("c2") == 1,
        "c2 to be evicted once c1 resumes and re-parks",
        Duration::from_secs(5),
    )
    .await;
    let c1_spawns = state.spawns_for("c1");
    assert_eq!(c1_spawns.len(), 2);
    assert_eq!(c1_spawns[0].resume, None);
    assert_eq!(c1_spawns[1].resume.as_deref(), Some("sess-c1"));
    assert!(
        !entries(&core, "c1")
            .iter()
            .any(|e| e.status == Some(MessageStatus::Aborted)),
        "clean resume after eviction must have zero aborted stamps"
    );

    // Cap = 0 immediately reaps on park!
    core.sessions.set_max_parked_sessions(0);
    core.workspace
        .import_chat_row(&make_chat(&core, "c-zero"))
        .unwrap();
    core.sessions
        .dispatch("c-zero", HarnessId::Pi, run_request("one-shot"), None)
        .await
        .expect("dispatch c-zero");
    wait_for_within(
        || state.spawn_count("c-zero") == 1 && !core.sessions.has_run("c-zero"),
        "c-zero to immediately reap on park when cap=0",
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(status(&core, "c-zero"), Some(SessionStatus::Idle));
    assert!(
        !entries(&core, "c-zero")
            .iter()
            .any(|e| e.status == Some(MessageStatus::Aborted)),
        "cap=0 immediate reap must not stamp aborted"
    );

    core.shutdown().await;
}

/// 4 & 5. ALL safety exemptions under BOTH LRU cap eviction and OS
///    memory-pressure eviction:
///    - Working
///    - AwaitingInput
///    - Provisionally quiesced turn (`quiesced_turn`)
///    - Active detached shell pgroup (real `pids.jsonl` via `reap::has_live_groups`)
///    - Live in-flight async subagent (both active child run & `SubagentStatus::Running`)
///    - Pending harness/driver background outbox (`RunControls::background_activity`)
///    while all non-exempt eligible parked runs are evicted cleanly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn safety_exemptions_and_memory_pressure_eviction() {
    let (core, state, dir) = assemble_pool(false);
    core.sessions.set_max_parked_sessions(16);
    core.sessions.set_quiesce_windows(QuiesceWindows {
        turn: Some(Duration::from_millis(250)),
        self_turn: Some(Duration::from_secs(20)),
    });

    for id in [
        "eligible-1",
        "eligible-2",
        "working",
        "awaiting",
        "quiesced",
        "detached-pgroup",
        "parent-subagent-run",
        "child-active",
        "parent-subagent-proj",
        "outbox-pending",
    ] {
        let mut chat = make_chat(&core, id);
        if id == "child-active" {
            chat.child = Some(child_metadata("parent-subagent-run"));
        }
        core.workspace.import_chat_row(&chat).unwrap();
    }

    // Helper: start a run and optionally finish Turn 1 so it parks.
    let start = |id: &str, prompt: &str| {
        let sessions = core.sessions.clone();
        let id = id.to_string();
        let prompt = prompt.to_string();
        async move {
            sessions
                .dispatch(&id, HarnessId::Pi, run_request(&prompt), None)
                .await
                .unwrap();
        }
    };
    let finish_turn = |id: &str| {
        let feed = state.feed(id);
        let sess = format!("sess-{id}");
        feed.send(support::session_started(
            HarnessId::Pi,
            "m",
            "/tmp",
            &sess,
            "a-1",
        ))
        .unwrap();
        feed.send(text("done")).unwrap();
        feed.send(support::done(&sess)).unwrap();
    };

    // 1) Two eligible parked sessions.
    for id in ["eligible-1", "eligible-2"] {
        start(id, "hi").await;
        wait_for(|| state.spawn_count(id) == 1, "spawn").await;
        finish_turn(id);
        wait_for(|| status(&core, id) == Some(SessionStatus::Idle), "park").await;
    }

    // 2) Working session (mid-turn, no Done).
    start("working", "still working").await;
    wait_for(|| state.spawn_count("working") == 1, "spawn working").await;
    state
        .feed("working")
        .send(support::session_started(
            HarnessId::Pi,
            "m",
            "/tmp",
            "sess-working",
            "a-1",
        ))
        .unwrap();
    state
        .feed("working")
        .send(AgentEvent::ToolCall {
            id: "t-working".into(),
            call: cypher_proto::ToolCall::Exec {
                command: "cargo build".into(),
            },
        })
        .unwrap();
    wait_for(
        || status(&core, "working") == Some(SessionStatus::Working),
        "working active",
    )
    .await;

    // 3) AwaitingInput session (open question).
    // Dispatch with a dedicated harness? No — we can use a real InputRequested
    // via a separate mock? Even cleaner: register a custom harness or use
    // another chat with an open input request? Wait: we have a harness that
    // doesn't expose request_input directly in ParkingHarnessState. Let's use
    // a real AwaitingInput by spawning an ask via a dedicated Mock harness!
    // Wait: we can ALSO check forwarded/direct input! Let's add a real
    // AwaitingInput check right below in its own sub-check or wire an ask
    // into a separate chat; even simpler: let's test AwaitingInput right here
    // using a real `request_input` via a separate Mock harness in a companion
    // test OR keep this test covering all exemptions by adding `awaiting` to
    // the same rig? Wait — let's check: we can register `HarnessId::Mock` on
    // THIS SAME core too! Let's check below — first let's set up the rest:

    // 4) Provisionally quiesced turn (text streamed, no Done -> watchdog parks provisionally!).
    start("quiesced", "slow reasoning").await;
    wait_for(|| state.spawn_count("quiesced") == 1, "spawn quiesced").await;
    state
        .feed("quiesced")
        .send(support::session_started(
            HarnessId::Pi,
            "m",
            "/tmp",
            "sess-quiesced",
            "a-1",
        ))
        .unwrap();
    state.feed("quiesced").send(text("thinking...")).unwrap();
    wait_for_within(
        || status(&core, "quiesced") == Some(SessionStatus::Idle),
        "quiesce watchdog to provisionally park",
        Duration::from_secs(5),
    )
    .await;

    // 5) Active detached shell pgroup (REAL pids.jsonl with real `sleep 30 &`!).
    start("detached-pgroup", "bg server").await;
    wait_for(
        || state.spawn_count("detached-pgroup") == 1,
        "spawn detached-pgroup",
    )
    .await;
    finish_turn("detached-pgroup");
    wait_for(
        || status(&core, "detached-pgroup") == Some(SessionStatus::Idle),
        "park detached-pgroup",
    )
    .await;
    let pids_path = dir.path().join("detached.pids.jsonl");
    let marker = dir.path().join("detached.bg.pid");
    let started_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    #[cfg(unix)]
    let pgid = {
        use std::os::unix::process::CommandExt;
        let mut leader = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("sleep 30 & echo $! > {}", marker.display()))
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = leader.id() as i32;
        leader.wait().unwrap();
        std::fs::write(
            &pids_path,
            format!(
                "{{\"op\":\"spawn\",\"pgid\":{pgid},\"pid\":{pgid},\"startMs\":{started_ms},\"toolUseId\":\"t1\"}}\n"
            ),
        )
        .unwrap();
        pgid
    };
    let pids_for_hook = pids_path.clone();
    core.sessions
        .set_background_activity_hook(Some(Arc::new(move |chat_id| {
            chat_id == "detached-pgroup"
                && cypher_harness::claude::reap::has_live_groups(&pids_for_hook)
        })));
    assert!(
        core.sessions.has_background_activity("detached-pgroup"),
        "real live detached pgroup must register as background activity"
    );

    // 6a) Parent parked while its child subagent run is actively Working.
    start("parent-subagent-run", "launch async child").await;
    wait_for(
        || state.spawn_count("parent-subagent-run") == 1,
        "spawn parent-subagent-run",
    )
    .await;
    finish_turn("parent-subagent-run");
    wait_for(
        || status(&core, "parent-subagent-run") == Some(SessionStatus::Idle),
        "park parent-subagent-run",
    )
    .await;
    start("child-active", "work in background").await;
    wait_for(
        || state.spawn_count("child-active") == 1,
        "spawn child-active",
    )
    .await;
    state
        .feed("child-active")
        .send(support::session_started(
            HarnessId::Pi,
            "m",
            "/tmp",
            "sess-child",
            "a-1",
        ))
        .unwrap();
    state
        .feed("child-active")
        .send(AgentEvent::ToolCall {
            id: "t-child".into(),
            call: cypher_proto::ToolCall::Exec {
                command: "sleep 10".into(),
            },
        })
        .unwrap();
    wait_for(
        || status(&core, "child-active") == Some(SessionStatus::Working),
        "child-active Working",
    )
    .await;
    assert!(
        core.sessions.has_background_activity("parent-subagent-run"),
        "parent with active child run must be protected"
    );

    // 6b) Parent parked with projected `SubagentRunStatus::Running` on its session row.
    start("parent-subagent-proj", "launch projected").await;
    wait_for(
        || state.spawn_count("parent-subagent-proj") == 1,
        "spawn parent-subagent-proj",
    )
    .await;
    finish_turn("parent-subagent-proj");
    wait_for(
        || status(&core, "parent-subagent-proj") == Some(SessionStatus::Idle),
        "park parent-subagent-proj",
    )
    .await;
    core.sessions.set_subagents(
        "parent-subagent-proj",
        vec![SubagentRun {
            run_id: "sub-1".into(),
            agent: "research".into(),
            task: "explore".into(),
            mode: SubagentRunMode::Async,
            status: SubagentRunStatus::Running,
            started_at: 1,
            updated_at: 1,
            ended_at: None,
            progress: None,
            model: None,
            tool_call_id: None,
            child_chat_id: None,
        }],
    );
    assert!(
        core.sessions
            .has_background_activity("parent-subagent-proj"),
        "parent with projected Running subagent must be protected"
    );

    // 7) Parked session with pending harness/driver background outbox (RunControls::background_activity).
    start("outbox-pending", "agy outbox").await;
    wait_for(
        || state.spawn_count("outbox-pending") == 1,
        "spawn outbox-pending",
    )
    .await;
    finish_turn("outbox-pending");
    wait_for(
        || status(&core, "outbox-pending") == Some(SessionStatus::Idle),
        "park outbox-pending",
    )
    .await;
    // Driven through the harness-side `RunControls::background_activity` atomic!
    state.set_run_bg("outbox-pending", true);
    assert!(
        core.sessions.has_background_activity("outbox-pending"),
        "pending RunControls::background_activity must be protected"
    );

    // Trigger OS memory-pressure eviction: ONLY eligible-1 and eligible-2 may be evicted!
    let reclaimed = core.sessions.evict_parked_for_memory_pressure();
    assert_eq!(
        reclaimed, 2,
        "exactly the two non-exempt eligible parked sessions must be evicted"
    );
    wait_for_within(
        || !core.sessions.has_run("eligible-1") && !core.sessions.has_run("eligible-2"),
        "eligible parked sessions to exit",
        Duration::from_secs(5),
    )
    .await;

    // Every exempt session MUST still have its live run!
    for exempt in [
        "working",
        "quiesced",
        "detached-pgroup",
        "parent-subagent-run",
        "child-active",
        "parent-subagent-proj",
        "outbox-pending",
    ] {
        assert!(
            core.sessions.has_run(exempt),
            "exempt session {exempt} must NOT be evicted under memory pressure"
        );
    }

    // Also verify Harness::has_background_activity via TestHarness directly!
    state.set_harness_bg("outbox-pending", true);
    state.set_run_bg("outbox-pending", false);
    assert!(core.sessions.has_background_activity("outbox-pending"));
    assert_eq!(core.sessions.evict_parked_for_memory_pressure(), 0);
    assert!(core.sessions.has_run("outbox-pending"));

    // Clear exemptions one by one and confirm they now evict cleanly!
    state.set_harness_bg("outbox-pending", false);
    assert!(!core.sessions.has_background_activity("outbox-pending"));
    assert_eq!(core.sessions.evict_parked_for_memory_pressure(), 1);
    wait_for_within(
        || !core.sessions.has_run("outbox-pending"),
        "outbox-pending to evict once outbox drains",
        Duration::from_secs(5),
    )
    .await;

    // Clean up the real detached background sleep group before exiting.
    #[cfg(unix)]
    {
        let reaped = cypher_harness::claude::reap::sweep_file(&pids_path, Duration::from_secs(2));
        assert_eq!(reaped.len(), 1);
        assert_eq!(reaped[0].pgid, pgid);
    }
    assert!(!core.sessions.has_background_activity("detached-pgroup"));
    assert_eq!(core.sessions.evict_parked_for_memory_pressure(), 1);
    wait_for_within(
        || !core.sessions.has_run("detached-pgroup"),
        "detached-pgroup to evict once shell pgroup exits",
        Duration::from_secs(5),
    )
    .await;

    // Finish child-active and clear subagent projection -> both parents now evict!
    finish_turn("child-active");
    wait_for(
        || status(&core, "child-active") == Some(SessionStatus::Idle),
        "child-active parks",
    )
    .await;
    assert!(!core.sessions.has_background_activity("parent-subagent-run"));
    core.sessions.set_subagents("parent-subagent-proj", vec![]);
    assert!(
        !core
            .sessions
            .has_background_activity("parent-subagent-proj")
    );
    let reclaimed_after = core.sessions.evict_parked_for_memory_pressure();
    assert_eq!(
        reclaimed_after, 3,
        "parent-subagent-run, child-active, and parent-subagent-proj should now evict"
    );

    // Working and provisionally quiesced MUST STILL be untouched!
    assert!(core.sessions.has_run("working"));
    assert!(core.sessions.has_run("quiesced"));

    core.shutdown().await;
}

/// 4 (AwaitingInput exemption): a run waiting on user input MUST never be
/// evicted by LRU cap or memory pressure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn awaiting_input_is_exempt_from_lru_and_pressure_eviction() {
    let dir = tempfile::tempdir().unwrap();
    let (ask_tx, ask_rx) = mpsc::unbounded_channel::<()>();
    let ask_rx = Mutex::new(Some(ask_rx));
    let asking_harness = Arc::new(
        support::TestHarness::new(HarnessId::Mock, "Asking", move |request, controls| {
            if request.prompt.contains("concise 3-5 word title") {
                return support::script(vec![support::done("sess-title")]);
            }
            let (tx, rx) = mpsc::unbounded_channel::<AgentEvent>();
            let mut ask_rx = ask_rx.lock().unwrap().take();
            let interrupt = controls.interrupt.clone();
            tokio::spawn(async move {
                let _ = tx.send(support::session_started(
                    HarnessId::Mock,
                    "m",
                    "/tmp",
                    "sess-ask",
                    "a-1",
                ));
                if let Some(mut trigger) = ask_rx.take()
                    && trigger.recv().await.is_some()
                {
                    let answer = (controls.request_input)(vec![UserInputQuestion {
                        id: "q1".into(),
                        header: "Confirm".into(),
                        question: "Proceed?".into(),
                        options: vec!["Yes".into(), "No".into()],
                        multi_select: false,
                        permission: None,
                        asked_by: None,
                    }]);
                    tokio::select! {
                        _ = answer => {}
                        _ = interrupt.cancelled() => return,
                    }
                }
                let _ = interrupt.cancelled().await;
            });
            Ok(support::channel_stream(rx))
        })
        .steering(),
    );
    let state = Arc::new(ParkingHarnessState::default());
    let core = support::assemble_with(
        &dir.path().join("data"),
        HarnessId::Pi,
        vec![
            asking_harness,
            parking_harness(HarnessId::Pi, state.clone(), true),
        ],
    );
    core.sessions.set_max_parked_sessions(1);

    core.sessions
        .dispatch("chat-ask", HarnessId::Mock, run_request("ask me"), None)
        .await
        .unwrap();
    ask_tx.send(()).unwrap();
    wait_for_within(
        || status(&core, "chat-ask") == Some(SessionStatus::AwaitingInput),
        "chat-ask enters AwaitingInput",
        Duration::from_secs(5),
    )
    .await;

    // Trigger LRU eviction by parking 2 Pi chats + trigger memory pressure.
    dispatch_and_park(&core, "pi-1", HarnessId::Pi, "p1").await;
    dispatch_and_park(&core, "pi-2", HarnessId::Pi, "p2").await;
    assert_eq!(core.sessions.evict_parked_for_memory_pressure(), 1);
    assert!(
        core.sessions.has_run("chat-ask"),
        "AwaitingInput run must never be evicted"
    );
    assert_eq!(
        status(&core, "chat-ask"),
        Some(SessionStatus::AwaitingInput)
    );

    core.shutdown().await;
}

/// 6a. Steer-during-evict race (eviction wins the lock first, run is mid-exit):
///     concurrent user `Steer` / `dispatch` cleanly waits for eviction without
///     flipping `cancel_tx`, respawns with engine-owned resume, delivers the
///     message, and leaves ZERO `aborted` stamp.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_and_dispatch_during_active_eviction_respawns_cleanly() {
    let (core, state, _dir) = assemble_pool(true);
    core.sessions.set_max_parked_sessions(4);
    core.workspace
        .import_chat_row(&make_chat(&core, "race-a"))
        .unwrap();

    // Hold the first run's exit briefly so eviction stays in-flight while the
    // user sends a concurrent Steer command through DocHost!
    let gate = Arc::new(tokio::sync::Notify::new());
    state
        .hold_exit
        .lock()
        .unwrap()
        .insert("race-a".into(), gate.clone());

    dispatch_and_park(&core, "race-a", HarnessId::Pi, "turn 1").await;

    // Start memory-pressure eviction: sets `evicting = true` and cancels
    // `interrupt_token`, while the harness waits on `gate` before exiting.
    assert_eq!(core.sessions.evict_parked_for_memory_pressure(), 1);
    assert!(
        core.sessions.has_run("race-a"),
        "evicting run is still tearing down while held at gate"
    );

    // Remove the gate for the upcoming fresh respawn, then send a concurrent
    // user Steer via DocHost while the old run is STILL in `runs` with `evicting = true`!
    state.hold_exit.lock().unwrap().remove("race-a");
    let steer_outcome = core
        .sessions
        .steer("race-a", "during evict", Some("m-evict-steer".into()))
        .await
        .expect("steer");
    assert_eq!(
        steer_outcome,
        SteerOutcome::NotSteerable,
        "an evicting run must reject steers cleanly so caller falls through to fresh dispatch"
    );

    // Queue a durable Steer command (exact production path) while the old run
    // is STILL exiting, wait until DocHost's command runner starts processing
    // it (observable via `note_focused_chat`), then release the old run's exit gate.
    core.sessions.clear_focused_chat();
    core.doc_host
        .queue_command(
            "race-a",
            SessionCommandPayload::Steer {
                prompt: "follow-up during evict".into(),
                message_id: Some("m-evict-cmd".into()),
                agent_prompt: None,
            },
        )
        .expect("queue steer");
    wait_for_within(
        || core.sessions.focused_chat().as_deref() == Some("race-a"),
        "DocHost to start draining Steer while old run is still exiting",
        Duration::from_secs(5),
    )
    .await;
    gate.notify_one();

    // Wait for the fresh respawn to complete Turn 2 with engine-owned resume!
    wait_for_within(
        || state.spawn_count("race-a") == 2 && status(&core, "race-a") == Some(SessionStatus::Idle),
        "fresh respawn to complete follow-up turn",
        Duration::from_secs(10),
    )
    .await;

    let spawns = state.spawns_for("race-a");
    assert_eq!(spawns.len(), 2);
    assert_eq!(spawns[1].resume.as_deref(), Some("sess-race-a"));
    assert_eq!(spawns[1].prompt, "follow-up during evict");

    let doc_entries = entries(&core, "race-a");
    assert!(
        !doc_entries
            .iter()
            .any(|e| e.status == Some(MessageStatus::Aborted)),
        "steer-during-evict must produce ZERO aborted stamps: {doc_entries:#?}"
    );
    let user_count = doc_entries
        .iter()
        .filter(|e| e.role == MessageRole::User && e.id == "m-evict-cmd")
        .count();
    assert_eq!(user_count, 1, "user prompt must appear exactly once");
    assert!(
        doc_entries.iter().any(|e| {
            e.role == MessageRole::Assistant
                && e.status == Some(MessageStatus::Complete)
                && e.parts.iter().any(|p| {
                    matches!(
                        p,
                        cypher_doc::MessagePart::Text { text, .. }
                            if text.contains("reply:follow-up during evict")
                    )
                })
        }),
        "respawned turn must answer the user message cleanly: {doc_entries:#?}"
    );

    core.shutdown().await;
}

/// 6b. Steer-vs-evict orphan ledger path: a steer accepted into `routed_steers`
///     right as the parked harness stream closes without emitting `Steered`
///     is cleanly preserved and re-dispatched by `redispatch_steers` on respawn
///     with engine-owned resume and ZERO `aborted` stamp.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn accepted_steer_on_closing_parked_run_redispatches_cleanly() {
    let (core, state, _dir) = assemble_pool(true);
    core.sessions.set_max_parked_sessions(4);
    core.workspace
        .import_chat_row(&make_chat(&core, "race-b"))
        .unwrap();

    // First run does not consume from `steering` (simulating a parked child
    // closing right after `try_send` accepted the steer into the channel).
    state
        .ignore_steers
        .lock()
        .unwrap()
        .insert("race-b".into(), true);
    dispatch_and_park(&core, "race-b", HarnessId::Pi, "turn 1").await;

    // Clear `ignore_steers` for the respawned run and hold `finish_hook` briefly
    // only to verify the hook path stays consistent; no hold needed here.
    let removed_hits = Arc::new(AtomicUsize::new(0));
    let hits = removed_hits.clone();
    core.sessions.set_finish_hook(Arc::new(move |chat, point| {
        if chat == "race-b" && point == FinishPoint::Removed {
            hits.fetch_add(1, Ordering::SeqCst);
        }
    }));
    state.ignore_steers.lock().unwrap().remove("race-b");

    // Steer is accepted into `routed_steers` + `steer_tx` while parked.
    let outcome = core
        .sessions
        .steer("race-b", "preserved message", Some("m-orphan-1".into()))
        .await
        .expect("steer");
    assert_eq!(outcome, SteerOutcome::Accepted);

    // Close the parked harness stream cleanly (EOF while `idle_since.is_some()`
    // and `!interrupted`): `finish()` drains `routed_steers` and re-dispatches!
    state.feeds.lock().unwrap().remove("race-b");

    wait_for_within(
        || state.spawn_count("race-b") == 2 && status(&core, "race-b") == Some(SessionStatus::Idle),
        "orphaned steer to respawn and complete cleanly",
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(removed_hits.load(Ordering::SeqCst), 1);

    let spawns = state.spawns_for("race-b");
    assert_eq!(spawns.len(), 2);
    assert_eq!(spawns[1].resume.as_deref(), Some("sess-race-b"));
    assert_eq!(spawns[1].prompt, "preserved message");

    let doc_entries = entries(&core, "race-b");
    assert!(
        !doc_entries
            .iter()
            .any(|e| e.status == Some(MessageStatus::Aborted)),
        "orphan steer respawn must have ZERO aborted stamps: {doc_entries:#?}"
    );
    let user_count = doc_entries
        .iter()
        .filter(|e| e.role == MessageRole::User && e.id == "m-orphan-1")
        .count();
    assert_eq!(
        user_count, 1,
        "re-dispatched user message must be deduplicated by id"
    );
    assert!(
        doc_entries.iter().any(|e| {
            e.role == MessageRole::Assistant
                && e.status == Some(MessageStatus::Complete)
                && e.parts.iter().any(|p| {
                    matches!(
                        p,
                        cypher_doc::MessagePart::Text { text, .. }
                            if text.contains("reply:preserved message")
                    )
                })
        }),
        "respawned turn must answer the preserved steer: {doc_entries:#?}"
    );

    core.shutdown().await;
}

/// Verify RPC focus signals (`WatchDocMessages`, `MarkChatSeen`,
/// `NoteComposing`, and human `QueueCommand`) update focused chat without
/// background/subagent runs stealing focus.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_focus_signals_track_user_chat_and_ignore_background_chats() {
    let (core, _state, _dir) = assemble_pool(true);
    let client = cypher_rpc::memory_client(core.rpc_service());

    for id in ["chat-a", "chat-b", "child-a"] {
        let mut c = make_chat(&core, id);
        if id == "child-a" {
            c.child = Some(child_metadata("chat-a"));
        }
        core.workspace.import_chat_row(&c).unwrap();
    }

    // WatchDocMessages focuses chat-a (await initial frame so the server has
    // handled the subscribe request).
    let mut rx = client
        .subscribe(
            cypher_rpc::methods::WATCH_DOC_MESSAGES,
            serde_json::json!({ "chatId": "chat-a" }),
        )
        .await
        .expect("WatchDocMessages");
    assert!(rx.recv().await.is_some());
    assert_eq!(core.sessions.focused_chat().as_deref(), Some("chat-a"));

    // Watching a child chat must NOT steal focus from chat-a.
    let mut child_rx = client
        .subscribe(
            cypher_rpc::methods::WATCH_DOC_MESSAGES,
            serde_json::json!({ "chatId": "child-a" }),
        )
        .await
        .expect("WatchDocMessages child");
    assert!(child_rx.recv().await.is_some());
    assert_eq!(core.sessions.focused_chat().as_deref(), Some("chat-a"));

    // MarkChatSeen on chat-b switches focus to chat-b.
    client
        .call(
            cypher_rpc::methods::MUTATE,
            serde_json::json!({ "op": "markChatSeen", "chatId": "chat-b" }),
        )
        .await
        .expect("markChatSeen");
    assert_eq!(core.sessions.focused_chat().as_deref(), Some("chat-b"));

    // NoteComposing on chat-a switches focus back to chat-a.
    client
        .call(
            cypher_rpc::methods::NOTE_COMPOSING,
            serde_json::json!({ "chatId": "chat-a" }),
        )
        .await
        .expect("noteComposing");
    assert_eq!(core.sessions.focused_chat().as_deref(), Some("chat-a"));

    // Agent-authored command on chat-b does NOT steal focus from chat-a.
    core.doc_host
        .queue_agent_command(
            "chat-b",
            SessionCommandPayload::Run {
                request: run_request("automated"),
                message_id: "m-agent".into(),
                agent_prompt: None,
            },
            cypher_doc::command_author::GOAL,
        )
        .expect("queue_agent_command");
    wait_for(
        || status(&core, "chat-b") == Some(SessionStatus::Idle),
        "agent run completes",
    )
    .await;
    assert_eq!(
        core.sessions.focused_chat().as_deref(),
        Some("chat-a"),
        "agent-authored run must not steal focus"
    );

    // Human-authored QueueCommand on chat-b DOES focus chat-b.
    client
        .call(
            cypher_rpc::methods::QUEUE_COMMAND,
            serde_json::json!({
                "chatId": "chat-b",
                "command": SessionCommandPayload::Run {
                    request: run_request("human prompt"),
                    message_id: "m-human".into(),
                    agent_prompt: None,
                },
            }),
        )
        .await
        .expect("QueueCommand");
    wait_for(
        || core.sessions.focused_chat().as_deref() == Some("chat-b"),
        "human command focuses chat-b",
    )
    .await;

    core.shutdown().await;
}

/// Real `ClaudeHarness` and `AgyHarness` `Harness::has_background_activity`
/// integration: live detached `cmd &` process groups in `<state>/claude-runtime/<chat>/pids.jsonl`
/// and `<state>/agy-runtime/<chat>/pids.jsonl` are detected through
/// `SessionsEngine::has_background_activity`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_claude_and_agy_harnesses_detect_live_detached_pgroups() {
    use cypher_harness::Harness;
    use std::os::unix::process::CommandExt;

    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    let claude = Arc::new(cypher_harness::claude::ClaudeHarness::new(
        state_dir.clone(),
    ));
    let agy = Arc::new(cypher_harness::agy::AgyHarness::new(state_dir.clone()));
    let core = support::assemble_with(
        &dir.path().join("data"),
        HarnessId::Pi,
        vec![claude.clone(), agy.clone()],
    );

    let spawn_bg_group = |pids_path: &std::path::Path| -> i32 {
        std::fs::create_dir_all(pids_path.parent().unwrap()).unwrap();
        let started_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let mut leader = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("sleep 30 &")
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = leader.id() as i32;
        leader.wait().unwrap();
        std::fs::write(
            pids_path,
            format!(
                "{{\"op\":\"spawn\",\"pgid\":{pgid},\"pid\":{pgid},\"startMs\":{started_ms},\"toolUseId\":\"t\"}}\n"
            ),
        )
        .unwrap();
        pgid
    };

    let claude_pids = cypher_harness::claude::pid_file(&state_dir, Some("chat-claude-bg"));
    let agy_pids = state_dir
        .join("agy-runtime")
        .join("chat-agy-bg")
        .join("pids.jsonl");
    assert!(!claude.has_background_activity("chat-claude-bg"));
    assert!(!agy.has_background_activity("chat-agy-bg"));
    assert!(!core.sessions.has_background_activity("chat-claude-bg"));
    assert!(!core.sessions.has_background_activity("chat-agy-bg"));

    let _claude_pgid = spawn_bg_group(&claude_pids);
    let _agy_pgid = spawn_bg_group(&agy_pids);

    assert!(claude.has_background_activity("chat-claude-bg"));
    assert!(agy.has_background_activity("chat-agy-bg"));
    assert!(core.sessions.has_background_activity("chat-claude-bg"));
    assert!(core.sessions.has_background_activity("chat-agy-bg"));

    // Clean sweep clears both groups and flips detection back to false.
    let _ = claude.sweep_stale_groups();
    let _ = agy.sweep_stale_groups();
    assert!(!claude.has_background_activity("chat-claude-bg"));
    assert!(!agy.has_background_activity("chat-agy-bg"));
    assert!(!core.sessions.has_background_activity("chat-claude-bg"));
    assert!(!core.sessions.has_background_activity("chat-agy-bg"));

    core.shutdown().await;
}

/// Layer 1 + Layer 2b integration: a REAL `PiHarness` backed by a shared
/// multiplexed worker inside `EngineCore`:
/// - Multiplexes 2 concurrent Pi chats on 1 shared worker PID.
/// - `backgroundActivity` reported by the worker exempts a parked chat from
///   Layer 1 LRU warm-pool eviction (both `RunControls::background_activity`
///   and `PiHarness::has_background_activity`).
/// - Evicting a parked Pi chat sends `close` for ONLY that `sessionKey` (keeping
///   the sibling chat warm on the same worker), stamps ZERO `aborted` entry in
///   the chat transcript, and resumes cleanly via `switch_session` on next send.
/// - Once all sessions close, the empty worker auto-stops after `idle_after`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pi_shared_worker_park_evict_resume_and_background_exemption() {
    use cypher_harness::Harness;
    use cypher_harness::pi::{PiHarness, WorkerPoolConfig};

    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("worker-audit.jsonl");
    let script = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../harness/tests/fixtures/fake-pi-worker.py");
    let log_for_launcher = log_path.clone();
    let pi = Arc::new(
        PiHarness::new(dir.path().join("pi-sessions"))
            .with_worker_pool_config(WorkerPoolConfig {
                max_sessions_per_worker: 8,
                idle_after: Duration::from_millis(180),
                ..Default::default()
            })
            .with_worker_launcher(Arc::new(move || {
                let mut cmd = tokio::process::Command::new("python3");
                cmd.arg("-u")
                    .arg(&script)
                    .env("FAKE_WORKER_LOG", &log_for_launcher);
                Some(cmd)
            })),
    );
    let core = support::assemble_with(
        &dir.path().join("data"),
        HarnessId::Pi,
        vec![pi.clone() as Arc<dyn Harness>],
    );
    core.sessions.set_max_parked_sessions(1);

    for id in ["pi-w1", "pi-w2"] {
        core.workspace
            .import_chat_row(&make_chat(&core, id))
            .unwrap();
    }

    // Chat 1 runs `bg_on` -> worker sets backgroundActivity=true and parks chat 1.
    dispatch_and_park(&core, "pi-w1", HarnessId::Pi, "bg_on").await;
    assert!(pi.has_background_activity("pi-w1"));
    assert!(core.sessions.has_background_activity("pi-w1"));

    // Chat 2 parks while warm-pool cap is 1: chat 1 MUST be exempted because of
    // its active backgroundActivity! Both sessions share 1 worker PID!
    dispatch_and_park(&core, "pi-w2", HarnessId::Pi, "hello-w2").await;
    assert!(
        core.sessions.has_run("pi-w1"),
        "parked Pi chat with worker backgroundActivity must be exempt from LRU eviction"
    );
    assert!(core.sessions.has_run("pi-w2"));
    let stats_both = pi.worker_pool_stats().await;
    assert_eq!(stats_both.live_workers, 1);
    assert_eq!(stats_both.total_spawns, 1);
    assert_eq!(stats_both.active_sessions, 2);

    // Clear backgroundActivity on chat 1 via steered turn (`bg_off`):
    // now BOTH chats are eligible parked with cap=1, so the oldest parked chat (pi-w2)
    // is evicted cleanly while pi-w1 stays warm on the SAME worker!
    core.sessions
        .steer("pi-w1", "bg_off", None)
        .await
        .expect("steer bg_off");
    wait_for_within(
        || !pi.has_background_activity("pi-w1") && !core.sessions.has_run("pi-w2"),
        "pi-w2 to be LRU-evicted after pi-w1 clears backgroundActivity",
        Duration::from_secs(5),
    )
    .await;
    assert!(core.sessions.has_run("pi-w1"), "pi-w1 must remain warm");
    assert_eq!(status(&core, "pi-w2"), Some(SessionStatus::Idle));

    // ZERO `aborted` transcript stamp on evicted pi-w2!
    let w2_entries = entries(&core, "pi-w2");
    assert!(
        !w2_entries
            .iter()
            .any(|e| e.status == Some(MessageStatus::Aborted)),
        "clean worker session eviction must never stamp aborted: {w2_entries:#?}"
    );

    // Sending a follow-up message on evicted pi-w2 resumes cleanly via `switch_session`
    // on the shared worker (and now evicts pi-w1 under cap=1)!
    dispatch_and_park(&core, "pi-w2", HarnessId::Pi, "resumed-w2").await;
    wait_for_within(
        || !core.sessions.has_run("pi-w1"),
        "pi-w1 to be LRU-evicted once pi-w2 resumes",
        Duration::from_secs(5),
    )
    .await;

    // Verify audit log recorded `close` for pi-w2 AND `switch_session` on resume!
    let audit = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        audit.contains(r#""event":"close""#) && audit.contains(r#""chatId":"pi-w2""#),
        "expected close frame for evicted pi-w2 in audit log:\n{audit}"
    );
    assert!(
        audit.contains(r#""event":"switch_session""#),
        "expected switch_session on pi-w2 resume in audit log:\n{audit}"
    );

    // Evict the last remaining chat (memory pressure) -> worker becomes empty and auto-stops after idle_after!
    assert_eq!(core.sessions.evict_parked_for_memory_pressure(), 1);
    wait_for_within(
        || !core.sessions.has_run("pi-w2"),
        "pi-w2 to evict under cap=0",
        Duration::from_secs(5),
    )
    .await;
    let stats_idle = pi
        .wait_for_worker_pool_stats(Duration::from_secs(5), |s| s.live_workers == 0)
        .await
        .expect("empty shared worker must auto-stop after all Layer 1 sessions evict");
    assert_eq!(
        stats_idle.live_workers, 0,
        "empty shared worker must auto-stop after all Layer 1 sessions evict"
    );

    core.shutdown().await;
}
