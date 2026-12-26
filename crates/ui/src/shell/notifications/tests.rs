use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use cypher_proto::{
    ApprovalState, Bot, BotApproval, BotChat, BotConnection, BotExchange, BotOrigin, BotRecords,
    BotSegment, BotThread, Chat, ChatStartedBy, ChildAgentProfile, ChildChat, ExchangeDirection,
    ExchangeState, GoalAsk, MemoryChat, MemoryScope, NotificationEventKind, NotificationKind,
    NotificationSourceKind, PeerBot, PermissionPromptKind, PermissionTone, PlanDecision,
    ReviewDecision, RunOutcome, RunRecord, Schedule, SegmentState, Session, SessionAsk,
    SessionStatus, Space, StepState, SubagentRun, SubagentRunMode, SubagentRunStatus, WorkState,
    WorkStep,
};

use super::*;
use crate::state::{AppState, ProjectScope};
use crate::test_fixtures as fx;

fn t(secs: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(1_760_000_000 + secs, 0).unwrap()
}

fn space(id: &str, name: &str) -> Space {
    Space {
        id: id.into(),
        name: Some(name.into()),
        path: format!("/work/{name}"),
        ..fx::space()
    }
}

fn session_chat(id: &str, space_id: Option<&str>, title: Option<&str>) -> Chat {
    Chat {
        id: id.into(),
        space_id: space_id.map(str::to_string),
        title: title.map(str::to_string),
        ..fx::chat()
    }
}

fn topic_chat(id: &str, bot_id: &str, title: Option<&str>) -> Chat {
    Chat {
        id: id.into(),
        title: title.map(str::to_string),
        bot: Some(BotChat::owner(bot_id)),
        ..fx::chat()
    }
}

fn thread_chat(id: &str, bot_id: &str, origin: BotOrigin, thread: BotThread) -> Chat {
    Chat {
        id: id.into(),
        bot: Some(BotChat::thread(bot_id, origin, thread)),
        ..fx::chat()
    }
}

fn worker_chat(id: &str, bot_id: &str, work_id: Option<&str>, space_id: Option<&str>) -> Chat {
    Chat {
        id: id.into(),
        space_id: space_id.map(str::to_string),
        title: Some("Worker session".into()),
        started_by: Some(ChatStartedBy {
            bot_id: bot_id.into(),
            work_id: work_id.map(str::to_string),
        }),
        ..fx::chat()
    }
}

fn child_chat(id: &str, parent_id: &str, agent: &str) -> Chat {
    Chat {
        id: id.into(),
        child: Some(ChildChat {
            parent_chat_id: parent_id.into(),
            parent_run_id: "run-1".into(),
            agent: agent.into(),
            task: "Investigate".into(),
            mode: SubagentRunMode::Async,
            tool_call_id: None,
            profile: ChildAgentProfile {
                system_prompt: String::new(),
                tools: Vec::new(),
                model: None,
                thinking: None,
                read_only: false,
            },
        }),
        ..fx::chat()
    }
}

fn session_row(chat_id: &str, status: SessionStatus, updated_at: DateTime<Utc>) -> Session {
    Session {
        chat_id: chat_id.into(),
        status,
        updated_at,
        ..fx::session()
    }
}

fn ask(
    request_id: &str,
    permission: Option<PermissionPromptKind>,
    tone: Option<PermissionTone>,
) -> SessionAsk {
    SessionAsk {
        request_id: request_id.into(),
        asked_at: 1_760_000_000_000,
        permission,
        tone,
        asked_by: None,
        from_chat_id: None,
        goal: None,
    }
}

fn bot(id: &str, name: &str, primary_chat_id: &str) -> Bot {
    Bot {
        id: id.into(),
        name: name.into(),
        chat_id: primary_chat_id.into(),
        ..fx::bot()
    }
}

fn open_segment(bot_id: &str, chat_id: &str, seq: u32, title: Option<&str>) -> BotSegment {
    BotSegment {
        id: chat_id.into(),
        bot_id: bot_id.into(),
        chat_id: chat_id.into(),
        seq,
        state: SegmentState::Open,
        reason: Default::default(),
        opened_at: 1_760_000_000_000,
        closed_at: None,
        range: None,
        first_at: None,
        last_at: None,
        entries: 1,
        owner_messages: 1,
        bytes: 128,
        title: title.map(str::to_string),
        summary: None,
        summary_state: Default::default(),
        pass: None,
        seal: None,
        prev: None,
        next: None,
        worktree_path: None,
    }
}

fn approval(
    id: &str,
    bot_id: &str,
    thread_chat_id: &str,
    action: &str,
    reason: &str,
) -> BotApproval {
    BotApproval {
        id: id.into(),
        bot_id: bot_id.into(),
        thread_chat_id: thread_chat_id.into(),
        work_id: None,
        action: action.into(),
        reason: reason.into(),
        created_at: 1_760_000_000_000,
        state: ApprovalState::Pending,
        decision: None,
    }
}

fn exchange(
    id: &str,
    bot_id: &str,
    connection_id: &str,
    direction: ExchangeDirection,
    state: ExchangeState,
    question: &str,
) -> BotExchange {
    BotExchange {
        id: id.into(),
        bot_id: bot_id.into(),
        connection_id: connection_id.into(),
        direction,
        question: question.into(),
        answer: Some("Draft answer".into()),
        state,
        asked_at: 1_760_000_000_000,
        answered_at: None,
        review: None,
    }
}

fn connection(id: &str, bot_id: &str, peer_name: &str) -> BotConnection {
    BotConnection {
        id: id.into(),
        bot_id: bot_id.into(),
        peer: PeerBot {
            room_id: "room-1".into(),
            name: peer_name.into(),
            owner_name: "Alice".into(),
            owner_avatar_url: None,
        },
        created_at: 1_760_000_000_000,
        reply_mode: Default::default(),
        scope: None,
        revoke_requested_at: None,
        revoked_at: None,
        thread_chat_id: None,
        last_exchange_at: None,
    }
}

fn set_session(state: &mut AppState, session: Session) {
    if let Some(existing) = state
        .sessions
        .iter_mut()
        .find(|s| s.chat_id == session.chat_id)
    {
        *existing = session;
    } else {
        state.sessions.push(session);
    }
}

// ---------------------------------------------------------------------------
// 1. Boot baseline seeding & runtime reset (zero flood)
// ---------------------------------------------------------------------------

