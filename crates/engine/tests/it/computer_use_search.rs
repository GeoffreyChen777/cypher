//! Opt-in engine → native backend → disposable inactive fixtures. No model,
//! global window list, HUD, display capture, settings or foreground paths.
use cypher_desktop_control::*;
use cypher_engine::{DesktopController, DesktopHostConfig, computer_use::COMPUTER_USE_DENY_OPTION};
use cypher_proto::{ComputerUseSettings, UserInputAnswer};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct App {
    child: Mutex<Child>,
    pid: u32,
    bundle: String,
    receipt: PathBuf,
}

impl Drop for App {
    fn drop(&mut self) {
        let child = self.child.get_mut().unwrap_or_else(|e| e.into_inner());
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl App {
    fn start(dir: &Path, shield: bool) -> Self {
        let bundle = format!("ai.mvp-lab.test.search.{}", uuid::Uuid::new_v4());
        let app = dir.join(format!("{bundle}.app/Contents"));
        let executable = app.join("MacOS/Search");
        fs::create_dir_all(app.join("MacOS")).unwrap();
        fs::copy(dir.join("Search"), &executable).unwrap();
        fs::write(
            app.join("Info.plist"),
            format!(
                "<plist version=\"1.0\"><dict>
            <key>CFBundleExecutable</key><string>Search</string>
            <key>CFBundleIdentifier</key><string>{bundle}</string>
            <key>CFBundlePackageType</key><string>APPL</string>
            <key>LSUIElement</key><true/></dict></plist>"
            ),
        )
        .unwrap();
        let mut cmd = Command::new(executable);
        if shield {
            cmd.arg("--shield");
        }
        let child = cmd
            .current_dir(dir)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", dir)
            .env("CFFIXED_USER_HOME", dir)
            .env("TMPDIR", dir)
            .spawn()
            .unwrap();
        let pid = child.id();
        Self {
            child: Mutex::new(child),
            pid,
            bundle,
            receipt: dir.join(if shield { "shield.json" } else { "state.json" }),
        }
    }

    fn state(&self) -> Option<Value> {
        let s: Value = serde_json::from_slice(&fs::read(&self.receipt).ok()?).ok()?;
        (s["pid"] == self.pid
            && s["activations"] == 0
            && s["interrupted"] == false
            && self.child.lock().ok()?.try_wait().ok()?.is_none())
        .then_some(s)
    }

    async fn until(&self, predicate: impl Fn(&Value) -> bool) {
        crate::support::wait_until(
            "fixture receipt",
            || self.state(),
            |state| state.as_ref().is_some_and(&predicate),
        )
        .await;
    }
}

struct Restricted {
    native: NativeDesktopBackend,
    app: App,
    cover: Option<App>,
}

fn denied() -> DesktopError {
    DesktopError::InvalidArgument {
        detail: "outside disposable fixture".into(),
    }
}

impl Restricted {
    fn window(&self) -> DesktopResult<u32> {
        if let Some(cover) = &self.cover {
            let s = cover.state().ok_or_else(denied)?;
            if s["clicks"] != 0 || s["keys"] != 0 || s["scrolls"] != 0 || s["drags"] != 0 {
                return Err(denied());
            }
        } else {
            let s = self.app.state().ok_or_else(denied)?;
            if s["wrong"] != 0 || s["permissionClicks"] != 0 {
                return Err(denied());
            }
        }
        self.app.state().ok_or_else(denied)?["window"]
            .as_u64()
            .and_then(|id| id.try_into().ok())
            .ok_or_else(denied)
    }
}

impl DesktopBackend for Restricted {
    fn process_epoch(&self, pid: u32) -> Option<u64> {
        (pid == self.app.pid && self.window().is_ok()).then(|| self.native.process_epoch(pid))?
    }
    fn resolve_surface(
        &self,
        win: &WindowInfo,
        p: &AccessPolicy,
        cancel: &CancellationToken,
    ) -> DesktopResult<Option<WindowSurface>> {
        let w = self.resolve_window(win.window_id, p)?;
        if win.pid != self.app.pid || win.bundle_id != w.bundle_id {
            return Err(denied());
        }
        self.native.resolve_surface(win, p, cancel)
    }
    fn await_window_content(&self, budget_ms: u64, policy: &AccessPolicy) {
        assert!(self.window().is_ok());
        self.native.await_window_content(budget_ms, policy);
    }
    fn tcc_status(&self) -> DesktopResult<TccStatus> {
        self.native.tcc_status()
    }
    fn list_windows(&self, p: &AccessPolicy) -> DesktopResult<Vec<WindowInfo>> {
        let id = self.window()?;
        if id == 0 {
            return Ok(vec![]);
        }
        let w = self.native.resolve_window(id, p)?;
        if w.pid != self.app.pid
            || w.bundle_id.as_ref() != Some(&self.app.bundle)
            || w.window_id != id
            || !w.is_on_screen
        {
            return Err(denied());
        }
        let mut result = vec![w];
        if self.cover.is_none() {
            let s = self.app.state().ok_or_else(denied)?;
            let child =
                u32::try_from(s["child"].as_u64().ok_or_else(denied)?).map_err(|_| denied())?;
            if child != 0 {
                let c = self.native.resolve_window(child, p)?;
                if c.pid != self.app.pid
                    || c.bundle_id.as_ref() != Some(&self.app.bundle)
                    || c.window_id != child
                    || !c.is_on_screen
                {
                    return Err(denied());
                }
                result.push(c);
            }
        }
        Ok(result)
    }
    fn resolve_app(&self, q: &AppTargetQuery) -> DesktopResult<ResolvedAppInfo> {
        self.window()?;
        if q.bundle_id.as_ref() != Some(&self.app.bundle) {
            return Err(denied());
        }
        let a = self.native.resolve_app(q)?;
        if a.pid != Some(self.app.pid) || a.bundle_id != q.bundle_id || !a.is_running {
            return Err(denied());
        }
        Ok(a)
    }
    fn open_app_with_options(
        &self,
        q: &AppTargetQuery,
        activate: bool,
        p: &AccessPolicy,
    ) -> DesktopResult<OpenAppOutcome> {
        if activate {
            return Err(denied());
        }
        let resolved = self.resolve_app(q)?;
        if self.cover.is_none() {
            // Fixture already running. Don't enumerate other on-screen
            // windows or send a reopen to test an attachment.
            return Ok(OpenAppOutcome {
                app_name: resolved.app_name,
                bundle_id: resolved.bundle_id,
                pid: resolved.pid,
                launched: false,
                activated: false,
                preferred_window_id: None,
                visible_window_ids: Vec::new(),
            });
        }
        self.native.open_app_with_options(q, false, p)
    }
    fn inspect_ui(
        &self,
        id: u32,
        o: &AxInspectOptions,
        p: &AccessPolicy,
    ) -> DesktopResult<(UiTreeSnapshot, UiRefTable)> {
        self.resolve_window(id, p)?;
        self.native.inspect_ui(id, o, p)
    }
    fn perform_action_targeted(
        &self,
        a: &DesktopAction,
        t: Option<&DesktopTarget>,
        p: &AccessPolicy,
        c: &CancellationToken,
    ) -> DesktopResult<ActionOutcome> {
        let target = t.ok_or_else(denied)?;
        let w = self.resolve_window(target.window_id, p)?;
        if target.focus_mode != FocusMode::Background
            || target.pid != w.pid
            || target.bundle_id != w.bundle_id
        {
            return Err(denied());
        }
        self.native.perform_action_targeted(a, t, p, c)
    }
    fn invalidate_refs(&self) {
        self.native.invalidate_refs();
    }
    fn start_esc_monitor(
        &self,
        c: CancellationToken,
        f: Arc<dyn Fn() + Send + Sync>,
    ) -> DesktopResult<EscMonitorGuard> {
        if self.cover.is_none() {
            return Ok(EscMonitorGuard::new(|| {}));
        }
        self.native.start_esc_monitor(c, f)
    }
    fn app_identity_for_pid(&self, _: u32) -> DesktopResult<Option<ResolvedAppInfo>> {
        Err(denied())
    }
    fn perform_action(
        &self,
        _: &DesktopAction,
        _: &AccessPolicy,
        _: &CancellationToken,
    ) -> DesktopResult<ActionOutcome> {
        Err(denied())
    }
    fn request_tcc_permission(
        &self,
        _: SystemSettingsPane,
    ) -> DesktopResult<TccPermissionRequestOutcome> {
        Err(denied())
    }
    fn open_system_settings(&self, _: SystemSettingsPane) -> DesktopResult<()> {
        Err(denied())
    }
    fn focus_window(&self, _: u32, _: &AccessPolicy) -> DesktopResult<WindowInfo> {
        Err(denied())
    }
    fn hit_test(&self, _: f64, _: f64, _: &AccessPolicy) -> DesktopResult<HitTestResult> {
        Err(denied())
    }
    fn capture_screenshot(
        &self,
        request: &ScreenshotRequest,
        policy: &AccessPolicy,
    ) -> DesktopResult<ScreenshotOutput> {
        let ScreenshotTarget::Window { window_id } = request.target else {
            return Err(denied());
        };
        if self.cover.is_some() || !self.tcc_status()?.screen_recording || request.include_cursor {
            return Err(denied());
        }
        let win = self.resolve_window(window_id, policy)?;
        let shot = self.native.capture_screenshot(request, policy)?;
        let space = shot.coordinate_space;
        if shot.window_id != Some(window_id)
            || request.region.is_none()
                && (space.origin_x != win.bounds.x
                    || space.origin_y != win.bounds.y
                    || space.logical_width != win.bounds.width
                    || space.logical_height != win.bounds.height)
        {
            return Err(denied());
        }
        Ok(shot)
    }
    fn start_capture_stream(&self, _: &AccessPolicy) -> DesktopResult<()> {
        Err(denied())
    }
    fn stop_capture_stream(&self) -> DesktopResult<()> {
        Ok(())
    }
    fn latest_frame_signature(&self) -> DesktopResult<Option<FrameSignature>> {
        Ok(None)
    }
    fn show_hud(&self, _: &HudState) -> DesktopResult<()> {
        Ok(())
    }
    fn hide_hud(&self) -> DesktopResult<()> {
        Ok(())
    }
    fn show_overlay_effect(&self, _: &OverlayEffect) -> DesktopResult<()> {
        Ok(())
    }
    fn hide_overlay(&self) -> DesktopResult<()> {
        Ok(())
    }
}

async fn call(d: &DesktopController, tool: &str, args: Value) -> Value {
    let r = d.execute_tool("fixture", tool, args, None).await.unwrap();
    assert!(!r.is_error && r.images.is_empty());
    serde_json::from_str(&r.text).unwrap()
}

async fn act(d: &DesktopController, action: Value, generation: Option<u64>) {
    let r = call(
        d,
        "desktop_act",
        json!({"action":action,"expectedGeneration":generation,
        "focusMode":"background","coordinateSpace":"screen","screenshotAfter":false}),
    )
    .await;
    let route = if generation.is_some() {
        "background_ax"
    } else {
        "background_pid"
    };
    assert_eq!(r["deliveryRoute"], route);
    assert_eq!(r["effectVerified"], false);
    assert_eq!(r["status"], "dispatched_unverified");
    assert_eq!(r["completed"][0]["deliveryRoute"], route);
}

async fn fixture_mode(b: &Restricted, mode: &str) {
    let path = b.app.receipt.with_file_name("command");
    fs::write(path.with_extension("tmp"), mode).unwrap();
    fs::rename(path.with_extension("tmp"), path).unwrap();
    b.app.until(|s| s["mode"] == mode).await;
    // Wait deterministically for AppKit to finish attaching/detaching the mode's surface.
    let policy = AccessPolicy::with_exclude_pid(std::process::id());
    let cancel = CancellationToken::new();
    let what = format!("fixture mode {mode} surface readiness");
    crate::support::wait_until(
        &what,
        || {
            let state = b.app.state()?;
            if state["mode"] != mode {
                return None;
            }
            let host_id = u32::try_from(state["window"].as_u64()?).ok()?;
            let child_id = u32::try_from(state["child"].as_u64()?).ok()?;
            let windows = b.list_windows(&policy).ok()?;
            let host_win = windows.iter().find(|w| w.window_id == host_id)?;
            let surface = b.resolve_surface(host_win, &policy, &cancel);
            let ready = match mode {
                "ordinary" | "pointer" => {
                    child_id != 0
                        && windows.iter().any(|w| w.window_id == child_id)
                        && matches!(
                            surface,
                            Ok(Some(ref s))
                                if s.kind == SurfaceKind::Sheet && s.window_id == child_id
                        )
                }
                "permission" => {
                    child_id != 0
                        && windows.iter().any(|w| w.window_id == child_id)
                        && matches!(
                            surface,
                            Ok(Some(ref s))
                                if s.kind == SurfaceKind::Sheet
                                    && s.window_id == child_id
                                    && s.decision.is_some()
                        )
                }
                "dialog" => {
                    child_id != 0
                        && windows.iter().any(|w| w.window_id == child_id)
                        && matches!(
                            surface,
                            Ok(Some(ref s))
                                if s.kind == SurfaceKind::Dialog && s.window_id == child_id
                        )
                }
                "popover" => {
                    child_id != 0
                        && windows
                            .iter()
                            .find(|w| w.window_id == child_id)
                            .is_some_and(|child_win| {
                                matches!(
                                    b.resolve_surface(child_win, &policy, &cancel),
                                    Ok(Some(ref s))
                                        if s.kind == SurfaceKind::Popover
                                            && s.window_id == child_id
                                            && s.root_id == host_id
                                )
                            })
                }
                "ambiguous" => {
                    child_id != 0
                        && matches!(
                            surface,
                            Err(ref err) if err.to_string().contains("[surface.unverified]")
                        )
                }
                "multi" => {
                    child_id != 0
                        && windows.len() == 2
                        && matches!(
                            surface,
                            Ok(Some(ref s))
                                if s.kind == SurfaceKind::Window && s.window_id == host_id
                        )
                }
                "ready" => {
                    child_id == 0
                        && windows.len() == 1
                        && matches!(
                            surface,
                            Ok(Some(ref s))
                                if s.kind == SurfaceKind::Window
                                    && s.window_id == host_id
                                    && s.decision.is_none()
                        )
                }
                _ => true,
            };
            Some((
                ready,
                child_id,
                windows.len(),
                surface.map(|s| s.map(|v| (v.kind, v.window_id, v.decision))),
            ))
        },
        |state| state.as_ref().is_some_and(|(ready, ..)| *ready),
    )
    .await;
}

#[tokio::test]
#[ignore = "opt-in: prohibited inactive AppKit child, existing AX; no activation, global events or display captures"]
async fn isolated_engine_surfaces() {
    assert_eq!(std::env::var("CYPHER_CU_SURFACES").as_deref(), Ok("1"));
    let dir = tempfile::tempdir().unwrap();
    let native = native_backend();
    let tcc = native.tcc_status().unwrap();
    assert!(tcc.accessibility);
    assert!(
        Command::new("/usr/bin/clang")
            .args(["-fobjc-arc", "-Wall", "-Werror", "-framework", "Cocoa"])
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/cu-e2e/SurfaceFixture.m"
            ))
            .arg("-o")
            .arg(dir.path().join("Search"))
            .status()
            .unwrap()
            .success()
    );
    let app = App::start(dir.path(), false);
    app.until(|s| s["mode"] == "ordinary").await;
    let b = Arc::new(Restricted {
        native,
        app,
        cover: None,
    });
    let d = DesktopController::new(
        &dir.path().join("data"),
        DesktopHostConfig::local_desktop()
            .with_backend(b.clone())
            .with_host_pid(std::process::id()),
    );
    d.set_settings(&ComputerUseSettings {
        enabled: true,
        ..Default::default()
    })
    .unwrap();
    let allowed = b.clone();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    d.set_approval_bridge(Some(Arc::new(move |chat, qs| {
        let (answer, wait) = tokio::sync::oneshot::channel();
        assert_eq!(chat, "fixture");
        assert_eq!(qs.len(), 1);
        assert!(allowed.window().is_ok());
        let q = &qs[0];
        if q.id.starts_with(cypher_proto::CU_RESUME_PREFIX) {
            assert_eq!(q.options, ["Continue", "Stop"]);
            assert!(q.question.contains("notification permission"));
            tx.send((q.id.clone(), answer)).unwrap();
        } else {
            assert!(q.id.starts_with("computer-use-app-"));
            let card = q.permission.as_ref().unwrap().card.as_ref().unwrap();
            assert!(
                matches!(card.targets.as_slice(),[t] if t.kind=="app" && t.value==allowed.app.bundle
                && t.mark.as_deref()==Some(format!("pid:{}",allowed.app.pid).as_str()))
            );
            answer
                .send(vec![UserInputAnswer {
                    question_id: q.id.clone(),
                    labels: vec![cypher_proto::CU_BACKGROUND_OPTION.into()],
                }])
                .unwrap();
        }
        Ok(wait)
    })));
    let host = b.window().unwrap();
    let open = json!({"action":"open_app","bundleId":b.app.bundle,"activate":false,"observe":true});
    for (i, (mode, kind)) in [
        ("ordinary", "sheet"),
        ("dialog", "dialog"),
        ("popover", "popover"),
    ]
    .into_iter()
    .enumerate()
    {
        fixture_mode(&b, mode).await;
        let id = b.app.state().unwrap()["child"].as_u64().unwrap();
        let attached = d
            .execute_tool("fixture", "desktop_windows", open.clone(), None)
            .await
            .unwrap();
        let result: Value = serde_json::from_str(&attached.text).unwrap();
        assert_eq!(
            result["window"]["windowId"],
            if mode == "popover" {
                json!(host)
            } else {
                json!(id)
            }
        );
        let listing = call(&d, "desktop_windows", json!({})).await;
        assert_eq!(listing["count"], 2);
        if mode == "popover" {
            // The popover extends outside its anchor's bounds and overlaps
            // the host. A host point underneath it must not even be planned.
            let policy = AccessPolicy::with_exclude_pid(std::process::id());
            let parent = b.resolve_window(host, &policy).unwrap();
            let child = b.resolve_window(id as u32, &policy).unwrap();
            let overlap = parent
                .bounds
                .intersect(child.bounds)
                .expect("fixture overlap")
                .center();
            assert!(
                b.native
                    .needs_system_input(
                        &parent,
                        &DesktopAction::Click {
                            x: overlap.x,
                            y: overlap.y,
                            button: MouseButton::Left,
                            clicks: 1
                        },
                        &policy,
                        &CancellationToken::new()
                    )
                    .is_err()
            );
        }
        let target = if mode == "popover" {
            json!(id)
        } else {
            json!(host)
        };
        let before = call(&d, "desktop_inspect_ui", json!({"windowId":target})).await;
        assert_eq!(before["surface"]["kind"], kind);
        assert_eq!(before["windowId"], id);
        assert_eq!(before["surface"]["rootId"], host);
        assert_eq!(before["surface"]["blocking"], mode != "popover");
        assert_eq!(
            before["surface"]["focusedId"],
            if mode == "popover" {
                json!(host)
            } else {
                json!(id)
            }
        );
        let outline = before["outline"].as_str().unwrap();
        assert!(!outline.contains("Parent trap"));
        let line = outline
            .lines()
            .find(|l| l.contains("Confirm"))
            .expect("missing child button")
            .trim_start();
        let button = line.strip_prefix('[').unwrap().split_once(']').unwrap().0;
        if tcc.screen_recording {
            let shot = d
                .execute_tool(
                    "fixture",
                    "desktop_screenshot",
                    json!({"windowId":target}),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(shot.images.len(), 1);
            let meta: Value = serde_json::from_str(&shot.text).unwrap();
            assert_eq!(meta["windowId"], id);
            assert!(meta["imageGeneration"].is_u64());
            assert!(meta["visualGeneration"].is_null());
            println!(
                "{kind} exact single-window pixels={}×{}",
                meta["coordinateSpace"]["imageWidth"], meta["coordinateSpace"]["imageHeight"]
            );
        }
        let action = json!({"type":"ax_press","refId":button});
        act(&d, action.clone(), before["generation"].as_u64()).await;
        b.app.until(|s| s["confirms"] == i + 1).await;
        assert!(
            d.execute_tool(
                "fixture",
                "desktop_act",
                json!({"action":action,
            "expectedGeneration":before["generation"],"screenshotAfter":false}),
                None
            )
            .await
            .is_err()
        );
        println!("{kind} confirmed once; stale ref rejected");
        d.release_for_chat(
            "fixture",
            cypher_engine::computer_use::ReleaseReason::TurnCompleted,
        );
    }
    if tcc.screen_recording {
        // A separate sheet and separate user intent, not a fallback or a
        // replay of the preceding semantic presses.
        fixture_mode(&b, "pointer").await;
        let id = b.app.state().unwrap()["child"].as_u64().unwrap() as u32;
        let policy = AccessPolicy::with_exclude_pid(std::process::id());
        let win = b.resolve_window(id, &policy).unwrap();
        let x = win.bounds.x + 145.;
        let y = win.bounds.y + win.bounds.height - 61.;
        assert!(
            !b.native
                .needs_system_input(
                    &win,
                    &DesktopAction::Click {
                        x,
                        y,
                        button: MouseButton::Left,
                        clicks: 1
                    },
                    &policy,
                    &CancellationToken::new()
                )
                .unwrap()
        );
        let shot = d
            .execute_tool(
                "fixture",
                "desktop_screenshot",
                json!({"windowId":id,
            "region":{"x":x-50.,"y":y-20.,"width":100.,"height":40.}}),
                None,
            )
            .await
            .unwrap();
        let meta: Value = serde_json::from_str(&shot.text).unwrap();
        let space: ScreenshotCoordinateSpace =
            serde_json::from_value(meta["coordinateSpace"].clone()).unwrap();
        assert_eq!((space.logical_width, space.logical_height), (100., 40.));
        let point = space.screen_to_image(x, y);
        let reply = call(
            &d,
            "desktop_act",
            json!({"action":{"type":"click","x":point.x,"y":point.y},
            "expectedGeneration":meta["imageGeneration"],"coordinateSpace":"image",
            "focusMode":"background","screenshotAfter":false}),
        )
        .await;
        assert_eq!(reply["deliveryRoute"], "background_pid");
        b.app
            .until(|s| s["confirms"] == 4 && s["downs"] == 1 && s["ups"] == 1)
            .await;
        println!(
            "native sheet plan=targeted; cropped pixels={}×{}; one directed pair and one confirmation",
            space.image_width, space.image_height
        );
        d.release_for_chat(
            "fixture",
            cypher_engine::computer_use::ReleaseReason::TurnCompleted,
        );
    }
    fixture_mode(&b, "ambiguous").await;
    let ambiguous = d
        .execute_tool(
            "fixture",
            "desktop_inspect_ui",
            json!({"windowId":host}),
            None,
        )
        .await
        .unwrap_err();
    assert!(ambiguous.to_string().contains("[surface.unverified]"));
    assert!(d.active_coordinate_space("fixture").is_none());
    fixture_mode(&b, "multi").await;
    let multi = call(&d, "desktop_windows", open.clone()).await;
    assert_eq!(multi["windowStatus"], "multiple_windows");
    fixture_mode(&b, "permission").await;
    let (resumed, ()) = tokio::join!(
        d.execute_tool("fixture", "desktop_windows", open, None),
        async {
            for attempt in 0..2 {
                let (id, answer) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(d.active_coordinate_space("fixture").is_none());
                assert_eq!(b.app.state().unwrap()["permissionClicks"], 0);
                if attempt == 1 {
                    fixture_mode(&b, "ready").await;
                }
                answer
                    .send(vec![UserInputAnswer {
                        question_id: id,
                        labels: vec![cypher_proto::CU_CONTINUE_ACK.into()],
                    }])
                    .unwrap();
            }
        }
    );
    let resumed: Value = serde_json::from_str(&resumed.unwrap().text).unwrap();
    assert_eq!(resumed["status"], "resumed_reobserve");
    assert_eq!(resumed["dispatch"], "not_sent");
    assert_eq!(resumed["window"]["windowId"], host);
    assert_eq!(resumed["completed"], false);
    assert!(resumed["outline"].as_str().unwrap().contains("*focused*"));
    for (action, observation) in [
        (json!({"type":"type_text","text":"fixture"}), Some(resumed)),
        (json!({"type":"hotkey","key":"return"}), None),
    ] {
        let obs = match observation {
            Some(v) => v,
            None => call(&d, "desktop_inspect_ui", json!({"windowId":host})).await,
        };
        let reply = call(
            &d,
            "desktop_act",
            json!({"action":action,"focusMode":"background",
            "expectedGeneration":obs["generation"],"screenshotAfter":false}),
        )
        .await;
        assert_eq!(reply["deliveryRoute"], "background_pid");
    }
    b.app
        .until(|s| s["searches"] == 1 && s["query"] == "fixture")
        .await;
    // Use a same-process AX read as a runloop barrier before asserting final counters.
    let _ = call(&d, "desktop_inspect_ui", json!({"windowId": host})).await;
    let s = b.app.state().unwrap();
    for (key, n) in [
        ("confirms", if tcc.screen_recording { 4 } else { 3 }),
        ("searches", 1),
        ("permissionClicks", 0),
        ("wrong", 0),
        ("activations", 0),
    ] {
        assert_eq!(s[key], n, "{key}");
    }
    println!(
        "multi unbound; permission recheck + fixture dismissal; query and Return once; traps, permission clicks, activations zero"
    );
    d.shutdown();
}

#[tokio::test]
#[ignore = "opt-in: requires an isolated macOS WindowServer with existing AX permission"]
async fn isolated_engine_search() {
    assert_eq!(std::env::var("CYPHER_CU_SEARCH").as_deref(), Ok("1"));
    let dir = tempfile::tempdir().unwrap();
    let native = native_backend();
    assert!(native.tcc_status().unwrap().accessibility);
    assert!(
        Command::new("/usr/bin/swiftc")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/cu-e2e/SearchFixture.swift"
            ))
            .arg("-o")
            .arg(dir.path().join("Search"))
            .status()
            .unwrap()
            .success()
    );
    let cover = App::start(dir.path(), true);
    cover.until(|s| s["window"].as_u64().unwrap() > 0).await;
    let app = App::start(dir.path(), false);
    app.until(|s| s["window"] == 0).await;
    let b = Arc::new(Restricted {
        native,
        app,
        cover: Some(cover),
    });
    let d = DesktopController::new(
        &dir.path().join("data"),
        DesktopHostConfig::local_desktop()
            .with_backend(b.clone())
            .with_host_pid(std::process::id()),
    );
    d.set_settings(&ComputerUseSettings {
        enabled: true,
        ..Default::default()
    })
    .unwrap();
    let allowed = b.clone();
    d.set_approval_bridge(Some(Arc::new(move |chat, qs| {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let allow = chat == "fixture"
            && allowed.window().is_ok()
            && qs.len() == 1
            && qs[0].id.starts_with("computer-use-app-")
            && qs[0]
                .permission
                .as_ref()
                .and_then(|p| p.card.as_ref())
                .is_some_and(|c| {
                    c.category == "desktop-control"
                        && matches!(c.targets.as_slice(), [t] if
                    t.kind=="app" && t.value==allowed.app.bundle &&
                    t.mark.as_deref()==Some(format!("pid:{}",allowed.app.pid).as_str()))
                });
        let option = if allow {
            cypher_proto::CU_BACKGROUND_OPTION
        } else {
            COMPUTER_USE_DENY_OPTION
        };
        tx.send(
            qs.into_iter()
                .map(|q| UserInputAnswer {
                    question_id: q.id,
                    labels: vec![option.into()],
                })
                .collect(),
        )
        .unwrap();
        Ok(rx)
    })));
    let open = json!({"action":"open_app","bundleId":b.app.bundle,"activate":false,"observe":true});
    for i in 0..2 {
        let start = Instant::now();
        let result = call(&d, "desktop_windows", open.clone()).await;
        assert_eq!(result["activated"], false);
        assert_eq!(result["windowStatus"], "bound");
        assert_eq!(b.app.state().unwrap()["opens"], 1);
        let seen = result["outline"]
            .as_str()
            .is_some_and(|s| s.contains("Find locally"));
        println!(
            "open={i} ms={} loadReceipt={} button={seen}",
            start.elapsed().as_millis(),
            b.app.state().unwrap()["dom"]["submits"] == 0
        );
        if !seen {
            // Timing evidence only. A late receipt never passes first-observation acceptance.
            b.app.until(|s| s["dom"]["submits"] == 0).await;
            panic!(
                "initial open_app observation omitted the local form; load receipt at {}ms, outline present={}",
                start.elapsed().as_millis(),
                result["outline"].is_string()
            );
        }
    }
    let id = b.window().unwrap();
    b.app.until(|s| s["dom"]["submits"] == 0).await;
    let inspect = || call(&d, "desktop_inspect_ui", json!({"windowId":id}));
    let cold = inspect().await;
    let outline = cold["outline"].as_str().unwrap();
    assert!(outline.contains("Find locally") && !outline.contains("NEVER-EXPOSE"));
    let w = b
        .list_windows(&AccessPolicy::with_exclude_pid(std::process::id()))
        .unwrap()
        .remove(0);
    // Classification only: neither the wrapper nor this call can dispatch
    // system input. Use the same AppKit and WKWebView points as SearchProbe.
    let policy = AccessPolicy::with_exclude_pid(std::process::id());
    let plan = |x: f64, y: f64| {
        b.native
            .needs_system_input(
                &w,
                &DesktopAction::Click {
                    x: w.bounds.x + x,
                    y: w.bounds.y + w.bounds.height - y,
                    button: MouseButton::Left,
                    clicks: 1,
                },
                &policy,
                &CancellationToken::new(),
            )
            .unwrap()
    };
    assert!(b.native.process_epoch(w.pid).is_some());
    assert!(
        !plan(80., 291.),
        "native editor should retain targeted delivery"
    );
    assert!(
        plan(295., 245.),
        "raw web mouse needs system state before first post"
    );
    println!("capability: native editor=targeted, WKWebView button=system; no probe clicks");
    act(
        &d,
        json!({"type":"click","x":w.bounds.x+80.0,"y":w.bounds.y+w.bounds.height-291.0}),
        None,
    )
    .await;
    let focused = |r: &Value, name: &str| {
        r["outline"]
            .as_str()
            .unwrap()
            .lines()
            .any(|l| l.contains(name) && l.contains("*focused*"))
    };
    assert!(focused(&inspect().await, "Local address"));
    act(&d, json!({"type":"type_text","text":"local"}), None).await;
    b.app.until(|s| s["address"] == "local").await;
    act(&d, json!({"type":"hotkey","key":"return"}), None).await;
    b.app.until(|s| s["submitted"] == "local").await;
    act(&d, json!({"type":"hotkey","key":"tab"}), None).await;
    b.app.until(|s| s["dom"]["active"] == "q").await;
    assert!(focused(&inspect().await, "Page query"));
    let query = "local 中文🙂 repeated-query 123";
    act(&d, json!({"type":"type_text","text":query}), None).await;
    b.app.until(|s| s["dom"]["query"] == query).await;
    let before = inspect().await;
    assert!(focused(&before, "Page query"));
    let line = before["outline"]
        .as_str()
        .unwrap()
        .lines()
        .find(|l| l.contains("Find locally") && l.contains("[ax_press only]"))
        .unwrap()
        .trim_start();
    let button = line.strip_prefix('[').unwrap().split_once(']').unwrap().0;
    let key = json!({"type":"ax_press","refId":button});
    act(
        &d,
        key.clone(),
        Some(before["generation"].as_u64().unwrap()),
    )
    .await;
    b.app.until(|s| s["dom"]["submits"] == 1).await;
    assert!(
        d.execute_tool(
            "fixture",
            "desktop_act",
            json!({"action":key,
        "expectedGeneration":before["generation"],"screenshotAfter":false}),
            None
        )
        .await
        .is_err()
    );
    let after = inspect().await;
    let result = format!("Found: {query}");
    assert!(after["outline"].as_str().unwrap().contains(&result));
    let s = b.app.state().unwrap();
    assert_eq!(s["dom"]["result"], result);
    assert_eq!(s["dom"]["submits"], 1);
    assert_eq!(s["clicks"], 1);
    assert_eq!(s["submissions"], 1);
    assert_eq!(s["address"], "local");
    assert_eq!(b.window().unwrap(), id);
    // A non-editor hit on a background surface must never authorize the
    // following text to flow into a previously focused address field.
    act(
        &d,
        json!({"type":"click","x":w.bounds.x+80.0,"y":w.bounds.y+w.bounds.height-291.0}),
        None,
    )
    .await;
    assert!(focused(&inspect().await, "Local address"));
    let before = b.app.state().unwrap();
    let blind=d.execute_tool("fixture","desktop_act",json!({
        "actions":[{"type":"click","x":w.bounds.x+30.0,"y":w.bounds.y+w.bounds.height-35.0},
            {"type":"type_text","text":"INVALID"}],"coordinateSpace":"screen","screenshotAfter":false
    }),None).await;
    // Use the same-process AX read as a barrier, never resend any action.
    let _ = inspect().await;
    let after = b.app.state().unwrap();
    println!(
        "blind rejected={} addressUnchanged={} keyCountUnchanged={}",
        blind.is_err(),
        after["address"] == before["address"],
        after["keys"] == before["keys"]
    );
    assert!(
        blind.is_err() && after["address"] == before["address"] && after["keys"] == before["keys"]
    );
    d.shutdown();
}
