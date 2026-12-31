//! High-fidelity macOS Computer Use v3 E2E & Regression Runner (Pillar 2 + Pillar 3).
//!
//! Usage:
//!   CYPHER_CU_ISOLATED_DESKTOP=1 cargo run -p cypher-engine --example cu_v3_e2e -- --pillar2
//!   CYPHER_CU_ISOLATED_DESKTOP=1 CYPHER_PI_RUNTIME_DIR=<stage> \
//!     cargo run -p cypher-engine --example cu_v3_e2e -- --pillar3 --harness agy
//!
//! Safety & isolation:
//! - Targets ONLY disposable `CuV3Fixture.app` and `CuDecoyFrontApp.app` compiled into `/tmp`.
//! - Never touches personal apps (Maps, Safari, Notes, etc.), formal Cypher, or Dev instances.
//! - Auto-approvers strictly match ONLY `ai.mvp-lab.cypher.test.CuV3Fixture` and exact child PID.
//! - Verifies system clipboard `changeCount` is unchanged across all text inputs and scenarios.
//! - Initializes AppKit (`NSApplicationLoad`) and pumps `CFRunLoopRunInMode` on the main thread
//!   so real HUD panels and Tier 3 `system_input` execute identically to production `Cypher.app`.

#![allow(clippy::print_stdout, clippy::print_stderr)]

#[cfg(not(target_os = "macos"))]
fn main() {
    panic!("cu_v3_e2e is macOS only");
}

#[cfg(target_os = "macos")]
fn main() {
    runner::main();
}