#[test]
fn boot_baseline_seeding_emits_zero_notifications_for_sessions_and_records() {
    let now = t(0);
    let mut state = AppState::new();
    state.apply_spaces(vec![space("s1", "cypher")]);
    state.apply_bots(vec![bot("b1", "Ops", "topic-1")]);
    state.apply_chats(vec![
        session_chat("c-work", Some("s1"), Some("Working chat")),
        session_chat("c-ask", Some("s1"), Some("Asking chat")),
        session_chat("c-err", Some("s1"), Some("Errored chat")),
        topic_chat("topic-1", "b1", Some("Main topic")),
    ]);
    let mut asking_row = session_row("c-ask", SessionStatus::AwaitingInput, now);
    asking_row.asking = Some(ask(
        "req-boot",
        Some(PermissionPromptKind::Escalate),
        Some(PermissionTone::Warning),
    ));
    state.apply_sessions(vec![
        session_row("c-work", SessionStatus::Working, now),
        asking_row,
        session_row("c-err", SessionStatus::Errored, now),
        session_row("topic-1", SessionStatus::Idle, now),
    ]);

    let mut done_work = fx::bot_work("w-done", "b1");
    done_work.state = WorkState::Done;
    done_work.ended_at = Some(now.timestamp_millis());
    let proposed_work = fx::bot_work("w-prop", "b1");
    let mut once_done = fx::bot_routine("r-once", "b1");
    once_done.schedule = Schedule::Once {
        at: "2026-12-26T09:00".into(),
    };
    once_done.last_run = Some(RunRecord {
        at: now.timestamp_millis() - 5_000,
        ended_at: Some(now.timestamp_millis()),
        outcome: RunOutcome::Done,
        summary: Some("Drink water".into()),
        chat_id: None,
        manual: false,
    });
    let mut failed_routine = fx::bot_routine("r-fail", "b1");
    failed_routine.last_run = Some(RunRecord {
        at: now.timestamp_millis() - 5_000,
        ended_at: Some(now.timestamp_millis()),
        outcome: RunOutcome::Failed,
        summary: Some("Boom".into()),
        chat_id: None,
        manual: false,
    });
    state.apply_bot_records(BotRecords {
        work: vec![done_work, proposed_work],
        approvals: vec![approval("a-boot", "b1", "topic-1", "Deploy", "Prod")],
        exchanges: vec![exchange(
            "ex-boot",
            "b1",
            "conn-1",
            ExchangeDirection::Incoming,
            ExchangeState::AwaitingReview,
            "Status?",
        )],
        routines: vec![once_done, failed_routine],
        ..Default::default()
    });

    let mut detector = DesktopNotifications::default();
    // First observation seeds everything silently.
    assert!(detector.observe(&state, now, true).is_empty());
    // Unchanged replay stays silent.
    assert!(detector.observe(&state, t(1), true).is_empty());

    // Runtime replacement resets record hydration so a re-sync does not flood.
    state.bot_records_synced = false;
    assert!(detector.observe(&state, t(2), true).is_empty());
    state.bot_records_synced = true;
    assert!(detector.observe(&state, t(3), true).is_empty());
}

#[test]
fn seed_captures_live_baseline_and_catches_first_transition() {
    let mut state = AppState::new();
    state.apply_spaces(vec![space("s1", "cypher")]);
    state.apply_chats(vec![session_chat("c1", Some("s1"), Some("Refactor"))]);
    state.apply_sessions(vec![session_row("c1", SessionStatus::Working, t(0))]);

    let mut detector = DesktopNotifications::default();
    detector.seed(&state, t(0));

    set_session(&mut state, session_row("c1", SessionStatus::Idle, t(5)));
    let notices = detector.observe(&state, t(5), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].event_kind,
        NotificationEventKind::SessionCompleted
    );
    assert_eq!(notices[0].title, "cypher · Session finished");
    assert_eq!(notices[0].body, "Refactor");
    assert_eq!(notices[0].sound, Sound::Done);
}

// ---------------------------------------------------------------------------
// 2. Consecutive asking.request_id prompts while staying AwaitingInput
// ---------------------------------------------------------------------------

#[test]
fn consecutive_asking_request_ids_fire_each_new_prompt() {
    let mut state = AppState::new();
    state.apply_spaces(vec![space("s1", "cypher")]);
    state.apply_chats(vec![session_chat("c1", Some("s1"), Some("Ship release"))]);
    state.apply_sessions(vec![session_row("c1", SessionStatus::Working, t(0))]);

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    // First approval prompt.
    let mut s = session_row("c1", SessionStatus::AwaitingInput, t(1));
    s.asking = Some(ask(
        "req-1",
        Some(PermissionPromptKind::Escalate),
        Some(PermissionTone::Neutral),
    ));
    set_session(&mut state, s.clone());
    let notices = detector.observe(&state, t(1), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].event_kind,
        NotificationEventKind::PermissionCommand
    );
    assert_eq!(notices[0].title, "cypher · Command approval needed");
    assert_eq!(notices[0].sound, Sound::Request);

    // Same request_id replay stays silent.
    assert!(detector.observe(&state, t(2), false).is_empty());

    // Second approval prompt arrives while status stays AwaitingInput.
    s.updated_at = t(3);
    let mut second = ask(
        "req-2",
        Some(PermissionPromptKind::Escalate),
        Some(PermissionTone::Warning),
    );
    second.asked_by = Some("deployer".into());
    second.from_chat_id = Some("child-1".into());
    s.asking = Some(second);
    set_session(&mut state, s);
    let notices = detector.observe(&state, t(3), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].event_kind,
        NotificationEventKind::PermissionWarning
    );
    assert_eq!(notices[0].source_kind, NotificationSourceKind::Subagent);
    assert_eq!(notices[0].title, "cypher · High-risk approval needed");
    assert!(notices[0].body.contains("deployer"));
    assert!(notices[0].body.contains("high-risk command execution"));
    assert_eq!(notices[0].sound, Sound::Request);
}

// ---------------------------------------------------------------------------
// 3. Permission tones, kinds, plain questions, and goal blocked
// ---------------------------------------------------------------------------

#[test]
fn permission_kinds_warning_tone_questions_and_goal_blocked_classify_and_format() {
    let mut state = AppState::new();
    state.apply_spaces(vec![space("s1", "cypher")]);
    state.apply_chats(vec![session_chat("c1", Some("s1"), Some("Audit"))]);
    state.apply_sessions(vec![session_row("c1", SessionStatus::Working, t(0))]);

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    let cases: Vec<(&str, Option<SessionAsk>, NotificationEventKind, &str, &str)> = vec![
        (
            "warning-access",
            Some(ask(
                "r-1",
                Some(PermissionPromptKind::Access),
                Some(PermissionTone::Warning),
            )),
            NotificationEventKind::PermissionWarning,
            "cypher · High-risk approval needed",
            "High-risk file access",
        ),
        (
            "neutral-escalate",
            Some(ask(
                "r-2",
                Some(PermissionPromptKind::Escalate),
                Some(PermissionTone::Neutral),
            )),
            NotificationEventKind::PermissionCommand,
            "cypher · Command approval needed",
            "command execution",
        ),
        (
            "omitted-tone-access",
            Some(ask("r-3", Some(PermissionPromptKind::Access), None)),
            NotificationEventKind::PermissionAccess,
            "cypher · File access approval needed",
            "file access",
        ),
        (
            "neutral-network",
            Some(ask(
                "r-4",
                Some(PermissionPromptKind::Network),
                Some(PermissionTone::Neutral),
            )),
            NotificationEventKind::PermissionNetwork,
            "cypher · Network approval needed",
            "network access",
        ),
        (
            "neutral-tool",
            Some(ask(
                "r-5",
                Some(PermissionPromptKind::Tool),
                Some(PermissionTone::Neutral),
            )),
            NotificationEventKind::PermissionTool,
            "cypher · Tool approval needed",
            "tool access",
        ),
        (
            "plain-question",
            Some(ask("r-6", None, None)),
            NotificationEventKind::Question,
            "cypher · Question waiting",
            "Waiting on your reply",
        ),
        (
            "goal-blocked-full",
            Some(SessionAsk {
                request_id: "goal:g-1".into(),
                asked_at: 1_760_000_000_000,
                permission: None,
                tone: None,
                asked_by: None,
                from_chat_id: None,
                goal: Some(GoalAsk {
                    goal_id: "g-1".into(),
                    objective: "Cut release".into(),
                    reason: Some("Missing signing credentials".into()),
                }),
            }),
            NotificationEventKind::GoalBlocked,
            "cypher · Goal blocked",
            "Missing signing credentials",
        ),
        (
            "goal-blocked-prefix-standin",
            Some(ask("goal:g-2", None, None)),
            NotificationEventKind::GoalBlocked,
            "cypher · Goal blocked",
            "Goal needs your help",
        ),
    ];

    let mut sec = 1;
    for (label, ask_val, expected_kind, expected_title, body_substr) in cases {
        let mut s = session_row("c1", SessionStatus::AwaitingInput, t(sec));
        s.asking = ask_val;
        set_session(&mut state, s);
        let notices = detector.observe(&state, t(sec), false);
        assert_eq!(notices.len(), 1, "case {label}");
        assert_eq!(notices[0].event_kind, expected_kind, "case {label}");
        assert_eq!(notices[0].title, expected_title, "case {label}");
        assert!(
            notices[0].body.contains(body_substr),
            "case {label}: body {:?} missing {:?}",
            notices[0].body,
            body_substr
        );
        assert_eq!(notices[0].sound, Sound::Request, "case {label}");
        sec += 1;
    }

    // Legacy host without `asking` metadata entering AwaitingInput -> Question.
    set_session(
        &mut state,
        session_row("c1", SessionStatus::Working, t(sec)),
    );
    assert!(detector.observe(&state, t(sec), false).is_empty());
    sec += 1;
    set_session(
        &mut state,
        session_row("c1", SessionStatus::AwaitingInput, t(sec)),
    );
    let notices = detector.observe(&state, t(sec), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].event_kind, NotificationEventKind::Question);
    assert_eq!(notices[0].sound, Sound::Request);
}

