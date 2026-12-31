//! Real macOS Computer Use E2E tests (Layer 2 GUI primitives + Layer 3 full-agent loop).
//!
//! Both tests are `#[ignore]` by default so normal CI / sandboxed `cargo test` runs never
//! require TCC grants or touch the live display. Run them via `scripts/test-computer-use-e2e.sh`
//! (or `cargo test -p cypher-engine --test it computer_use_live -- --ignored --nocapture`).
//!
//! Safety & isolation:
//! - Targets ONLY the disposable `CuTestTarget.app` fixture compiled into `/tmp`.
//! - Auto-approver strictly permits ONLY `CuTestTarget` (`ai.mvp-lab.cypher.test.CuTestTarget`)
//!   with this child PID. Display capture and unknown/mixed targets are denied.
//! - Uses an isolated `TempDir` for `EngineCore` data and Unix IPC sockets (never `~/.cypher`).
//! - Terminates `CuTestTarget` and its overlay helper unconditionally on drop.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use cypher_desktop_control::{AccessPolicy, DesktopBackend, NativeDesktopBackend, Point, Rect};
use cypher_doc::SessionCommandPayload;
use cypher_engine::{
    DesktopHostConfig, EngineCore, HarnessRegistry,
    computer_use::{COMPUTER_USE_APPROVE_OPTION, COMPUTER_USE_DENY_OPTION},
    serve_ipc,
};
use cypher_harness::{
    Harness, HarnessError, RunControls, RunProfile, agy::AgyHarness, claude::ClaudeHarness,
};
use cypher_proto::{
    AgentEvent, ChatComputerUseConfig, ChatConfig, ComputerUseSettings, DesktopToolReply,
    DoneStatus, HarnessId, Model, PermissionOutcome, ReasoningLevel, RunRequest, SandboxLevel,
    SessionStatus, SlashCommand, SteeringMode, ToolCall, UserInputAnswer,
};
use cypher_rpc::{RpcClient, RpcError, memory_client, methods};
use futures::StreamExt;
use futures::stream::BoxStream;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::{self, TestHarness, done_with, session_started};

const TARGET_APP_NAME: &str = "CuTestTarget";
const TARGET_BUNDLE_ID: &str = "ai.mvp-lab.cypher.test.CuTestTarget";
const DECOY_APP_NAME: &str = "CuDecoyFrontApp";
const DECOY_BUNDLE_ID: &str = "ai.mvp-lab.cypher.test.CuDecoyFrontApp";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecoyState {
    pid: u32,
    window_id: u32,
    window_bounds: Rect,
    click_count: u32,
    key_down_count: u32,
    typed_text: String,
    is_active: bool,
    resignations: u32,
    order_violations: u32,
    samples: u64,
    max_cursor_drift: f64,
    max_sample_gap_ms: f64,
    #[allow(dead_code)]
    updated_at_ms: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StyleRun {
    text: String,
    bold: bool,
    italic: bool,
    underline: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetState {
    pid: u32,
    window_id: u32,
    overlay_pid: Option<u32>,
    overlay_window_id: Option<u32>,
    window_bounds: Rect,
    submit_button_bounds: Rect,
    text_view_bounds: Rect,
    plain_text: String,
    runs: Vec<StyleRun>,
    submit_count: u32,
    #[serde(default)]
    menu_triggered_count: u32,
    last_click_window_point: Option<Point>,
    last_click_screen_point: Option<Point>,
    last_click_inside_submit: Option<bool>,
    last_key_modifier_flags: u64,
    updated_at_ms: i64,
}

struct CuTestTargetBundle {
    _tmp: Option<TempDir>,
    app_exec: PathBuf,
    decoy_exec: PathBuf,
    overlay_exec: PathBuf,
}

impl CuTestTargetBundle {
    fn build_fresh() -> Self {
        assert_eq!(
            std::env::var("CYPHER_CU_ISOLATED_DESKTOP").as_deref(),
            Ok("1"),
            "Live fixtures require an explicit isolated GUI login"
        );
        let tmp = tempfile::Builder::new()
            .prefix("cu-e2e-bundle-")
            .tempdir()
            .expect("create temp dir for CuTestTarget.app");
        let root = tmp.path();
        let contents = root.join("CuTestTarget.app/Contents");
        let macos_dir = contents.join("MacOS");
        let decoy_contents = root.join("CuDecoyFrontApp.app/Contents");
        let decoy_macos_dir = decoy_contents.join("MacOS");
        let overlay_dir = root.join("overlay-bin");
        let modcache = root.join("modcache");
        std::fs::create_dir_all(&macos_dir).expect("create MacOS dir");
        std::fs::create_dir_all(&decoy_macos_dir).expect("create Decoy MacOS dir");
        std::fs::create_dir_all(&overlay_dir).expect("create overlay-bin dir");
        std::fs::create_dir_all(&modcache).expect("create modcache dir");

        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>{TARGET_APP_NAME}</string>
    <key>CFBundleExecutable</key>
    <string>{TARGET_APP_NAME}</string>
    <key>CFBundleIdentifier</key>
    <string>{TARGET_BUNDLE_ID}</string>
    <key>CFBundleName</key>
    <string>{TARGET_APP_NAME}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>1.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>LSUIElement</key>
    <false/>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
"#
        );
        std::fs::write(contents.join("Info.plist"), plist).expect("write Info.plist");

        let decoy_plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>{DECOY_APP_NAME}</string>
    <key>CFBundleExecutable</key>
    <string>{DECOY_APP_NAME}</string>
    <key>CFBundleIdentifier</key>
    <string>{DECOY_BUNDLE_ID}</string>
    <key>CFBundleName</key>
    <string>{DECOY_APP_NAME}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>1.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>LSUIElement</key>
    <false/>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
"#
        );
        std::fs::write(decoy_contents.join("Info.plist"), decoy_plist)
            .expect("write Decoy Info.plist");

        let swift_src =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/cu-e2e/CuTestTarget.swift");
        assert!(
            swift_src.is_file(),
            "missing CuTestTarget.swift at {}",
            swift_src.display()
        );
        let decoy_src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/cu-e2e/CuDecoyFrontApp.swift");
        assert!(
            decoy_src.is_file(),
            "missing CuDecoyFrontApp.swift at {}",
            decoy_src.display()
        );

        let app_exec = macos_dir.join(TARGET_APP_NAME);
        let status = Command::new("xcrun")
            .args([
                "swiftc",
                "-Onone",
                "-module-cache-path",
                &modcache.display().to_string(),
                "-framework",
                "AppKit",
                "-framework",
                "CoreGraphics",
                &swift_src.display().to_string(),
                "-o",
                &app_exec.display().to_string(),
            ])
            .status()
            .expect("invoke xcrun swiftc for CuTestTarget");
        assert!(
            status.success(),
            "swiftc failed to build CuTestTarget.swift"
        );

        let decoy_exec = decoy_macos_dir.join(DECOY_APP_NAME);
        let decoy_status = Command::new("xcrun")
            .args([
                "swiftc",
                "-Onone",
                "-module-cache-path",
                &modcache.display().to_string(),
                "-framework",
                "AppKit",
                "-framework",
                "CoreGraphics",
                &decoy_src.display().to_string(),
                "-o",
                &decoy_exec.display().to_string(),
            ])
            .status()
            .expect("invoke xcrun swiftc for CuDecoyFrontApp");
        assert!(
            decoy_status.success(),
            "swiftc failed to build CuDecoyFrontApp.swift"
        );

        // Unbundled sibling executable named `NotificationCenter` to simulate macOS's
        // elevated click-through system overlay (different PID, no bundle ID).
        let overlay_exec = overlay_dir.join("NotificationCenter");
        std::fs::copy(&app_exec, &overlay_exec).expect("copy overlay helper binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&overlay_exec, std::fs::Permissions::from_mode(0o755));
        }

        Self {
            _tmp: Some(tmp),
            app_exec,
            decoy_exec,
            overlay_exec,
        }
    }
}

struct CuDecoyFrontGuard {
    _state_dir: TempDir,
    state_file: PathBuf,
    child: Child,
    pid: u32,
}

impl CuDecoyFrontGuard {
    fn spawn_occluding(bundle: &CuTestTargetBundle, rect: Rect, target_window: u32) -> Self {
        let state_dir = tempfile::Builder::new()
            .prefix("cu-e2e-decoy-state-")
            .tempdir()
            .expect("create decoy state dir");
        let state_file = state_dir.path().join("decoy-state.json");

        let child = Command::new(&bundle.decoy_exec)
            .arg("--target-window")
            .arg(target_window.to_string())
            .arg("--state-file")
            .arg(&state_file)
            .arg("--x")
            .arg(format!("{:.1}", rect.x))
            .arg("--y")
            .arg(format!("{:.1}", rect.y))
            .arg("--w")
            .arg(format!("{:.1}", rect.width))
            .arg("--h")
            .arg(format!("{:.1}", rect.height))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn CuDecoyFrontApp");
        let pid = child.id();
        Self {
            _state_dir: state_dir,
            state_file,
            child,
            pid,
        }
    }

    fn read_state(&self) -> Option<DecoyState> {
        let raw = std::fs::read_to_string(&self.state_file).ok()?;
        serde_json::from_str(&raw).ok()
    }

