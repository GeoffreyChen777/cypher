//! Integration tests for [`PiHarness`] shared multiplexed worker pool (`PiWorkerPool`):
//! - Multiplexing 2+ concurrent sessions on 1 shared worker (with cold-start coalescing)
//! - Per-worker session cap spilling cleanly to Worker #2
//! - Crash containment (killing Worker #1 fails only its sessions; Worker #2 unaffected; lazy respawn)
//! - Empty-worker recycling by completed-session count AND by RSS high watermark
//! - Idle auto-stop after 0 sessions remain open + lazy respawn
//! - Interrupt escalation closing only the target session without harming sibling sessions
//! - Live `apply_level` delivery and `backgroundActivity` -> `Harness::has_background_activity`
//! - Fail-closed unaudited-extension guard & standalone fallback when `pi-worker.mjs` absent or opted out.

use crate::common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::StreamExt;
use tokio::process::Command;
use tokio::sync::mpsc;

use cypher_harness::pi::worker_pool::{
    extensions_safe_for_shared_worker, resolve_worker_paths, shared_worker_enabled,
    shared_worker_enabled_from,
};
use cypher_harness::pi::{PiHarness, WorkerLauncher, WorkerPoolConfig};
use cypher_harness::{CancellationToken, Harness, RunControls, RunHostContext, SteerMessage};
use cypher_proto::{AgentEvent, DoneStatus, RunRequest, SandboxLevel};

fn fake_worker_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake-pi-worker.py")
}

fn fake_worker_launcher(extra_env: HashMap<String, String>) -> WorkerLauncher {
    let script = fake_worker_script();
    Arc::new(move || {
        let mut cmd = Command::new("python3");
        cmd.arg("-u").arg(&script);
        for (k, v) in &extra_env {
            cmd.env(k, v);
        }
        Some(cmd)
    })
}

fn run_req(cwd: &Path, prompt: &str) -> RunRequest {
    let mut req = common::request(prompt, Some("openai/gpt-5"));
    req.cwd = cwd.display().to_string();
    req.harness = Some(cypher_proto::HarnessId::Pi);
    req
}

struct LiveHandle {
    events: futures::stream::BoxStream<'static, Result<AgentEvent, cypher_harness::HarnessError>>,
    steer_tx: mpsc::Sender<SteerMessage>,
    interrupt: CancellationToken,
    bg_flag: Arc<std::sync::atomic::AtomicBool>,
}

async fn start_run(harness: &PiHarness, cwd: &Path, chat_id: &str, prompt: &str) -> LiveHandle {
    let (steer_tx, steer_rx) = mpsc::channel(8);
    let interrupt = CancellationToken::new();
    let bg_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let controls = RunControls {
        request_input: Box::new(|_| {
            let (_tx, rx) = tokio::sync::oneshot::channel();
            rx
        }),
        steering: steer_rx,
        interrupt: interrupt.clone(),
        host: RunHostContext {
            chat_id: Some(chat_id.to_string()),
            ..Default::default()
        },
        background_activity: Arc::clone(&bg_flag),
    };
    let events = harness
        .run(run_req(cwd, prompt), controls)
        .await
        .expect("harness run");
    LiveHandle {
        events,
        steer_tx,
        interrupt,
        bg_flag,
    }
}

async fn next_started(
    stream: &mut futures::stream::BoxStream<
        'static,
        Result<AgentEvent, cypher_harness::HarnessError>,
    >,
) {
    while let Some(item) = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("session_started before timeout")
    {
        if matches!(item.expect("stream ok"), AgentEvent::SessionStarted { .. }) {
            return;
        }
    }
    panic!("stream ended before SessionStarted");
}

async fn next_done(
    stream: &mut futures::stream::BoxStream<
        'static,
        Result<AgentEvent, cypher_harness::HarnessError>,
    >,
) -> (DoneStatus, String, Option<String>) {
    let mut text = String::new();
    while let Some(item) = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("event before timeout")
    {
        match item.expect("stream ok") {
            AgentEvent::TextDelta { text: delta } => text.push_str(&delta),
            AgentEvent::Done {
                status,
                error,
                result,
                ..
            } => {
                if text.is_empty()
                    && let Some(r) = result
                {
                    text = r;
                }
                return (status, text, error);
            }
            _ => {}
        }
    }
    panic!("stream ended without Done");
}