// ---------------------------------------------------------------------------
// 4. Errored failures (session, topic, async subagent) & async settlement
// ---------------------------------------------------------------------------

#[test]
fn errored_sessions_and_open_topics_notify_with_urgent_request_sound() {
    let mut state = AppState::new();
    state.apply_spaces(vec![space("s1", "cypher")]);
    state.apply_bots(vec![bot("b1", "Ops", "topic-1")]);
    let mut c1 = session_chat("c1", Some("s1"), Some("Fix bug"));
    c1.last_message_preview = Some("Provider returned 500".into());
    let t1 = topic_chat("topic-1", "b1", Some("Primary"));
    let t2 = topic_chat("topic-2", "b1", Some("Release prep"));
    state.apply_chats(vec![c1, t1, t2]);
    state.apply_bot_records(BotRecords {
        segments: vec![
            open_segment("b1", "topic-1", 1, Some("Primary")),
            open_segment("b1", "topic-2", 2, Some("Release prep")),
        ],
        ..Default::default()
    });
    state.apply_sessions(vec![
        session_row("c1", SessionStatus::Working, t(0)),
        session_row("topic-1", SessionStatus::Working, t(0)),
        session_row("topic-2", SessionStatus::Working, t(0)),
    ]);

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    // Session errors + secondary open parallel topic errors + primary topic completes.
    set_session(&mut state, session_row("c1", SessionStatus::Errored, t(5)));
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Idle, t(5)),
    );
    set_session(
        &mut state,
        session_row("topic-2", SessionStatus::Errored, t(5)),
    );
    let notices = detector.observe(&state, t(5), false);
    assert_eq!(notices.len(), 3);

    assert_eq!(notices[0].event_kind, NotificationEventKind::SessionFailed);
    assert_eq!(notices[0].title, "cypher · Session failed");
    assert_eq!(notices[0].body, "Fix bug — Provider returned 500");
    assert_eq!(notices[0].sound, Sound::Request);

    assert_eq!(notices[1].event_kind, NotificationEventKind::TopicReplied);
    assert_eq!(notices[1].title, "Ops · Workspace replied");
    assert_eq!(notices[1].body, "Primary");
    assert_eq!(notices[1].sound, Sound::Done);

    assert_eq!(notices[2].event_kind, NotificationEventKind::TopicFailed);
    assert_eq!(notices[2].title, "Ops · Workspace reply failed");
    assert!(notices[2].body.starts_with("Release prep"));
    assert_eq!(notices[2].sound, Sound::Request);
}

#[test]
fn async_subagent_launch_waits_for_settlement_and_reports_done_or_subagent_failed() {
    let mut state = AppState::new();
    state.apply_spaces(vec![space("s1", "cypher")]);
    state.apply_chats(vec![session_chat("c1", Some("s1"), Some("Refactor"))]);
    state.apply_sessions(vec![session_row("c1", SessionStatus::Working, t(0))]);

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    let run = |id: &str, agent: &str, status: SubagentRunStatus| SubagentRun {
        run_id: id.into(),
        tool_call_id: None,
        agent: agent.into(),
        model: None,
        task: "Check edge cases".into(),
        mode: SubagentRunMode::Async,
        status,
        progress: None,
        started_at: t(0).timestamp_millis(),
        updated_at: t(5).timestamp_millis(),
        ended_at: (status != SubagentRunStatus::Running).then(|| t(5).timestamp_millis()),
        child_chat_id: None,
    };

    // Parent goes Idle while async child is still Running: stay silent.
    let mut s = session_row("c1", SessionStatus::Idle, t(2));
    s.subagents = vec![run("r1", "reviewer", SubagentRunStatus::Running)];
    set_session(&mut state, s.clone());
    assert!(detector.observe(&state, t(2), false).is_empty());

    // Async child fails -> SubagentFailed with urgent Request sound.
    s.updated_at = t(5);
    s.subagents = vec![run("r1", "reviewer", SubagentRunStatus::Error)];
    set_session(&mut state, s.clone());
    let notices = detector.observe(&state, t(5), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].event_kind, NotificationEventKind::SubagentFailed);
    assert_eq!(notices[0].source_kind, NotificationSourceKind::Subagent);
    assert_eq!(notices[0].title, "cypher · Subagent failed");
    assert!(
        notices[0]
            .body
            .contains("reviewer failed: Check edge cases")
    );
    assert_eq!(notices[0].sound, Sound::Request);

    // Next normal turn while old failed `r1` stays in snapshot -> SessionCompleted (not stale failure).
    s.status = SessionStatus::Working;
    s.updated_at = t(10);
    set_session(&mut state, s.clone());
    assert!(detector.observe(&state, t(10), false).is_empty());

    s.status = SessionStatus::Idle;
    s.updated_at = t(15);
    set_session(&mut state, s.clone());
    let notices = detector.observe(&state, t(15), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].event_kind,
        NotificationEventKind::SessionCompleted
    );
    assert_eq!(notices[0].sound, Sound::Done);

    // New async batch succeeds even with historical failed `r1` still present.
    s.status = SessionStatus::Working;
    s.updated_at = t(20);
    s.subagents = vec![
        run("r1", "reviewer", SubagentRunStatus::Error),
        run("r2", "tester", SubagentRunStatus::Running),
    ];
    set_session(&mut state, s.clone());
    assert!(detector.observe(&state, t(20), false).is_empty());

    s.status = SessionStatus::Idle;
    s.updated_at = t(22);
    set_session(&mut state, s.clone());
    assert!(detector.observe(&state, t(22), false).is_empty());

    s.updated_at = t(25);
    s.subagents[1].status = SubagentRunStatus::Done;
    set_session(&mut state, s);
    let notices = detector.observe(&state, t(25), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].event_kind,
        NotificationEventKind::SessionCompleted
    );
    assert!(notices[0].body.contains("Subagent tester finished"));
    assert_eq!(notices[0].sound, Sound::Done);
}

// ---------------------------------------------------------------------------
// 5. Staleness, missing metadata, archived, memory passes, child chats
// ---------------------------------------------------------------------------

#[test]
fn staleness_guards_prevent_phantom_completions_and_keep_open_asks_live() {
    let mut state = AppState::new();
    state.apply_spaces(vec![space("s1", "cypher")]);
    state.apply_chats(vec![
        session_chat("c-crash", Some("s1"), Some("Crashed")),
        session_chat("c-stale-ask", Some("s1"), Some("Offline ask")),
    ]);
    state.apply_sessions(vec![
        session_row("c-crash", SessionStatus::Working, t(0)),
        session_row("c-stale-ask", SessionStatus::Working, t(0)),
    ]);

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    // 60 seconds pass without heartbeat: `c-crash` ages out (`effective_indicator == None`)
    // while its row still says `Working` — must NOT fire a phantom completion.
    assert!(detector.observe(&state, t(60), false).is_empty());
    // Later sync brings `Idle`: baseline is already Idle -> still silent.
    set_session(
        &mut state,
        session_row("c-crash", SessionStatus::Idle, t(65)),
    );
    assert!(detector.observe(&state, t(65), false).is_empty());

    // Open `asking` still fires even when `updated_at` is older than 45s.
    let mut stale_ask = session_row("c-stale-ask", SessionStatus::Idle, t(0));
    stale_ask.asking = Some(ask("req-old", None, None));
    set_session(&mut state, stale_ask);
    let notices = detector.observe(&state, t(120), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].event_kind, NotificationEventKind::Question);
}