    async fn wait_ready_and_frontmost(&self, backend: &NativeDesktopBackend) -> DecoyState {
        let expected_pid = self.pid;
        support::wait_for_some("CuDecoyFrontApp active & frontmost", || {
            let st = self.read_state()?;
            if st.pid != self.pid
                || st.samples == 0
                || st.window_id == 0
                || !st.window_bounds.is_valid()
                || !st.is_active
            {
                return None;
            }
            let front = backend.frontmost_pid().ok()??;
            (front == expected_pid).then_some(st)
        })
        .await
    }

    fn pid(&self) -> u32 {
        self.pid
    }
}

impl Drop for CuDecoyFrontGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn cursor_drift_px(before: Point, after: Point) -> f64 {
    ((after.x - before.x).powi(2) + (after.y - before.y).powi(2)).sqrt()
}

struct CuTestTargetGuard {
    _state_dir: TempDir,
    state_file: PathBuf,
    child: Child,
    pid: u32,
    overlay_pid: Mutex<Option<u32>>,
}

impl CuTestTargetGuard {
    fn spawn(bundle: &CuTestTargetBundle, start_unfocused: bool, with_overlay: bool) -> Self {
        let state_dir = tempfile::Builder::new()
            .prefix("cu-e2e-state-")
            .tempdir()
            .expect("create state dir");
        let state_file = state_dir.path().join("state.json");

        let mut cmd = Command::new(&bundle.app_exec);
        cmd.arg("--state-file")
            .arg(&state_file)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if start_unfocused {
            cmd.arg("--start-unfocused");
        }
        if with_overlay {
            cmd.arg("--with-overlay")
                .arg("--overlay-helper")
                .arg(&bundle.overlay_exec);
        }
        let child = cmd.spawn().expect("spawn CuTestTarget");
        let pid = child.id();
        Self {
            _state_dir: state_dir,
            state_file,
            child,
            pid,
            overlay_pid: Mutex::new(None),
        }
    }

    fn read_state(&self) -> Option<TargetState> {
        let raw = std::fs::read_to_string(&self.state_file).ok()?;
        let parsed: TargetState = serde_json::from_str(&raw).ok()?;
        if let Some(opid) = parsed.overlay_pid {
            *self.overlay_pid.lock().unwrap() = Some(opid);
        }
        Some(parsed)
    }

    async fn wait_ready(&self, require_overlay: bool) -> TargetState {
        support::wait_for_some("CuTestTarget ready state", || {
            let st = self.read_state()?;
            if st.pid != self.pid || st.window_id == 0 || !st.window_bounds.is_valid() {
                return None;
            }
            if require_overlay && (st.overlay_pid.is_none() || st.overlay_window_id.is_none()) {
                return None;
            }
            Some(st)
        })
        .await
    }

    fn tracked_pids(&self) -> (u32, Option<u32>) {
        (self.pid, *self.overlay_pid.lock().unwrap())
    }
}