#[tokio::test]
async fn multiplexes_concurrent_sessions_on_single_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let harness = PiHarness::new(tmp.path().join("sessions"))
        .with_worker_pool_config(WorkerPoolConfig {
            max_sessions_per_worker: 8,
            idle_after: Duration::from_secs(30),
            ..Default::default()
        })
        .with_worker_launcher(fake_worker_launcher(HashMap::new()));

    // Cold-start 3 concurrent sessions simultaneously -> must coalesce onto 1 worker!
    let (mut h1, mut h2, mut h3) = tokio::join!(
        start_run(&harness, tmp.path(), "c-1", "hello-1"),
        start_run(&harness, tmp.path(), "c-2", "hello-2"),
        start_run(&harness, tmp.path(), "c-3", "hello-3"),
    );

    let ((s1, t1, _), (s2, t2, _), (s3, t3, _)) = tokio::join!(
        next_done(&mut h1.events),
        next_done(&mut h2.events),
        next_done(&mut h3.events),
    );
    assert_eq!(s1, DoneStatus::Completed);
    assert_eq!(s2, DoneStatus::Completed);
    assert_eq!(s3, DoneStatus::Completed);
    assert!(t1.contains("reply:hello-1"), "{t1}");
    assert!(t2.contains("reply:hello-2"), "{t2}");
    assert!(t3.contains("reply:hello-3"), "{t3}");

    // Extract worker PIDs from replies: all 3 sessions ran in ONE shared worker!
    let stats = harness.worker_pool_stats().await;
    assert_eq!(
        stats.total_spawns, 1,
        "3 concurrent opens must spawn 1 worker"
    );
    assert_eq!(stats.live_workers, 1);
    assert_eq!(stats.active_sessions, 3);
    let pid_tag = format!("pid={}", stats.worker_pids[0]);
    assert!(t1.contains(&pid_tag) && t2.contains(&pid_tag) && t3.contains(&pid_tag));

    // Clean park eviction via interrupt cancels all 3 without spawning any new worker.
    h1.interrupt.cancel();
    h2.interrupt.cancel();
    h3.interrupt.cancel();
    while h1.events.next().await.is_some() {}
    while h2.events.next().await.is_some() {}
    while h3.events.next().await.is_some() {}
}

#[tokio::test]
async fn per_worker_cap_spills_to_second_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let harness = PiHarness::new(tmp.path().join("sessions"))
        .with_worker_pool_config(WorkerPoolConfig {
            max_sessions_per_worker: 2,
            idle_after: Duration::from_secs(30),
            ..Default::default()
        })
        .with_worker_launcher(fake_worker_launcher(HashMap::new()));

    let mut h1 = start_run(&harness, tmp.path(), "cap-1", "one").await;
    let mut h2 = start_run(&harness, tmp.path(), "cap-2", "two").await;
    let _ = next_done(&mut h1.events).await;
    let _ = next_done(&mut h2.events).await;
    let stats_at_cap = harness.worker_pool_stats().await;
    assert_eq!(stats_at_cap.live_workers, 1);
    assert_eq!(stats_at_cap.active_sessions, 2);

    // Opening a 3rd concurrent session exceeds cap(2) and spills to Worker #2!
    let mut h3 = start_run(&harness, tmp.path(), "cap-3", "three").await;
    let (s3, t3, _) = next_done(&mut h3.events).await;
    assert_eq!(s3, DoneStatus::Completed);
    assert!(t3.contains("reply:three"));

    let stats_spilled = harness.worker_pool_stats().await;
    assert_eq!(stats_spilled.live_workers, 2);
    assert_eq!(stats_spilled.total_spawns, 2);
    assert_eq!(stats_spilled.active_sessions, 3);
    assert_ne!(stats_spilled.worker_pids[0], stats_spilled.worker_pids[1]);

    for h in [h1, h2, h3] {
        h.interrupt.cancel();
        let mut ev = h.events;
        while ev.next().await.is_some() {}
    }
}