#[test]
fn non_user_facing_internal_chats_and_missing_metadata_stay_silent() {
    let mut state = AppState::new();
    state.apply_bots(vec![bot("b1", "Ops", "topic-1")]);

    let mut archived = session_chat("archived", None, Some("Old"));
    archived.archived = true;
    let mut memory = session_chat("mem", None, None);
    memory.memory = Some(MemoryChat {
        store_id: "st".into(),
        scope: MemoryScope::You,
        pass_id: "p1".into(),
        topic: None,
    });
    let peer = thread_chat(
        "peer",
        "b1",
        BotOrigin::Peer,
        BotThread::Peer {
            connection_id: "c1".into(),
        },
    );
    let closed_seg = thread_chat("seg", "b1", BotOrigin::Owner, BotThread::Segment);
    let unknown = thread_chat("unk", "b1", BotOrigin::Owner, BotThread::Unknown);
    let child = child_chat("child", "root", "worker");
    let root = session_chat("root", None, Some("Root"));
    let mut closed_topic_seg = open_segment("b1", "closed-topic", 2, Some("Closed"));
    closed_topic_seg.state = SegmentState::Closed;
    let closed_topic = topic_chat("closed-topic", "b1", Some("Closed"));

    state.apply_chats(vec![
        archived,
        memory,
        peer,
        closed_seg,
        unknown,
        child,
        root,
        closed_topic,
    ]);
    state.apply_bot_records(BotRecords {
        segments: vec![closed_topic_seg],
        ..Default::default()
    });
    state.apply_sessions(vec![
        session_row("archived", SessionStatus::Working, t(0)),
        session_row("mem", SessionStatus::Working, t(0)),
        session_row("peer", SessionStatus::Working, t(0)),
        session_row("seg", SessionStatus::Working, t(0)),
        session_row("unk", SessionStatus::Working, t(0)),
        session_row("child", SessionStatus::Working, t(0)),
        session_row("root", SessionStatus::Working, t(0)),
        session_row("closed-topic", SessionStatus::Working, t(0)),
        session_row("no-meta", SessionStatus::Working, t(0)),
    ]);

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    for (sec, status) in [
        (1, SessionStatus::AwaitingInput),
        (2, SessionStatus::Errored),
        (3, SessionStatus::Working),
        (4, SessionStatus::Idle),
    ] {
        for id in [
            "archived",
            "mem",
            "peer",
            "seg",
            "unk",
            "child",
            "closed-topic",
            "no-meta",
        ] {
            let mut s = session_row(id, status, t(sec));
            if status == SessionStatus::AwaitingInput {
                s.asking = Some(ask(&format!("req-{id}-{sec}"), None, None));
            }
            set_session(&mut state, s);
        }
        assert!(
            detector.observe(&state, t(sec), false).is_empty(),
            "internal chats must remain silent at status {status:?}"
        );
    }

    // Late metadata arrival for `no-meta` seeds baseline silently, never replays.
    state
        .chats
        .push(session_chat("no-meta", None, Some("Late")));
    assert!(detector.observe(&state, t(5), false).is_empty());

    // Unarchiving does not replay a suppressed completion.
    state
        .chats
        .iter_mut()
        .find(|c| c.id == "archived")
        .unwrap()
        .archived = false;
    assert!(detector.observe(&state, t(6), false).is_empty());

    // Child ask notifies only when mirrored to root.
    let mut root_ask = session_row("root", SessionStatus::AwaitingInput, t(7));
    let mut mirrored = ask("mirror-1", None, None);
    mirrored.from_chat_id = Some("child".into());
    mirrored.asked_by = Some("worker".into());
    root_ask.asking = Some(mirrored);
    set_session(&mut state, root_ask);
    let notices = detector.observe(&state, t(7), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].event_kind, NotificationEventKind::Question);
    assert_eq!(notices[0].source_kind, NotificationSourceKind::Subagent);
    assert_eq!(notices[0].title, "Question waiting");
    assert_eq!(notices[0].body, "Root — worker has a question");
}

// ---------------------------------------------------------------------------
// 6. Workspace Needs-you records & hidden work/routine/worker asks + dedupe
// ---------------------------------------------------------------------------

#[test]
fn workspace_needs_you_records_fire_once_per_new_pending_item() {
    let mut state = AppState::new();
    state.apply_bots(vec![bot("b1", "Ops", "topic-1")]);
    state.apply_chats(vec![
        topic_chat("topic-1", "b1", Some("Main")),
        thread_chat(
            "r-thread",
            "b1",
            BotOrigin::Routine,
            BotThread::Routine {
                routine_id: "r1".into(),
            },
        ),
    ]);
    state.apply_bot_records(BotRecords {
        connections: vec![connection("conn-1", "b1", "PartnerBot")],
        ..Default::default()
    });

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    // 1. Proposed plan with 2 steps + summary.
    let mut plan = fx::bot_work("w1", "b1");
    plan.title = "Migrate DB".into();
    plan.summary = Some("Adds new indexes".into());
    plan.steps.push(WorkStep {
        id: "2".into(),
        title: "Verify".into(),
        project: None,
        detail: None,
        state: StepState::Pending,
        sessions: vec![],
        note: None,
        started_at: None,
        ended_at: None,
        session_choice: Default::default(),
    });
    // 2. Topic approval + plan approval + routine approval.
    let app_topic = approval("a1", "b1", "topic-1", "Run deploy script", "Needs prod key");
    let mut app_plan = approval("a-plan", "b1", "topic-1", "Steer session", "");
    app_plan.work_id = Some("w1".into());
    let app_routine = approval("a2", "b1", "r-thread", "Open PR", "Automated fix");
    // 3. Incoming peer exchange awaiting review + outgoing (must stay silent).
    let ex_in = exchange(
        "ex1",
        "b1",
        "conn-1",
        ExchangeDirection::Incoming,
        ExchangeState::AwaitingReview,
        "Can we ship Friday?",
    );
    let ex_out = exchange(
        "ex2",
        "b1",
        "conn-1",
        ExchangeDirection::Outgoing,
        ExchangeState::AwaitingReview,
        "Outgoing ignored",
    );

    let mut records = state.bot_records.clone();
    records.work.push(plan);
    records.approvals.extend([app_topic, app_plan, app_routine]);
    records.exchanges.extend([ex_in, ex_out]);
    state.apply_bot_records(records);

    let notices = detector.observe(&state, t(5), false);
    assert_eq!(notices.len(), 5);

    assert_eq!(notices[0].event_kind, NotificationEventKind::PlanProposed);
    assert_eq!(notices[0].source_kind, NotificationSourceKind::Plan);
    assert_eq!(notices[0].title, "Ops · Plan awaiting approval");
    assert_eq!(notices[0].body, "Migrate DB — 2 steps · Adds new indexes");
    assert_eq!(notices[0].sound, Sound::Request);

    assert_eq!(notices[1].event_kind, NotificationEventKind::BotApproval);
    assert_eq!(notices[1].source_kind, NotificationSourceKind::Topic);
    assert_eq!(notices[1].title, "Ops · Workspace approval needed");
    assert_eq!(notices[1].body, "Run deploy script — Needs prod key");
    assert_eq!(notices[1].sound, Sound::Request);

    assert_eq!(notices[2].event_kind, NotificationEventKind::BotApproval);
    assert_eq!(notices[2].source_kind, NotificationSourceKind::Plan);
    assert_eq!(notices[2].body, "Steer session — Migrate DB");

    assert_eq!(notices[3].event_kind, NotificationEventKind::BotApproval);
    assert_eq!(notices[3].source_kind, NotificationSourceKind::Routine);
    assert_eq!(notices[3].title, "Ops · Workspace approval needed");
    assert_eq!(notices[3].body, "Open PR — Automated fix");

    assert_eq!(notices[4].event_kind, NotificationEventKind::PeerReview);
    assert_eq!(notices[4].source_kind, NotificationSourceKind::Topic);
    assert_eq!(notices[4].title, "Ops · Peer reply ready for review");
    assert_eq!(notices[4].body, "Reply to PartnerBot — Can we ship Friday?");
    assert_eq!(notices[4].sound, Sound::Request);

    // Subsequent ticks with same waiting records stay silent.
    assert!(detector.observe(&state, t(6), false).is_empty());

    // Deciding them stays silent.
    let mut decided = state.bot_records.clone();
    decided.work[0].decision = Some(PlanDecision {
        approve: true,
        at: t(7).timestamp_millis(),
    });
    decided.approvals[0].decision = Some(PlanDecision {
        approve: true,
        at: t(7).timestamp_millis(),
    });
    decided.exchanges[0].review = Some(ReviewDecision {
        send: true,
        text: None,
        at: t(7).timestamp_millis(),
    });
    state.apply_bot_records(decided);
    assert!(detector.observe(&state, t(7), false).is_empty());
}