fn pid_is_alive(pid: u32) -> bool {
    // SAFETY: `kill(pid, 0)` only probes process existence without sending a signal.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

// Only terminate a Child we own; telemetry is not authority to signal a PID.
impl Drop for CuTestTargetGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn assert_sampled_invariants(initial: &DecoyState, current: &DecoyState) {
    assert_eq!(initial.pid, current.pid);
    assert_eq!(initial.window_id, current.window_id);
    assert!(
        current.samples > initial.samples && current.max_sample_gap_ms <= 500.0,
        "missing or stalled order/cursor sampling"
    );
    assert_eq!(current.resignations, 0);
    assert_eq!(current.order_violations, 0);
    assert!(current.max_cursor_drift <= 0.01);
    println!(
        "samples={} max_gap_ms={:.1} resignations={} order_violations={} max_cursor_drift_px={:.2}",
        current.samples,
        current.max_sample_gap_ms,
        current.resignations,
        current.order_violations,
        current.max_cursor_drift
    );
}

async fn call_desktop_tool(
    agent_client: &RpcClient,
    chat_id: &str,
    tool: &str,
    args: Value,
) -> Result<DesktopToolReply, RpcError> {
    agent_client
        .call_as(
            methods::DESKTOP_TOOL,
            json!({
                "chatId": chat_id,
                "tool": tool,
                "args": args,
                "toolCallId": format!("live-{tool}"),
                "desktopGrant": support::desktop_grant(chat_id),
            }),
        )
        .await
}

/// Strictly scoped auto-approver for live E2E runs: approves ONLY `CuTestTarget`
/// (`ai.mvp-lab.cypher.test.CuTestTarget`) with this launch's exact PID.
fn spawn_cu_test_target_approver(
    core: Arc<EngineCore>,
    chat_id: &str,
    fixture_pid: u32,
) -> tokio::task::JoinHandle<Vec<(String, bool)>> {
    let (_replay, mut sub) = core.sessions.subscribe(chat_id, 0).unwrap();
    let chat_id = chat_id.to_string();
    tokio::spawn(async move {
        let mut decisions = Vec::new();
        while let Ok(je) = sub.recv().await {
            if let AgentEvent::InputRequested {
                request_id,
                questions,
            } = je.event
                && let Some(q) = questions.first()
            {
                let allow = questions.len() == 1
                    && q.id.starts_with("computer-use-app-")
                    && q.permission
                        .as_ref()
                        .and_then(|p| p.card.as_ref())
                        .is_some_and(|card| {
                            card.category == "desktop-control"
                                && fixture_only(&card.targets, fixture_pid)
                        });
                let choice = if allow {
                    COMPUTER_USE_APPROVE_OPTION
                } else {
                    COMPUTER_USE_DENY_OPTION
                };
                let _ = core.sessions.respond_input(
                    &chat_id,
                    &request_id,
                    vec![UserInputAnswer {
                        question_id: q.id.clone(),
                        labels: vec![choice.to_string()],
                    }],
                );
                decisions.push((q.id.clone(), allow));
            }
        }
        decisions
    })
}

fn fixture_only(targets: &[cypher_proto::CardTarget], pid: u32) -> bool {
    pid != 0
        && matches!(targets, [t] if t.kind == "app" && t.value == TARGET_BUNDLE_ID
        && t.mark.as_deref() == Some(format!("pid:{pid}").as_str()))
}

#[test]
fn approver_checks_exact_bundle_pid_and_no_other_target() {
    let mut t = cypher_proto::CardTarget {
        kind: "app".into(),
        value: TARGET_BUNDLE_ID.into(),
        mark: Some("pid:42".into()),
    };
    assert!(fixture_only(std::slice::from_ref(&t), 42));
    assert!(!fixture_only(std::slice::from_ref(&t), 43));
    assert!(!fixture_only(&[t.clone(), t.clone()], 42));
    t.kind = "display".into();
    assert!(!fixture_only(std::slice::from_ref(&t), 42));
    t.kind = "app".into();
    t.value.push_str(".screen");
    assert!(!fixture_only(&[t], 42));
    assert!(!fixture_only(&[], 42));
}

fn assert_non_blank_image(bytes: &[u8], expected_mime: &str) {
    match expected_mime {
        "image/jpeg" => assert!(bytes.starts_with(&[0xFF, 0xD8]), "expected JPEG header"),
        "image/png" => assert!(bytes.starts_with(b"\x89PNG"), "expected PNG header"),
        other => panic!("unexpected mime {other}"),
    }
    let img = image::load_from_memory(bytes)
        .expect("screenshot bytes must decode as a valid image")
        .to_rgb8();
    assert!(img.width() > 0 && img.height() > 0);
    let first = *img.get_pixel(0, 0);
    let has_variation = img.pixels().any(|p| *p != first);
    assert!(
        has_variation,
        "screenshot ({}x{}) appears completely blank / solid color {:?}",
        img.width(),
        img.height(),
        first
    );
}

fn require_live_tcc(backend: &NativeDesktopBackend) {
    assert_eq!(
        std::env::var("CYPHER_CU_ISOLATED_DESKTOP").as_deref(),
        Ok("1")
    );
    let status = backend.tcc_status().expect("query macOS TCC status");
    assert!(
        status.all_granted(),
        "Live Computer Use E2E requires macOS 14+ with Accessibility & Screen Recording granted \
         (got macos_supported={}, accessibility={}, screen_recording={}). Run outside the Seatbelt sandbox.",
        status.macos_supported,
        status.accessibility,
        status.screen_recording
    );
}

// ============================================================================
// Layer 2: Real macOS GUI Primitive E2E Closed Loop (no LLM)
// ============================================================================

#[tokio::test]
#[ignore = "live macOS GUI E2E test; run via scripts/test-computer-use-e2e.sh"]
async fn layer2_real_macos_gui_primitives_closed_loop() {
    let backend = Arc::new(NativeDesktopBackend::new());
    require_live_tcc(&backend);

    // Confirm all required macOS private SPIs resolve cleanly on this host.
    let spi = backend.spi_capabilities().expect("query SPI capabilities");
    assert!(
        spi.core_graphics_window_location
            && spi.hi_services_get_window
            && spi.hi_services_get_actual_pid,
        "required route dependencies unavailable (not an ABI check): {spi:?}"
    );

    let bundle = CuTestTargetBundle::build_fresh();
    let target = CuTestTargetGuard::spawn(&bundle, true, false);
    let initial = target.wait_ready(false).await;
    let cu_pid = initial.pid;
    let cu_wid = initial.window_id;

    // Position CuDecoyFrontApp directly IN FRONT OF & FULLY OCCLUDING CuTestTarget
    // at the exact same screen rect, active & frontmost with focus in its NSTextField!
    let decoy =
        CuDecoyFrontGuard::spawn_occluding(&bundle, initial.window_bounds, initial.window_id);
    let decoy_initial = decoy.wait_ready_and_frontmost(&backend).await;
    let decoy_pid = decoy_initial.pid;
    let decoy_wid = decoy_initial.window_id;
    assert_ne!(cu_pid, decoy_pid);

    // Wait for WindowServer to register both CuTestTarget and CuDecoyFrontApp.
    let policy = AccessPolicy::current_process();
    support::wait_for(
        || {
            backend.list_windows(&policy).ok().is_some_and(|ws| {
                ws.iter().any(|w| w.window_id == cu_wid)
                    && ws.iter().any(|w| w.window_id == decoy_wid)
            })
        },
        "CuTestTarget and CuDecoyFrontApp visible in WindowServer",
    )
    .await;

    let front_pid_before = backend.frontmost_pid().unwrap().expect("frontmost pid");
    assert_eq!(
        front_pid_before, decoy_pid,
        "CuDecoyFrontApp must be frontmost before occluded background E2E starts"
    );
    let cursor_before = backend
        .current_cursor_position()
        .expect("query cursor before")
        .expect("cursor coordinates present");

    let engine_dir = tempfile::Builder::new()
        .prefix("cu-e2e-layer2-engine-")
        .tempdir()
        .expect("create isolated engine dir");
    let (feed_tx, feed_rx) = tokio::sync::mpsc::unbounded_channel();
    let feed_rx = Arc::new(Mutex::new(Some(feed_rx)));
    let reg = HarnessRegistry::new();
    reg.register(Arc::new(TestHarness::new(
        HarnessId::Mock,
        "LiveLayer2Mock",
        move |req, _| {
            if req.prompt == "layer2-live-turn"
                && let Some(rx) = feed_rx.lock().unwrap().take()
            {
                Ok(support::channel_stream(rx))
            } else {
                support::script(vec![done_with(DoneStatus::Completed, None)])
            }
        },
    )));
    let core = Arc::new(
        EngineCore::assemble_with_desktop(
            engine_dir.path(),
            Arc::new(reg),
            HarnessId::Mock,
            None,
            DesktopHostConfig::headless()
                .with_local_desktop_mode(true)
                .with_backend(backend.clone())
                .with_host_pid(std::process::id())
                .with_idle_timeout(Duration::from_secs(60)),
        )
        .expect("assemble EngineCore with native desktop backend"),
    );

    let chat_id = "cu-layer2-chat";
    core.workspace
        .create_chat(
            chat_id,
            None,
            Some(&core.device_id),
            Some(ChatConfig {
                harness: HarnessId::Mock,
                model: Some("mock-1".into()),
                reasoning: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                computer_use: None,
            }),
            Some(engine_dir.path().display().to_string()),
        )
        .unwrap();
    core.workspace
        .rename_chat(chat_id, "Layer 2 Occluded Background E2E")
        .unwrap();

    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(initial.pid, target.pid);
    let approver = spawn_cu_test_target_approver(Arc::clone(&core), chat_id, target.pid);

    core.sessions
        .dispatch(
            chat_id,
            HarnessId::Mock,
            RunRequest {
                prompt: "layer2-live-turn".into(),
                cwd: engine_dir.path().display().to_string(),
                sandbox: SandboxLevel::WorkspaceWrite,
                model: Some("mock-1".into()),
                reasoning: None,
                model_options: Default::default(),
                harness: Some(HarnessId::Mock),
                resume: None,
                auto_approve: false,
                attachments: Vec::new(),
                pending_attachments: Vec::new(),
                worktree: None,
            },
            None,
        )
        .await
        .unwrap();
    feed_tx
        .send(session_started(
            HarnessId::Mock,
            "mock-1",
            &engine_dir.path().display().to_string(),
            "sess-layer2",
            "msg-layer2",
        ))
        .unwrap();
    support::wait_for(
        || {
            support::desktop_grant(chat_id).is_some()
                && core.sessions.has_run(chat_id)
                && core
                    .sessions
                    .watch_sessions()
                    .borrow()
                    .iter()
                    .any(|s| s.chat_id == chat_id && s.status == SessionStatus::Working)
        },
        "layer2 live turn becomes active",
    )
    .await;

    let assert_background_invariants = |step: &str| {
        let now_front = backend.frontmost_pid().unwrap().expect("frontmost pid");
        assert_eq!(
            now_front, decoy_pid,
            "{step}: frontmost PID changed from decoy ({decoy_pid}) to {now_front} (focus stolen!)"
        );
        let now_cursor = backend
            .current_cursor_position()
            .unwrap()
            .expect("cursor pos");
        let drift = cursor_drift_px(cursor_before, now_cursor);
        assert!(
            drift <= 0.01,
            "{step}: physical cursor drifted by {drift:.2}px (before={cursor_before:?}, now={now_cursor:?})"
        );
        let decoy_st = decoy.read_state().expect("read CuDecoyFrontApp state");
        assert_eq!(
            decoy_st.click_count, 0,
            "{step}: CuDecoyFrontApp received {} stray click(s)!",
            decoy_st.click_count
        );
        assert_eq!(
            decoy_st.key_down_count, 0,
            "{step}: CuDecoyFrontApp received {} stray keyDown(s)!",
            decoy_st.key_down_count
        );
        assert!(
            decoy_st.typed_text.is_empty(),
            "{step}: CuDecoyFrontApp text field leaked text: {:?}",
            decoy_st.typed_text
        );
    };

    // ------------------------------------------------------------------------
    // 1. Non-activating open_app(activate: false, observe: true) on OCCLUDED
    //    background CuTestTarget: captures CuTestTarget (NOT CuDecoyFrontApp),
    //    reads bulk AX hierarchy via AXUIElementCopyHierarchy, keeps decoy frontmost!
    // ------------------------------------------------------------------------
    let open_reply = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_windows",
        json!({
            "action": "open_app",
            "appName": TARGET_APP_NAME,
            "bundleId": TARGET_BUNDLE_ID,
            "activate": false,
            "observe": true,
        }),
    )
    .await
    .unwrap();
    assert!(!open_reply.is_error, "open_app failed: {}", open_reply.text);
    let open_json: Value = serde_json::from_str(&open_reply.text).unwrap();
    assert_eq!(open_json["activated"], Value::Bool(false));
    assert_eq!(open_json["pid"].as_u64(), Some(u64::from(cu_pid)));
    assert_eq!(
        open_json["window"]["windowId"].as_u64(),
        Some(u64::from(cu_wid))
    );
    assert_eq!(
        open_reply.images.len(),
        1,
        "open_app(observe: true) must capture occluded CuTestTarget screenshot: {open_json}"
    );
    let open_shot_bytes = BASE64_STANDARD.decode(&open_reply.images[0].data).unwrap();
    assert_non_blank_image(&open_shot_bytes, &open_reply.images[0].mime_type);
    let open_outline = open_json["outline"].as_str().unwrap_or_default();
    assert!(
        open_outline.contains("AXTextArea") && open_outline.contains("Submit"),
        "open_app(observe: true) must return bulk AX outline containing AXTextArea & Submit:\n{open_outline}"
    );
    assert!(
        !open_outline.contains("DecoyField"),
        "open_app(observe: true) must inspect CuTestTarget, NOT CuDecoyFrontApp:\n{open_outline}"
    );
    let open_obs_ax_ms = open_json["timing"]["axMs"].as_u64().unwrap_or(0);
    let open_obs_capture_ms = open_json["timing"]["captureMs"].as_u64().unwrap_or(0);
    assert_background_invariants("step 1 (open_app background + observe)");

    // Confirm top-window hit_test at Submit button center genuinely sees CuDecoyFrontApp
    // (proving CuTestTarget is physically occluded by CuDecoyFrontApp!).
    let state_before_click = target.read_state().expect("read CuTestTarget state");
    let submit_center = state_before_click.submit_button_bounds.center();
    let occluder_hit = backend
        .hit_test(submit_center.x, submit_center.y, &policy)
        .expect("hit_test at occluded Submit center");
    assert_eq!(
        occluder_hit.pid,
        Some(decoy_pid),
        "CuDecoyFrontApp (#{decoy_wid}) must physically occlude CuTestTarget Submit center {submit_center:?}; got {occluder_hit:?}"
    );

    // Capture warm occluded window screenshot + inspect bulk AX tree explicitly for clean metrics.
    let win_shot = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_screenshot",
        json!({ "windowId": cu_wid }),
    )
    .await
    .unwrap();
    assert!(
        !win_shot.is_error,
        "window screenshot failed: {}",
        win_shot.text
    );
    let win_shot_json: Value = serde_json::from_str(&win_shot.text).unwrap();
    let win_capture_ms = win_shot_json["timing"]["captureMs"].as_u64().unwrap();
    assert!(
        win_capture_ms < 2_000,
        "occluded window captureMs={win_capture_ms}ms exceeded budget"
    );
    let coord_space = &win_shot_json["coordinateSpace"];
    let origin_x = coord_space["originX"].as_f64().unwrap();
    let origin_y = coord_space["originY"].as_f64().unwrap();
    let logical_w = coord_space["logicalWidth"].as_f64().unwrap();
    let logical_h = coord_space["logicalHeight"].as_f64().unwrap();
    let img_w = coord_space["imageWidth"].as_f64().unwrap();
    let img_h = coord_space["imageHeight"].as_f64().unwrap();

    let inspect = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_inspect_ui",
        json!({ "windowId": cu_wid }),
    )
    .await
    .unwrap();
    assert!(
        !inspect.is_error,
        "desktop_inspect_ui failed: {}",
        inspect.text
    );
    let inspect_json: Value = serde_json::from_str(&inspect.text).unwrap();
    let ax_ms = inspect_json["timing"]["axMs"].as_u64().unwrap();
    assert!(ax_ms < 500, "bulk axMs={ax_ms}ms exceeded 500ms budget");
    let outline = inspect_json["outline"].as_str().unwrap_or_default();
    assert!(
        outline.contains("AXTextArea") && outline.contains("Submit"),
        "expected AXTextArea & Submit in bulk AX outline:\n{outline}"
    );
    assert_background_invariants("step 2 (occluded capture + bulk AX)");

    // ------------------------------------------------------------------------
    // 2. Background ax_menu(["Actions", "Mark Verified"]) on OCCLUDED CuTestTarget
    // ------------------------------------------------------------------------
    let menu_start = Instant::now();
    let menu_reply = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "action": { "type": "ax_menu", "path": ["Actions", "Mark Verified"] }
        }),
    )
    .await
    .unwrap();
    let ax_menu_ms = menu_start.elapsed().as_millis() as u64;
    assert!(
        !menu_reply.is_error,
        "background ax_menu ['Actions', 'Mark Verified'] failed: {}",
        menu_reply.text
    );
    let menu_json: Value = serde_json::from_str(&menu_reply.text).unwrap();
    assert_eq!(menu_json["deliveryRoute"], "background_ax");
    let after_menu = support::wait_for_some("CuTestTarget menuTriggeredCount == 1", || {
        let st = target.read_state()?;
        (st.menu_triggered_count == 1).then_some(st)
    })
    .await;
    assert_eq!(after_menu.menu_triggered_count, 1);
    assert_background_invariants("step 3 (background ax_menu)");

    // Disabled menu item still returns clear disabled error in background mode.
    let disabled_menu = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "action": { "type": "ax_menu", "path": ["Actions", "Disabled Action"] }
        }),
    )
    .await
    .unwrap();
    assert!(
        disabled_menu.is_error && disabled_menu.text.to_ascii_lowercase().contains("disabled"),
        "disabled ax_menu item must return clear disabled error, got: {}",
        disabled_menu.text
    );
    assert_background_invariants("step 3b (disabled background ax_menu)");

    // ------------------------------------------------------------------------
    // A failed command revokes coordinates. Acquire a fresh image before using pixels.
    let refreshed = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_screenshot",
        json!({"windowId":cu_wid}),
    )
    .await
    .unwrap();
    assert!(!refreshed.is_error);
    assert_eq!(
        serde_json::from_str::<Value>(&refreshed.text).unwrap()["coordinateSpace"],
        serde_json::from_str::<Value>(&win_shot.text).unwrap()["coordinateSpace"]
    );
    // 3. Background PID-targeted click on OCCLUDED CuTestTarget's Submit button
    //    (physically covered by CuDecoyFrontApp!)
    // ------------------------------------------------------------------------
    let submit_img_x = ((submit_center.x - origin_x) / logical_w) * img_w;
    let submit_img_y = ((submit_center.y - origin_y) / logical_h) * img_h;
    let click_reply = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_act",
        json!({
            "coordinateSpace": "image",
            "action": { "type": "click", "x": submit_img_x, "y": submit_img_y }
        }),
    )
    .await
    .unwrap();
    assert!(
        !click_reply.is_error,
        "background Submit click failed: {}",
        click_reply.text
    );
    let click_json: Value = serde_json::from_str(&click_reply.text).unwrap();
    assert_eq!(click_json["deliveryRoute"], "background_pid");
    assert!(
        click_json.get("hitMismatch").is_none(),
        "background Submit click must not produce hitMismatch: {click_json}"
    );
    assert!(
        click_json.get("clickWarning").is_none(),
        "background Submit click must not produce clickWarning: {click_json}"
    );
    assert_eq!(
        click_json["timing"]["settleMode"], "background_delay",
        "occluded background window must use bounded background_delay: {}",
        click_json["timing"]
    );
    let click_settle_mode = click_json["timing"]["settleMode"]
        .as_str()
        .unwrap_or("unknown")
        .to_string();
    let click_settle_ms = click_json["timing"]["settleMs"].as_u64().unwrap_or(0);

    let after_submit = support::wait_for_some("CuTestTarget submitCount == 1", || {
        let st = target.read_state()?;
        (st.submit_count == 1).then_some(st)
    })
    .await;
    assert_eq!(after_submit.submit_count, 1);
    assert_eq!(after_submit.last_click_inside_submit, Some(true));
    assert!(
        after_submit.last_click_window_point.is_some(),
        "CuTestTarget must record lastClickWindowPoint"
    );
    assert!(after_submit.updated_at_ms > 0);
    let landed = after_submit
        .last_click_screen_point
        .expect("lastClickScreenPoint recorded");
    let click_err_px =
        ((landed.x - submit_center.x).powi(2) + (landed.y - submit_center.y).powi(2)).sqrt();
    assert!(
        click_err_px < 2.0,
        "background click coordinate error {click_err_px:.2}px too large (expected {submit_center:?}, landed {landed:?})"
    );
    assert_background_invariants("step 4 (occluded background Submit click)");

    // ------------------------------------------------------------------------
    // 4. Background click into OCCLUDED CuTestTarget text view + rich-text
    //    type_text & hotkeys + synthetic Esc + Chinese multiline Unicode input
    // ------------------------------------------------------------------------
    let text_center = after_submit.text_view_bounds.center();
    let focus_tv = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "action": { "type": "click", "x": text_center.x, "y": text_center.y }
        }),
    )
    .await
    .unwrap();
    assert!(
        !focus_tv.is_error,
        "background text view click failed: {}",
        focus_tv.text
    );
    assert_background_invariants("step 5a (occluded background text view click)");

    // Batch 1 (8 actions): Title\n + Cmd+B Bold Cmd+B + " plain " + Cmd+I Italic
    let batch1 = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_act",
        json!({
            "actions": [
                { "type": "type_text", "text": "Title" },
                { "type": "hotkey", "spec": "return" },
                { "type": "hotkey", "spec": "cmd+b" },
                { "type": "type_text", "text": "Bold" },
                { "type": "hotkey", "spec": "cmd+b" },
                { "type": "type_text", "text": " plain " },
                { "type": "hotkey", "spec": "cmd+i" },
                { "type": "type_text", "text": "Italic" }
            ]
        }),
    )
    .await
    .unwrap();
    assert!(
        !batch1.is_error,
        "background rich-text batch1 failed: {}",
        batch1.text
    );
    let batch1_json: Value = serde_json::from_str(&batch1.text).unwrap();
    assert_eq!(batch1_json["deliveryRoute"], "background_pid");
    let batch1_settle_mode = batch1_json["timing"]["settleMode"]
        .as_str()
        .unwrap_or("unknown");
    let batch1_settle_ms = batch1_json["timing"]["settleMs"].as_u64().unwrap_or(0);
    assert_eq!(batch1_settle_mode, "background_delay");
    assert_background_invariants("step 5b (background rich-text batch1)");

    // Batch 2 (2 actions): Cmd+U + Under
    let batch2 = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_act",
        json!({
            "actions": [
                { "type": "hotkey", "spec": "cmd+u" },
                { "type": "type_text", "text": "Under" }
            ]
        }),
    )
    .await
    .unwrap();
    assert!(
        !batch2.is_error,
        "background rich-text batch2 failed: {}",
        batch2.text
    );
    let batch2_json: Value = serde_json::from_str(&batch2.text).unwrap();
    assert_eq!(batch2_json["deliveryRoute"], "background_pid");
    let batch2_settle_mode = batch2_json["timing"]["settleMode"]
        .as_str()
        .unwrap_or("unknown");
    let batch2_settle_ms = batch2_json["timing"]["settleMs"].as_u64().unwrap_or(0);
    assert_eq!(batch2_settle_mode, "background_delay");
    assert_background_invariants("step 5c (background rich-text batch2)");

    // Synthetic Escape via CGEventPostToPid must NOT trigger the physical Esc kill switch!
    let esc_reply = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "action": { "type": "hotkey", "spec": "escape" }
        }),
    )
    .await
    .unwrap();
    assert!(
        !esc_reply.is_error,
        "synthetic background Escape must be ignored by physical Esc monitor: {}",
        esc_reply.text
    );
    assert_background_invariants("step 5d (background synthetic Escape)");

    let final_state = support::wait_for_some("CuTestTarget final typed text", || {
        let st = target.read_state()?;
        (st.plain_text == "Title\nBold plain ItalicUnder").then_some(st)
    })
    .await;

    let find_run = |needle: &str| -> &StyleRun {
        final_state
            .runs
            .iter()
            .find(|r| r.text == needle)
            .unwrap_or_else(|| {
                panic!(
                    "expected exact style run {:?} in {:?}",
                    needle, final_state.runs
                )
            })
    };
    let r_title = find_run("Title\n");
    assert!(
        !r_title.bold && !r_title.italic && !r_title.underline,
        "Title run: {r_title:?}"
    );
    let r_bold = find_run("Bold");
    assert!(
        r_bold.bold && !r_bold.italic && !r_bold.underline,
        "Bold run: {r_bold:?}"
    );
    let r_plain = find_run(" plain ");
    assert!(
        !r_plain.bold && !r_plain.italic && !r_plain.underline,
        "plain run: {r_plain:?}"
    );
    let r_italic = find_run("Italic");
    assert!(
        !r_italic.bold && r_italic.italic && !r_italic.underline,
        "Italic run: {r_italic:?}"
    );
    let r_under = find_run("Under");
    assert!(r_under.underline && !r_under.bold, "Under run: {r_under:?}");
    assert_eq!(
        final_state.last_key_modifier_flags, 0,
        "last typed key must arrive with 0 modifier flags (no sticky Cmd leak)"
    );

    // Clear document via background Cmd+N and test multiline Chinese Unicode input!
    let clear_doc = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "action": { "type": "hotkey", "spec": "cmd+n" }
        }),
    )
    .await
    .unwrap();
    assert!(
        !clear_doc.is_error,
        "background Cmd+N clear failed: {}",
        clear_doc.text
    );
    support::wait_for(
        || {
            target
                .read_state()
                .is_some_and(|st| st.plain_text.is_empty())
        },
        "CuTestTarget text cleared before background Unicode input",
    )
    .await;

    const UNICODE_SAMPLE: &str = "第一行：后台定向输入🚀测试\n第二行：Hello Computer Use v2!";
    let unicode_start = Instant::now();
    let unicode_reply = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "action": { "type": "type_text", "text": UNICODE_SAMPLE }
        }),
    )
    .await
    .unwrap();
    let unicode_ms = unicode_start.elapsed().as_millis() as u64;
    assert!(
        !unicode_reply.is_error,
        "background Unicode type_text failed: {}",
        unicode_reply.text
    );

    let typed_state = support::wait_for_some(
        "CuTestTarget received exact background Unicode input text",
        || {
            let st = target.read_state()?;
            (st.plain_text == UNICODE_SAMPLE).then_some(st)
        },
    )
    .await;
    assert_eq!(typed_state.plain_text, UNICODE_SAMPLE);

    assert_background_invariants("step 5e (background Unicode input)");

    // ------------------------------------------------------------------------
    // 5. Release lock, verify ZERO modifying keyboard CGEventTaps (0x1c00),
    //    and confirm clean teardown of both CuTestTarget and CuDecoyFrontApp
    // ------------------------------------------------------------------------
    let _ = client.stop_desktop_control(None).await;
    let tap_count_after = backend
        .modifying_keyboard_tap_count()
        .expect("query modifying keyboard CGEventTap count");
    assert_eq!(
        tap_count_after, 0,
        "Computer Use v2 must leave ZERO modifying keyboard CGEventTaps (0x1c00), found {tap_count_after}"
    );
    assert_background_invariants("step 6 (post-lock-release)");

    let cursor_after = backend.current_cursor_position().unwrap().unwrap();
    let total_cursor_drift = cursor_drift_px(cursor_before, cursor_after);
    let decoy_final = decoy
        .read_state()
        .expect("read final CuDecoyFrontApp state");

    assert_sampled_invariants(&decoy_initial, &decoy_final);
    println!(
        "\n=== PASS LAYER 2 OCCLUDED-BACKGROUND MACOS GUI E2E METRICS ===\n\
         frontmost_at_checkpoints=true (decoy_pid={decoy_pid}, decoy_wid={decoy_wid}, cu_pid={cu_pid}, cu_wid={cu_wid})\n\
         endpoint_cursor_drift_px={total_cursor_drift:.2}px, decoy_clicks={}, decoy_keys={}, decoy_text={:?}\n\
         modifying_keyboard_taps_0x1c00={tap_count_after}\n\
         open_app(activate=false,observe=true): ax_ms={open_obs_ax_ms}ms, capture_ms={open_obs_capture_ms}ms\n\
         occluded_window_capture_ms={win_capture_ms}ms, bulk_ax_ms={ax_ms}ms\n\
         submit_click_error_px={click_err_px:.2}px, submit_count={}, click_settle={click_settle_mode} ({click_settle_ms}ms)\n\
         batch1_settle={batch1_settle_mode} ({batch1_settle_ms}ms), batch2_settle={batch2_settle_mode} ({batch2_settle_ms}ms)\n\
         bg_ax_menu={ax_menu_ms}ms (menuTriggeredCount={})\n\
         bg_unicode={unicode_ms}ms (exact_unicode_multiline=true)\n\
         rich_text={:?}\n\
         runs={:?}\n\
         =========================================================",
        decoy_final.click_count,
        decoy_final.key_down_count,
        decoy_final.typed_text,
        final_state.submit_count,
        after_menu.menu_triggered_count,
        final_state.plain_text,
        final_state.runs
    );

    let _ = feed_tx.send(done_with(DoneStatus::Completed, Some("sess-layer2")));
    approver.abort();
    core.shutdown().await;

    let d_pid = decoy.pid();
    drop(decoy);
    support::wait_for(|| !pid_is_alive(d_pid), "CuDecoyFrontApp exits cleanly").await;

    let (t_pid, o_pid) = target.tracked_pids();
    drop(target);
    support::wait_for(|| !pid_is_alive(t_pid), "CuTestTarget exits cleanly").await;
    if let Some(opid) = o_pid {
        support::wait_for(|| !pid_is_alive(opid), "overlay helper exits cleanly").await;
    }
}