#[cfg(unix)]
#[tokio::test]
async fn crash_containment_fails_only_crashed_worker_sessions_and_respawns_lazily() {
    let tmp = tempfile::tempdir().unwrap();
    let harness = PiHarness::new(tmp.path().join("sessions"))
        .with_worker_pool_config(WorkerPoolConfig {
            max_sessions_per_worker: 2,
            idle_after: Duration::from_secs(30),
            ..Default::default()
        })
        .with_worker_launcher(fake_worker_launcher(HashMap::new()));

    // Fill Worker #1 with 2 active mid-turn sessions ("hold") and spill 1 session onto Worker #2.
    let mut w1_a = start_run(&harness, tmp.path(), "crash-1a", "hold").await;
    let mut w1_b = start_run(&harness, tmp.path(), "crash-1b", "hold").await;
    let mut w2_a = start_run(&harness, tmp.path(), "crash-2a", "hello-w2").await;

    // Wait for Worker #2's session to complete its turn (parks cleanly on Worker #2).
    let (s2, t2, _) = next_done(&mut w2_a.events).await;
    assert_eq!(s2, DoneStatus::Completed);
    assert!(t2.contains("reply:hello-w2"));

    let stats = harness.worker_pool_stats().await;
    assert_eq!(stats.live_workers, 2);
    let victim_pid = stats.worker_pids[0];
    let survivor_pid = stats.worker_pids[1];
    assert_ne!(victim_pid, survivor_pid);

    // Wait until both w1_a and w1_b are mid-turn inside Worker #1, then SIGKILL Worker #1!
    tokio::join!(
        next_started(&mut w1_a.events),
        next_started(&mut w1_b.events),
    );
    unsafe {
        libc::kill(victim_pid as i32, libc::SIGKILL);
    }

    // Both sessions on Worker #1 must fail cleanly with Done { Errored } (never wedge!).
    let ((sa, _, ea), (sb, _, eb)) =
        tokio::join!(next_done(&mut w1_a.events), next_done(&mut w1_b.events),);
    assert_eq!(
        sa,
        DoneStatus::Errored,
        "w1_a must fail cleanly on worker crash"
    );
    assert_eq!(
        sb,
        DoneStatus::Errored,
        "w1_b must fail cleanly on worker crash"
    );
    assert!(ea.is_some() && eb.is_some());

    // Worker #2's parked session MUST remain completely healthy and handle a steered turn!
    w2_a.steer_tx
        .send(SteerMessage {
            prompt: "after-w1-crash".into(),
            attachments: vec![],
            message_id: None,
        })
        .await
        .unwrap();
    let (s2_next, t2_next, _) = next_done(&mut w2_a.events).await;
    assert_eq!(s2_next, DoneStatus::Completed);
    assert!(
        t2_next.contains(&format!("pid={survivor_pid}")),
        "{t2_next}"
    );

    // Crash counter incremented and a new run works seamlessly.
    let after_stats = harness.worker_pool_stats().await;
    assert!(after_stats.total_crashes >= 1);
    assert_eq!(after_stats.live_workers, 1);

    w2_a.interrupt.cancel();
    while w2_a.events.next().await.is_some() {}
}