#[test]
fn hidden_work_routine_and_worker_asks_notify_only_on_input_and_dedupe_mirrored_root_asks() {
    let mut state = AppState::new();
    state.apply_spaces(vec![space("s1", "cypher")]);
    state.apply_bots(vec![bot("b1", "Ops", "topic-1")]);

    let mut work = fx::bot_work("w1", "b1");
    work.title = "Upgrade deps".into();
    work.state = WorkState::Running;
    work.steps[0].sessions.push("worker-1".into());

    let mut routine = fx::bot_routine("r1", "b1");
    routine.name = "Nightly check".into();

    state.apply_chats(vec![
        topic_chat("topic-1", "b1", Some("Main")),
        thread_chat(
            "work-thread",
            "b1",
            BotOrigin::Owner,
            BotThread::Work {
                work_id: "w1".into(),
            },
        ),
        thread_chat(
            "routine-thread",
            "b1",
            BotOrigin::Routine,
            BotThread::Routine {
                routine_id: "r1".into(),
            },
        ),
        thread_chat(
            "routine-session",
            "b1",
            BotOrigin::Routine,
            BotThread::RoutineSession {
                routine_id: "r1".into(),
            },
        ),
        worker_chat("worker-1", "b1", Some("w1"), Some("s1")),
    ]);
    state.apply_bot_records(BotRecords {
        work: vec![work],
        routines: vec![routine],
        ..Default::default()
    });
    state.apply_sessions(vec![
        session_row("topic-1", SessionStatus::Idle, t(0)),
        session_row("work-thread", SessionStatus::Working, t(0)),
        session_row("routine-thread", SessionStatus::Working, t(0)),
        session_row("routine-session", SessionStatus::Working, t(0)),
        session_row("worker-1", SessionStatus::Working, t(0)),
    ]);

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    // Hidden work thread, routine thread, and project routine session ask -> each fires once.
    let mut wt = session_row("work-thread", SessionStatus::AwaitingInput, t(1));
    wt.asking = Some(ask(
        "wt-1",
        Some(PermissionPromptKind::Access),
        Some(PermissionTone::Neutral),
    ));
    let mut rt = session_row("routine-thread", SessionStatus::AwaitingInput, t(1));
    rt.asking = Some(ask("rt-1", None, None));
    let mut rs = session_row("routine-session", SessionStatus::AwaitingInput, t(1));
    rs.asking = Some(ask(
        "rs-1",
        Some(PermissionPromptKind::Network),
        Some(PermissionTone::Neutral),
    ));
    set_session(&mut state, wt.clone());
    set_session(&mut state, rt);
    set_session(&mut state, rs);

    let notices = detector.observe(&state, t(1), false);
    assert_eq!(notices.len(), 3);
    assert_eq!(
        notices[0].event_kind,
        NotificationEventKind::PermissionAccess
    );
    assert_eq!(notices[0].source_kind, NotificationSourceKind::Plan);
    assert_eq!(notices[0].title, "Ops · File access approval needed");
    assert!(notices[0].body.starts_with("Upgrade deps"));

    assert_eq!(notices[1].event_kind, NotificationEventKind::Question);
    assert_eq!(notices[1].source_kind, NotificationSourceKind::Routine);
    assert!(notices[1].body.starts_with("Nightly check"));

    assert_eq!(
        notices[2].event_kind,
        NotificationEventKind::PermissionNetwork
    );
    assert_eq!(notices[2].source_kind, NotificationSourceKind::Routine);
    assert!(notices[2].body.starts_with("Nightly check"));

    // Switching ask request_id on work-thread fires again.
    wt.updated_at = t(2);
    wt.asking = Some(ask("wt-2", None, None));
    set_session(&mut state, wt);
    let notices = detector.observe(&state, t(2), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].event_kind, NotificationEventKind::Question);

    // Completions and errors on hidden threads / plan workers stay silent.
    set_session(
        &mut state,
        session_row("work-thread", SessionStatus::Working, t(3)),
    );
    set_session(
        &mut state,
        session_row("routine-thread", SessionStatus::Working, t(3)),
    );
    set_session(
        &mut state,
        session_row("routine-session", SessionStatus::Working, t(3)),
    );
    assert!(detector.observe(&state, t(3), false).is_empty());

    set_session(
        &mut state,
        session_row("work-thread", SessionStatus::Idle, t(4)),
    );
    set_session(
        &mut state,
        session_row("routine-thread", SessionStatus::Errored, t(4)),
    );
    set_session(
        &mut state,
        session_row("routine-session", SessionStatus::Idle, t(4)),
    );
    set_session(
        &mut state,
        session_row("worker-1", SessionStatus::Idle, t(4)),
    );
    assert!(detector.observe(&state, t(4), false).is_empty());

    // Dedupe case 1 (same frame): worker asks AND root mirrors `from_chat_id = worker-1` -> pings ONCE.
    let mut w_ask = session_row("worker-1", SessionStatus::AwaitingInput, t(5));
    w_ask.asking = Some(ask(
        "w-req-1",
        Some(PermissionPromptKind::Escalate),
        Some(PermissionTone::Warning),
    ));
    let mut root_mirror = session_row("topic-1", SessionStatus::AwaitingInput, t(5));
    let mut m_ask = ask(
        "m-req-1",
        Some(PermissionPromptKind::Escalate),
        Some(PermissionTone::Warning),
    );
    m_ask.from_chat_id = Some("worker-1".into());
    root_mirror.asking = Some(m_ask);
    set_session(&mut state, w_ask);
    set_session(&mut state, root_mirror);
    let notices = detector.observe(&state, t(5), false);
    assert_eq!(notices.len(), 1, "same-frame mirrored ask must ping once");
    assert_eq!(
        notices[0].event_kind,
        NotificationEventKind::PermissionWarning
    );

    // Reset both to Working.
    set_session(
        &mut state,
        session_row("worker-1", SessionStatus::Working, t(6)),
    );
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Idle, t(6)),
    );
    assert!(detector.observe(&state, t(6), false).is_empty());

    // Dedupe case 2 (cross-frame): worker asks in frame 1, root mirrors in frame 2 -> pings ONCE total.
    let mut w_ask2 = session_row("worker-1", SessionStatus::AwaitingInput, t(7));
    w_ask2.asking = Some(ask("w-req-2", None, None));
    set_session(&mut state, w_ask2);
    let notices = detector.observe(&state, t(7), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].source_kind, NotificationSourceKind::Plan);
    assert!(notices[0].body.contains("Upgrade deps › Worker session"));

    let mut root_mirror2 = session_row("topic-1", SessionStatus::AwaitingInput, t(8));
    let mut m_ask2 = ask("m-req-2", None, None);
    m_ask2.from_chat_id = Some("worker-1".into());
    root_mirror2.asking = Some(m_ask2);
    set_session(&mut state, root_mirror2);
    assert!(
        detector.observe(&state, t(8), false).is_empty(),
        "late root mirror of already-announced worker ask must not double-ping"
    );

    // Consecutive new ask while mirrored: worker moves to w-req-3 and root to m-req-3 -> pings ONCE.
    let mut w_ask3 = session_row("worker-1", SessionStatus::AwaitingInput, t(9));
    w_ask3.asking = Some(ask("w-req-3", Some(PermissionPromptKind::Tool), None));
    let mut root_mirror3 = session_row("topic-1", SessionStatus::AwaitingInput, t(9));
    let mut m_ask3 = ask("m-req-3", Some(PermissionPromptKind::Tool), None);
    m_ask3.from_chat_id = Some("worker-1".into());
    root_mirror3.asking = Some(m_ask3);
    set_session(&mut state, w_ask3);
    set_session(&mut state, root_mirror3);
    let notices = detector.observe(&state, t(9), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].event_kind, NotificationEventKind::PermissionTool);

    // Dedupe case 3 (reverse cross-frame): root mirrors in frame 1, worker arrives in frame 2 -> pings ONCE total.
    set_session(
        &mut state,
        session_row("worker-1", SessionStatus::Working, t(10)),
    );
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Idle, t(10)),
    );
    assert!(detector.observe(&state, t(10), false).is_empty());

    let mut root_mirror4 = session_row("topic-1", SessionStatus::AwaitingInput, t(11));
    let mut m_ask4 = ask("m-req-4", Some(PermissionPromptKind::Network), None);
    m_ask4.from_chat_id = Some("worker-1".into());
    root_mirror4.asking = Some(m_ask4);
    set_session(&mut state, root_mirror4);
    let notices = detector.observe(&state, t(11), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].event_kind,
        NotificationEventKind::PermissionNetwork
    );

    let mut w_ask4 = session_row("worker-1", SessionStatus::AwaitingInput, t(12));
    w_ask4.asking = Some(ask("w-req-4", Some(PermissionPromptKind::Network), None));
    set_session(&mut state, w_ask4);
    assert!(
        detector.observe(&state, t(12), false).is_empty(),
        "worker ask already mirrored on root must stay silent"
    );
}