// ============================================================================
// Layer 3: Real Full-Agent End-to-End Verification Against CuTestTarget
// ============================================================================

#[derive(Debug, Clone)]
struct RecordedAgentEvent {
    is_subrunner: bool,
    event: AgentEvent,
}

fn auth_unavailable(error: &str) -> bool {
    matches!(
        error.trim(),
        "authentication_required" | "oauth_token_expired" | "Not logged in · Please run /login"
    )
}

fn clean_terminal(v: &Value) -> bool {
    v["completed"] == true
        && v["limitReached"] == false
        && v["aborted"] == false
        && v.get("error").is_none()
        && v["steps"].as_u64().is_some_and(|s| s > 0)
        && v["parentImageCount"] == 0
        && v["screenshotPath"]
            .as_str()
            .is_some_and(|s| s.starts_with("cu-preview:"))
}

fn clean_event(rec: &RecordedAgentEvent) -> bool {
    match &rec.event {
        AgentEvent::Error { .. } => false,
        AgentEvent::Done { status, error, .. } => {
            *status == DoneStatus::Completed && error.is_none()
        }
        AgentEvent::ToolCall { call, .. } => !is_bash_or_osascript_call(call),
        AgentEvent::ToolResult {
            is_error,
            permission,
            ..
        } => {
            !is_error
                && !permission
                    .as_ref()
                    .is_some_and(|p| p.outcome == PermissionOutcome::Denied)
        }
        _ => true,
    }
}

