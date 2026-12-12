//! A run refused before it starts never re-dispatches the steers it took in
//! (docs/development/antigravity-report.md N3). A configuration or
//! precondition refusal — an Antigravity chat while Cypher's permission
//! control is off, a signed-out runtime, a missing plugin — ends the run
//! with an error before any session or turn began. Steers sent while it was
//! starting were never delivered; re-dispatching each as a fresh turn only
//! reproduced the refusal (each re-dispatch took the remaining steers in and
//! was refused again: ten re-dispatches and eight identical error cards in
//! four seconds, live). The chat shows the refusal once, after the messages.
//!
//! A run that really died mid-turn (it had started) still re-dispatches the
//! steers it never confirmed, as before.

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cypher_doc::{MessagePart, MessageRole};
use cypher_engine::{EngineCore, SteerOutcome};
use cypher_proto::{AgentEvent, DoneStatus, HarnessId, SessionStatus};

use support::{EventStream, channel_stream, entries, run_request, script, status, wait_for};

const REFUSAL: &str = "Antigravity chats need Cypher's permission control, which is off or cannot \
     sandbox on this device: Cypher decides every Antigravity tool call. Turn it on in Settings → \
     Permissions.";

/// The refusal as a driver sends it: an error, then an errored Done — no
/// SessionStarted, nothing streamed.
fn refusal() -> Vec<AgentEvent> {
    vec![
        AgentEvent::Error {
            message: REFUSAL.into(),
        },
        AgentEvent::Done {
            status: DoneStatus::Errored,
            result: None,
            error: Some(REFUSAL.into()),
            session_id: None,
        },
    ]
}

fn titler(prompt: &str) -> bool {
    prompt.contains("concise 3-5 word title")
}

/// Assistant entries carrying an error part: the error cards a reader sees.
fn error_cards(core: &EngineCore, chat: &str) -> usize {
    entries(core, chat)
        .iter()
        .filter(|e| e.role == MessageRole::Assistant)
        .filter(|e| {
            e.parts
                .iter()
                .any(|p| matches!(p, MessagePart::Error { .. }))
        })
        .count()
}