// ---------------------------------------------------------------------------
// 7. Plan outcomes (Done / Failed / Stopped / Cancelled)
// ---------------------------------------------------------------------------

#[test]
fn plan_terminal_outcomes_notify_with_expected_semantics_and_cancelled_stays_silent() {
    let mut state = AppState::new();
    state.apply_bots(vec![bot("b1", "Ops", "topic-1")]);

    let make_work = |id: &str, title: &str, st: WorkState| {
        let mut w = fx::bot_work(id, "b1");
        w.title = title.into();
        w.state = st;
        w
    };
    state.apply_bot_records(BotRecords {
        work: vec![
            make_work("w-done", "Ship API", WorkState::Running),
            make_work("w-fail", "Migrate DB", WorkState::Running),
            make_work("w-stop", "Load test", WorkState::Running),
            make_work("w-cancel", "Draft plan", WorkState::Proposed),
        ],
        ..Default::default()
    });

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    let mut next = state.bot_records.clone();
    next.work[0].state = WorkState::Done;
    next.work[0].result = Some("Deployed cleanly".into());
    next.work[1].state = WorkState::Failed;
    next.work[1].result = Some("Migration timeout".into());
    next.work[2].state = WorkState::Stopped;
    next.work[2].steps[0].state = StepState::Done;
    next.work[3].state = WorkState::Cancelled;
    state.apply_bot_records(next);

    let notices = detector.observe(&state, t(10), false);
    assert_eq!(notices.len(), 3, "Cancelled must stay silent");

    assert_eq!(notices[0].event_kind, NotificationEventKind::PlanCompleted);
    assert_eq!(notices[0].legacy_kind, NotificationKind::Completed);
    assert_eq!(notices[0].title, "Ops · Plan completed");
    assert_eq!(notices[0].body, "Ship API — Deployed cleanly");
    assert_eq!(notices[0].sound, Sound::Done);

    assert_eq!(notices[1].event_kind, NotificationEventKind::PlanFailed);
    assert_eq!(notices[1].legacy_kind, NotificationKind::Failed);
    assert_eq!(notices[1].title, "Ops · Plan failed");
    assert_eq!(notices[1].body, "Migrate DB — Migration timeout");
    assert_eq!(notices[1].sound, Sound::Request);

    // Contract: `plan_stopped` has `legacyKind: "completed"` and Sound::Done.
    assert_eq!(notices[2].event_kind, NotificationEventKind::PlanStopped);
    assert_eq!(notices[2].legacy_kind, NotificationKind::Completed);
    assert_eq!(notices[2].title, "Ops · Plan stopped");
    assert_eq!(notices[2].body, "Load test — 1/1 steps done");
    assert_eq!(notices[2].sound, Sound::Done);

    // Replay stays silent.
    assert!(detector.observe(&state, t(11), false).is_empty());
}

// ---------------------------------------------------------------------------
// 8. Once reminders vs topic routines vs standing routines
// ---------------------------------------------------------------------------