#[test]
fn live_gate_requires_positive_evidence_and_never_skips_on_prose() {
    assert!(!auth_unavailable("please sign in after a failed click"));
    assert!(auth_unavailable("oauth_token_expired"));
    let ok = json!({"completed":true,"limitReached":false,"aborted":false,"steps":1,
        "parentImageCount":0,"screenshotPath":"cu-preview:fixture"});
    assert!(clean_terminal(&ok));
    for (field, bad) in [
        ("completed", json!(false)),
        ("steps", json!(0)),
        ("limitReached", json!(true)),
        ("aborted", json!(true)),
        ("error", json!("unknown")),
        ("parentImageCount", json!(1)),
    ] {
        let mut v = ok.clone();
        v[field] = bad;
        assert!(!clean_terminal(&v));
    }
    assert!(!clean_terminal(&json!({"summary":"done"})));
}

struct SpyHarness {
    inner: Arc<dyn Harness>,
    events: Arc<Mutex<Vec<RecordedAgentEvent>>>,
}

impl SpyHarness {
    fn new(inner: Arc<dyn Harness>, events: Arc<Mutex<Vec<RecordedAgentEvent>>>) -> Self {
        Self { inner, events }
    }
}

#[async_trait]
impl Harness for SpyHarness {
    fn id(&self) -> HarnessId {
        self.inner.id()
    }
    fn display_name(&self) -> &str {
        self.inner.display_name()
    }
    fn supports_steering(&self) -> bool {
        self.inner.supports_steering()
    }
    fn steering_mode(&self) -> SteeringMode {
        self.inner.steering_mode()
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        self.inner.reasoning_levels()
    }
    fn installed(&self) -> bool {
        self.inner.installed()
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        self.inner.models().await
    }
    async fn commands(&self) -> Result<Vec<SlashCommand>, HarnessError> {
        self.inner.commands().await
    }
    fn apply_level(&self, chat_id: &str, level: SandboxLevel) -> bool {
        self.inner.apply_level(chat_id, level)
    }
    fn set_fast_mode(&self, chat_id: &str, enabled: bool) -> bool {
        self.inner.set_fast_mode(chat_id, enabled)
    }
    fn pending_fast_mode(&self, chat_id: &str) -> Option<bool> {
        self.inner.pending_fast_mode(chat_id)
    }
    fn has_background_activity(&self, chat_id: &str) -> bool {
        self.inner.has_background_activity(chat_id)
    }
    fn invalidate_discovery(&self) {
        self.inner.invalidate_discovery();
    }
    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let is_subrunner = matches!(controls.host.profile, RunProfile::DesktopSubRunner(_));
        support::capture_desktop_grant(&controls.host);
        let log = Arc::clone(&self.events);
        let inner_stream = self.inner.run(request, controls).await?;
        let wrapped = inner_stream.map(move |item| {
            if let Ok(ev) = &item {
                log.lock().unwrap().push(RecordedAgentEvent {
                    is_subrunner,
                    event: ev.clone(),
                });
            }
            item
        });
        Ok(Box::pin(wrapped))
    }
}