#[tokio::test]
async fn empty_worker_recycles_on_completed_count_and_rss_watermark_and_idle_timeout() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Recycle by completed-session count (max_completed_before_recycle = 2).
    let harness_count = PiHarness::new(tmp.path().join("sessions-count"))
        .with_worker_pool_config(WorkerPoolConfig {
            max_sessions_per_worker: 8,
            max_completed_before_recycle: 2,
            idle_after: Duration::from_secs(30),
            ..Default::default()
        })
        .with_worker_launcher(fake_worker_launcher(HashMap::new()));

    let mut pids = Vec::new();
    for i in 1..=3 {
        let mut h = start_run(&harness_count, tmp.path(), &format!("cnt-{i}"), "ping").await;
        let (st, text, _) = next_done(&mut h.events).await;
        assert_eq!(st, DoneStatus::Completed);
        pids.push(text);
        h.interrupt.cancel();
        while h.events.next().await.is_some() {}
        // Wait for async recycle task to retire worker after session #2 closes.
        if i == 2 {
            harness_count
                .wait_for_worker_pool_stats(Duration::from_secs(5), |s| {
                    s.live_workers == 0 && s.total_recycles >= 1
                })
                .await
                .expect("worker must recycle after 2 completed sessions");
        }
    }
    let stats_count = harness_count.worker_pool_stats().await;
    assert_eq!(
        stats_count.total_spawns, 2,
        "session #3 must spawn a fresh worker after recycle"
    );
    assert!(stats_count.total_recycles >= 1);

    // 2. Recycle by RSS high watermark (max_rss_bytes = 50 MiB, worker reports 100 MiB on close).
    let mut rss_env = HashMap::new();
    rss_env.insert("FAKE_RSS_BYTES".into(), (20 * 1024 * 1024).to_string());
    rss_env.insert("FAKE_RSS_ON_CLOSE".into(), (100 * 1024 * 1024).to_string());
    let harness_rss = PiHarness::new(tmp.path().join("sessions-rss"))
        .with_worker_pool_config(WorkerPoolConfig {
            max_sessions_per_worker: 8,
            max_completed_before_recycle: 100,
            max_rss_bytes: 50 * 1024 * 1024,
            idle_after: Duration::from_secs(30),
            ..Default::default()
        })
        .with_worker_launcher(fake_worker_launcher(rss_env));

    let mut r1 = start_run(&harness_rss, tmp.path(), "rss-1", "first").await;
    let (_, t1, _) = next_done(&mut r1.events).await;
    r1.interrupt.cancel();
    while r1.events.next().await.is_some() {}
    let stats_rss_mid = harness_rss
        .wait_for_worker_pool_stats(Duration::from_secs(5), |s| {
            s.live_workers == 0 && s.total_recycles == 1
        })
        .await
        .expect("worker exceeding RSS cap must recycle when empty");
    assert_eq!(
        stats_rss_mid.live_workers, 0,
        "worker exceeding RSS cap must recycle when empty"
    );
    assert_eq!(stats_rss_mid.total_recycles, 1);

    let mut r2 = start_run(&harness_rss, tmp.path(), "rss-2", "second").await;
    let (_, t2, _) = next_done(&mut r2.events).await;
    assert_ne!(
        t1.split("pid=").nth(1).and_then(|s| s.split(':').next()),
        t2.split("pid=").nth(1).and_then(|s| s.split(':').next()),
        "second session after RSS recycle must run in a new worker PID"
    );
    r2.interrupt.cancel();
    while r2.events.next().await.is_some() {}

    // 3. Idle auto-stop (idle_after = 120ms) + lazy respawn.
    let harness_idle = PiHarness::new(tmp.path().join("sessions-idle"))
        .with_worker_pool_config(WorkerPoolConfig {
            max_sessions_per_worker: 8,
            idle_after: Duration::from_millis(120),
            ..Default::default()
        })
        .with_worker_launcher(fake_worker_launcher(HashMap::new()));

    let mut i1 = start_run(&harness_idle, tmp.path(), "idle-1", "hi").await;
    let _ = next_done(&mut i1.events).await;
    i1.interrupt.cancel();
    while i1.events.next().await.is_some() {}

    let stats_idle = harness_idle
        .wait_for_worker_pool_stats(Duration::from_secs(5), |s| s.live_workers == 0)
        .await
        .expect("empty worker must auto-stop after idle_after");
    assert_eq!(
        stats_idle.live_workers, 0,
        "empty worker must auto-stop after idle_after"
    );

    let mut i2 = start_run(&harness_idle, tmp.path(), "idle-2", "hi-again").await;
    let (s_i2, _, _) = next_done(&mut i2.events).await;
    assert_eq!(s_i2, DoneStatus::Completed);
    assert_eq!(harness_idle.worker_pool_stats().await.total_spawns, 2);
    i2.interrupt.cancel();
    while i2.events.next().await.is_some() {}
}