#[cfg(target_os = "macos")]
mod runner {
    use std::ffi::c_void;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use cypher_desktop_control::{
        AccessPolicy, CancellationToken, DesktopAction, DesktopBackend, DesktopError,
        DesktopTarget, FocusMode, ImageFormat, MouseButton, NativeDesktopBackend, Rect,
        ScreenshotRequest, ScreenshotTarget, SurfaceKind, approved_operation,
    };
    use cypher_doc::SessionCommandPayload;
    use cypher_engine::{
        DesktopController, DesktopHostConfig, EngineCore, HarnessRegistry, serve_ipc,
    };
    use cypher_harness::{
        Harness, HarnessError, RunControls, RunProfile, agy::AgyHarness, claude::ClaudeHarness,
    };
    use cypher_proto::{
        AgentEvent, CU_ALLOW_SESSION_ACK, CU_ALLOW_SESSION_OPTION, CU_BACKGROUND_OPTION,
        CU_CONTINUE_ACK, CU_DENY_OPTION, CU_RESUME_PREFIX, ChatComputerUseConfig, ChatConfig,
        ComputerUseSettings, DoneStatus, HarnessId, Model, PermissionOutcome, ReasoningLevel,
        RunRequest, SandboxLevel, SlashCommand, SteeringMode, ToolCall, UserInputAnswer,
        UserInputQuestion,
    };
    use cypher_rpc::{RpcClient, memory_client, methods};
    use futures::StreamExt;
    use futures::stream::BoxStream;
    use serde::Deserialize;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    const FIXTURE_NAME: &str = "CuV3Fixture";
    const FIXTURE_BUNDLE: &str = "ai.mvp-lab.cypher.test.CuV3Fixture";
    const DECOY_NAME: &str = "CuDecoyFrontApp";
    const DECOY_BUNDLE: &str = "ai.mvp-lab.cypher.test.CuDecoyFrontApp";

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        fn NSApplicationLoad() -> bool;
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source: bool) -> i32;
        fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
        fn CGEventSourceFlagsState(state: i32) -> u64;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXUIElementCreateApplication(pid: i32) -> *const c_void;
        fn AXUIElementSetMessagingTimeout(element: *const c_void, timeout: f32) -> i32;
        fn AXUIElementCopyAttributeValue(
            element: *const c_void,
            attribute: *const c_void,
            value: *mut *const c_void,
        ) -> i32;
        fn CFRelease(cf: *const c_void);
        fn CFArrayGetCount(array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(array: *const c_void, idx: isize) -> *const c_void;
        fn CFGetTypeID(cf: *const c_void) -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn AXUIElementGetTypeID() -> usize;
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const i8,
            encoding: u32,
        ) -> *const c_void;
    }

    fn count_raw_ax_nodes_for_pid(pid: u32, max_nodes: usize) -> (usize, usize) {
        unsafe {
            let app = AXUIElementCreateApplication(pid as i32);
            if app.is_null() {
                return (0, 0);
            }
            let _ = AXUIElementSetMessagingTimeout(app, 0.5);
            let k_windows = CFStringCreateWithCString(
                std::ptr::null(),
                c"AXWindows".as_ptr(),
                0x0800_0100, // kCFStringEncodingUTF8
            );
            let k_children =
                CFStringCreateWithCString(std::ptr::null(), c"AXChildren".as_ptr(), 0x0800_0100);
            let mut wins_ref: *const c_void = std::ptr::null();
            let err = AXUIElementCopyAttributeValue(app, k_windows, &mut wins_ref);
            let mut total = 0usize;
            let mut max_depth = 0usize;
            if err == 0 && !wins_ref.is_null() && CFGetTypeID(wins_ref) == CFArrayGetTypeID() {
                let n = CFArrayGetCount(wins_ref);
                for wi in 0..n {
                    let win = CFArrayGetValueAtIndex(wins_ref, wi);
                    let deadline = Instant::now() + Duration::from_secs(3);
                    let mut w_total = 0usize;
                    let mut w_depth = 0usize;
                    walk_ax_count(
                        win,
                        k_children,
                        0,
                        deadline,
                        max_nodes,
                        &mut w_total,
                        &mut w_depth,
                    );
                    if w_total > total {
                        total = w_total;
                        max_depth = w_depth;
                    }
                }
            }
            if !wins_ref.is_null() {
                CFRelease(wins_ref);
            }
            CFRelease(k_windows);
            CFRelease(k_children);
            CFRelease(app);
            (total, max_depth)
        }
    }

    unsafe fn walk_ax_count(
        elem: *const c_void,
        k_children: *const c_void,
        depth: usize,
        deadline: Instant,
        max_nodes: usize,
        total: &mut usize,
        max_depth: &mut usize,
    ) {
        if elem.is_null() || *total >= max_nodes || depth > 48 || Instant::now() >= deadline {
            return;
        }
        *total += 1;
        if depth > *max_depth {
            *max_depth = depth;
        }
        unsafe {
            let _ = AXUIElementSetMessagingTimeout(elem, 0.25);
            let mut children_ref: *const c_void = std::ptr::null();
            let err = AXUIElementCopyAttributeValue(elem, k_children, &mut children_ref);
            if err != 0 || children_ref.is_null() {
                if !children_ref.is_null() {
                    CFRelease(children_ref);
                }
                return;
            }
            if CFGetTypeID(children_ref) == CFArrayGetTypeID() {
                let count = CFArrayGetCount(children_ref);
                let ax_type = AXUIElementGetTypeID();
                for i in 0..count {
                    if *total >= max_nodes || Instant::now() >= deadline {
                        break;
                    }
                    let child = CFArrayGetValueAtIndex(children_ref, i);
                    if !child.is_null() && CFGetTypeID(child) == ax_type {
                        walk_ax_count(
                            child,
                            k_children,
                            depth + 1,
                            deadline,
                            max_nodes,
                            total,
                            max_depth,
                        );
                    }
                }
            }
            CFRelease(children_ref);
        }
    }

    #[derive(Debug, Clone, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct DomState {
        web_submit_count: u32,
        textarea_value: String,
        active_element_id: String,
        canvas_frames: u32,
        canvas_clicks: u32,
        drag_moves: u32,
        drag_held: bool,
        drag_delta_x: f64,
        drag_delta_y: f64,
        scroll_top: f64,
        wheel_events: u32,
        #[allow(dead_code)]
        dom_hotkeys: Vec<String>,
        untrusted_events: u32,
    }

    #[derive(Debug, Clone, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FixtureState {
        pid: u32,
        #[allow(dead_code)]
        window_id: u32,
        secondary_window_id: u32,
        sheet_window_id: u32,
        #[allow(dead_code)]
        sheet_kind: String,
        ordinary_sheet_open: bool,
        ordinary_sheet_applied: u32,
        permission_sheet_open: bool,
        permission_sheet_clicks: u32,
        window_bounds: Rect,
        #[allow(dead_code)]
        secondary_window_bounds: Option<Rect>,
        #[allow(dead_code)]
        sheet_bounds: Option<Rect>,
        sheet_apply_button_bounds: Option<Rect>,
        native_button_bounds: Rect,
        native_editor_bounds: Rect,
        secure_field_bounds: Rect,
        #[allow(dead_code)]
        web_view_bounds: Rect,
        secondary_button_bounds: Option<Rect>,
        web_submit_bounds: Option<Rect>,
        web_textarea_bounds: Option<Rect>,
        web_canvas_bounds: Option<Rect>,
        web_scroll_box_bounds: Option<Rect>,
        native_clicks: u32,
        secondary_clicks: u32,
        menu_action_count: u32,
        native_text: String,
        secure_field_text: String,
        secure_field_clicks: u32,
        app_hotkeys_received: Vec<String>,
        is_active: bool,
        main_window_is_key: bool,
        secondary_window_is_key: bool,
        last_command_seq: u32,
        pasteboard_change_count: i64,
        dom: DomState,
    }

    #[derive(Debug, Clone, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct DecoyState {
        pid: u32,
        #[allow(dead_code)]
        window_id: u32,
        click_count: u32,
        key_down_count: u32,
        typed_text: String,
        is_active: bool,
        resignations: u32,
        samples: u64,
    }

    struct Bundles {
        _tmp: TempDir,
        fixture_exec: PathBuf,
        decoy_exec: PathBuf,
    }

    impl Bundles {
        fn build() -> Self {
            let tmp = tempfile::Builder::new()
                .prefix("cu-v3-bundles-")
                .tempdir()
                .expect("create bundle tempdir");
            let root = tmp.path();
            let modcache = root.join("modcache");
            fs::create_dir_all(&modcache).unwrap();

            let build_app = |name: &str, bundle: &str, src_rel: &str, frameworks: &[&str]| {
                let contents = root.join(format!("{name}.app/Contents"));
                let macos = contents.join("MacOS");
                fs::create_dir_all(&macos).unwrap();
                let plist = format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleDisplayName</key><string>{name}</string>
  <key>CFBundleExecutable</key><string>{name}</string>
  <key>CFBundleIdentifier</key><string>{bundle}</string>
  <key>CFBundleName</key><string>{name}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSUIElement</key><false/>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>"#
                );
                fs::write(contents.join("Info.plist"), plist).unwrap();
                let src = Path::new(env!("CARGO_MANIFEST_DIR")).join(src_rel);
                assert!(src.is_file(), "missing {}", src.display());
                let exe = macos.join(name);
                let mut cmd = Command::new("xcrun");
                cmd.args(["swiftc", "-Onone", "-module-cache-path"])
                    .arg(&modcache);
                for fw in frameworks {
                    cmd.args(["-framework", fw]);
                }
                let st = cmd
                    .arg(&src)
                    .arg("-o")
                    .arg(&exe)
                    .status()
                    .expect("invoke swiftc");
                assert!(st.success(), "swiftc failed for {name}");
                exe
            };

            let fixture_exec = build_app(
                FIXTURE_NAME,
                FIXTURE_BUNDLE,
                "../../scripts/cu-e2e/CuV3Fixture.swift",
                &["AppKit", "CoreGraphics", "WebKit"],
            );
            let decoy_exec = build_app(
                DECOY_NAME,
                DECOY_BUNDLE,
                "../../scripts/cu-e2e/CuDecoyFrontApp.swift",
                &["AppKit", "CoreGraphics"],
            );
            Self {
                _tmp: tmp,
                fixture_exec,
                decoy_exec,
            }
        }
    }

    struct FixtureGuard {
        _dir: TempDir,
        state_file: PathBuf,
        command_file: PathBuf,
        child: Child,
        pid: u32,
        seq: AtomicUsize,
    }

    impl FixtureGuard {
        fn spawn(
            bundles: &Bundles,
            multi_window: bool,
            start_unfocused: bool,
            initial_sheet: Option<&str>,
        ) -> Self {
            let dir = tempfile::Builder::new()
                .prefix("cu-v3-fixture-run-")
                .tempdir()
                .unwrap();
            let state_file = dir.path().join("state.json");
            let command_file = dir.path().join("command.txt");
            let mut cmd = Command::new(&bundles.fixture_exec);
            cmd.arg("--state-file")
                .arg(&state_file)
                .arg("--command-file")
                .arg(&command_file)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if multi_window {
                cmd.arg("--multi-window");
            }
            if start_unfocused {
                cmd.arg("--start-unfocused");
            }
            if let Some(sheet) = initial_sheet {
                cmd.arg("--initial-sheet").arg(sheet);
            }
            let child = cmd.spawn().expect("spawn CuV3Fixture");
            let pid = child.id();
            Self {
                _dir: dir,
                state_file,
                command_file,
                child,
                pid,
                seq: AtomicUsize::new(0),
            }
        }

        fn read_state(&self) -> Option<FixtureState> {
            let raw = fs::read_to_string(&self.state_file).ok()?;
            let st: FixtureState = serde_json::from_str(&raw).ok()?;
            (st.pid == self.pid).then_some(st)
        }

        async fn send_cmd(&self, cmd: &str) -> FixtureState {
            let next = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
            let tmp = self.command_file.with_extension("tmp");
            fs::write(&tmp, format!("{next}:{cmd}")).unwrap();
            fs::rename(&tmp, &self.command_file).unwrap();
            self.wait_until(&format!("cmd {cmd} applied"), |st| {
                st.last_command_seq >= next as u32
            })
            .await
        }

        async fn wait_until(
            &self,
            label: &str,
            pred: impl Fn(&FixtureState) -> bool,
        ) -> FixtureState {
            let start = Instant::now();
            loop {
                if let Some(st) = self.read_state()
                    && pred(&st)
                {
                    return st;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(12),
                    "timeout waiting for fixture condition: {label}; last={:?}",
                    self.read_state()
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }

    impl Drop for FixtureGuard {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    struct DecoyGuard {
        _dir: TempDir,
        state_file: PathBuf,
        child: Child,
        pid: u32,
    }

    impl DecoyGuard {
        fn spawn(bundles: &Bundles, rect: Rect, target_wid: u32) -> Self {
            let dir = tempfile::Builder::new()
                .prefix("cu-v3-decoy-run-")
                .tempdir()
                .unwrap();
            let state_file = dir.path().join("decoy.json");
            let child = Command::new(&bundles.decoy_exec)
                .arg("--target-window")
                .arg(target_wid.to_string())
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
                _dir: dir,
                state_file,
                child,
                pid,
            }
        }

        fn read_state(&self) -> Option<DecoyState> {
            let raw = fs::read_to_string(&self.state_file).ok()?;
            let st: DecoyState = serde_json::from_str(&raw).ok()?;
            (st.pid == self.pid).then_some(st)
        }

        async fn wait_frontmost(&self, backend: &NativeDesktopBackend) -> DecoyState {
            let start = Instant::now();
            loop {
                if let Some(st) = self.read_state()
                    && st.is_active
                    && st.samples > 0
                    && backend.frontmost_pid().ok().flatten() == Some(self.pid)
                {
                    return st;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "timeout waiting for CuDecoyFrontApp frontmost"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }

    impl Drop for DecoyGuard {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn pid_is_alive(pid: u32) -> bool {
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    async fn wait_pid_dead(pid: u32, label: &str) {
        let start = Instant::now();
        while pid_is_alive(pid) {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "{label} (pid={pid}) did not exit"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn center_of(r: Rect) -> (f64, f64) {
        (r.x + r.width * 0.5, r.y + r.height * 0.5)
    }

    fn make_session_approver(
        expected_pid: u32,
        ack_label: &'static str,
        approvals_count: Arc<AtomicUsize>,
    ) -> cypher_engine::computer_use::ApprovalBridge {
        Arc::new(move |_chat, qs| {
            assert_eq!(qs.len(), 1);
            let q = &qs[0];
            let allowed = q.id.starts_with("computer-use-app-")
                && q.permission
                    .as_ref()
                    .and_then(|p| p.card.as_ref())
                    .is_some_and(|card| {
                        matches!(
                            card.targets.as_slice(),
                            [t] if t.kind == "app"
                                && t.value == FIXTURE_BUNDLE
                                && t.mark.as_deref() == Some(format!("pid:{expected_pid}").as_str())
                        )
                    });
            let (tx, rx) = tokio::sync::oneshot::channel();
            let label = if allowed {
                approvals_count.fetch_add(1, Ordering::SeqCst);
                ack_label
            } else {
                println!(
                    "[approver DENY] id={} header={:?} q={:?}",
                    q.id, q.header, q.question
                );
                CU_DENY_OPTION
            };
            let _ = tx.send(vec![UserInputAnswer {
                question_id: q.id.clone(),
                labels: vec![label.to_string()],
            }]);
            Ok(rx)
        })
    }

    // =========================================================================
    // PILLAR 2: High-Fidelity 11-Scenario Disposable Fixture Regression Suite
    // =========================================================================
    async fn run_pillar2(bundles: &Bundles) {
        println!("\n============================================================");
        println!("PILLAR 2: High-Fidelity 11-Scenario Disposable Fixture Suite");
        println!("============================================================");

        let backend = Arc::new(NativeDesktopBackend::new());
        let tcc = backend.tcc_status().expect("query TCC");
        assert!(
            tcc.all_granted(),
            "TCC grants required (got macos14={} ax={} sr={})",
            tcc.macos_supported,
            tcc.accessibility,
            tcc.screen_recording
        );

        let fixture = FixtureGuard::spawn(bundles, true, true, None);
        let init = fixture
            .wait_until("CuV3Fixture main+secondary+WebKit ready", |st| {
                st.window_id != 0
                    && st.secondary_window_id != 0
                    && st.web_submit_bounds.is_some()
                    && st.web_textarea_bounds.is_some()
                    && st.web_canvas_bounds.is_some()
                    && st.web_scroll_box_bounds.is_some()
                    && st.dom.canvas_frames >= 5
            })
            .await;

        let clipboard_start = init.pasteboard_change_count;
        println!(
            "Fixture ready: pid={} main_wid={} sec_wid={} clipboard_changeCount={}",
            init.pid, init.window_id, init.secondary_window_id, clipboard_start
        );

        // Spawn foreground occluding decoy for initial occluded tests.
        let decoy = DecoyGuard::spawn(bundles, init.window_bounds, init.window_id);
        let _decoy_st = decoy.wait_frontmost(&backend).await;
        println!("Decoy ready & frontmost: pid={}", decoy.pid);

        let tmp_engine = tempfile::Builder::new()
            .prefix("cu-v3-p2-engine-")
            .tempdir()
            .unwrap();
        let ctrl = DesktopController::new(
            tmp_engine.path(),
            DesktopHostConfig::local_desktop().with_backend(backend.clone()),
        );
        ctrl.set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
        let approval_count = Arc::new(AtomicUsize::new(0));
        ctrl.set_approval_bridge(Some(make_session_approver(
            fixture.pid,
            CU_ALLOW_SESSION_ACK,
            Arc::clone(&approval_count),
        )));

        // ---------------------------------------------------------------------
        // Scenario 1: >1,000 AX nodes (resolve_surface, inspect_ui, window_info,
        //             bg click, and Tier 3 system fallback all pass cleanly!)
        // ---------------------------------------------------------------------
        let (raw_ax_nodes, raw_ax_depth) = count_raw_ax_nodes_for_pid(fixture.pid, 3000);
        println!(
            "[Scenario 1] Raw AX tree measured: nodes={raw_ax_nodes}, max_depth={raw_ax_depth}"
        );
        assert!(
            raw_ax_nodes > 1000,
            "Fixture must have >1,000 real AX nodes, got {raw_ax_nodes}"
        );
        assert!(
            raw_ax_depth >= 25,
            "Fixture must exceed legacy depth-24 cap, got {raw_ax_depth}"
        );

        let policy = AccessPolicy::current_process();
        let resolved_win = backend
            .resolve_window(init.window_id, &policy)
            .expect("resolve_window must succeed on >1000-node window");
        assert_eq!(resolved_win.window_id, init.window_id);
        let cancel = CancellationToken::new();
        let surf = backend
            .resolve_surface(&resolved_win, &policy, &cancel)
            .expect("resolve_surface must not hit [surface.unverified] on >1000-node window")
            .expect("surface present");
        assert_eq!(surf.kind, SurfaceKind::Window);
        assert!(surf.decision.is_none());

        // Inspect UI through DesktopController (also triggers 1-time session approval)
        let chat = "p2-main";
        let inspect_reply = ctrl
            .execute_tool(
                chat,
                "desktop_inspect_ui",
                json!({ "windowId": init.window_id }),
                None,
            )
            .await
            .expect("desktop_inspect_ui must succeed on >1000-node window");
        assert!(!inspect_reply.is_error);
        let ins_json: Value = serde_json::from_str(&inspect_reply.text).unwrap();
        assert!(
            ins_json["nodeCount"].as_u64().unwrap_or(0) > 0,
            "inspect_ui returned 0 nodes"
        );

        // Background click on native "Native Action" button while decoy stays frontmost!
        let (nb_x, nb_y) = center_of(init.native_button_bounds);
        let bg_click_reply = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": { "type": "click", "x": nb_x, "y": nb_y }
                }),
                None,
            )
            .await
            .expect("bg click on >1000-node window must succeed");
        assert!(!bg_click_reply.is_error);
        let st_after_bg = fixture
            .wait_until("nativeClicks == 1", |s| s.native_clicks == 1)
            .await;
        assert_eq!(st_after_bg.native_clicks, 1);

        // Tier 3 system fallback click on WebView "Submit Task" button (continuously animating canvas!)
        let web_submit = st_after_bg.web_submit_bounds.unwrap();
        let (ws_x, ws_y) = center_of(web_submit);
        let sys_click_reply = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": { "type": "click", "x": ws_x, "y": ws_y }
                }),
                None,
            )
            .await
            .expect("Tier 3 click on WebView inside >1000-node window must succeed");
        assert!(!sys_click_reply.is_error);
        let sys_click_json: Value = serde_json::from_str(&sys_click_reply.text).unwrap();
        assert_eq!(
            sys_click_json["deliveryRoute"], "system_input",
            "unexpected sys_click_reply: {}",
            sys_click_reply.text
        );
        let st_after_web = fixture
            .wait_until("webSubmitCount == 1", |s| s.dom.web_submit_count == 1)
            .await;
        println!(
            "PASS [Scenario 1]: >1000 AX nodes ({raw_ax_nodes} nodes, depth {raw_ax_depth}), resolve_surface/inspect_ui/bg_click/tier3_click all clean"
        );

        // ---------------------------------------------------------------------
        // Scenario 2 (Real blinking text caret) & Scenario 3 (Live animating Canvas)
        // ---------------------------------------------------------------------
        let frames_before = st_after_web.dom.canvas_frames;
        let ta_bounds = st_after_web.web_textarea_bounds.unwrap();
        let (ta_x, ta_y) = center_of(ta_bounds);
        let focus_ta = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": { "type": "click", "x": ta_x, "y": ta_y }
                }),
                None,
            )
            .await
            .expect("click on blinking-caret textarea must succeed");
        assert!(!focus_ta.is_error);
        let st_ta = fixture
            .wait_until("textarea focused & canvas still animating", |s| {
                s.dom.active_element_id == "notes" && s.dom.canvas_frames > frames_before + 3
            })
            .await;

        // Click on the continuously animating canvas while textarea caret is blinking!
        let canvas_bounds = st_ta.web_canvas_bounds.unwrap();
        let (cv_x, cv_y) = center_of(canvas_bounds);
        let click_canvas = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": { "type": "click", "x": cv_x, "y": cv_y }
                }),
                None,
            )
            .await
            .expect("system click on continuously animating canvas must succeed");
        assert!(!click_canvas.is_error);
        let st_cv = fixture
            .wait_until("canvasClicks >= 1", |s| s.dom.canvas_clicks >= 1)
            .await;
        println!(
            "PASS [Scenarios 2 & 3]: Real blinking caret + live animating canvas (frames {} -> {}, canvasClicks={})",
            frames_before, st_cv.dom.canvas_frames, st_cv.dom.canvas_clicks
        );

        // ---------------------------------------------------------------------
        // Scenario 5: Chinese + English + multiline text input + ZERO clipboard pollution!
        // ---------------------------------------------------------------------
        let pb_before_text = st_cv.pasteboard_change_count;
        // Re-click blinking-caret textarea, then type multiline Chinese+English text!
        ctrl.execute_tool(
            chat,
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                "action": { "type": "click", "x": ta_x, "y": ta_y }
            }),
            None,
        )
        .await
        .unwrap();
        fixture
            .wait_until("textarea re-focused", |s| {
                s.dom.active_element_id == "notes"
            })
            .await;

        let multiline_text = "你好世界\nLine 2 — CU v3";
        let type_reply = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "action": { "type": "type_text", "text": multiline_text }
                }),
                None,
            )
            .await
            .expect("multiline Unicode type_text must succeed");
        assert!(!type_reply.is_error);
        let st_typed = fixture
            .wait_until("exact multiline Unicode text received in textarea", |s| {
                s.dom.textarea_value == multiline_text
            })
            .await;
        assert_eq!(st_typed.dom.textarea_value, multiline_text);
        assert_eq!(
            st_typed.pasteboard_change_count, pb_before_text,
            "Clipboard changeCount mutated during Unicode multiline type_text! before={} after={}",
            pb_before_text, st_typed.pasteboard_change_count
        );
        // Also verify native AppKit NSTextView multiline Unicode receipt & zero clipboard mutation!
        let (ned_x, ned_y) = center_of(st_typed.native_editor_bounds);
        ctrl.execute_tool(
            chat,
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                "action": { "type": "click", "x": ned_x, "y": ned_y }
            }),
            None,
        )
        .await
        .expect("click native editor");
        let native_multiline = "背景中文\nNative Line 2";
        ctrl.execute_tool(
            chat,
            "desktop_act",
            json!({ "action": { "type": "type_text", "text": native_multiline } }),
            None,
        )
        .await
        .expect("type multiline Unicode into native NSTextView");
        let st_native_typed = fixture
            .wait_until(
                "exact multiline Unicode received in native NSTextView",
                |s| s.native_text == native_multiline,
            )
            .await;
        assert_eq!(
            st_native_typed.pasteboard_change_count, pb_before_text,
            "Clipboard changeCount mutated during native NSTextView multiline type_text!"
        );
        println!(
            "PASS [Scenario 5]: Multiline Chinese+English text exact receipt (WebKit={:?}, Native={:?}), clipboard changeCount unchanged ({})",
            st_typed.dom.textarea_value,
            st_native_typed.native_text,
            st_native_typed.pasteboard_change_count
        );

        // ---------------------------------------------------------------------
        // Scenario 6: Hotkeys (Cmd+F, Cmd+L, Cmd+A, Return, Esc, arrows)
        //             including when NO AXTextField is focused beforehand!
        // ---------------------------------------------------------------------
        fixture.send_cmd("blur_focus").await;
        fixture.send_cmd("clear_hotkeys").await;
        let expected_hotkeys = [
            "cmd+d", "cmd+f", "cmd+l", "cmd+a", "return", "escape", "left", "right", "up", "down",
        ];
        for spec in expected_hotkeys {
            let hk_reply = ctrl
                .execute_tool(
                    chat,
                    "desktop_act",
                    json!({ "action": { "type": "hotkey", "spec": spec } }),
                    None,
                )
                .await
                .unwrap_or_else(|e| {
                    panic!("hotkey {spec} failed when no AXTextField focused: {e}")
                });
            assert!(
                !hk_reply.is_error,
                "hotkey {spec} returned is_error=true: {}",
                hk_reply.text
            );
        }
        let st_hk = fixture
            .wait_until("all hotkeys received", |s| {
                expected_hotkeys
                    .iter()
                    .all(|k| s.app_hotkeys_received.iter().any(|r| r == k))
            })
            .await;
        assert_eq!(
            backend.modifying_keyboard_tap_count().unwrap(),
            0,
            "zero modifying keyboard taps"
        );
        // Verify synthetic hotkeys left ZERO stuck modifier flags in macOS HIDSystemState!
        let hid_mod_mask: u64 = 0x0002_0000 | 0x0004_0000 | 0x0008_0000 | 0x0010_0000 | 0x0080_0000;
        let hid_flags_after = unsafe {
            CGEventSourceFlagsState(1 /* kCGEventSourceStateHIDSystemState */)
        };
        assert_eq!(
            hid_flags_after & hid_mod_mask,
            0,
            "Tier 3 hotkeys MUST NOT leave modifier flags stuck in HIDSystemState! flags=0x{hid_flags_after:x}"
        );
        println!(
            "PASS [Scenario 6]: All {} hotkeys delivered with NO AXTextField focused: {:?}",
            expected_hotkeys.len(),
            st_hk.app_hotkeys_received
        );

        // ---------------------------------------------------------------------
        // Scenario 7: Smooth drag & scroll with ground-truth delta & offset receipts
        // ---------------------------------------------------------------------
        let cv = st_hk.web_canvas_bounds.unwrap();
        let drag_from_x = cv.x + 50.0;
        let drag_from_y = cv.y + 45.0;
        let drag_to_x = cv.x + 210.0; // +160px
        let drag_to_y = cv.y + 69.0; // +24px
        let drag_reply = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": {
                        "type": "drag",
                        "fromX": drag_from_x,
                        "fromY": drag_from_y,
                        "toX": drag_to_x,
                        "toY": drag_to_y,
                        "durationMs": 320
                    }
                }),
                None,
            )
            .await
            .expect("smooth drag on live canvas must succeed");
        assert!(!drag_reply.is_error);
        let st_drag = fixture
            .wait_until("smooth drag delta receipt", |s| {
                !s.dom.drag_held
                    && s.dom.drag_moves >= 4
                    && (s.dom.drag_delta_x - 160.0).abs() <= 12.0
                    && (s.dom.drag_delta_y - 24.0).abs() <= 12.0
            })
            .await;

        let sb = st_drag.web_scroll_box_bounds.unwrap();
        let (sb_x, sb_y) = center_of(sb);
        let scroll_reply = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": {
                        "type": "scroll",
                        "x": sb_x,
                        "y": sb_y,
                        "deltaX": 0,
                        "deltaY": -260
                    }
                }),
                None,
            )
            .await
            .expect("scroll inside WKWebView scrollBox must succeed");
        assert!(!scroll_reply.is_error);
        let st_scroll = fixture
            .wait_until("scroll offset receipt", |s| {
                s.dom.wheel_events >= 1 && s.dom.scroll_top > 10.0
            })
            .await;
        println!(
            "PASS [Scenario 7]: Smooth drag (moves={}, dx={:.1}, dy={:.1}) & scroll (wheelEvents={}, scrollTop={:.1})",
            st_drag.dom.drag_moves,
            st_drag.dom.drag_delta_x,
            st_drag.dom.drag_delta_y,
            st_scroll.dom.wheel_events,
            st_scroll.dom.scroll_top
        );

        // ---------------------------------------------------------------------
        // Scenario 8: Menu bar ax_menu mutates fixture state
        // ---------------------------------------------------------------------
        let menu_reply = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "action": { "type": "ax_menu", "path": ["Actions", "Mark CU v3 Verified"] }
                }),
                None,
            )
            .await
            .expect("ax_menu must succeed");
        assert!(!menu_reply.is_error);
        let st_menu = fixture
            .wait_until("menuActionCount == 1", |s| s.menu_action_count == 1)
            .await;
        println!(
            "PASS [Scenario 8]: ax_menu Actions -> Mark CU v3 Verified triggered (menuActionCount={})",
            st_menu.menu_action_count
        );

        // ---------------------------------------------------------------------
        // Scenario 4: Multi-window app (2+ visible windows):
        //   - open_app auto-binds preferredWindowId and lists other visibleWindowIds
        //   - Tier 3 system_activate raises the SPECIFIC bound window & executes in SAME step!
        // ---------------------------------------------------------------------
        let open_reply = ctrl
            .execute_tool(
                chat,
                "desktop_windows",
                json!({
                    "action": "open_app",
                    "bundleId": FIXTURE_BUNDLE,
                    "appName": FIXTURE_NAME,
                    "observe": false
                }),
                None,
            )
            .await
            .expect("open_app on multi-window app must succeed without failing on 2+ windows");
        assert!(!open_reply.is_error);
        let open_json: Value = serde_json::from_str(&open_reply.text).unwrap();
        assert_eq!(
            open_json["windowStatus"], "bound",
            "open_app must auto-bind: {open_json}"
        );
        let bound_wid = open_json["window"]["windowId"].as_u64().unwrap_or(0) as u32;
        let visible_wids: Vec<u32> = open_json["visibleWindowIds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_u64().map(|n| n as u32))
            .collect();
        assert!(
            bound_wid == init.window_id || bound_wid == init.secondary_window_id,
            "open_app must auto-bind preferred window, got {open_json}"
        );
        assert!(
            visible_wids.contains(&init.window_id)
                && visible_wids.contains(&init.secondary_window_id),
            "open_app must list all visibleWindowIds, got {visible_wids:?}"
        );
        let pref_wid = bound_wid;

        // Ensure Main window is key, then bind Secondary window and run Tier 3 drag/click on Secondary!
        fixture.send_cmd("focus_main_window").await;
        fixture
            .wait_until("main window is key before multi-window Tier 3 test", |s| {
                s.main_window_is_key
            })
            .await;

        let sec_shot = ctrl
            .execute_tool(
                chat,
                "desktop_screenshot",
                json!({ "windowId": init.secondary_window_id }),
                None,
            )
            .await
            .expect("bind secondary window via screenshot");
        assert!(!sec_shot.is_error);
        let sec_btn = st_menu.secondary_button_bounds.unwrap();
        let (sb2_x, sb2_y) = center_of(sec_btn);
        // Use a tiny drag (which routes directly to Tier 3 system_activate!) on the Secondary Confirm button
        // to prove Tier 3 activates & raises specifically `secondary_window_id` and executes in ONE step!
        let sec_act = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": {
                        "type": "drag",
                        "fromX": sb2_x,
                        "fromY": sb2_y,
                        "toX": sb2_x + 2.0,
                        "toY": sb2_y,
                        "durationMs": 60
                    }
                }),
                None,
            )
            .await
            .expect(
                "Tier 3 multi-window system_activate on secondary window must succeed in same step",
            );
        assert!(!sec_act.is_error);
        let sec_act_json: Value = serde_json::from_str(&sec_act.text).unwrap();
        assert_eq!(sec_act_json["status"], "dispatched_unverified");
        assert_eq!(sec_act_json["deliveryRoute"], "system_input");
        let st_sec = fixture
            .wait_until("secondary window raised & clicked in same step", |s| {
                s.secondary_window_is_key && s.secondary_clicks == 1
            })
            .await;
        println!(
            "PASS [Scenario 4]: Multi-window open_app (preferred={pref_wid}, visible={visible_wids:?}) + Tier 3 raised specific secondary wid={} in same step (secondaryClicks={})",
            init.secondary_window_id, st_sec.secondary_clicks
        );

        // ---------------------------------------------------------------------
        // Scenario 9: Ordinary Non-Permission Sheet ("Find Options" with benign
        //             "Search location" label) does NOT pause; agent interacts & dismisses!
        // ---------------------------------------------------------------------
        fixture.send_cmd("show_ordinary_sheet").await;
        let st_ord = fixture
            .wait_until("ordinary sheet open", |s| {
                s.ordinary_sheet_open
                    && s.sheet_window_id != 0
                    && s.sheet_apply_button_bounds.is_some()
            })
            .await;

        let ord_inspect = ctrl
            .execute_tool(
                chat,
                "desktop_inspect_ui",
                json!({ "windowId": init.window_id }),
                None,
            )
            .await
            .expect("ordinary non-permission sheet must NOT trigger permission pause!");
        assert!(!ord_inspect.is_error);
        let ord_json: Value = serde_json::from_str(&ord_inspect.text).unwrap();
        let ord_gen = ord_json["generation"].as_u64().unwrap();
        // Find OK button ref on the sheet and ax_press it directly!
        let outline = ord_json["outline"].as_str().unwrap_or("");
        let ok_ref = outline
            .lines()
            .find(|l| l.contains("AXButton") && l.contains("\"OK\""))
            .and_then(|l| {
                let start = l.find("[e")? + 1;
                let end = l[start..].find(']')? + start;
                Some(l[start..end].to_string())
            });
        if let Some(ref_id) = ok_ref {
            let press_ok = ctrl
                .execute_tool(
                    chat,
                    "desktop_act",
                    json!({
                        "expectedGeneration": ord_gen,
                        "action": { "type": "ax_press", "refId": ref_id }
                    }),
                    None,
                )
                .await
                .expect("ax_press OK on ordinary sheet must succeed");
            assert!(!press_ok.is_error);
        } else {
            let (ok_x, ok_y) = center_of(st_ord.sheet_apply_button_bounds.unwrap());
            let click_ok = ctrl
                .execute_tool(
                    chat,
                    "desktop_act",
                    json!({
                        "coordinateSpace": "screen",
                        "action": { "type": "click", "x": ok_x, "y": ok_y }
                    }),
                    None,
                )
                .await
                .expect("click OK on ordinary sheet must succeed");
            assert!(!click_ok.is_error);
        }
        let st_after_ord = fixture
            .wait_until("ordinary sheet dismissed via agent OK", |s| {
                !s.ordinary_sheet_open && s.ordinary_sheet_applied == 1
            })
            .await;
        println!(
            "PASS [Scenario 9]: Ordinary sheet ('Find Options' / 'Search location') had 0 false pauses & dismissed cleanly (applied={})",
            st_after_ord.ordinary_sheet_applied
        );

        // ---------------------------------------------------------------------
        // Scenario 10: Maps-isomorphic Permission Sheet:
        //   - Triggers permission pause with sanitized DecisionPrompt summary
        //   - `Show CuV3Fixture` brings occluded fixture + sheet to front WITHOUT dismissing wait
        //   - Clicking `Continue` 3 times while sheet is open does NOT hard-terminate
        //   - Dismissing sheet causes ~500ms poll to auto-resolve, re-observe, and resume
        //     WITHOUT replaying old pre-sheet click!
        // ---------------------------------------------------------------------
        // Bring decoy to front so fixture is occluded first!
        backend
            .present_window_for_user(decoy.pid, None, &policy)
            .expect("bring decoy to front");
        decoy.wait_frontmost(&backend).await;

        fixture.send_cmd("show_permission_sheet").await;
        let st_perm = fixture
            .wait_until("permission sheet open", |s| {
                s.permission_sheet_open && s.sheet_window_id != 0
            })
            .await;
        let native_clicks_before_perm = st_perm.native_clicks;

        // Wire a channel-based approval bridge to observe pause cards interactively!
        let (card_tx, mut card_rx) = tokio::sync::mpsc::unbounded_channel::<(
            UserInputQuestion,
            tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>,
        )>();
        ctrl.set_approval_bridge(Some(Arc::new(move |_chat, qs| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            card_tx.send((qs[0].clone(), tx)).unwrap();
            Ok(rx)
        })));

        // Bind/screenshot Main window first? Actually calling `desktop_act` directly on bound Main
        // window (or `desktop_screenshot` on Main window) will hit `select_surface` -> `decision.required` -> `handoff`!
        let ctrl_clone = ctrl.clone();
        let main_wid = init.window_id;
        let (nb_x2, nb_y2) = center_of(st_perm.native_button_bounds);
        let pause_task = tokio::spawn(async move {
            // Re-observe main window (which has the attached permission sheet) -> triggers pause!
            // Also verify via desktop_act on already-bound main window or open_app.
            // Let's call desktop_screenshot(windowId=main_wid) OR desktop_act after binding main_wid.
            // Wait: desktop_act is currently bound to secondary window; let's call desktop_screenshot(main_wid)
            // which calls select_surface -> decision -> handoff!
            let _ = (nb_x2, nb_y2);
            ctrl_clone
                .execute_tool(
                    chat,
                    "desktop_screenshot",
                    json!({ "windowId": main_wid }),
                    None,
                )
                .await
        });

        let (q0, ans_tx0) = tokio::time::timeout(Duration::from_secs(8), card_rx.recv())
            .await
            .expect("timeout waiting for initial permission pause card")
            .expect("pause card channel closed");
        assert!(q0.id.starts_with(CU_RESUME_PREFIX), "got q.id={}", q0.id);
        assert_eq!(q0.options, ["Continue", "Show CuV3Fixture", "Stop"]);
        assert!(
            q0.question
                .contains("Get Notified When Updates Arrive (Not Now / Enable Notifications)"),
            "missing sanitized DecisionPrompt summary in pause card: {}",
            q0.question
        );

        // Call `Show CuV3Fixture` (present_paused_window) while occluded by decoy!
        let presented = ctrl
            .present_paused_window(chat, &q0.id)
            .expect("present_paused_window must succeed");
        assert!(presented, "present_paused_window must return true");
        fixture
            .wait_until("Show CuV3Fixture brought fixture to front", |s| {
                s.is_active && s.permission_sheet_open
            })
            .await;
        assert!(
            !pause_task.is_finished(),
            "Show CuV3Fixture must NOT dismiss or end the pause wait!"
        );

        // Click `Continue` 3 times while permission sheet is STILL open -> must NOT hard-terminate!
        let mut cur_q = q0;
        let mut cur_tx = ans_tx0;
        for attempt in 1..=3 {
            cur_tx
                .send(vec![UserInputAnswer {
                    question_id: cur_q.id.clone(),
                    labels: vec![CU_CONTINUE_ACK.to_string()],
                }])
                .unwrap();
            let (next_q, next_tx) = tokio::time::timeout(Duration::from_secs(8), card_rx.recv())
                .await
                .unwrap_or_else(|_| panic!("timeout waiting for Still waiting card #{attempt}"))
                .expect("card channel closed");
            assert!(
                next_q.header == "Still waiting" && next_q.question.contains("Still waiting"),
                "Continue #{attempt} while sheet open must show gentle Still waiting, got header={} q={}",
                next_q.header,
                next_q.question
            );
            cur_q = next_q;
            cur_tx = next_tx;
        }
        assert!(
            !pause_task.is_finished(),
            "3 Continue clicks while sheet is open must NOT hard-terminate!"
        );

        // Now simulate user dismissing the permission sheet -> ~500ms background poll auto-resolves!
        // Keep `cur_tx` alive so we prove auto-resume happens via poll (dropping `rx` in engine), NOT via Continue!
        let t_dismiss = Instant::now();
        fixture.send_cmd("dismiss_sheet").await;
        let resumed_reply = tokio::time::timeout(Duration::from_secs(8), pause_task)
            .await
            .expect("timeout waiting for ~500ms background poll auto-resume")
            .unwrap()
            .expect("permission pause must auto-resume cleanly");
        let resume_ms = t_dismiss.elapsed().as_millis();
        assert!(!resumed_reply.is_error);
        let resumed_json: Value = serde_json::from_str(&resumed_reply.text).unwrap();
        assert_eq!(resumed_json["status"], "resumed_reobserve");
        assert!(
            cur_tx.is_closed(),
            "engine must drop pause card receiver on auto-resume so UI dismisses card"
        );
        let st_resumed = fixture.read_state().unwrap();
        assert_eq!(st_resumed.permission_sheet_clicks, 0);
        assert_eq!(st_resumed.native_clicks, native_clicks_before_perm);
        println!(
            "PASS [Scenario 10]: Maps-isomorphic permission sheet paused with sanitized summary, Show brought occluded app+sheet to front, 3x Continue stayed alive, auto-resumed in {resume_ms}ms with 0 replayed clicks"
        );

        // Restore session approver for Scenario 11.
        ctrl.set_approval_bridge(Some(make_session_approver(
            fixture.pid,
            CU_ALLOW_SESSION_ACK,
            Arc::clone(&approval_count),
        )));

        // ---------------------------------------------------------------------
        // Scenario 11: Negative & Safety Checks
        // ---------------------------------------------------------------------
        // 11a. Self-PID blocked + off-main-thread self-PID AX crash guard
        let self_pid = std::process::id();
        assert_eq!(
            backend.present_window_for_user(self_pid, Some(1), &policy),
            Err(DesktopError::SelfBlocked { pid: self_pid })
        );
        let self_target = DesktopTarget {
            surface: None,
            ax_identity: None,
            pid: self_pid,
            window_id: 999,
            origin_x: 0.0,
            origin_y: 0.0,
            width: 200.0,
            height: 200.0,
            bundle_id: Some("ai.mvp-lab.cypher".into()),
            app_name: Some("Cypher".into()),
            focus_mode: FocusMode::Background,
            show_overlay: true,
        };
        assert_eq!(
            backend.perform_action_targeted(
                &DesktopAction::Click {
                    x: 50.0,
                    y: 50.0,
                    button: MouseButton::Left,
                    clicks: 1
                },
                Some(&self_target),
                &policy,
                &cancel
            ),
            Err(DesktopError::SelfBlocked { pid: self_pid })
        );
        // Verify off-main-thread self-PID operations & release_background_focus do not crash.
        let bg_guard_ok = std::thread::spawn({
            let b = backend.clone();
            let p = policy.clone();
            let c = cancel.clone();
            let t = self_target.clone();
            move || {
                let blocked_ok = b
                    .perform_action_targeted(
                        &DesktopAction::Click {
                            x: 10.0,
                            y: 10.0,
                            button: MouseButton::Left,
                            clicks: 1,
                        },
                        Some(&t),
                        &p,
                        &c,
                    )
                    .is_err();
                blocked_ok && b.release_background_focus().is_ok()
            }
        })
        .join()
        .expect("off-main-thread self-PID guard must not panic/crash");
        assert!(bg_guard_ok);

        // 11b. Sensitive apps blocked (1Password, Keychain Access, SecurityAgent)
        for sensitive_bid in [
            "com.1password.1password",
            "com.apple.keychainaccess",
            "com.apple.SecurityAgent",
        ] {
            let err = policy
                .check_app_target(None, None, Some(sensitive_bid))
                .unwrap_err();
            assert_eq!(
                err,
                DesktopError::AppBlocked {
                    bundle_id: sensitive_bid.to_string()
                }
            );
        }

        // 11c. AXSecureTextField strictly blocked on BOTH background and system paths (never escalates to Tier 3!)
        // Re-bind main window first.
        ctrl.execute_tool(
            chat,
            "desktop_screenshot",
            json!({ "windowId": init.window_id }),
            None,
        )
        .await
        .unwrap();
        let (sec_x, sec_y) = center_of(st_resumed.secure_field_bounds);
        let click_sec = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": { "type": "click", "x": sec_x, "y": sec_y }
                }),
                None,
            )
            .await;
        assert!(
            click_sec.is_err(),
            "click on AXSecureTextField MUST be rejected and never escalate to Tier 3, got {click_sec:?}"
        );
        fixture.send_cmd("focus_secure").await;
        let type_sec = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "action": { "type": "type_text", "text": "hunter2" }
                }),
                None,
            )
            .await;
        assert!(
            type_sec.is_err(),
            "type_text on focused AXSecureTextField MUST be rejected (never escalate to Tier 3), got {type_sec:?}"
        );
        let st_sec_chk = fixture.read_state().unwrap();
        assert_eq!(st_sec_chk.secure_field_clicks, 0);
        assert!(
            st_sec_chk.secure_field_text.is_empty(),
            "AXSecureTextField must receive zero text, got {:?}",
            st_sec_chk.secure_field_text
        );
        // Move focus off secureField before next tests
        fixture.send_cmd("blur_focus").await;

        // 11d. Esc emergency abort immediately stops mid-drag & releases held mouse button cleanly!
        ctrl.execute_tool(
            chat,
            "desktop_screenshot",
            json!({ "windowId": init.window_id }),
            None,
        )
        .await
        .unwrap();
        let cv2 = st_sec_chk.web_canvas_bounds.unwrap();
        let t_abort_start = Instant::now();
        let (abort_res, ()) = tokio::join!(
            ctrl.execute_tool(
                chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": {
                        "type": "drag",
                        "fromX": cv2.x + 30.0,
                        "fromY": cv2.y + 40.0,
                        "toX": cv2.x + 360.0,
                        "toY": cv2.y + 60.0,
                        "durationMs": 3000
                    }
                }),
                None,
            ),
            async {
                fixture
                    .wait_until("drag held in canvas", |s| s.dom.drag_held)
                    .await;
                ctrl.stop_desktop_control(Some(chat));
            }
        );
        let abort_elapsed = t_abort_start.elapsed();
        assert!(abort_res.is_err(), "aborted drag must return error");
        assert!(
            abort_elapsed < Duration::from_millis(2000),
            "abort must stop immediately (not wait 3s), took {abort_elapsed:?}"
        );
        fixture
            .wait_until("mouseUp released cleanly after abort", |s| !s.dom.drag_held)
            .await;
        assert!(
            !unsafe { CGEventSourceButtonState(0, 0) },
            "left mouse button must NOT remain held after abort"
        );

        // 11e. Background only strictly NEVER activates the fixture window (frontmost PID stays on decoy!)
        backend
            .present_window_for_user(decoy.pid, None, &policy)
            .expect("bring decoy back to front");
        let decoy_before_bg = decoy.wait_frontmost(&backend).await;
        let bg_chat = "p2-bg-only";
        let bg_approvals = Arc::new(AtomicUsize::new(0));
        ctrl.set_approval_bridge(Some(make_session_approver(
            fixture.pid,
            CU_BACKGROUND_OPTION,
            Arc::clone(&bg_approvals),
        )));
        ctrl.execute_tool(
            bg_chat,
            "desktop_screenshot",
            json!({ "windowId": init.window_id }),
            None,
        )
        .await
        .expect("bg-only screenshot");
        let clicks_before_bgonly = fixture.read_state().unwrap().native_clicks;
        let bg_only_click = ctrl
            .execute_tool(
                bg_chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": { "type": "click", "x": nb_x, "y": nb_y }
                }),
                None,
            )
            .await
            .expect("bg-only click on native button");
        assert!(!bg_only_click.is_error);
        // Also click on WKWebView submit button under Background only: must NEVER activate fixture!
        let _ = ctrl
            .execute_tool(
                bg_chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": { "type": "click", "x": ws_x, "y": ws_y }
                }),
                None,
            )
            .await;
        let front_after_bgonly = backend.frontmost_pid().unwrap().unwrap();
        let decoy_after_bgonly = decoy.read_state().unwrap();
        assert_eq!(
            front_after_bgonly, decoy.pid,
            "Background only MUST NEVER activate fixture! frontmost={front_after_bgonly} decoy={}",
            decoy.pid
        );
        assert_eq!(
            decoy_after_bgonly.resignations, decoy_before_bg.resignations,
            "Background only caused decoy focus resignation!"
        );
        assert_eq!(decoy_after_bgonly.click_count, decoy_before_bg.click_count);
        assert_eq!(
            decoy_after_bgonly.key_down_count,
            decoy_before_bg.key_down_count
        );
        assert!(decoy_after_bgonly.typed_text.is_empty());
        let clicks_after_bgonly = fixture.read_state().unwrap().native_clicks;
        assert!(
            clicks_after_bgonly > clicks_before_bgonly,
            "bg-only native click should still land in background"
        );
        ctrl.stop_desktop_control(Some(bg_chat));

        // 11f. Cross-turn session approval persistence across multiple turns (`run` changes)!
        let cross_dir = tempfile::Builder::new()
            .prefix("cu-v3-p2-crossturn-")
            .tempdir()
            .unwrap();
        let reg = HarnessRegistry::new();
        let captured_grant = Arc::new(Mutex::new(Option::<String>::None));
        let grant_sink = Arc::clone(&captured_grant);
        let turn_gate = Arc::new(tokio::sync::Notify::new());
        let turn_gate_h = Arc::clone(&turn_gate);
        let turn_started = Arc::new(tokio::sync::Notify::new());
        let turn_started_h = Arc::clone(&turn_started);

        struct HoldHarness {
            grant_sink: Arc<Mutex<Option<String>>>,
            started: Arc<tokio::sync::Notify>,
            gate: Arc<tokio::sync::Notify>,
        }
        #[async_trait]
        impl Harness for HoldHarness {
            fn id(&self) -> HarnessId {
                HarnessId::Pi
            }
            fn display_name(&self) -> &str {
                "HoldHarness"
            }
            fn supports_steering(&self) -> bool {
                false
            }
            fn steering_mode(&self) -> SteeringMode {
                SteeringMode::TurnBoundary
            }
            fn reasoning_levels(&self) -> &[ReasoningLevel] {
                &[]
            }
            fn installed(&self) -> bool {
                true
            }
            async fn models(&self) -> Result<Vec<Model>, HarnessError> {
                Ok(vec![])
            }
            async fn commands(&self) -> Result<Vec<SlashCommand>, HarnessError> {
                Ok(vec![])
            }
            async fn run(
                &self,
                _request: RunRequest,
                controls: RunControls,
            ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError>
            {
                if let Some(g) = controls.host.desktop_grant.as_ref() {
                    *self.grant_sink.lock().unwrap() = Some(g.expose_to_driver().to_string());
                } else {
                    // Ignore any ephemeral background helper runs (e.g. title generation).
                    let (tx, rx) = futures::channel::mpsc::unbounded();
                    let _ = tx.unbounded_send(Ok(AgentEvent::Done {
                        status: DoneStatus::Completed,
                        result: None,
                        error: None,
                        session_id: None,
                    }));
                    return Ok(Box::pin(rx));
                }
                let started = Arc::clone(&self.started);
                let gate = Arc::clone(&self.gate);
                let (tx, rx) = futures::channel::mpsc::unbounded();
                tokio::spawn(async move {
                    let _ = tx.unbounded_send(Ok(AgentEvent::SessionStarted {
                        harness: HarnessId::Pi,
                        model: "test-model".into(),
                        tools: vec![],
                        cwd: "/tmp".into(),
                        session_id: "cross-turn".into(),
                        assistant_message_id: uuid::Uuid::new_v4().to_string(),
                    }));
                    started.notify_one();
                    gate.notified().await;
                    let _ = tx.unbounded_send(Ok(AgentEvent::Done {
                        status: DoneStatus::Completed,
                        result: None,
                        error: None,
                        session_id: Some("cross-turn".into()),
                    }));
                });
                Ok(Box::pin(rx))
            }
        }
        reg.register(Arc::new(HoldHarness {
            grant_sink,
            started: turn_started_h,
            gate: turn_gate_h,
        }));
        let core = Arc::new(
            EngineCore::assemble_with_desktop(
                cross_dir.path(),
                Arc::new(reg),
                HarnessId::Pi,
                None,
                DesktopHostConfig::local_desktop().with_backend(backend.clone()),
            )
            .expect("assemble cross-turn EngineCore"),
        );
        let client = memory_client(core.rpc_service());
        let agent_client = memory_client(core.agent_rpc_service());
        client
            .set_computer_use_settings(&ComputerUseSettings {
                enabled: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let xchat = "p2-cross-turn";
        core.workspace
            .create_chat(
                xchat,
                None,
                Some(&core.device_id),
                Some(ChatConfig {
                    harness: HarnessId::Pi,
                    model: None,
                    reasoning: None,
                    model_options: Default::default(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    computer_use: Some(ChatComputerUseConfig::follow_chat()),
                }),
                Some(cross_dir.path().display().to_string()),
            )
            .unwrap();

        core.workspace
            .rename_chat(xchat, "Cross-turn Persistence")
            .unwrap();
        let x_approvals = Arc::new(AtomicUsize::new(0));
        let x_approvals_c = Arc::clone(&x_approvals);
        let x_pid = fixture.pid;
        let (_rep, mut x_sub) = core.sessions.subscribe(xchat, 0).unwrap();
        let core_app = Arc::clone(&core);
        let approver_task = tokio::spawn(async move {
            while let Ok(je) = x_sub.recv().await {
                if let AgentEvent::InputRequested {
                    request_id,
                    questions,
                } = je.event
                    && let Some(q) = questions.first()
                {
                    let ok = q.id.starts_with("computer-use-app-")
                        && q.permission
                            .as_ref()
                            .and_then(|p| p.card.as_ref())
                            .is_some_and(|c| {
                                matches!(
                                    c.targets.as_slice(),
                                    [t] if t.kind == "app"
                                        && t.value == FIXTURE_BUNDLE
                                        && t.mark.as_deref() == Some(format!("pid:{x_pid}").as_str())
                                )
                            });
                    if ok {
                        x_approvals_c.fetch_add(1, Ordering::SeqCst);
                    }
                    let _ = core_app.sessions.respond_input(
                        xchat,
                        &request_id,
                        vec![UserInputAnswer {
                            question_id: q.id.clone(),
                            labels: vec![
                                if ok {
                                    CU_ALLOW_SESSION_ACK
                                } else {
                                    CU_DENY_OPTION
                                }
                                .to_string(),
                            ],
                        }],
                    );
                }
            }
        });

        let (_rep2, mut done_sub) = core.sessions.subscribe(xchat, 0).unwrap();
        for turn_idx in 1..=2 {
            core.doc_host
                .queue_command(
                    xchat,
                    SessionCommandPayload::Run {
                        request: RunRequest {
                            prompt: format!("turn {turn_idx}"),
                            cwd: cross_dir.path().display().to_string(),
                            sandbox: SandboxLevel::WorkspaceWrite,
                            model: None,
                            reasoning: None,
                            model_options: Default::default(),
                            harness: Some(HarnessId::Pi),
                            resume: None,
                            auto_approve: false,
                            attachments: vec![],
                            pending_attachments: vec![],
                            worktree: None,
                        },
                        message_id: format!("m-{turn_idx}"),
                        agent_prompt: None,
                    },
                )
                .unwrap();
            turn_started.notified().await;
            let grant = { captured_grant.lock().unwrap().take() }.expect("desktop grant");
            let reply: cypher_proto::DesktopToolReply = agent_client
                .call_as(
                    methods::DESKTOP_TOOL,
                    json!({
                        "chatId": xchat,
                        "tool": "desktop_screenshot",
                        "args": { "windowId": init.window_id },
                        "toolCallId": format!("tc-{turn_idx}"),
                        "desktopGrant": grant,
                    }),
                )
                .await
                .expect("cross-turn desktop_screenshot");
            assert!(!reply.is_error);
            turn_gate.notify_one();
            loop {
                let ev = done_sub.recv().await.unwrap().event;
                if matches!(ev, AgentEvent::Done { .. }) {
                    break;
                }
            }
        }
        assert_eq!(
            x_approvals.load(Ordering::SeqCst),
            1,
            "Session approval MUST persist across Turn 1 and Turn 2 (expected 1 prompt, got {})",
            x_approvals.load(Ordering::SeqCst)
        );
        approver_task.abort();
        core.shutdown().await;

        // ---------------------------------------------------------------------
        // Scenario 12: Background-caller activation (macOS 14+ cooperative activation
        //              regression), `cmd+d` Tier 3 hotkey, `[ax.disabled]` non-empty
        //              AX error, and non-sticky Tier 3 after user switches to decoy.
        // ---------------------------------------------------------------------
        let bg_act_chat = "p2-bg-caller-activation";
        let bg_act_approvals = Arc::new(AtomicUsize::new(0));
        ctrl.set_approval_bridge(Some(make_session_approver(
            fixture.pid,
            CU_ALLOW_SESSION_ACK,
            Arc::clone(&bg_act_approvals),
        )));

        // 12a. Put CuDecoyFrontApp genuinely frontmost so our test binary is NOT frontmost.
        backend
            .present_window_for_user(decoy.pid, None, &policy)
            .expect("bring decoy frontmost before focus_window test");
        decoy.wait_frontmost(&backend).await;
        let front_before_focus = backend.frontmost_pid().unwrap();
        assert_eq!(front_before_focus, Some(decoy.pid));
        assert_ne!(
            front_before_focus,
            Some(std::process::id()),
            "test caller MUST be in the background (not frontmost)"
        );

        // `desktop_windows(focus)` from background caller must reliably activate CuV3Fixture!
        let focus_from_bg = ctrl
            .execute_tool(
                bg_act_chat,
                "desktop_windows",
                json!({
                    "action": "focus",
                    "windowId": init.window_id,
                    "observe": false
                }),
                None,
            )
            .await
            .expect("focus_window from background caller must succeed on macOS 14+");
        assert!(!focus_from_bg.is_error, "{}", focus_from_bg.text);
        let focus_json: Value = serde_json::from_str(&focus_from_bg.text).unwrap();
        assert_eq!(focus_json["focused"]["isFocused"], true);
        assert_eq!(backend.frontmost_pid().unwrap(), Some(fixture.pid));
        fixture
            .wait_until(
                "fixture active & main window key after bg focus_window",
                |s| s.is_active && s.main_window_is_key,
            )
            .await;

        // 12b. Put CuDecoyFrontApp genuinely frontmost AGAIN so our test binary is in the
        //      background, then prove Tier 3 `system_activate` + `click` activates CuV3Fixture
        //      and lands the click on the WebView Submit button!
        backend
            .present_window_for_user(decoy.pid, None, &policy)
            .expect("bring decoy frontmost before Tier 3 system_activate test");
        decoy.wait_frontmost(&backend).await;
        assert_eq!(backend.frontmost_pid().unwrap(), Some(decoy.pid));
        assert_ne!(backend.frontmost_pid().unwrap(), Some(std::process::id()));

        let submits_before_bg_t3 = fixture.read_state().unwrap().dom.web_submit_count;
        let bg_t3_click = ctrl
            .execute_tool(
                bg_act_chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "action": { "type": "click", "x": ws_x, "y": ws_y }
                }),
                None,
            )
            .await
            .expect("Tier 3 system_activate + click from background caller must succeed");
        assert!(!bg_t3_click.is_error, "{}", bg_t3_click.text);
        let bg_t3_json: Value = serde_json::from_str(&bg_t3_click.text).unwrap();
        assert_eq!(bg_t3_json["deliveryRoute"], "system_input");
        assert_eq!(backend.frontmost_pid().unwrap(), Some(fixture.pid));
        fixture
            .wait_until(
                "webSubmitCount incremented from background-caller Tier 3 click",
                |s| s.dom.web_submit_count == submits_before_bg_t3 + 1,
            )
            .await;

        // 12c. `cmd+d` permitted in Tier 3 while fixture is frontmost!
        fixture.send_cmd("clear_hotkeys").await;
        let cmd_d_reply = ctrl
            .execute_tool(
                bg_act_chat,
                "desktop_act",
                json!({ "action": { "type": "hotkey", "spec": "cmd+d" } }),
                None,
            )
            .await
            .expect("cmd+d must be permitted in Tier 3 system keyboard delivery");
        assert!(!cmd_d_reply.is_error, "{}", cmd_d_reply.text);
        let cmd_d_json: Value = serde_json::from_str(&cmd_d_reply.text).unwrap();
        assert_eq!(cmd_d_json["deliveryRoute"], "system_input");
        fixture
            .wait_until("cmd+d received by fixture", |s| {
                s.app_hotkeys_received.iter().any(|k| k == "cmd+d")
            })
            .await;

        // 12d. After user switches back to CuDecoyFrontApp, Tier 3 stickiness MUST drop so
        //      subsequent `cmd+d` uses Tier 2 (`background_pid`) and does NOT steal focus!
        backend
            .present_window_for_user(decoy.pid, None, &policy)
            .expect("switch focus back to decoy to simulate user switching to Terminal");
        let decoy_before_bg_hk = decoy.wait_frontmost(&backend).await;
        fixture.send_cmd("clear_hotkeys").await;
        let bg_hk_reply = ctrl
            .execute_tool(
                bg_act_chat,
                "desktop_act",
                json!({ "action": { "type": "hotkey", "spec": "cmd+d" } }),
                None,
            )
            .await
            .expect("cmd+d after user switched away must fall back to Tier 2 cleanly");
        assert!(!bg_hk_reply.is_error, "{}", bg_hk_reply.text);
        let bg_hk_json: Value = serde_json::from_str(&bg_hk_reply.text).unwrap();
        assert_eq!(
            bg_hk_json["deliveryRoute"], "background_pid",
            "expected Tier 2 background delivery when user switched away, got {}",
            bg_hk_reply.text
        );
        assert_eq!(backend.frontmost_pid().unwrap(), Some(decoy.pid));
        assert_eq!(
            decoy.read_state().unwrap().resignations,
            decoy_before_bg_hk.resignations,
            "Tier 2 hotkey after switching away must not steal focus from decoy"
        );

        // 12e. Inspect Secondary Window & verify `ax_press` and `ax_set_value` on `[disabled]`
        //      AXTextField return a clear, non-empty `[ax.disabled]` error (never `invalid argument: `).
        let sec_inspect = ctrl
            .execute_tool(
                bg_act_chat,
                "desktop_inspect_ui",
                json!({ "windowId": init.secondary_window_id }),
                None,
            )
            .await
            .expect("inspect secondary window for disabled field");
        assert!(!sec_inspect.is_error, "{}", sec_inspect.text);
        let sec_ins_json: Value = serde_json::from_str(&sec_inspect.text).unwrap();
        let sec_gen = sec_ins_json["generation"].as_u64().unwrap();
        let sec_outline = sec_ins_json["outline"].as_str().unwrap_or("");
        let disabled_ref = sec_outline
            .lines()
            .find(|l| l.contains("Disabled Route Field") && l.contains("[disabled]"))
            .and_then(|l| {
                let start = l.find("[e")? + 1;
                let end = l[start..].find(']')? + start;
                Some(l[start..end].to_string())
            })
            .unwrap_or_else(|| {
                panic!("expected '[disabled]' Disabled Route Field in outline:\n{sec_outline}")
            });
        let press_disabled_err = ctrl
            .execute_tool(
                bg_act_chat,
                "desktop_act",
                json!({
                    "expectedGeneration": sec_gen,
                    "action": { "type": "ax_press", "refId": disabled_ref }
                }),
                None,
            )
            .await
            .expect_err("ax_press on disabled field must fail")
            .to_string();
        assert!(
            press_disabled_err.contains("[ax.disabled]"),
            "ax_press on disabled field must return [ax.disabled], got: {press_disabled_err:?}"
        );
        let set_disabled_err = ctrl
            .execute_tool(
                bg_act_chat,
                "desktop_act",
                json!({
                    "expectedGeneration": sec_gen,
                    "action": { "type": "ax_set_value", "refId": disabled_ref, "value": "Kings Cross" }
                }),
                None,
            )
            .await
            .expect_err("ax_set_value on disabled field must fail")
            .to_string();
        assert!(
            set_disabled_err.contains("[ax.disabled]"),
            "ax_set_value on disabled field must return [ax.disabled], got: {set_disabled_err:?}"
        );
        ctrl.stop_desktop_control(Some(bg_act_chat));
        println!(
            "PASS [Scenario 12]: Background-caller focus_window + Tier 3 system_activate/click succeeded while CuDecoyFrontApp was frontmost, cmd+d delivered, Tier 3 stickiness cleared on app switch, and [ax.disabled] returned clear errors"
        );

        // =====================================================================
        // Scenario 13: Parallel Post-Action AX Refresh (`inspectAfter` default)
        // =====================================================================
        let pax_chat = "cu-v3-post-ax";
        let open_pax = ctrl
            .execute_tool(
                pax_chat,
                "desktop_windows",
                json!({ "action": "focus", "windowId": init.secondary_window_id, "observe": true }),
                None,
            )
            .await
            .expect("focus secondary window with observe for Scenario 13");
        let open_pax_json: Value = serde_json::from_str(&open_pax.text).unwrap();
        let pax_gen1 = open_pax_json["generation"].as_u64().expect("initial gen");
        let pax_outline1 = open_pax_json["outline"].as_str().expect("initial outline");
        let sec_btn_ref = pax_outline1
            .lines()
            .find(|l| l.contains("Secondary Confirm"))
            .and_then(|l| {
                let s = l.split('[').nth(1)?;
                Some(s.split(']').next()?.to_string())
            })
            .unwrap_or_else(|| {
                panic!("find Secondary Confirm ref in initial outline:\n{pax_outline1}")
            });
        let clicks_before_13 = fixture.read_state().unwrap().secondary_clicks;

        // First ax_press with default inspectAfter=true returns BOTH screenshot AND refreshed outline/gen!
        let pax_act1 = ctrl
            .execute_tool(
                pax_chat,
                "desktop_act",
                json!({
                    "expectedGeneration": pax_gen1,
                    "settleMs": 0,
                    "action": { "type": "ax_press", "refId": sec_btn_ref }
                }),
                None,
            )
            .await
            .expect("Scenario 13 first ax_press");
        assert!(!pax_act1.is_error, "{pax_act1:?}");
        assert_eq!(pax_act1.images.len(), 1, "post-action screenshot expected");
        let pax_body1: Value = serde_json::from_str(&pax_act1.text).unwrap();
        let pax_gen2 = pax_body1["generation"]
            .as_u64()
            .expect("Scenario 13 refreshed generation");
        assert!(pax_gen2 > pax_gen1);
        let pax_outline2 = pax_body1["outline"]
            .as_str()
            .expect("Scenario 13 refreshed outline");
        let sec_btn_ref2 = pax_outline2
            .lines()
            .find(|l| l.contains("Secondary Confirm"))
            .and_then(|l| {
                let s = l.split('[').nth(1)?;
                Some(s.split(']').next()?.to_string())
            })
            .unwrap_or_else(|| {
                panic!("find Secondary Confirm ref in post-action outline:\n{pax_outline2}")
            });
        let cap1_ms = pax_body1["timing"]["captureMs"].as_u64().unwrap();
        let post_ax1_ms = pax_body1["timing"]["postAxMs"].as_u64().unwrap();
        let tot1_ms = pax_body1["timing"]["totalMs"].as_u64().unwrap();
        assert!(pax_body1["timing"]["axMs"].is_u64());

        // Follow-up ax_press using pax_gen2 directly succeeds WITHOUT calling desktop_inspect_ui!
        let pax_act2 = ctrl
            .execute_tool(
                pax_chat,
                "desktop_act",
                json!({
                    "expectedGeneration": pax_gen2,
                    "settleMs": 0,
                    "action": { "type": "ax_press", "refId": sec_btn_ref2 }
                }),
                None,
            )
            .await
            .expect("Scenario 13 follow-up ax_press using post-action generation");
        assert!(!pax_act2.is_error, "{pax_act2:?}");
        let pax_body2: Value = serde_json::from_str(&pax_act2.text).unwrap();
        let cap2_ms = pax_body2["timing"]["captureMs"].as_u64().unwrap();
        let post_ax2_ms = pax_body2["timing"]["postAxMs"].as_u64().unwrap();
        let tot2_ms = pax_body2["timing"]["totalMs"].as_u64().unwrap();
        let st_13 = fixture
            .wait_until("Scenario 13 two ax_press clicks", |s| {
                s.secondary_clicks >= clicks_before_13 + 2
            })
            .await;
        assert_eq!(st_13.secondary_clicks, clicks_before_13 + 2);
        ctrl.stop_desktop_control(Some(pax_chat));
        println!(
            "PASS [Scenario 13]: Parallel post-action AX refresh succeeded (act1: captureMs={cap1_ms}ms postAxMs={post_ax1_ms}ms totalMs={tot1_ms}ms; act2: captureMs={cap2_ms}ms postAxMs={post_ax2_ms}ms totalMs={tot2_ms}ms; chained ax_press without desktop_inspect_ui)"
        );

        // =====================================================================
        // Scenario 14: Overhaul Verification — @(x,y) Direct Coordinate Hit,
        //              Outline Byte Cap, Fast Tier 3 Batch, Bounded FallbackSleep,
        //              and 3s-Gap Session SCWindow Cache
        // =====================================================================
        let ov_chat = "cu-v3-overhaul-s14";
        let parse_at_xy = |line: &str| -> Option<(f64, f64)> {
            let start = line.rfind("@(")? + 2;
            let end = line[start..].find(')')? + start;
            let (xs, ys) = line[start..end].split_once(',')?;
            Some((xs.trim().parse().ok()?, ys.trim().parse().ok()?))
        };

        // 14a. Secondary window observe emits exact @(x,y) on BOTH disabled field and Secondary Confirm button,
        //      and clicking Secondary Confirm using ONLY its @(x,y) image coordinates succeeds on first click!
        let ov_sec = ctrl
            .execute_tool(
                ov_chat,
                "desktop_windows",
                json!({ "action": "focus", "windowId": init.secondary_window_id, "observe": true }),
                None,
            )
            .await
            .expect("Scenario 14 focus secondary window");
        let ov_sec_json: Value = serde_json::from_str(&ov_sec.text).unwrap();
        let ov_sec_outline = ov_sec_json["outline"].as_str().unwrap_or("");
        let disabled_line = ov_sec_outline
            .lines()
            .find(|l| l.contains("Disabled Route Field") && l.contains("[disabled]"))
            .unwrap_or_else(|| {
                panic!("expected Disabled Route Field in outline:\n{ov_sec_outline}")
            });
        let (dis_x, dis_y) = parse_at_xy(disabled_line)
            .unwrap_or_else(|| panic!("expected @(x,y) on disabled field line: {disabled_line}"));
        // Click disabled field via its @(x,y) image coordinates cleanly (default coordinateSpace="image").
        let dis_click = ctrl
            .execute_tool(
                ov_chat,
                "desktop_act",
                json!({
                    "settleMs": 0,
                    "screenshotAfter": false,
                    "inspectAfter": false,
                    "action": { "type": "click", "x": dis_x, "y": dis_y }
                }),
                None,
            )
            .await
            .expect("Scenario 14 click disabled field via @(x,y)");
        assert!(!dis_click.is_error, "{dis_click:?}");

        let confirm_line = ov_sec_outline
            .lines()
            .find(|l| l.contains("Secondary Confirm"))
            .unwrap_or_else(|| panic!("expected Secondary Confirm in outline:\n{ov_sec_outline}"));
        let (btn_x, btn_y) = parse_at_xy(confirm_line)
            .unwrap_or_else(|| panic!("expected @(x,y) on Secondary Confirm line: {confirm_line}"));
        let sec_clicks_before_14 = fixture.read_state().unwrap().secondary_clicks;
        let btn_click = ctrl
            .execute_tool(
                ov_chat,
                "desktop_act",
                json!({
                    "settleMs": 0,
                    "screenshotAfter": false,
                    "inspectAfter": false,
                    "action": { "type": "click", "x": btn_x, "y": btn_y }
                }),
                None,
            )
            .await
            .expect("Scenario 14 click Secondary Confirm via @(x,y)");
        assert!(!btn_click.is_error, "{btn_click:?}");
        let st_14_btn = fixture
            .wait_until(
                "Scenario 14 @(x,y) first-click hit Secondary Confirm",
                |s| s.secondary_clicks > sec_clicks_before_14,
            )
            .await;
        assert_eq!(st_14_btn.secondary_clicks, sec_clicks_before_14 + 1);

        // 14b. Main window (>1000 AX nodes): outline byte budget prevents >10KB truncation!
        let ov_main = ctrl
            .execute_tool(
                ov_chat,
                "desktop_windows",
                json!({ "action": "focus", "windowId": init.window_id, "observe": true }),
                None,
            )
            .await
            .expect("Scenario 14 focus main window");
        let ov_main_json: Value = serde_json::from_str(&ov_main.text).unwrap();
        let ov_main_outline = ov_main_json["outline"].as_str().unwrap_or("");
        assert!(
            ov_main_outline.len() <= cypher_desktop_control::POST_ACTION_OUTLINE_MAX_BYTES,
            "open/focus observe outline must stay <= 4000 bytes, got {}",
            ov_main_outline.len()
        );
        assert!(
            ov_main.text.len() < 9_500,
            "total tool JSON must stay well under 10KB truncation limit, got {}",
            ov_main.text.len()
        );
        assert!(
            ov_main_outline.contains("@("),
            "main outline must include @(x,y) coordinates"
        );

        // 14c. 3-action Tier 3 batch [click, cmd+a, type_text("NW9 4GB")] finishes fast (< 800ms)
        //      and FallbackSleep with maxSettleMs: 2000 finishes within bounded cap (<= 450ms)!
        let (ta_x14, ta_y14) = center_of(init.web_textarea_bounds.expect("web textarea bounds"));
        let batch_14 = ctrl
            .execute_tool(
                ov_chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "settleMs": 0,
                    "screenshotAfter": false,
                    "inspectAfter": false,
                    "actions": [
                        { "type": "click", "x": ta_x14, "y": ta_y14 },
                        { "type": "hotkey", "spec": "cmd+a" },
                        { "type": "type_text", "text": "NW9 4GB" }
                    ]
                }),
                None,
            )
            .await
            .expect("Scenario 14 3-action Tier 3 batch");
        assert!(!batch_14.is_error, "{batch_14:?}");
        let batch_14_json: Value = serde_json::from_str(&batch_14.text).unwrap();
        let batch_14_act_ms = batch_14_json["timing"]["actMs"].as_u64().unwrap();
        let st_14_ta = fixture
            .wait_until("Scenario 14 textarea equals NW9 4GB", |s| {
                s.dom.textarea_value == "NW9 4GB"
            })
            .await;
        assert_eq!(st_14_ta.dom.textarea_value, "NW9 4GB");
        assert!(
            batch_14_act_ms < 800,
            "Scenario 14 3-action Tier 3 batch must complete < 800ms, got {batch_14_act_ms}ms"
        );

        let fb_14 = ctrl
            .execute_tool(
                ov_chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "maxSettleMs": 2000,
                    "actions": [
                        { "type": "click", "x": ta_x14, "y": ta_y14 },
                        { "type": "hotkey", "spec": "cmd+a" },
                        { "type": "type_text", "text": "NW9 4GB" }
                    ]
                }),
                None,
            )
            .await
            .expect("Scenario 14 FallbackSleep cap check");
        assert!(!fb_14.is_error, "{fb_14:?}");
        let fb_14_json: Value = serde_json::from_str(&fb_14.text).unwrap();
        assert_eq!(fb_14_json["timing"]["settleMode"], "fallback_sleep");
        let fb_14_settle_ms = fb_14_json["timing"]["settleMs"].as_u64().unwrap();
        assert!(
            fb_14_settle_ms <= 450,
            "Scenario 14 FallbackSleep with maxSettleMs=2000 must stay <= 450ms, got {fb_14_settle_ms}ms"
        );
        let fb_14_outline = fb_14_json["outline"].as_str().unwrap_or("");
        assert!(fb_14_outline.len() <= cypher_desktop_control::POST_ACTION_OUTLINE_MAX_BYTES);

        // 14d. Single-window SCWindow cache survives a 3.0s simulated LLM turn pause!
        let _ = backend.stop_capture_stream();
        let req_14 = ScreenshotRequest {
            target: ScreenshotTarget::Window {
                window_id: init.window_id,
            },
            region: None,
            max_dimension: 1280,
            format: ImageFormat::Jpeg { quality: 0.75 },
            include_cursor: false,
            include_child_windows: true,
        };
        let mut main_win_14 = backend.resolve_window(init.window_id, &policy).unwrap();
        main_win_14.surface = backend
            .resolve_surface(&main_win_14, &policy, &cancel)
            .unwrap();
        let t_cold = Instant::now();
        let _ = approved_operation(&cancel, Some(&main_win_14), None, || {
            backend.capture_screenshot(&req_14, &policy)
        })
        .expect("Scenario 14 cold capture");
        let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let t_warm = Instant::now();
        let _ = approved_operation(&cancel, Some(&main_win_14), None, || {
            backend.capture_screenshot(&req_14, &policy)
        })
        .expect("Scenario 14 warm capture after 3s gap");
        let warm_3s_ms = t_warm.elapsed().as_secs_f64() * 1000.0;
        ctrl.stop_desktop_control(Some(ov_chat));
        println!(
            "PASS [Scenario 14]: @(x,y) hit disabled field ({dis_x:.0},{dis_y:.0}) & Secondary Confirm ({btn_x:.0},{btn_y:.0}) on 1st click, outline capped ({}B / json {}B), 3-action Tier 3 batch={batch_14_act_ms}ms, FallbackSleep(max=2000)={fb_14_settle_ms}ms, 3s-gap SCWindow cold={cold_ms:.1}ms -> warm={warm_3s_ms:.1}ms",
            ov_main_outline.len(),
            ov_main.text.len()
        );

        // Final clipboard invariance check across ALL 14 scenarios!
        let final_st = fixture.read_state().unwrap();
        assert_eq!(
            final_st.pasteboard_change_count, clipboard_start,
            "System clipboard MUST remain untouched across entire Pillar 2 suite! start={} end={}",
            clipboard_start, final_st.pasteboard_change_count
        );
        assert_eq!(final_st.dom.untrusted_events, 0);
        println!(
            "PASS [Scenario 11]: Self-PID + off-main guard, Sensitive apps blocked, AXSecureTextField blocked on bg & system, Esc mid-drag abort released button cleanly, Background-only kept decoy frontmost (0 resignations), Cross-turn session approval persisted (1 prompt / 2 turns)"
        );
        println!(
            "PASS [Clipboard Invariant]: pasteboard.changeCount unchanged ({clipboard_start} -> {})",
            final_st.pasteboard_change_count
        );

        ctrl.shutdown();
        let d_pid = decoy.pid;
        drop(decoy);
        wait_pid_dead(d_pid, "CuDecoyFrontApp").await;
        let f_pid = fixture.pid;
        drop(fixture);
        wait_pid_dead(f_pid, "CuV3Fixture").await;
        println!("=== PILLAR 2 ALL 14 SCENARIOS PASSED ===");
    }

    // =========================================================================
    // PILLAR 3: Real LLM `desktop_run` End-to-End Closed-Loop Verification
    // =========================================================================
    #[derive(Clone)]
    struct RecordedEv {
        is_subrunner: bool,
        event: AgentEvent,
    }

    struct SpyHarness {
        inner: Arc<dyn Harness>,
        events: Arc<Mutex<Vec<RecordedEv>>>,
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
            let log = Arc::clone(&self.events);
            let stream = self.inner.run(request, controls).await?;
            let mapped = stream.map(move |item| {
                if let Ok(ev) = &item {
                    log.lock().unwrap().push(RecordedEv {
                        is_subrunner,
                        event: ev.clone(),
                    });
                }
                item
            });
            Ok(Box::pin(mapped))
        }
    }

    fn desktop_tool_name(call: &ToolCall) -> Option<&str> {
        match call {
            ToolCall::Unknown { name, .. } if name.starts_with("desktop_") => Some(name.as_str()),
            ToolCall::Mcp { tool, .. } if tool.starts_with("desktop_") => Some(tool.as_str()),
            _ => None,
        }
    }

    fn is_bash_or_osascript(call: &ToolCall) -> bool {
        match call {
            ToolCall::Exec { .. } => true,
            ToolCall::Mcp { tool, input, .. } => {
                let l = tool.to_ascii_lowercase();
                l == "bash"
                    || l.contains("osascript")
                    || l.contains("run_command")
                    || input
                        .as_ref()
                        .is_some_and(|v| v.to_string().to_ascii_lowercase().contains("osascript"))
            }
            ToolCall::Unknown { name, input } => {
                let l = name.to_ascii_lowercase();
                l == "bash"
                    || l.contains("osascript")
                    || l.contains("run_command")
                    || input
                        .as_ref()
                        .is_some_and(|v| v.to_string().to_ascii_lowercase().contains("osascript"))
            }
            _ => false,
        }
    }

    async fn run_pillar3(bundles: &Bundles, harness_mode: &str) {
        println!("\n============================================================");
        println!("PILLAR 3: Real LLM desktop_run Closed-Loop E2E (harness={harness_mode})");
        println!("============================================================");

        let runtime_dir = PathBuf::from(
            std::env::var("CYPHER_PI_RUNTIME_DIR")
                .expect("CYPHER_PI_RUNTIME_DIR must point to staged pi-runtime"),
        );
        let backend = Arc::new(NativeDesktopBackend::new());
        let tcc = backend.tcc_status().expect("query TCC");
        assert!(tcc.all_granted(), "TCC grants required");

        // Launch CuV3Fixture with >1,100 AX nodes + real blinking caret + live animating canvas
        // + an initial ordinary non-permission "Find Options" sheet!
        let fixture = FixtureGuard::spawn(bundles, false, true, Some("ordinary"));
        let init = fixture
            .wait_until(
                "CuV3Fixture ready with ordinary sheet + live canvas",
                |st| {
                    st.window_id != 0
                        && st.ordinary_sheet_open
                        && st.web_submit_bounds.is_some()
                        && st.web_textarea_bounds.is_some()
                        && st.dom.canvas_frames >= 5
                },
            )
            .await;
        let clipboard_before = init.pasteboard_change_count;
        let (raw_nodes, raw_depth) = count_raw_ax_nodes_for_pid(fixture.pid, 3000);
        println!(
            "Pillar 3 fixture ready: pid={} wid={} raw_ax_nodes={} depth={} ordinary_sheet_open={} clipboard={}",
            init.pid,
            init.window_id,
            raw_nodes,
            raw_depth,
            init.ordinary_sheet_open,
            clipboard_before
        );

        let harness_id = match harness_mode {
            "claude" => HarnessId::ClaudeCode,
            _ => HarnessId::Antigravity,
        };
        let model = match harness_id {
            HarnessId::Antigravity => std::env::var("CYPHER_CU_E2E_AGY_MODEL")
                .unwrap_or_else(|_| "gemini-4-hydrogen".into()),
            HarnessId::ClaudeCode => std::env::var("CYPHER_CU_E2E_CLAUDE_MODEL")
                .unwrap_or_else(|_| "claude-haiku-5-5".into()),
            _ => unreachable!(),
        };

        let engine_dir = tempfile::Builder::new()
            .prefix("cu-v3-p3-engine-")
            .tempdir()
            .unwrap();
        let data_root = engine_dir.path();
        let agent_dir = data_root.join("pi-runtime/agent");
        let support_dir = data_root.join("pi-runtime/support");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::create_dir_all(&support_dir).unwrap();

        let uid = unsafe { libc::geteuid() };
        let ipc_hex = uuid::Uuid::new_v4().simple().to_string();
        let agent_socket = PathBuf::from(format!("/tmp/cypher-ipc-{uid}/{ipc_hex}/agent.sock"));
        let socket_str = agent_socket.display().to_string();

        let recorded = Arc::new(Mutex::new(Vec::<RecordedEv>::new()));
        let reg = HarnessRegistry::new();
        match harness_id {
            HarnessId::Antigravity => {
                let real = Arc::new(
                    AgyHarness::new(data_root.to_path_buf())
                        .with_runtime(runtime_dir.clone(), agent_dir.clone())
                        .with_support_dir(support_dir.clone())
                        .with_engine_bridge(Some(socket_str.clone())),
                );
                assert!(real.installed(), "AgyHarness not installed");
                reg.register(Arc::new(SpyHarness {
                    inner: real,
                    events: Arc::clone(&recorded),
                }));
            }
            HarnessId::ClaudeCode => {
                let real = Arc::new(
                    ClaudeHarness::new(data_root.to_path_buf())
                        .with_runtime(runtime_dir.clone(), agent_dir.clone())
                        .with_support_dir(support_dir.clone())
                        .with_engine_bridge(Some(socket_str.clone())),
                );
                assert!(real.installed(), "ClaudeHarness not installed");
                reg.register(Arc::new(SpyHarness {
                    inner: real,
                    events: Arc::clone(&recorded),
                }));
            }
            _ => unreachable!(),
        }

        let core = Arc::new(
            EngineCore::assemble_with_desktop(
                data_root,
                Arc::new(reg),
                harness_id,
                None,
                DesktopHostConfig::local_desktop()
                    .with_backend(backend.clone())
                    .with_idle_timeout(Duration::from_secs(60)),
            )
            .expect("assemble Pillar 3 EngineCore"),
        );
        let ipc_task = serve_ipc(&agent_socket, core.agent_rpc_service())
            .await
            .expect("serve Pillar 3 AgentRpc IPC");
        let client: RpcClient = memory_client(core.rpc_service());
        client
            .set_computer_use_settings(&ComputerUseSettings {
                enabled: true,
                ..Default::default()
            })
            .await
            .unwrap();

        let chat_id = "cu-v3-pillar3";
        let cu_cfg = ChatComputerUseConfig::dedicated(
            Some(harness_id),
            model.clone(),
            Some(ReasoningLevel::Low),
        );
        core.workspace
            .create_chat(
                chat_id,
                None,
                Some(&core.device_id),
                Some(ChatConfig {
                    harness: harness_id,
                    model: Some(model.clone()),
                    reasoning: Some(ReasoningLevel::Low),
                    model_options: Default::default(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    computer_use: Some(cu_cfg),
                }),
                Some(data_root.display().to_string()),
            )
            .unwrap();
        core.workspace
            .rename_chat(chat_id, "CU v3 Pillar 3")
            .unwrap();

        // Scoped auto-approver for CuV3Fixture only (answers CU_ALLOW_SESSION_ACK).
        let fixture_pid = fixture.pid;
        let core_app = Arc::clone(&core);
        let (_rep, mut app_sub) = core.sessions.subscribe(chat_id, 0).unwrap();
        let approval_prompts = Arc::new(AtomicUsize::new(0));
        let approval_prompts_c = Arc::clone(&approval_prompts);
        let approver = tokio::spawn(async move {
            while let Ok(je) = app_sub.recv().await {
                if let AgentEvent::InputRequested {
                    request_id,
                    questions,
                } = je.event
                    && let Some(q) = questions.first()
                {
                    let allow = q.id.starts_with("computer-use-app-")
                        && q.options.iter().any(|o| o == CU_ALLOW_SESSION_OPTION)
                        && q.permission
                            .as_ref()
                            .and_then(|p| p.card.as_ref())
                            .is_some_and(|c| {
                                matches!(
                                    c.targets.as_slice(),
                                    [t] if t.kind == "app"
                                        && t.value == FIXTURE_BUNDLE
                                        && t.mark.as_deref() == Some(format!("pid:{fixture_pid}").as_str())
                                )
                            });
                    let choice = if allow {
                        approval_prompts_c.fetch_add(1, Ordering::SeqCst);
                        CU_ALLOW_SESSION_ACK
                    } else {
                        println!(
                            "[Pillar 3 DENY unexpected InputRequested] id={} q={}",
                            q.id, q.question
                        );
                        CU_DENY_OPTION
                    };
                    let _ = core_app.sessions.respond_input(
                        chat_id,
                        &request_id,
                        vec![UserInputAnswer {
                            question_id: q.id.clone(),
                            labels: vec![choice.to_string()],
                        }],
                    );
                }
            }
        });

        let (_rep2, mut sub) = core.sessions.subscribe(chat_id, 0).unwrap();
        let prompt = "Use desktop_run to work with the open app CuV3Fixture: \
            (1) Dismiss the 'Find Options' sheet by clicking its OK button, \
            (2) Click inside the WebKit Panel's Multiline Notes textarea and type exactly '你好世界' on the first line and 'Line 2 — CU v3' on the second line, \
            (3) Click the red 'Submit Task' button inside the WebKit Panel and verify it changes to 'Submitted #1'.";
        let started = Instant::now();
        core.doc_host
            .queue_command(
                chat_id,
                SessionCommandPayload::Run {
                    request: RunRequest {
                        prompt: prompt.into(),
                        cwd: data_root.display().to_string(),
                        sandbox: SandboxLevel::WorkspaceWrite,
                        model: Some(model.clone()),
                        reasoning: Some(ReasoningLevel::Low),
                        model_options: Default::default(),
                        harness: Some(harness_id),
                        resume: None,
                        auto_approve: false,
                        attachments: vec![],
                        pending_attachments: vec![],
                        worktree: None,
                    },
                    message_id: "msg-cu-v3-p3".into(),
                    agent_prompt: None,
                },
            )
            .expect("queue Pillar 3 run");

        let mut done_status = None;
        let mut done_error = None;
        let mut desktop_run_output: Option<String> = None;
        let mut desktop_run_ids: Vec<String> = Vec::new();
        let mut progress_updates: Vec<String> = Vec::new();

        let wait_res = tokio::time::timeout(Duration::from_secs(210), async {
            while let Ok(je) = sub.recv().await {
                match je.event {
                    AgentEvent::ToolCall { id, call } => {
                        if desktop_tool_name(&call) == Some("desktop_run") {
                            desktop_run_ids.push(id);
                        }
                    }
                    AgentEvent::ToolProgress { id, output } => {
                        if desktop_run_ids.contains(&id) {
                            println!("  [progress] {output}");
                            progress_updates.push(output);
                        }
                    }
                    AgentEvent::ToolResult {
                        id,
                        output,
                        is_error,
                        ..
                    } => {
                        if desktop_run_ids.contains(&id) {
                            println!(
                                "  [desktop_run result] is_error={is_error} output={output:?}"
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
        let wall_ms = started.elapsed().as_millis();

        // Print full sub-runner tool trace for diagnosis!
        let all_events = recorded.lock().unwrap().clone();
        let mut bash_calls = 0usize;
        let mut tool_errors = 0usize;
        let mut hook_denials = 0usize;
        let mut sub_steps = 0usize;
        let mut sub_inspect_calls = 0usize;
        let mut sub_act_calls = 0usize;
        let mut sub_screenshot_calls = 0usize;
        let mut sub_windows_calls = 0usize;
        let mut sub_read_file_calls = 0usize;
        let mut sub_llm_turns = 0usize;
        let mut capture_ms_samples: Vec<u64> = Vec::new();
        let mut post_ax_ms_samples: Vec<u64> = Vec::new();
        let mut native_total_ms_samples: Vec<u64> = Vec::new();
        for rec in &all_events {
            match &rec.event {
                AgentEvent::AssistantMessageCompleted { .. } if rec.is_subrunner => {
                    sub_llm_turns += 1;
                }
                AgentEvent::ToolCall { id, call } => {
                    if is_bash_or_osascript(call) {
                        bash_calls += 1;
                    }
                    if rec.is_subrunner {
                        match call {
                            ToolCall::ReadFile { path } => {
                                sub_read_file_calls += 1;
                                println!(
                                    "  [sub read_file #{sub_read_file_calls}] id={id} path={path}"
                                );
                            }
                            ToolCall::Unknown { name, .. }
                                if name == "read_file" || name == "view_file" =>
                            {
                                sub_read_file_calls += 1;
                                println!("  [sub {name} #{sub_read_file_calls}] id={id}");
                            }
                            _ => {}
                        }
                        if let Some(name) = desktop_tool_name(call) {
                            sub_steps += 1;
                            match name {
                                "desktop_inspect_ui" => sub_inspect_calls += 1,
                                "desktop_act" => sub_act_calls += 1,
                                "desktop_screenshot" => sub_screenshot_calls += 1,
                                "desktop_windows" => sub_windows_calls += 1,
                                _ => {}
                            }
                            println!("  [sub step #{sub_steps}] id={id} tool={name} call={call:?}");
                        }
                    }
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
                        println!("  [DENIED] sub={} id={id} out={output:?}", rec.is_subrunner);
                    }
                    if *is_error {
                        tool_errors += 1;
                        println!("  [ERROR] sub={} id={id} out={output:?}", rec.is_subrunner);
                    }
                    if rec.is_subrunner
                        && let Some(raw) = output.as_deref()
                    {
                        let timing_obj = serde_json::from_str::<Value>(raw)
                            .ok()
                            .and_then(|v| v.get("timing").cloned())
                            .or_else(|| {
                                let idx = raw.find("\"timing\":{")?;
                                let rest = &raw[idx + "\"timing\":".len()..];
                                let end = rest.find('}')?;
                                serde_json::from_str::<Value>(&rest[..=end]).ok()
                            });
                        if let Some(t) = timing_obj {
                            if let Some(ms) = t["captureMs"].as_u64() {
                                capture_ms_samples.push(ms);
                            }
                            if let Some(ms) = t["postAxMs"].as_u64() {
                                post_ax_ms_samples.push(ms);
                            }
                            if let Some(ms) = t["totalMs"].as_u64() {
                                native_total_ms_samples.push(ms);
                            }
                            println!(
                                "  [sub timing] id={id} actMs={:?} axMs={:?} postAxMs={:?} settleMs={:?} captureMs={:?} totalMs={:?} hasOutline={}",
                                t["actMs"].as_u64(),
                                t["axMs"].as_u64(),
                                t["postAxMs"].as_u64(),
                                t["settleMs"].as_u64(),
                                t["captureMs"].as_u64(),
                                t["totalMs"].as_u64(),
                                raw.contains("\"outline\"")
                            );
                        }
                    }
                }
                _ => {}
            }
        }

        let final_st = fixture
            .read_state()
            .expect("read Pillar 3 final fixture state");
        println!("\n=== PILLAR 3 RESULTS ===");
        println!("harness={harness_id:?} model={model} wall_ms={wall_ms}ms");
        println!("done_status={done_status:?} done_error={done_error:?}");
        println!(
            "approval_prompts={} sub_llm_turns={} sub_steps={} (windows={} inspect={} act={} shot={}) read_file={} tool_errors={} hook_denials={} bash_calls={} progress_count={}",
            approval_prompts.load(Ordering::SeqCst),
            sub_llm_turns,
            sub_steps,
            sub_windows_calls,
            sub_inspect_calls,
            sub_act_calls,
            sub_screenshot_calls,
            sub_read_file_calls,
            tool_errors,
            hook_denials,
            bash_calls,
            progress_updates.len()
        );
        println!(
            "native_timings: captureMs={:?} postAxMs={:?} totalMs={:?} sum_totalMs={}",
            capture_ms_samples,
            post_ax_ms_samples,
            native_total_ms_samples,
            native_total_ms_samples.iter().sum::<u64>()
        );
        println!(
            "fixture_receipt: ordinarySheetOpen={} ordinarySheetApplied={} webSubmitCount={} textareaValue={:?} clipboard_before={} clipboard_after={} canvasFrames={}",
            final_st.ordinary_sheet_open,
            final_st.ordinary_sheet_applied,
            final_st.dom.web_submit_count,
            final_st.dom.textarea_value,
            clipboard_before,
            final_st.pasteboard_change_count,
            final_st.dom.canvas_frames
        );
        if let Some(out) = &desktop_run_output {
            println!("desktop_run_json={out}");
        }

        // Clean up processes BEFORE assertions so no fixture process is ever leaked on failure!
        let _ = client.stop_desktop_control(None).await;
        approver.abort();
        core.shutdown().await;
        ipc_task.abort();
        if let Some(sock_dir) = agent_socket.parent() {
            let _ = fs::remove_dir_all(sock_dir);
        }
        let f_pid = fixture.pid;
        drop(fixture);
        wait_pid_dead(f_pid, "Pillar 3 CuV3Fixture").await;

        assert!(wait_res.is_ok(), "Pillar 3 timed out after 210s");
        assert_eq!(
            done_status,
            Some(DoneStatus::Completed),
            "error={done_error:?}"
        );
        assert_eq!(bash_calls, 0, "must make 0 bash/osascript calls");
        assert_eq!(hook_denials, 0, "must have 0 hook denials");
        assert_eq!(
            final_st.pasteboard_change_count, clipboard_before,
            "clipboard must stay unchanged during Pillar 3"
        );
        assert!(
            !final_st.ordinary_sheet_open,
            "ordinary sheet must be dismissed"
        );
        assert!(
            final_st.ordinary_sheet_applied >= 1,
            "ordinary sheet OK must be clicked"
        );
        assert!(
            final_st.dom.web_submit_count >= 1,
            "Submit Task must be clicked"
        );
        assert!(
            final_st.dom.textarea_value.contains("你好世界")
                && final_st.dom.textarea_value.contains("Line 2"),
            "textarea must receive exact multiline Chinese+English text, got {:?}",
            final_st.dom.textarea_value
        );
        let run_json: Value = serde_json::from_str(
            desktop_run_output
                .as_deref()
                .expect("missing desktop_run output"),
        )
        .expect("parse desktop_run output");
        assert_eq!(
            run_json["goalVerified"], true,
            "desktop_run must report goalVerified=true, got {run_json}"
        );
        println!("=== PILLAR 3 PASSED ===");
    }

    async fn run_bench_capture(bundles: &Bundles) {
        println!("\n============================================================");
        println!("BENCHMARK: 20 Consecutive Single-Window Captures + JPEG Size/Encode");
        println!("============================================================");
        let backend = Arc::new(NativeDesktopBackend::new());
        let tcc = backend.tcc_status().expect("query TCC");
        assert!(tcc.all_granted(), "TCC grants required");

        let fixture = FixtureGuard::spawn(bundles, false, true, None);
        let init = fixture
            .wait_until("CuV3Fixture ready for capture bench", |st| {
                st.window_id != 0
                    && st.web_submit_bounds.is_some()
                    && st.web_textarea_bounds.is_some()
            })
            .await;
        let clipboard_before = init.pasteboard_change_count;
        let policy = AccessPolicy::default();
        let cancel = CancellationToken::new();
        let mut win = backend
            .resolve_window(init.window_id, &policy)
            .expect("resolve fixture window");
        win.surface = backend
            .resolve_surface(&win, &policy, &cancel)
            .expect("resolve fixture surface");

        let summarize = |label: &str, samples: &[f64], bytes: &[usize]| {
            let mut sorted = samples.to_vec();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let n = sorted.len();
            let min = sorted[0];
            let p50 = sorted[n / 2];
            let p95 = sorted[((n as f64 * 0.95).ceil() as usize)
                .saturating_sub(1)
                .min(n - 1)];
            let max = sorted[n - 1];
            let avg = samples.iter().sum::<f64>() / n as f64;
            let avg_kb = (bytes.iter().sum::<usize>() as f64 / n as f64) / 1024.0;
            println!(
                "[{label}] n={n} min={min:.1}ms p50={p50:.1}ms avg={avg:.1}ms p95={p95:.1}ms max={max:.1}ms avg_size={avg_kb:.1}KB"
            );
            let ms_list: Vec<String> = samples.iter().map(|v| format!("{v:.1}")).collect();
            println!("  samples_ms=[{}]", ms_list.join(", "));
        };

        let run_series =
            |label: &str, max_dim: u32, quality: f32, count: usize, save_path: Option<&str>| {
                let mut times = Vec::with_capacity(count);
                let mut sizes = Vec::with_capacity(count);
                let mut last_dims = (0u32, 0u32);
                for i in 0..count {
                    let req = ScreenshotRequest {
                        target: ScreenshotTarget::Window {
                            window_id: win.window_id,
                        },
                        region: None,
                        max_dimension: max_dim,
                        format: ImageFormat::Jpeg { quality },
                        include_cursor: false,
                        include_child_windows: true,
                    };
                    let t0 = Instant::now();
                    let out = approved_operation(&cancel, Some(&win), None, || {
                        backend.capture_screenshot(&req, &policy)
                    })
                    .expect("capture fixture window");
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    times.push(ms);
                    sizes.push(out.bytes.len());
                    last_dims = (
                        out.coordinate_space.image_width,
                        out.coordinate_space.image_height,
                    );
                    if i == 0
                        && let Some(path) = save_path
                    {
                        fs::write(path, &out.bytes).expect("write benchmark sample JPEG");
                    }
                }
                println!(
                    "[{label}] output_dims={}x{} saved={:?}",
                    last_dims.0, last_dims.1, save_path
                );
                summarize(label, &times, &sizes);
                if times.len() > 1 {
                    summarize(
                        &format!("{label} (warm #2..#{count})"),
                        &times[1..],
                        &sizes[1..],
                    );
                }
            };

        // 20 consecutive captures at current default: 1280px @ q=0.75
        run_series(
            "1280px@q=0.75",
            1280,
            0.75,
            20,
            Some("/tmp/cu-v3-bench-1280-q75.jpg"),
        );
        // 20 consecutive captures at candidate: 1024px @ q=0.68
        run_series(
            "1024px@q=0.68",
            1024,
            0.68,
            20,
            Some("/tmp/cu-v3-bench-1024-q68.jpg"),
        );

        let final_st = fixture.read_state().expect("read final bench state");
        assert_eq!(final_st.pasteboard_change_count, clipboard_before);
        let f_pid = fixture.pid;
        drop(fixture);
        wait_pid_dead(f_pid, "Bench CuV3Fixture").await;
        println!("=== CAPTURE BENCHMARK COMPLETE ===");
    }

    async fn run_bench_overhaul(bundles: &Bundles) {
        println!("\n============================================================");
        println!(
            "BENCHMARK: CU v3 Overhaul Metrics (Outline / Tier 3 Batch / 3s Cache / FallbackSleep)"
        );
        println!("============================================================");
        let backend = Arc::new(NativeDesktopBackend::new());
        let tcc = backend.tcc_status().expect("query TCC");
        assert!(tcc.all_granted(), "TCC grants required");

        let fixture = FixtureGuard::spawn(bundles, false, true, None);
        let init = fixture
            .wait_until("CuV3Fixture ready for overhaul bench", |st| {
                st.window_id != 0
                    && st.web_submit_bounds.is_some()
                    && st.web_textarea_bounds.is_some()
            })
            .await;
        let clipboard_before = init.pasteboard_change_count;

        let dir = TempDir::new().unwrap();
        let ctrl = DesktopController::new(
            dir.path(),
            DesktopHostConfig::local_desktop().with_backend(backend.clone()),
        );
        ctrl.set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
        let approval_count = Arc::new(AtomicUsize::new(0));
        ctrl.set_approval_bridge(Some(make_session_approver(
            fixture.pid,
            CU_ALLOW_SESSION_ACK,
            Arc::clone(&approval_count),
        )));

        let chat = "cu-v3-bench-overhaul";
        // 1. Open app + observe (measures initial outline size & coordinates)
        let open_res = ctrl
            .execute_tool(
                chat,
                "desktop_windows",
                json!({ "action": "open_app", "bundleId": FIXTURE_BUNDLE, "observe": true }),
                None,
            )
            .await
            .expect("open_app observe");
        let open_json: Value = serde_json::from_str(&open_res.text).unwrap();
        let open_outline = open_json["outline"].as_str().unwrap_or("");
        let open_has_coords = open_outline.contains("@(");
        println!(
            "[1. Outline] open_app: bytes={} total_json_bytes={} truncated={:?} outlineTruncated={:?} has_coords={}",
            open_outline.len(),
            open_res.text.len(),
            open_json.get("truncated"),
            open_json.get("outlineTruncated"),
            open_has_coords
        );

        let inspect_res = ctrl
            .execute_tool(
                chat,
                "desktop_inspect_ui",
                json!({ "windowId": init.window_id }),
                None,
            )
            .await
            .expect("desktop_inspect_ui");
        let inspect_json: Value = serde_json::from_str(&inspect_res.text).unwrap();
        let inspect_outline = inspect_json["outline"].as_str().unwrap_or("");
        println!(
            "[1. Outline] inspect_ui: bytes={} total_json_bytes={} truncated={:?} outlineTruncated={:?} has_coords={}",
            inspect_outline.len(),
            inspect_res.text.len(),
            inspect_json.get("truncated"),
            inspect_json.get("outlineTruncated"),
            inspect_outline.contains("@(")
        );

        // 2. 3-action Tier 3 batch: [click(WebKit textarea), cmd+a, type_text("NW9 4GB")]
        let (ta_x, ta_y) = center_of(init.web_textarea_bounds.expect("web textarea bounds"));
        // Warm up Tier 3 once so the window is already frontmost (mirrors real subsequent batch).
        let _ = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "settleMs": 0,
                    "screenshotAfter": false,
                    "inspectAfter": false,
                    "actions": [
                        { "type": "click", "x": ta_x, "y": ta_y },
                        { "type": "type_text", "text": "initial seed" }
                    ]
                }),
                None,
            )
            .await
            .expect("warm tier3 click+type");
        let mut batch_act_ms = Vec::new();
        let mut batch_total_ms = Vec::new();
        for trial in 1..=3 {
            let target_text = if trial % 2 == 1 { "NW9 4GB" } else { "N1C 4AG" };
            let t0 = Instant::now();
            let res = ctrl
                .execute_tool(
                    chat,
                    "desktop_act",
                    json!({
                        "coordinateSpace": "screen",
                        "settleMs": 0,
                        "screenshotAfter": false,
                        "inspectAfter": false,
                        "actions": [
                            { "type": "click", "x": ta_x, "y": ta_y },
                            { "type": "hotkey", "spec": "cmd+a" },
                            { "type": "type_text", "text": target_text }
                        ]
                    }),
                    None,
                )
                .await
                .expect("3-action Tier 3 batch");
            let wall = t0.elapsed().as_millis() as u64;
            let body: Value = serde_json::from_str(&res.text).unwrap();
            let act_ms = body["timing"]["actMs"].as_u64().unwrap_or(wall);
            let tot_ms = body["timing"]["totalMs"].as_u64().unwrap_or(wall);
            let st = fixture
                .wait_until("textarea matches batch text", |s| {
                    s.dom.textarea_value == target_text
                })
                .await;
            assert_eq!(st.dom.textarea_value, target_text);
            println!(
                "[2. Tier3 3-action batch #{trial}] text={target_text:?} actMs={act_ms}ms totalMs={tot_ms}ms wall={wall}ms route={:?}",
                body["deliveryRoute"]
            );
            batch_act_ms.push(act_ms);
            batch_total_ms.push(tot_ms);
        }
        let avg_act = batch_act_ms.iter().sum::<u64>() as f64 / batch_act_ms.len() as f64;
        let avg_tot = batch_total_ms.iter().sum::<u64>() as f64 / batch_total_ms.len() as f64;
        println!(
            "[2. Tier3 3-action batch summary] actMs={batch_act_ms:?} avg_act={avg_act:.1}ms avg_total={avg_tot:.1}ms"
        );

        // 3. FallbackSleep with maxSettleMs: 2000 (on foreground Tier 3 window, no SCStream)
        let settle_res = ctrl
            .execute_tool(
                chat,
                "desktop_act",
                json!({
                    "coordinateSpace": "screen",
                    "maxSettleMs": 2000,
                    "actions": [
                        { "type": "click", "x": ta_x, "y": ta_y },
                        { "type": "hotkey", "spec": "cmd+a" },
                        { "type": "type_text", "text": "NW9 4GB" }
                    ]
                }),
                None,
            )
            .await
            .expect("Tier 3 batch with maxSettleMs=2000");
        let settle_body: Value = serde_json::from_str(&settle_res.text).unwrap();
        let settle_outline = settle_body["outline"].as_str().unwrap_or("");
        println!(
            "[3. FallbackSleep + PostAx] maxSettleMs=2000 -> actMs={:?} settleMs={:?} settleMode={:?} captureMs={:?} postAxMs={:?} totalMs={:?} outlineBytes={}",
            settle_body["timing"]["actMs"],
            settle_body["timing"]["settleMs"],
            settle_body["timing"]["settleMode"],
            settle_body["timing"]["captureMs"],
            settle_body["timing"]["postAxMs"],
            settle_body["timing"]["totalMs"],
            settle_outline.len()
        );
        ctrl.stop_desktop_control(Some(chat));

        // 4. Single-window SCWindow capture across 3.0s simulated LLM turn gaps
        let policy = AccessPolicy::default();
        let cancel = CancellationToken::new();
        let mut win = backend
            .resolve_window(init.window_id, &policy)
            .expect("resolve fixture window");
        win.surface = backend
            .resolve_surface(&win, &policy, &cancel)
            .expect("resolve fixture surface");
        let _ = backend.stop_capture_stream(); // ensure cold start
        let mut gap_samples = Vec::new();
        for i in 0..4 {
            if i > 0 {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            let req = ScreenshotRequest {
                target: ScreenshotTarget::Window {
                    window_id: win.window_id,
                },
                region: None,
                max_dimension: 1280,
                format: ImageFormat::Jpeg { quality: 0.75 },
                include_cursor: false,
                include_child_windows: true,
            };
            let t0 = Instant::now();
            let out = approved_operation(&cancel, Some(&win), None, || {
                backend.capture_screenshot(&req, &policy)
            })
            .expect("capture with 3s gap");
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            gap_samples.push(ms);
            println!(
                "[4. SCWindow 3s-gap capture #{i}] {:.1}ms ({} bytes)",
                ms,
                out.bytes.len()
            );
        }
        let warm_avg = gap_samples[1..].iter().sum::<f64>() / (gap_samples.len() - 1) as f64;
        println!(
            "[4. SCWindow 3s-gap summary] cold={:.1}ms post_3s_samples={:?} post_3s_avg={:.1}ms",
            gap_samples[0],
            &gap_samples[1..],
            warm_avg
        );

        let final_st = fixture
            .read_state()
            .expect("read final overhaul bench state");
        assert_eq!(final_st.pasteboard_change_count, clipboard_before);
        ctrl.shutdown();
        let f_pid = fixture.pid;
        drop(fixture);
        wait_pid_dead(f_pid, "OverhaulBench CuV3Fixture").await;
        println!("=== OVERHAUL BENCHMARK COMPLETE ===");
    }

    pub fn main() {
        assert_eq!(
            std::env::var("CYPHER_CU_ISOLATED_DESKTOP").as_deref(),
            Ok("1"),
            "Set CYPHER_CU_ISOLATED_DESKTOP=1 to run isolated CU v3 E2E"
        );
        let args: Vec<String> = std::env::args().collect();
        let mut do_p2 = false;
        let mut do_p3 = false;
        let mut do_bench = false;
        let mut do_overhaul_bench = false;
        let mut harness = "agy".to_string();
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--pillar2" => do_p2 = true,
                "--pillar3" => do_p3 = true,
                "--bench-capture" => do_bench = true,
                "--bench-overhaul" => do_overhaul_bench = true,
                "--all" => {
                    do_p2 = true;
                    do_p3 = true;
                }
                "--harness" => {
                    i += 1;
                    harness = args.get(i).cloned().unwrap_or_else(|| "agy".into());
                }
                other => panic!("Unknown arg: {other}"),
            }
            i += 1;
        }
        assert!(
            do_p2 || do_p3 || do_bench || do_overhaul_bench,
            "Pass --pillar2, --pillar3, --bench-capture, --bench-overhaul, or --all"
        );

        assert!(unsafe { NSApplicationLoad() }, "NSApplicationLoad failed");
        let worker = std::thread::spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let bundles = Bundles::build();
                    if do_bench {
                        run_bench_capture(&bundles).await;
                    }
                    if do_overhaul_bench {
                        run_bench_overhaul(&bundles).await;
                    }
                    if do_p2 {
                        run_pillar2(&bundles).await;
                    }
                    if do_p3 {
                        run_pillar3(&bundles, &harness).await;
                    }
                })
        });
        while !worker.is_finished() {
            unsafe {
                CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.02, true);
            }
        }
        worker.join().unwrap();
    }
}