#[derive(Debug)]
struct Layer3Metrics {
    harness: HarnessId,
    model: String,
    wall_ms: u64,
    steps: u64,
    tool_errors: usize,
    hook_denials: usize,
    bash_or_osascript_calls: usize,
    agy_step_media_reads: usize,
    warm_reused: bool,
    warm_wall_ms: u64,
    frontmost_preserved: bool,
    cursor_drift_px: f64,
    decoy_clicks: u32,
    decoy_keys: u32,
    plain_text: String,
    submit_count: u32,
}

fn is_bash_or_osascript_call(call: &ToolCall) -> bool {
    match call {
        ToolCall::Exec { .. } => true,
        ToolCall::Mcp { tool, input, .. } => {
            let lower = tool.to_ascii_lowercase();
            lower == "bash"
                || lower.contains("osascript")
                || lower.contains("run_command")
                || input
                    .as_ref()
                    .is_some_and(|v| v.to_string().to_ascii_lowercase().contains("osascript"))
        }
        ToolCall::Unknown { name, input } => {
            let lower = name.to_ascii_lowercase();
            lower == "bash"
                || lower.contains("osascript")
                || lower.contains("run_command")
                || input
                    .as_ref()
                    .is_some_and(|v| v.to_string().to_ascii_lowercase().contains("osascript"))
        }
        _ => false,
    }
}

fn desktop_tool_name(call: &ToolCall) -> Option<&str> {
    match call {
        ToolCall::Unknown { name, .. } if name.starts_with("desktop_") => Some(name.as_str()),
        ToolCall::Mcp { tool, .. } if tool.starts_with("desktop_") => Some(tool.as_str()),
        _ => None,
    }
}

fn is_agy_step_media_read(call: &ToolCall) -> bool {
    match call {
        ToolCall::ReadFile { path } => {
            path.contains(".system_generated/steps/") && path.contains("media_")
        }
        _ => false,
    }
}

fn assert_world_bolded_in_state(state: &TargetState) {
    assert!(
        state.plain_text.contains("Hello World"),
        "CuTestTarget plainText must contain 'Hello World', got {:?} (runs={:?})",
        state.plain_text,
        state.runs
    );
    // Check character-level bold coverage for the "World" slice inside "Hello World".
    let mut bold_chars = Vec::new();
    let mut chars_all = Vec::new();
    for run in &state.runs {
        for ch in run.text.chars() {
            chars_all.push(ch);
            bold_chars.push(run.bold);
        }
    }
    let full: String = chars_all.iter().collect();
    let start_byte = full.find("Hello World").expect("Hello World present");
    let start_char = full[..start_byte].chars().count();
    let hello_range = start_char..(start_char + "Hello".chars().count());
    let world_start = start_char + "Hello ".chars().count();
    let world_range = world_start..(world_start + "World".chars().count());

    assert!(
        world_range.clone().all(|i| bold_chars[i]),
        "every character of 'World' must be bold; runs={:?}",
        state.runs
    );
    assert!(
        hello_range.clone().all(|i| !bold_chars[i]),
        "'Hello' should not be bold; runs={:?}",
        state.runs
    );
}