#[test]
fn once_reminders_topic_routines_failures_and_standing_routine_gating() {
    let mut state = AppState::new();
    state.apply_bots(vec![bot("b1", "Ops", "topic-1")]);

    let mut once_rem = fx::bot_routine("r-once", "b1");
    once_rem.name = "Standup".into();
    once_rem.prompt = "Join daily standup".into();
    once_rem.schedule = Schedule::Once {
        at: "2026-12-26T10:00".into(),
    };
    once_rem.topic_chat_id = None;

    let mut topic_routine = fx::bot_routine("r-topic", "b1");
    topic_routine.name = "PR monitor".into();
    topic_routine.schedule = Schedule::Interval { minutes: 30 };
    topic_routine.topic_chat_id = Some("topic-1".into());

    let mut standing_ok = fx::bot_routine("r-standing-ok", "b1");
    standing_ok.name = "Digest".into();
    standing_ok.schedule = Schedule::Daily {
        time: "09:00".into(),
        days: vec![],
    };
    standing_ok.topic_chat_id = None;

    let mut standing_fail = fx::bot_routine("r-standing-fail", "b1");
    standing_fail.name = "Backup check".into();
    standing_fail.schedule = Schedule::Daily {
        time: "03:00".into(),
        days: vec![],
    };
    standing_fail.topic_chat_id = None;

    state.apply_bot_records(BotRecords {
        routines: vec![once_rem, topic_routine, standing_ok, standing_fail],
        ..Default::default()
    });

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    let run = |at_s: i64, end_s: i64, outcome: RunOutcome, summary: Option<&str>| RunRecord {
        at: t(at_s).timestamp_millis(),
        ended_at: Some(t(end_s).timestamp_millis()),
        outcome,
        summary: summary.map(str::to_string),
        chat_id: None,
        manual: false,
    };

    // All four finish with `standing_routines = false` (default).
    let mut next = state.bot_records.clone();
    next.routines[0].last_run = Some(run(1, 5, RunOutcome::Done, None));
    next.routines[1].last_run = Some(run(1, 5, RunOutcome::Done, Some("2 PRs ready")));
    next.routines[2].last_run = Some(run(1, 5, RunOutcome::Done, Some("All green")));
    next.routines[3].last_run = Some(run(1, 5, RunOutcome::Failed, Some("Disk full")));
    state.apply_bot_records(next);

    let notices = detector.observe(&state, t(5), false);
    assert_eq!(
        notices.len(),
        3,
        "standing routine completion stays silent by default"
    );

    assert_eq!(notices[0].event_kind, NotificationEventKind::Reminder);
    assert_eq!(notices[0].title, "Ops · Reminder");
    assert_eq!(notices[0].body, "Standup — Join daily standup");
    assert_eq!(notices[0].sound, Sound::Done);

    assert_eq!(
        notices[1].event_kind,
        NotificationEventKind::RoutineCompleted
    );
    assert_eq!(notices[1].title, "Ops · Routine finished");
    assert_eq!(notices[1].body, "PR monitor — 2 PRs ready");
    assert_eq!(notices[1].sound, Sound::Done);

    assert_eq!(notices[2].event_kind, NotificationEventKind::RoutineFailed);
    assert_eq!(notices[2].title, "Ops · Routine failed");
    assert_eq!(notices[2].body, "Backup check — Disk full");
    assert_eq!(notices[2].sound, Sound::Request);

    // Same run replayed never re-fires even if `standing_routines` flips on later.
    assert!(detector.observe(&state, t(6), true).is_empty());

    // Skipped / Running outcomes stay silent.
    let mut skipped = state.bot_records.clone();
    skipped.routines[2].last_run = Some(run(10, 11, RunOutcome::Skipped, None));
    state.apply_bot_records(skipped);
    assert!(detector.observe(&state, t(11), true).is_empty());

    // A NEW standing routine completion DOES notify when `standing_routines == true`.
    let mut enabled = state.bot_records.clone();
    enabled.routines[2].last_run = Some(run(20, 25, RunOutcome::Done, Some("Morning digest")));
    state.apply_bot_records(enabled);
    let notices = detector.observe(&state, t(25), true);
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].event_kind,
        NotificationEventKind::RoutineCompleted
    );
    assert_eq!(notices[0].title, "Ops · Routine finished");
    assert_eq!(notices[0].body, "Digest — Morning digest");
    assert_eq!(notices[0].sound, Sound::Done);
}

// ---------------------------------------------------------------------------
// 9. 60-second follow-up topic_replied deduplication
// ---------------------------------------------------------------------------

#[test]
fn topic_replied_suppressed_for_60s_after_plan_or_routine_outcome_on_same_topic_only() {
    let mut state = AppState::new();
    state.apply_bots(vec![bot("b1", "Ops", "topic-1")]);
    state.apply_chats(vec![
        topic_chat("topic-1", "b1", Some("Release")),
        topic_chat("topic-2", "b1", Some("Infra")),
    ]);
    let mut work = fx::bot_work("w1", "b1");
    work.chat_id = "topic-1".into();
    work.state = WorkState::Running;
    state.apply_bot_records(BotRecords {
        segments: vec![
            open_segment("b1", "topic-1", 1, Some("Release")),
            open_segment("b1", "topic-2", 2, Some("Infra")),
        ],
        work: vec![work],
        ..Default::default()
    });
    state.apply_sessions(vec![
        session_row("topic-1", SessionStatus::Working, t(0)),
        session_row("topic-2", SessionStatus::Working, t(0)),
    ]);

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    // Plan finishes on topic-1 AND topic-1's follow-up summary finishes in the SAME tick.
    // topic-2 also finishes an unrelated reply in the same tick.
    let mut next = state.bot_records.clone();
    next.work[0].state = WorkState::Done;
    state.apply_bot_records(next);
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Idle, t(10)),
    );
    set_session(
        &mut state,
        session_row("topic-2", SessionStatus::Idle, t(10)),
    );

    let notices = detector.observe(&state, t(10), false);
    assert_eq!(notices.len(), 2);
    assert_eq!(notices[0].event_kind, NotificationEventKind::PlanCompleted);
    assert_eq!(notices[1].event_kind, NotificationEventKind::TopicReplied);
    assert_eq!(notices[1].chat_id.as_deref(), Some("topic-2"));

    // Another follow-up reply on topic-1 at +30s (still within 60s) stays suppressed.
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Working, t(35)),
    );
    assert!(detector.observe(&state, t(35), false).is_empty());
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Idle, t(40)),
    );
    assert!(detector.observe(&state, t(40), false).is_empty());

    // Failure or ask on topic-1 within 60s is NOT suppressed.
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Errored, t(50)),
    );
    let notices = detector.observe(&state, t(50), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].event_kind, NotificationEventKind::TopicFailed);

    // After 60s (+61s from t(10) = t(71)), topic-1 replies notify again.
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Working, t(68)),
    );
    assert!(detector.observe(&state, t(68), false).is_empty());
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Idle, t(71)),
    );
    let notices = detector.observe(&state, t(71), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].event_kind, NotificationEventKind::TopicReplied);

    // Silent standing routine completion does NOT suppress topic_replied,
    // whereas an emitted reminder DOES suppress immediate topic_replied on its topic.
    let mut standing = fx::bot_routine("r-stand", "b1");
    standing.topic_chat_id = None;
    let mut reminder = fx::bot_routine("r-rem", "b1");
    reminder.schedule = Schedule::Once {
        at: "2026-12-26T12:00".into(),
    };
    reminder.topic_chat_id = Some("topic-1".into());
    let mut with_routines = state.bot_records.clone();
    with_routines.routines = vec![standing, reminder];
    state.apply_bot_records(with_routines);
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Working, t(80)),
    );
    assert!(detector.observe(&state, t(80), false).is_empty());

    let mut stand_done = state.bot_records.clone();
    stand_done.routines[0].last_run = Some(RunRecord {
        at: t(81).timestamp_millis(),
        ended_at: Some(t(82).timestamp_millis()),
        outcome: RunOutcome::Done,
        summary: None,
        chat_id: None,
        manual: false,
    });
    state.apply_bot_records(stand_done);
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Idle, t(82)),
    );
    let notices = detector.observe(&state, t(82), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].event_kind, NotificationEventKind::TopicReplied);

    // Now reminder fires on topic-1 while topic-1 also goes Working -> Idle.
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Working, t(90)),
    );
    assert!(detector.observe(&state, t(90), false).is_empty());
    let mut rem_done = state.bot_records.clone();
    rem_done.routines[1].last_run = Some(RunRecord {
        at: t(91).timestamp_millis(),
        ended_at: Some(t(92).timestamp_millis()),
        outcome: RunOutcome::Done,
        summary: Some("Ping".into()),
        chat_id: None,
        manual: false,
    });
    state.apply_bot_records(rem_done);
    set_session(
        &mut state,
        session_row("topic-1", SessionStatus::Idle, t(92)),
    );
    let notices = detector.observe(&state, t(92), false);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].event_kind, NotificationEventKind::Reminder);
}

// ---------------------------------------------------------------------------
// 10. Window scoping & send_pending gating
// ---------------------------------------------------------------------------