fn user_texts(core: &EngineCore, chat: &str) -> Vec<String> {
    entries(core, chat)
        .iter()
        .filter(|e| e.role == MessageRole::User)
        .flat_map(|e| e.parts.iter())
        .filter_map(|p| match p {
            MessagePart::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The main run plays `start`, waits until it has taken `steers` steers in
/// (never confirming them), then plays `end`; every later run (a
/// re-dispatch) is counted and answered by `later`.
fn rig(
    main: &'static str,
    start: Vec<AgentEvent>,
    steers: usize,
    end: Vec<AgentEvent>,
    later: impl Fn(&cypher_proto::RunRequest) -> Vec<AgentEvent> + Send + Sync + 'static,
) -> (support::Rig, Arc<AtomicUsize>) {
    let redispatches = Arc::new(AtomicUsize::new(0));
    let count = redispatches.clone();
    let harness =
        support::TestHarness::new(HarnessId::Mock, "RefusedStart", move |request, controls| {
            if titler(&request.prompt) {
                return script(vec![support::done_with(DoneStatus::Completed, None)]);
            }
            if request.prompt != main {
                count.fetch_add(1, Ordering::SeqCst);
                return script(later(&request));
            }
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let mut steering = controls.steering;
            let (start, end) = (start.clone(), end.clone());
            tokio::spawn(async move {
                for event in start {
                    if tx.send(event).is_err() {
                        return;
                    }
                }
                let mut taken = 0;
                while taken < steers {
                    if steering.recv().await.is_none() {
                        break;
                    }
                    taken += 1;
                }
                for event in end {
                    if tx.send(event).is_err() {
                        return;
                    }
                }
                // The stream stays open (a driver that refused keeps running):
                // the run ends on its errored Done, not on the stream's end.
                let _keep = steering;
                futures::future::pending::<()>().await;
            });
            Ok::<EventStream, _>(channel_stream(rx))
        })
        .steering();
    (support::rig(harness), redispatches)
}

/// N3: steers sent to a run that is then refused at start are not
/// re-dispatched; the chat holds the messages and one refusal card.
#[tokio::test]
async fn a_run_refused_at_start_never_re_dispatches_its_steers() {
    const CHAT: &str = "chat-refused-start";
    let (rig, redispatches) = rig("first", Vec::new(), 2, refusal(), |_| refusal());
    rig.core
        .sessions
        .dispatch(CHAT, HarnessId::Mock, run_request("first"), None)
        .await
        .expect("dispatch");
    for (prompt, id) in [("second", "msg-2"), ("third", "msg-3")] {
        let outcome = rig
            .core
            .sessions
            .steer(CHAT, prompt, Some(id.to_string()))
            .await
            .expect("steer");
        assert_eq!(outcome, SteerOutcome::Accepted, "{prompt}");
    }
    wait_for(
        || status(&rig.core, CHAT) == Some(SessionStatus::Errored),
        "the refusal settles the chat Errored",
    )
    .await;
    // Give any (wrong) re-dispatch a beat to surface: each would be a run.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        redispatches.load(Ordering::SeqCst),
        0,
        "a run refused at start must not re-dispatch the steers it took in"
    );
    assert_eq!(error_cards(&rig.core, CHAT), 1, "the refusal shows once");
    assert_eq!(status(&rig.core, CHAT), Some(SessionStatus::Errored));
    // The messages stay where they were sent, above the refusal.
    let users = user_texts(&rig.core, CHAT);
    for prompt in ["first", "second", "third"] {
        assert!(users.iter().any(|t| t == prompt), "{prompt} in {users:?}");
    }
    // Round 5 (owner, 2026-12-12): the steers are not lost either: their
    // text goes back to the owner's composer, by the chat's session notice
    // (every client puts its draft into the composer once).
    let notice = |core: &EngineCore| {
        core.sessions
            .session_status(CHAT)
            .and_then(|session| session.notice)
    };
    wait_for(
        || notice(&rig.core).is_some_and(|n| n.draft.is_some()),
        "the returned steers' notice",
    )
    .await;
    let notice = notice(&rig.core).unwrap();
    assert_eq!(notice.draft.as_deref(), Some("second\n\nthird"));
    assert_eq!(
        notice.text,
        "Not sent: your 2 messages are back in the composer."
    );
    rig.core.sessions.shutdown().await;
}

/// The other side: a run that started and then died mid-turn still
/// re-dispatches the steer it never confirmed, once, and that turn runs.
#[tokio::test]
async fn a_run_dying_mid_turn_still_re_dispatches_its_unconfirmed_steer() {
    const CHAT: &str = "chat-died-mid-turn";
    let started = vec![
        support::session_started(HarnessId::Mock, "mock-1", "/tmp", "hs-died", "a-died"),
        support::text("Working on it"),
    ];
    let end = vec![
        AgentEvent::Error {
            message: "Mock runtime driver exited (signal 9)".into(),
        },
        AgentEvent::Done {
            status: DoneStatus::Errored,
            result: None,
            error: Some("Mock runtime driver exited (signal 9)".into()),
            session_id: Some("hs-died".into()),
        },
    ];
    let (rig, redispatches) = rig("first", started, 1, end, |request| {
        vec![
            support::session_started(HarnessId::Mock, "mock-1", &request.cwd, "hs-2", "a-2"),
            support::text(&format!("answered {}", request.prompt)),
            support::done("hs-2"),
        ]
    });
    rig.core
        .sessions
        .dispatch(CHAT, HarnessId::Mock, run_request("first"), None)
        .await
        .expect("dispatch");
    let outcome = rig
        .core
        .sessions
        .steer(CHAT, "second", Some("msg-2".to_string()))
        .await
        .expect("steer");
    assert_eq!(outcome, SteerOutcome::Accepted);
    wait_for(
        || {
            entries(&rig.core, CHAT).iter().any(|e| {
                e.parts.iter().any(
                    |p| matches!(p, MessagePart::Text { text, .. } if text == "answered second"),
                )
            })
        },
        "the orphaned steer runs as its own turn",
    )
    .await;
    assert_eq!(redispatches.load(Ordering::SeqCst), 1);
    // Re-dispatched, so nothing goes back to the composer.
    assert!(
        rig.core
            .sessions
            .session_status(CHAT)
            .and_then(|session| session.notice)
            .is_none_or(|notice| notice.draft.is_none())
    );
    rig.core.sessions.shutdown().await;
}