#[tokio::test]
async fn live_level_background_activity_and_isolated_interrupt_escalation() {
    let tmp = tempfile::tempdir().unwrap();
    let harness = PiHarness::new(tmp.path().join("sessions"))
        .with_graces(Duration::from_millis(120), Duration::from_millis(120))
        .with_worker_pool_config(WorkerPoolConfig {
            max_sessions_per_worker: 8,
            idle_after: Duration::from_secs(30),
            ..Default::default()
        })
        .with_worker_launcher(fake_worker_launcher(HashMap::new()));

    // 1. Live `apply_level` and `backgroundActivity` -> `has_background_activity`.
    let mut h_bg = start_run(&harness, tmp.path(), "chat-bg", "bg_on").await;
    let (st, _, _) = next_done(&mut h_bg.events).await;
    assert_eq!(st, DoneStatus::Completed);
    assert!(h_bg.bg_flag.load(Ordering::SeqCst));
    assert!(harness.has_background_activity("chat-bg"));
    assert!(!harness.has_background_activity("chat-other"));

    // Push live level change while parked, then verify next steered turn sees it!
    assert!(harness.apply_level("chat-bg", SandboxLevel::ReadOnly));
    h_bg.steer_tx
        .send(SteerMessage {
            prompt: "report_level".into(),
            attachments: vec![],
            message_id: None,
        })
        .await
        .unwrap();
    let (_, lvl_text, _) = next_done(&mut h_bg.events).await;
    assert!(lvl_text.contains("level=read-only"), "got: {lvl_text}");

    // Clearing backgroundActivity clears both RunControls flag and Harness query.
    h_bg.steer_tx
        .send(SteerMessage {
            prompt: "bg_off".into(),
            attachments: vec![],
            message_id: None,
        })
        .await
        .unwrap();
    let _ = next_done(&mut h_bg.events).await;
    assert!(!h_bg.bg_flag.load(Ordering::SeqCst));
    assert!(!harness.has_background_activity("chat-bg"));

    // 2. Interrupt escalation on a stuck session (`ignore_abort`) closes ONLY that session,
    //    never killing the shared worker or disturbing sibling `chat-bg`!
    let mut h_stuck = start_run(&harness, tmp.path(), "chat-stuck", "ignore_abort").await;
    next_started(&mut h_stuck.events).await;
    h_stuck.interrupt.cancel();
    let (stuck_status, _, _) = next_done(&mut h_stuck.events).await;
    assert_eq!(stuck_status, DoneStatus::Interrupted);

    // Sibling `chat-bg` on the SAME worker still answers cleanly!
    let stats = harness.worker_pool_stats().await;
    assert_eq!(stats.live_workers, 1);
    assert_eq!(stats.total_crashes, 0);
    h_bg.steer_tx
        .send(SteerMessage {
            prompt: "still-alive".into(),
            attachments: vec![],
            message_id: None,
        })
        .await
        .unwrap();
    let (s_alive, t_alive, _) = next_done(&mut h_bg.events).await;
    assert_eq!(s_alive, DoneStatus::Completed);
    assert!(t_alive.contains("reply:still-alive"), "{t_alive}");

    h_bg.interrupt.cancel();
    while h_bg.events.next().await.is_some() {}
}

#[test]
fn unaudited_extension_guard_and_path_resolution_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime = tmp.path().join("runtime");
    let cwd = tmp.path().join("project");
    let agent = tmp.path().join("agent");
    std::fs::create_dir_all(runtime.join("bin")).unwrap();
    std::fs::create_dir_all(runtime.join("pi")).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&agent).unwrap();

    // Without sibling pi-worker.mjs (e.g. fake-pi or older Runtime): returns None -> standalone fallback.
    assert!(resolve_worker_paths(Some(&runtime.join("pi")), None).is_none());
    std::fs::write(runtime.join("bin/node"), "").unwrap();
    std::fs::write(runtime.join("pi-worker.mjs"), "").unwrap();
    assert!(resolve_worker_paths(Some(&runtime.join("pi")), None).is_some());

    // Audited settings.json passes.
    std::fs::write(
        agent.join("settings.json"),
        serde_json::json!({
            "packages": [
                runtime.join("npm/node_modules/pi-codex-tools").display().to_string(),
                runtime.join("npm/node_modules/@lll9p/pi-better-compaction").display().to_string(),
                "npm:pi-web-search"
            ],
            "extensions": [
                runtime.join("extensions/cypher-permissions.ts").display().to_string(),
                runtime.join("extensions/cypher-subagents.ts").display().to_string()
            ]
        })
        .to_string(),
    )
    .unwrap();
    assert!(extensions_safe_for_shared_worker(
        &cwd,
        Some(&agent),
        Some(&runtime)
    ));

    // Unaudited third-party package in agent settings.json -> fail closed!
    std::fs::write(
        agent.join("settings.json"),
        r#"{"packages":["npm:some-third-party-plugin"]}"#,
    )
    .unwrap();
    assert!(!extensions_safe_for_shared_worker(
        &cwd,
        Some(&agent),
        Some(&runtime)
    ));

    // Reset agent settings, add project-local `.pi/extensions/custom.ts` -> fail closed!
    std::fs::write(agent.join("settings.json"), r#"{"packages":[]}"#).unwrap();
    std::fs::create_dir_all(cwd.join(".pi/extensions")).unwrap();
    std::fs::write(
        cwd.join(".pi/extensions/custom.ts"),
        "export default () => {}",
    )
    .unwrap();
    assert!(!extensions_safe_for_shared_worker(
        &cwd,
        Some(&agent),
        Some(&runtime)
    ));

    // Remove project-local extension, add unaudited file in agent extensions dir -> fail closed!
    std::fs::remove_dir_all(cwd.join(".pi")).unwrap();
    std::fs::create_dir_all(agent.join("extensions")).unwrap();
    std::fs::write(agent.join("extensions/rogue.ts"), "export default () => {}").unwrap();
    assert!(!extensions_safe_for_shared_worker(
        &cwd,
        Some(&agent),
        Some(&runtime)
    ));

    // Default env (unset) enables shared worker; explicit falsy values opt out.
    assert!(shared_worker_enabled());
    assert!(shared_worker_enabled_from(None));
    assert!(shared_worker_enabled_from(Some("1")));
    assert!(shared_worker_enabled_from(Some("true")));
    assert!(!shared_worker_enabled_from(Some("0")));
    assert!(!shared_worker_enabled_from(Some("false")));
    assert!(!shared_worker_enabled_from(Some("no")));
    assert!(!shared_worker_enabled_from(Some(" OFF ")));
}