#[test]
fn window_scoping_keeps_project_and_workspace_notifications_once_only() {
    let mut main_state = AppState::new();
    main_state.apply_spaces(vec![space("s1", "cypher"), space("s2", "other")]);
    main_state.apply_bots(vec![bot("b1", "Ops", "topic-1")]);
    main_state.apply_chats(vec![
        session_chat("c1", Some("s1"), Some("In project window")),
        session_chat("c2", Some("s2"), Some("In main window")),
        topic_chat("topic-1", "b1", Some("Workspace topic")),
        worker_chat("worker-s1", "b1", Some("w-new"), Some("s1")),
    ]);
    main_state.apply_bot_records(BotRecords::default());
    main_state.apply_sessions(vec![
        session_row("c1", SessionStatus::Working, t(0)),
        session_row("c2", SessionStatus::Working, t(0)),
        session_row("topic-1", SessionStatus::Working, t(0)),
        session_row("worker-s1", SessionStatus::Working, t(0)),
    ]);
    main_state.set_project_scope_for_test(ProjectScope {
        only: None,
        hidden: HashSet::from(["s1".to_string()]),
    });

    let mut proj_state = AppState::new();
    proj_state.apply_spaces(main_state.spaces.clone());
    proj_state.apply_bots(main_state.bots.clone());
    proj_state.apply_chats(main_state.chats.clone());
    proj_state.apply_bot_records(main_state.bot_records.clone());
    proj_state.apply_sessions(main_state.sessions.clone());
    proj_state.set_project_scope_for_test(ProjectScope {
        only: Some("s1".into()),
        hidden: HashSet::new(),
    });

    let mut main_det = DesktopNotifications::default();
    let mut proj_det = DesktopNotifications::default();
    main_det.seed(&main_state, t(0));
    proj_det.seed(&proj_state, t(0));

    // All three sessions finish, plan worker in s1 asks, AND a new plan is proposed in workspace b1.
    let mut worker_ask = session_row("worker-s1", SessionStatus::AwaitingInput, t(5));
    worker_ask.asking = Some(ask("w-ask-1", None, None));
    for st in [&mut main_state, &mut proj_state] {
        set_session(st, session_row("c1", SessionStatus::Idle, t(5)));
        set_session(st, session_row("c2", SessionStatus::Idle, t(5)));
        set_session(st, session_row("topic-1", SessionStatus::Idle, t(5)));
        set_session(st, worker_ask.clone());
        st.apply_bot_records(BotRecords {
            work: vec![fx::bot_work("w-new", "b1")],
            ..Default::default()
        });
    }

    let main_notices = main_det.observe(&main_state, t(5), false);
    let proj_notices = proj_det.observe(&proj_state, t(5), false);

    // Main receives: w-new (PlanProposed), c2 (SessionCompleted), topic-1 (TopicReplied), worker-s1 (Question). NOT c1.
    assert_eq!(main_notices.len(), 4);
    assert!(
        main_notices
            .iter()
            .all(|n| n.chat_id.as_deref() != Some("c1"))
    );
    assert!(
        main_notices
            .iter()
            .any(|n| n.chat_id.as_deref() == Some("worker-s1"))
    );

    // Project window receives ONLY c1 (SessionCompleted). NOT c2, topic-1, worker-s1, or w-new.
    assert_eq!(proj_notices.len(), 1);
    assert_eq!(proj_notices[0].chat_id.as_deref(), Some("c1"));

    // When s1 returns to main window, c1's already-observed completion never replays.
    main_state.set_project_scope_for_test(ProjectScope::default());
    assert!(main_det.observe(&main_state, t(6), false).is_empty());
}

#[test]
fn send_pending_gates_completions_only_not_asks_or_failures() {
    let mut state = AppState::new();
    state.apply_spaces(vec![space("s1", "cypher")]);
    state.apply_chats(vec![
        session_chat("c-done", Some("s1"), Some("Done chat")),
        session_chat("c-ask", Some("s1"), Some("Ask chat")),
        session_chat("c-err", Some("s1"), Some("Err chat")),
    ]);
    state.apply_sessions(vec![
        session_row("c-done", SessionStatus::Working, t(0)),
        session_row("c-ask", SessionStatus::Working, t(0)),
        session_row("c-err", SessionStatus::Working, t(0)),
    ]);

    let mut detector = DesktopNotifications::default();
    assert!(detector.observe(&state, t(0), false).is_empty());

    // Queue pending sends on all three chats.
    state.begin_pending_send("c-done", "m1", t(1));
    state.begin_pending_send("c-ask", "m2", t(1));
    state.begin_pending_send("c-err", "m3", t(1));

    set_session(&mut state, session_row("c-done", SessionStatus::Idle, t(2)));
    let mut ask_s = session_row("c-ask", SessionStatus::AwaitingInput, t(2));
    ask_s.asking = Some(ask("req-1", None, None));
    set_session(&mut state, ask_s);
    set_session(
        &mut state,
        session_row("c-err", SessionStatus::Errored, t(2)),
    );

    let notices = detector.observe(&state, t(2), false);
    assert_eq!(notices.len(), 2, "c-done gated, c-ask and c-err still fire");
    assert_eq!(notices[0].chat_id.as_deref(), Some("c-ask"));
    assert_eq!(notices[1].chat_id.as_deref(), Some("c-err"));

    // After send_pending TTL expires, the suppressed c-done baseline does NOT replay.
    let after_ttl = t(2) + Duration::minutes(10);
    assert!(detector.observe(&state, after_ttl, false).is_empty());
}

// ---------------------------------------------------------------------------
// 11. Formatting & delivery settings gating
// ---------------------------------------------------------------------------

#[test]
fn title_fallback_and_single_line_body_clipping() {
    assert_eq!(
        format_title(
            Some("  cypher\n\tdev  "),
            NotificationEventKind::GoalBlocked
        ),
        "cypher dev · Goal blocked"
    );
    assert_eq!(
        format_title(None, NotificationEventKind::SessionCompleted),
        "Session finished"
    );
    assert_eq!(
        format_title(Some("   \x00\x07  "), NotificationEventKind::Reminder),
        "Reminder"
    );

    let long_detail = format!("line 1\nline 2\t{}", "x".repeat(300));
    let body = join_body("Session\nTitle", Some(&long_detail));
    assert!(!body.contains('\n') && !body.contains('\t'));
    assert!(body.starts_with("Session Title — line 1 line 2 "));
    assert!(body.ends_with('…'));
    assert!(body.chars().count() <= DESKTOP_BODY_MAX_CHARS);
}

#[test]
fn delivery_respects_sound_banner_background_only_and_focus() {
    let notice = DesktopNotification {
        event_kind: NotificationEventKind::SessionFailed,
        source_kind: NotificationSourceKind::Session,
        legacy_kind: NotificationKind::Failed,
        sound: Sound::Request,
        title: "cypher · Session failed".into(),
        body: "Fix tests — exited with status 1".into(),
        chat_id: Some("c1".into()),
    };

    // Focused + background_only=true: chime plays, banner skipped.
    let d = delivery_for(
        &notice,
        DesktopNotificationSettings {
            sound_enabled: true,
            notifications_enabled: true,
            background_only: true,
            standing_routines: false,
        },
        true,
    );
    assert_eq!(d.sound, Some(Sound::Request));
    assert_eq!(d.banner, None);

    // Unfocused + background_only=true: both chime and banner fire.
    let d = delivery_for(
        &notice,
        DesktopNotificationSettings {
            sound_enabled: true,
            notifications_enabled: true,
            background_only: true,
            standing_routines: false,
        },
        false,
    );
    assert_eq!(d.sound, Some(Sound::Request));
    assert_eq!(
        d.banner,
        Some((
            "cypher · Session failed".into(),
            "Fix tests — exited with status 1".into()
        ))
    );

    // Focused + background_only=false: banner fires even while focused.
    let d = delivery_for(
        &notice,
        DesktopNotificationSettings {
            sound_enabled: false,
            notifications_enabled: true,
            background_only: false,
            standing_routines: false,
        },
        true,
    );
    assert_eq!(d.sound, None);
    assert!(d.banner.is_some());

    // Notifications disabled: banner never fires even when unfocused.
    let d = delivery_for(
        &notice,
        DesktopNotificationSettings {
            sound_enabled: false,
            notifications_enabled: false,
            background_only: false,
            standing_routines: false,
        },
        false,
    );
    assert_eq!(d.sound, None);
    assert_eq!(d.banner, None);
}
