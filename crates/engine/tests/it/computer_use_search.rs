//! Opt-in engine → native backend → disposable inactive WKWebView. No model,
//! global window list, HUD, screenshots, system settings or foreground paths.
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
        let start = Instant::now();
        while !self.state().as_ref().is_some_and(&predicate) {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "missing receipt or interrupted"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }
}

struct Restricted {
    native: NativeDesktopBackend,
    app: App,
    cover: App,
}

fn denied() -> DesktopError {
    DesktopError::InvalidArgument {
        detail: "outside disposable fixture".into(),
    }
}

impl Restricted {
    fn window(&self) -> DesktopResult<u32> {
        let s = self.cover.state().ok_or_else(denied)?;
        if s["clicks"] != 0 || s["keys"] != 0 || s["scrolls"] != 0 || s["drags"] != 0 {
            return Err(denied());
        }
        self.app.state().ok_or_else(denied)?["window"]
            .as_u64()
            .and_then(|id| id.try_into().ok())
            .ok_or_else(denied)
    }
}

impl DesktopBackend for Restricted {
    fn await_window_content(&self, budget_ms: u64) {
        assert!(self.window().is_ok());
        self.native.await_window_content(budget_ms);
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
        Ok(vec![w])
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
        self.resolve_app(q)?;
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
        _: &ScreenshotRequest,
        _: &AccessPolicy,
    ) -> DesktopResult<ScreenshotOutput> {
        Err(denied())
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
    let b = Arc::new(Restricted { native, app, cover });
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
        assert!(seen, "initial open_app observation omitted the local form");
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