async fn run_layer3_for_harness(
    bundle: &CuTestTargetBundle,
    runtime_dir: &Path,
    harness_id: HarnessId,
    model: &str,
    allow_auth_skip: bool,
) -> Option<Layer3Metrics> {
    let backend = Arc::new(NativeDesktopBackend::new());
    require_live_tcc(&backend);

    let target = CuTestTargetGuard::spawn(bundle, true, false);
    let initial = target.wait_ready(false).await;

    // Keep CuDecoyFrontApp active directly IN FRONT OF & FULLY OCCLUDING CuTestTarget
    // throughout the entire real-LLM Layer 3 run!
    let decoy =
        CuDecoyFrontGuard::spawn_occluding(bundle, initial.window_bounds, initial.window_id);
    let decoy_initial = decoy.wait_ready_and_frontmost(&backend).await;
    let decoy_pid = decoy_initial.pid;
    let cursor_before = backend
        .current_cursor_position()
        .expect("query cursor before Layer 3")
        .expect("cursor position present");

    let engine_dir = tempfile::Builder::new()
        .prefix("cu-e2e-layer3-engine-")
        .tempdir()
        .expect("create isolated Layer 3 engine dir");
    let data_root = engine_dir.path();
    let agent_dir = data_root.join("pi-runtime/agent");
    let support_dir = data_root.join("pi-runtime/support");
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::create_dir_all(&support_dir).unwrap();

    let uid = unsafe { libc::geteuid() };
    let ipc_hex = uuid::Uuid::new_v4().simple().to_string();
    let agent_socket = PathBuf::from(format!("/tmp/cypher-ipc-{uid}/{ipc_hex}/agent.sock"));
    let socket_str = agent_socket.display().to_string();

    let recorded = Arc::new(Mutex::new(Vec::<RecordedAgentEvent>::new()));
    let reg = HarnessRegistry::new();

    match harness_id {
        HarnessId::Antigravity => {
            let real = Arc::new(
                AgyHarness::new(data_root.to_path_buf())
                    .with_runtime(runtime_dir.to_path_buf(), agent_dir.clone())
                    .with_support_dir(support_dir.clone())
                    .with_engine_bridge(Some(socket_str.clone())),
            );
            assert!(
                real.installed(),
                "Antigravity harness not installed (runtime={}, agy={:?})",
                runtime_dir.display(),
                real.agy_path()
            );
            reg.register(Arc::new(SpyHarness::new(real, Arc::clone(&recorded))));
        }
        HarnessId::ClaudeCode => {
            let real = Arc::new(
                ClaudeHarness::new(data_root.to_path_buf())
                    .with_runtime(runtime_dir.to_path_buf(), agent_dir.clone())
                    .with_support_dir(support_dir.clone())
                    .with_engine_bridge(Some(socket_str.clone())),
            );
            assert!(
                real.installed(),
                "Claude harness not installed (runtime={})",
                runtime_dir.display()
            );
            reg.register(Arc::new(TestHarness::new(
                HarnessId::Pi,
                "PiPlaceholderForClaudeRoute",
                |_, _| {
                    Err(HarnessError::Unsupported(
                        "unexpected Pi fallback for claude-bridge model".into(),
                    ))
                },
            )));
            reg.register(Arc::new(SpyHarness::new(real, Arc::clone(&recorded))));
        }
        other => panic!("unsupported Layer 3 harness {other:?}"),
    }

    let core = Arc::new(
        EngineCore::assemble_with_desktop(
            data_root,
            Arc::new(reg),
            harness_id,
            None,
            DesktopHostConfig::headless()
                .with_local_desktop_mode(true)
                .with_backend(backend.clone())
                .with_host_pid(std::process::id())
                .with_idle_timeout(Duration::from_secs(60)),
        )
        .expect("assemble Layer 3 EngineCore"),
    );

    let ipc_task = serve_ipc(&agent_socket, core.agent_rpc_service())
        .await
        .expect("bind isolated Layer 3 AgentRpc IPC socket");

    let client = memory_client(core.rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    let (parent_harness, parent_model) = match harness_id {
        HarnessId::ClaudeCode => (HarnessId::Pi, format!("claude-bridge/{model}")),
        other => (other, model.to_string()),
    };

    let chat_id = format!("cu-layer3-{harness_id:?}").to_ascii_lowercase();
    let cu_cfg = ChatComputerUseConfig::dedicated(
        Some(harness_id),
        model.to_string(),
        Some(ReasoningLevel::Low),
    );
    core.workspace
        .create_chat(
            &chat_id,
            None,
            Some(&core.device_id),
            Some(ChatConfig {
                harness: parent_harness,
                model: Some(parent_model.clone()),
                reasoning: Some(ReasoningLevel::Low),
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                computer_use: Some(cu_cfg),
            }),
            Some(data_root.display().to_string()),
        )
        .unwrap();
    core.workspace
        .rename_chat(&chat_id, "Layer 3 Live E2E")
        .unwrap();

    assert_eq!(initial.pid, target.pid);
    let approver = spawn_cu_test_target_approver(Arc::clone(&core), &chat_id, target.pid);
    let (_replay, mut sub) = core.sessions.subscribe(&chat_id, 0).unwrap();

    let prompt =
        "Open CuTestTarget, type 'Hello World' with 'World' bolded, and click the Submit button.";
    let started = Instant::now();
    core.doc_host
        .queue_command(
            &chat_id,
            SessionCommandPayload::Run {
                request: RunRequest {
                    prompt: prompt.to_string(),
                    cwd: data_root.display().to_string(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    model: Some(parent_model.clone()),
                    reasoning: Some(ReasoningLevel::Low),
                    model_options: Default::default(),
                    harness: Some(parent_harness),
                    resume: None,
                    auto_approve: false,
                    attachments: Vec::new(),
                    pending_attachments: Vec::new(),
                    worktree: None,
                },
                message_id: format!("msg-layer3-{harness_id:?}"),
                agent_prompt: None,
            },
        )
        .expect("queue Layer 3 parent turn");

    // Event-driven wait for parent turn completion (zero sleep calls).
    let mut done_status = None;
    let mut done_error = None;
    let mut desktop_run_output: Option<String> = None;
    let mut desktop_run_call_ids: Vec<String> = Vec::new();
    let mut live_progress_updates: Vec<String> = Vec::new();
    let turn_res = tokio::time::timeout(Duration::from_secs(240), async {
        while let Ok(je) = sub.recv().await {
            match je.event {
                AgentEvent::ToolCall { id, call } => {
                    if desktop_tool_name(&call) == Some("desktop_run") {
                        desktop_run_call_ids.push(id);
                    }
                }
                AgentEvent::ToolProgress { id, output } => {
                    if desktop_run_call_ids.contains(&id) {
                        live_progress_updates.push(output);
                    }
                }
                AgentEvent::ToolResult {
                    id,
                    output,
                    is_error,
                    ..
                } => {
                    if desktop_run_call_ids.contains(&id) {
                        assert!(
                            !is_error,
                            "desktop_run tool returned is_error=true: {output:?}"
                        );
                        desktop_run_output = output;
                    }
                }
                AgentEvent::Done { status, error, .. } => {
                    done_status = Some(status);
                    done_error = error;
                    break;
                }
                _ => {}
            }
        }
    })
    .await;
    let wall_ms = started.elapsed().as_millis() as u64;
    let all_events = recorded.lock().unwrap().clone();
    if allow_auth_skip
        && desktop_run_call_ids.is_empty()
        && turn_res.is_ok()
        && done_status == Some(DoneStatus::Errored)
        && done_error.as_deref().is_some_and(auth_unavailable)
    {
        println!("SKIP Layer 3 {harness_id:?}: CLI authentication unavailable");
        let _ = client.stop_desktop_control(None).await;
        approver.abort();
        core.shutdown().await;
        ipc_task.abort();
        if let Some(sock_dir) = agent_socket.parent() {
            let _ = std::fs::remove_dir_all(sock_dir);
        }
        let d_pid = decoy.pid();
        drop(decoy);
        support::wait_for(
            || !pid_is_alive(d_pid),
            "CuDecoyFrontApp exits after auth skip",
        )
        .await;
        let (t_pid, o_pid) = target.tracked_pids();
        drop(target);
        support::wait_for(
            || !pid_is_alive(t_pid),
            "CuTestTarget exits after auth skip",
        )
        .await;
        if let Some(opid) = o_pid {
            support::wait_for(|| !pid_is_alive(opid), "overlay exits after auth skip").await;
        }
        return None;
    }

    assert!(
        turn_res.is_ok(),
        "Layer 3 ({harness_id:?}/{model}) timed out after 240s"
    );
    assert_eq!(
        done_status,
        Some(DoneStatus::Completed),
        "Layer 3 parent turn did not complete cleanly: status={done_status:?} error={done_error:?}"
    );
    assert!(done_error.is_none());
    assert_eq!(
        desktop_run_call_ids.len(),
        1,
        "expected one delegated parent operation"
    );
    assert!(
        all_events.iter().all(clean_event),
        "Layer 3 contains an error or interrupted run"
    );

    // Inspect ALL events recorded across BOTH parent and sub-runner.
    let mut call_map: HashMap<(bool, String), ToolCall> = HashMap::new();
    let mut bash_or_osascript_calls = 0usize;
    let mut tool_errors = 0usize;
    let mut hook_denials = 0usize;
    let mut agy_step_media_reads = 0usize;
    let mut agy_media_read_ids: Vec<String> = Vec::new();
    let mut subrunner_desktop_steps = 0u64;

    for rec in &all_events {
        match &rec.event {
            AgentEvent::ToolCall { id, call } => {
                if is_bash_or_osascript_call(call) {
                    bash_or_osascript_calls += 1;
                    eprintln!(
                        "[Layer 3 VIOLATION] bash/osascript call (sub={}): {call:?}",
                        rec.is_subrunner
                    );
                }
                if rec.is_subrunner {
                    if desktop_tool_name(call).is_some() {
                        subrunner_desktop_steps += 1;
                    }
                    if is_agy_step_media_read(call) {
                        agy_media_read_ids.push(id.clone());
                    }
                }
                call_map.insert((rec.is_subrunner, id.clone()), call.clone());
            }
            AgentEvent::ToolResult {
                id,
                is_error,
                output,
                permission,
                ..
            } => {
                let denied = permission
                    .as_ref()
                    .is_some_and(|p| p.outcome == PermissionOutcome::Denied);
                if denied {
                    hook_denials += 1;
                    eprintln!(
                        "[Layer 3 VIOLATION] hook denial (sub={}, id={id}, call={:?}): output={output:?}",
                        rec.is_subrunner,
                        call_map.get(&(rec.is_subrunner, id.clone()))
                    );
                }
                if *is_error {
                    tool_errors += 1;
                    eprintln!(
                        "[Layer 3 VIOLATION] tool error (sub={}, id={id}, call={:?}): output={output:?}",
                        rec.is_subrunner,
                        call_map.get(&(rec.is_subrunner, id.clone()))
                    );
                }
                if rec.is_subrunner && agy_media_read_ids.contains(id) && !*is_error && !denied {
                    agy_step_media_reads += 1;
                }
            }
            _ => {}
        }
    }

    let desktop_run_json: Value = serde_json::from_str(
        desktop_run_output
            .as_deref()
            .expect("missing structured desktop result"),
    )
    .expect("malformed desktop result");
    assert!(clean_terminal(&desktop_run_json));
    let steps = desktop_run_json["steps"].as_u64().unwrap();
    assert_eq!(steps, subrunner_desktop_steps);
    assert!(
        !live_progress_updates.is_empty(),
        "desktop_run must stream live ToolProgress sub-step updates to parent chat"
    );

    // Read CuTestTarget ground-truth telemetry.
    let final_state = target
        .read_state()
        .expect("read CuTestTarget final telemetry");

    assert_eq!(
        bash_or_osascript_calls, 0,
        "Layer 3 ({harness_id:?}/{model}) must make 0 bash/osascript calls"
    );
    assert_eq!(
        hook_denials, 0,
        "Layer 3 ({harness_id:?}/{model}) must have 0 pre-tool hook denials"
    );
    assert_eq!(
        tool_errors, 0,
        "Layer 3 ({harness_id:?}/{model}) must have 0 tool errors"
    );
    if harness_id == HarnessId::Antigravity {
        assert!(
            agy_step_media_reads >= 1,
            "Layer 3 Antigravity sub-runner must call read_file on .system_generated/steps/*/media_* and be allowed (observed {agy_step_media_reads} allowed reads)"
        );
    }
    assert_world_bolded_in_state(&final_state);
    assert_eq!(final_state.submit_count, 1);
    // Verify occluded-background invariants after the primary real-LLM run!
    let front_after_main = backend.frontmost_pid().unwrap().expect("frontmost pid");
    let cursor_after_main = backend.current_cursor_position().unwrap().unwrap();
    let drift_main = cursor_drift_px(cursor_before, cursor_after_main);
    let decoy_after_main = decoy.read_state().expect("read CuDecoyFrontApp state");
    assert_eq!(
        front_after_main, decoy_pid,
        "Layer 3 ({harness_id:?}/{model}) stole focus from CuDecoyFrontApp ({decoy_pid}) -> {front_after_main}"
    );
    assert!(
        drift_main <= 0.01,
        "Layer 3 ({harness_id:?}/{model}) moved physical cursor by {drift_main:.2}px"
    );
    assert_eq!(
        decoy_after_main.click_count, 0,
        "Layer 3 ({harness_id:?}/{model}) leaked {} click(s) onto CuDecoyFrontApp",
        decoy_after_main.click_count
    );
    assert_eq!(
        decoy_after_main.key_down_count, 0,
        "Layer 3 ({harness_id:?}/{model}) leaked {} keyDown(s) onto CuDecoyFrontApp",
        decoy_after_main.key_down_count
    );
    assert!(
        decoy_after_main.typed_text.is_empty(),
        "Layer 3 ({harness_id:?}/{model}) leaked text onto CuDecoyFrontApp: {:?}",
        decoy_after_main.typed_text
    );

    // ------------------------------------------------------------------------
    // 2nd follow-up desktop_run on the SAME chat proving warmReused == true!
    // ------------------------------------------------------------------------
    let warm_started = Instant::now();
    // A parked root has no RPC authority. Dispatch a real follow-up through the
    // same local interactive parent instead of impersonating it on agent.sock.
    let warm_start_index = recorded.lock().unwrap().len();
    core.doc_host.queue_command(&chat_id, SessionCommandPayload::Run {
        request:RunRequest{
            prompt:"Use desktop_run once to inspect CuTestTarget without changes. Ask it to take a fresh window screenshot and report the current submit count as exactly submit_count=N.".into(),
            cwd:data_root.display().to_string(),sandbox:SandboxLevel::WorkspaceWrite,model:Some(parent_model),
            reasoning:Some(ReasoningLevel::Low),model_options:Default::default(),harness:Some(parent_harness),
            resume:None,auto_approve:false,attachments:vec![],pending_attachments:vec![],worktree:None,
        }, message_id:format!("msg-layer3-warm-{harness_id:?}"), agent_prompt:None,
    }).unwrap();
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let event = sub.recv().await.expect("warm parent stream closed").event;
            if let AgentEvent::Done { status, error, .. } = event {
                assert_eq!(status, DoneStatus::Completed);
                assert!(error.is_none());
                break;
            }
        }
    })
    .await
    .expect("warm parent terminal event");
    let warm_wall_ms = warm_started.elapsed().as_millis() as u64;
    let warm = recorded.lock().unwrap()[warm_start_index..].to_vec();
    assert!(
        warm.iter().all(clean_event),
        "warm run failed, denied or used a shell"
    );
    let root_ids: Vec<_> = warm
        .iter()
        .filter_map(|rec| match &rec.event {
            AgentEvent::ToolCall { id, call }
                if !rec.is_subrunner && desktop_tool_name(call) == Some("desktop_run") =>
            {
                Some(id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(root_ids.len(), 1);
    let warm_json: Value = warm
        .iter()
        .find_map(|rec| match &rec.event {
            AgentEvent::ToolResult {
                id,
                output: Some(output),
                is_error: false,
                ..
            } if !rec.is_subrunner && id == root_ids[0] => serde_json::from_str(output).ok(),
            _ => None,
        })
        .expect("missing structured warm result");
    assert!(clean_terminal(&warm_json));
    assert_eq!(warm_json["parentImageCount"], 0);
    assert_eq!(
        warm_json["summary"].as_str().map(str::trim),
        Some("submit_count=1")
    );
    assert_eq!(target.read_state().unwrap().submit_count, 1);
    assert!(warm.iter().any(|rec|rec.is_subrunner && matches!(&rec.event,AgentEvent::ToolCall{call,..} if desktop_tool_name(call).is_some())));
    let warm_reused = warm_json["timing"]["warmReused"].as_bool().unwrap_or(false);
    assert!(
        warm_reused,
        "2nd desktop_run on the same chat must reuse parked warm sub-runner (warmReused=true), got: {warm_json}"
    );

    let front_after_warm = backend.frontmost_pid().unwrap().expect("frontmost pid");
    let cursor_after_warm = backend.current_cursor_position().unwrap().unwrap();
    let total_cursor_drift = cursor_drift_px(cursor_before, cursor_after_warm);
    let decoy_final = decoy
        .read_state()
        .expect("read final CuDecoyFrontApp state");
    let frontmost_preserved = front_after_main == decoy_pid && front_after_warm == decoy_pid;
    assert!(
        frontmost_preserved,
        "Layer 3 warm follow-up must keep CuDecoyFrontApp ({decoy_pid}) frontmost (got {front_after_warm})"
    );
    assert!(
        total_cursor_drift <= 0.01,
        "Layer 3 total physical cursor drift {total_cursor_drift:.2}px exceeded 0px budget"
    );
    assert_eq!(decoy_final.click_count, 0);
    assert_eq!(decoy_final.key_down_count, 0);
    assert!(decoy_final.typed_text.is_empty());

    assert_sampled_invariants(&decoy_initial, &decoy_final);
    let metrics = Layer3Metrics {
        harness: harness_id,
        model: model.to_string(),
        wall_ms,
        steps,
        tool_errors,
        hook_denials,
        bash_or_osascript_calls,
        agy_step_media_reads,
        warm_reused,
        warm_wall_ms,
        frontmost_preserved,
        cursor_drift_px: total_cursor_drift,
        decoy_clicks: decoy_final.click_count,
        decoy_keys: decoy_final.key_down_count,
        plain_text: final_state.plain_text,
        submit_count: final_state.submit_count,
    };

    println!(
        "\n=== PASS LAYER 3 OCCLUDED-BACKGROUND FULL-AGENT E2E METRICS ({:?} / {}) ===\n\
         wall_ms={}ms, steps={}, tool_errors={}, hook_denials={}, bash_or_osascript={}\n\
         frontmost_at_checkpoints={}, endpoint_cursor_drift_px={:.2}px, decoy_clicks={}, decoy_keys={}\n\
         agy_step_media_reads={}, live_progress_updates={}, warm_reused={} (2nd call {}ms, images_empty={})\n\
         cu_pid={}, decoy_pid={}, plain_text={:?}, submit_count={}\n\
         ======================================================================",
        metrics.harness,
        metrics.model,
        metrics.wall_ms,
        metrics.steps,
        metrics.tool_errors,
        metrics.hook_denials,
        metrics.bash_or_osascript_calls,
        metrics.frontmost_preserved,
        metrics.cursor_drift_px,
        metrics.decoy_clicks,
        metrics.decoy_keys,
        metrics.agy_step_media_reads,
        live_progress_updates.len(),
        metrics.warm_reused,
        metrics.warm_wall_ms,
        warm_json["parentImageCount"] == 0,
        initial.pid,
        decoy_pid,
        metrics.plain_text,
        metrics.submit_count,
    );

    let _ = client.stop_desktop_control(None).await;
    assert_eq!(
        backend.modifying_keyboard_tap_count().unwrap(),
        0,
        "Layer 3 must leave ZERO modifying keyboard CGEventTaps (0x1c00)"
    );
    approver.abort();
    core.shutdown().await;
    ipc_task.abort();
    if let Some(sock_dir) = agent_socket.parent() {
        let _ = std::fs::remove_dir_all(sock_dir);
    }

    let d_pid = decoy.pid();
    drop(decoy);
    support::wait_for(
        || !pid_is_alive(d_pid),
        "CuDecoyFrontApp exits after Layer 3",
    )
    .await;
    let (t_pid, o_pid) = target.tracked_pids();
    drop(target);
    support::wait_for(|| !pid_is_alive(t_pid), "CuTestTarget exits after Layer 3").await;
    if let Some(opid) = o_pid {
        support::wait_for(|| !pid_is_alive(opid), "overlay helper exits after Layer 3").await;
    }

    Some(metrics)
}

#[tokio::test]
#[ignore = "live real-LLM Computer Use E2E test; run via scripts/test-computer-use-e2e.sh"]
async fn layer3_real_llm_desktop_run_closed_loop() {
    let runtime_dir = PathBuf::from(std::env::var("CYPHER_PI_RUNTIME_DIR").expect(
        "CYPHER_PI_RUNTIME_DIR must point to a fresh staged Computer Use v2 Pi Runtime (never ~/.cypher)",
    ));
    let root = PathBuf::from(std::env::var("CYPHER_CU_RUN_ROOT").expect("use isolated runner"));
    assert_eq!(runtime_dir, root.join("pi-runtime-stage"));
    assert_eq!(runtime_dir.canonicalize().unwrap(), runtime_dir);
    assert!(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("cu-e2e-run-")
    );
    assert!(
        runtime_dir.join("agy-driver/main.mjs").is_file(),
        "staged runtime missing agy-driver/main.mjs at {}",
        runtime_dir.display()
    );
    assert!(
        runtime_dir.join("claude-driver/main.mjs").is_file(),
        "staged runtime missing claude-driver/main.mjs at {}",
        runtime_dir.display()
    );

    let mode = std::env::var("CYPHER_CU_E2E_HARNESS").unwrap_or_else(|_| "all".into());
    let agy_model =
        std::env::var("CYPHER_CU_E2E_AGY_MODEL").unwrap_or_else(|_| "gemini-4-hydrogen".into());
    let claude_model =
        std::env::var("CYPHER_CU_E2E_CLAUDE_MODEL").unwrap_or_else(|_| "claude-haiku-5-5".into());

    let bundle = CuTestTargetBundle::build_fresh();
    let mut ran_any = false;

    if mode == "all" || mode == "agy" {
        let res = run_layer3_for_harness(
            &bundle,
            &runtime_dir,
            HarnessId::Antigravity,
            &agy_model,
            false,
        )
        .await;
        assert!(res.is_some(), "Antigravity Layer 3 run must execute");
        ran_any = true;
    }

    if mode == "all" || mode == "claude" {
        let allow_skip = mode == "all";
        if run_layer3_for_harness(
            &bundle,
            &runtime_dir,
            HarnessId::ClaudeCode,
            &claude_model,
            allow_skip,
        )
        .await
        .is_some()
        {
            ran_any = true;
        }
    }

    assert!(ran_any, "Layer 3 must run at least one real LLM harness");
}