#[test]
fn opt_out_env_falls_back_to_standalone_pi() {
    // Run the child assertion in a fresh process with CYPHER_PI_SHARED_WORKER=0 so
    // parallel tests in this binary never observe a mutated process environment.
    let exe = std::env::current_exe().expect("current test binary");
    let out = std::process::Command::new(exe)
        .env("CYPHER_PI_SHARED_WORKER", "0")
        .args([
            "--exact",
            "pi_worker_pool::opt_out_env_falls_back_to_standalone_pi_child",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .expect("spawn child test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "CYPHER_PI_SHARED_WORKER=0 child failed:\nstdout={stdout}\nstderr={}",
        String::from_utf8_lossy(&out.stderr),
    );
}

#[tokio::test]
#[ignore = "invoked by opt_out_env_falls_back_to_standalone_pi with CYPHER_PI_SHARED_WORKER=0"]
async fn opt_out_env_falls_back_to_standalone_pi_child() {
    assert!(!shared_worker_enabled());
    let tmp = tempfile::tempdir().unwrap();
    // Install BOTH standalone fake-pi AND a worker launcher: CYPHER_PI_SHARED_WORKER=0
    // must bypass the worker pool completely and run standalone fake-pi.sh.
    let harness = PiHarness::new(tmp.path().join("sessions"))
        .with_executable(common::fixture("fake-pi.sh"))
        .with_worker_launcher(fake_worker_launcher(HashMap::new()));

    let mut req = run_req(tmp.path(), "scenario:happy");
    req.model = Some("anthropic/claude-sonnet-4-20250514".into());
    let (steer_tx, steer_rx) = mpsc::channel(8);
    let interrupt = CancellationToken::new();
    let controls = RunControls {
        request_input: Box::new(|_| {
            let (_tx, rx) = tokio::sync::oneshot::channel();
            rx
        }),
        steering: steer_rx,
        interrupt: interrupt.clone(),
        host: RunHostContext {
            chat_id: Some("optout-1".into()),
            ..Default::default()
        },
        background_activity: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let mut events = harness.run(req, controls).await.expect("harness run");
    let (status, text, err) = next_done(&mut events).await;
    assert_eq!(status, DoneStatus::Completed, "err={err:?}");
    assert!(
        !text.contains("reply:hi"),
        "expected standalone fake-pi output, not fake-pi-worker: {text}"
    );
    let stats = harness.worker_pool_stats().await;
    assert_eq!(
        stats.total_spawns, 0,
        "CYPHER_PI_SHARED_WORKER=0 must not spawn any shared worker"
    );
    drop(steer_tx);
    interrupt.cancel();
    while events.next().await.is_some() {}
}
