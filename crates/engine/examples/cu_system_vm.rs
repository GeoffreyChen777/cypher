//! Real system events. Dedicated, disposable graphical login/VM only!
//! Never a cargo test. The negative and positive paths both require the
//! operator's live terminal confirmation before initializing AppKit.

#[cfg(not(target_os = "macos"))]
fn main() {
    panic!("macOS only")
}

#[cfg(target_os = "macos")]
fn main() {
    vm::run()
}

#[cfg(target_os = "macos")]
mod vm {
    use base64::Engine as _;
    use cypher_desktop_control::{DesktopBackend, native_backend};
    use cypher_engine::{DesktopController, DesktopHostConfig};
    use cypher_proto::{ComputerUseSettings, DesktopToolReply, UserInputAnswer};
    use serde_json::{Value, json};
    use std::{
        ffi::c_void,
        fs,
        io::{IsTerminal, Write},
        path::{Path, PathBuf},
        process::{Child, Command},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {
        fn NSApplicationLoad() -> bool;
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source: bool) -> i32;
        fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
    }

    fn notice(message: &str) {
        let mut terminal = std::io::stdout().lock();
        writeln!(terminal, "{message}").expect("interactive terminal closed");
        terminal.flush().expect("cannot display confirmation");
    }

    pub fn run() {
        assert_eq!(
            std::env::args().nth(1).as_deref(),
            Some("--isolated-graphical-login")
        );
        assert_eq!(
            std::env::var("CYPHER_CU_SYSTEM_VM").as_deref(),
            Ok("disposable-no-user-apps")
        );
        assert!(std::io::stdin().is_terminal() && std::io::stdout().is_terminal());
        notice(
            "REAL GLOBAL INPUT. Confirm this is a dedicated disposable GUI login or VM, NOT a daily desktop. Type ISOLATED-GUI-ONLY to continue.",
        );
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ISOLATED-GUI-ONLY");
        assert!(unsafe { NSApplicationLoad() });
        let worker = std::thread::spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(100), exercise())
                        .await
                        .unwrap()
                })
        });
        while !worker.is_finished() {
            unsafe {
                CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.02, true);
            }
        }
        worker.join().unwrap();
    }

    struct Fixture {
        child: Child,
        bundle: String,
        path: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Fixture {
        fn start(root: &Path, cover: bool) -> Self {
            let bundle = format!("ai.mvp-lab.test.cu23.{}", uuid::Uuid::new_v4());
            let app = root.join(format!("{bundle}.app/Contents"));
            fs::create_dir_all(app.join("MacOS")).unwrap();
            fs::write(
                app.join("Info.plist"),
                format!(
                    "<plist version=\"1.0\"><dict>
              <key>CFBundleExecutable</key><string>Probe</string>
              <key>CFBundleIdentifier</key><string>{bundle}</string>
              <key>CFBundlePackageType</key><string>APPL</string></dict></plist>"
                ),
            )
            .unwrap();
            let exe = app.join("MacOS/Probe");
            fs::copy(root.join("Probe"), &exe).unwrap();
            let mut cmd = Command::new(exe);
            cmd.current_dir(root)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", root)
                .env("CFFIXED_USER_HOME", root)
                .env("TMPDIR", root)
                .env("CU_DISPOSABLE_GRAPHICAL_LOGIN", "confirmed")
                .arg("--isolated-fixture");
            if cover {
                cmd.arg("--cover");
            }
            Self {
                child: cmd.spawn().unwrap(),
                bundle,
                path: root.join(if cover { "cover.json" } else { "target.json" }),
            }
        }

        fn state(&self) -> Option<Value> {
            let v: Value = serde_json::from_slice(&fs::read(&self.path).ok()?).ok()?;
            assert_eq!(v["pid"], self.child.id());
            Some(v)
        }

        async fn until(&self, ok: impl Fn(&Value) -> bool) -> Value {
            let start = Instant::now();
            loop {
                if let Some(v) = self.state().filter(|v| ok(v)) {
                    return v;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(6),
                    "missing receiver proof"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    struct Frame {
        generation: u64,
        image: image::RgbImage,
    }
    impl Frame {
        fn read(reply: DesktopToolReply, status: Option<&str>) -> Self {
            let v: Value = serde_json::from_str(&reply.text).unwrap();
            if let Some(s) = status {
                assert_eq!(v["status"], s);
                assert_eq!(v["effectVerified"], false);
                if s == "dispatched_unverified" {
                    assert_eq!(v["deliveryRoute"], "system_input");
                }
            }
            assert_eq!(reply.images.len(), 1);
            let raw = base64::engine::general_purpose::STANDARD
                .decode(&reply.images[0].data)
                .unwrap();
            let image = image::load_from_memory(&raw).unwrap().to_rgb8();
            let meta = if status.is_some() {
                &v["screenshot"]
            } else {
                &v
            };
            assert_eq!(meta["coordinateSpace"]["imageWidth"], image.width());
            Self {
                generation: meta["visualGeneration"].as_u64().unwrap(),
                image,
            }
        }

        // Locate by actual window pixels, not a window offset, DOM geometry or
        // AX action. Scale the gesture using the observed physical width.
        fn target(&self, color: [u8; 3]) -> (f64, f64, f64) {
            let (mut l, mut r, mut t, mut b) = (u32::MAX, 0, u32::MAX, 0);
            for (x, y, p) in self.image.enumerate_pixels() {
                if p.0.iter().zip(color).all(|(&c, val)| c.abs_diff(val) < 18) {
                    l = l.min(x);
                    r = r.max(x);
                    t = t.min(y);
                    b = b.max(y);
                }
            }
            assert!(r > l && b > t, "visual landmark missing");
            (f64::from(l), f64::from(t + b) / 2., f64::from(r - l + 1))
        }

        fn click(&self, color: [u8; 3]) -> Value {
            let (l, y, w) = self.target(color);
            json!({"type":"click","x":l+w/2.,"y":y})
        }

        fn drag(&self, color: [u8; 3], width: f64, distance: f64, ms: u64) -> Value {
            let (l, y, w) = self.target(color);
            let x = l + 20. * w / width;
            json!({"type":"drag","fromX":x,"fromY":y,"toX":x+distance*w/width,"toY":y,"durationMs":ms})
        }

        async fn act(&self, d: &DesktopController, a: Value, status: &str) -> Self {
            let r = d
                .execute_tool(
                    "fixture",
                    "desktop_act",
                    json!({"action":a,
                "expectedGeneration":self.generation}),
                    None,
                )
                .await
                .unwrap();
            Self::read(r, Some(status))
        }
    }

    const BUTTON: [u8; 3] = [222, 43, 99];
    const EDIT: [u8; 3] = [35, 190, 154];
    const PAD: [u8; 3] = [55, 92, 222];
    const TILE: [u8; 3] = [223, 143, 34];
    const SENT: &str = "dispatched_unverified";

    async fn exercise() {
        let tcc = native_backend().tcc_status().unwrap();
        assert!(
            tcc.accessibility && tcc.screen_recording && tcc.macos_supported,
            "existing permissions required"
        );
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("main.swift"),
            include_str!("../../../scripts/cu-e2e/SystemTarget.swift"),
        )
        .unwrap();
        assert!(
            Command::new("/usr/bin/swiftc")
                .current_dir(root)
                .args(["main.swift", "-o", "Probe"])
                .status()
                .unwrap()
                .success()
        );
        let app = Fixture::start(root, false);
        let state = app.until(|v| v["dom"]["clicks"] == 0).await;
        let cover = Fixture::start(root, true);
        cover
            .until(|v| v["key"] == true && v["active"] == true)
            .await;
        let wid = state["window"].as_u64().unwrap();
        let pid = app.child.id();
        let bundle = app.bundle.clone();
        let d = DesktopController::new(&root.join("engine"), DesktopHostConfig::local_desktop());
        d.set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
        let n = Arc::new(AtomicUsize::new(0));
        let calls = n.clone();
        d.set_approval_bridge(Some(Arc::new(move |chat, qs| {
            assert_eq!(chat, "fixture");
            assert_eq!(calls.fetch_add(1, Ordering::SeqCst), 0);
            assert_eq!(qs.len(), 1);
            let q = &qs[0];
            assert!(q.id.starts_with("computer-use-app-"));
            assert!(
                q.options
                    .iter()
                    .any(|o| o == cypher_proto::CU_ALLOW_SESSION_OPTION)
            );
            let card = q.permission.as_ref().unwrap().card.as_ref().unwrap();
            assert!(
                matches!(card.targets.as_slice(),[t] if t.kind=="app" && t.value==bundle &&
                t.mark.as_deref()==Some(format!("pid:{pid}").as_str()))
            );
            let (tx, rx) = tokio::sync::oneshot::channel();
            tx.send(vec![UserInputAnswer {
                question_id: q.id.clone(),
                labels: vec![cypher_proto::CU_ALLOW_SESSION_ACK.into()],
            }])
            .unwrap();
            Ok(rx)
        })));
        let shot = d
            .execute_tool(
                "fixture",
                "desktop_screenshot",
                json!({"windowId":wid,"format":"png"}),
                None,
            )
            .await
            .unwrap();
        let f = Frame::read(shot, None);
        let f = f.act(&d, f.click(BUTTON), "not_sent_reobserve").await;
        app.until(|v| v["active"] == true && v["key"] == true && v["dom"]["downs"] == 0)
            .await;
        let f = f.act(&d, f.click(BUTTON), SENT).await;
        app.until(|v| v["dom"]["clicks"] == 1 && v["dom"]["meta"] == 0)
            .await;
        let f = f.act(&d, f.click(EDIT), SENT).await;
        app.until(|v| v["dom"]["editor"] == true).await;
        let text = "abc中文🙂 input across chunks";
        let f = f
            .act(&d, json!({"type":"type_text","text":text}), SENT)
            .await;
        app.until(|v| v["dom"]["value"] == text).await;
        let f = f
            .act(&d, json!({"type":"hotkey","spec":"return"}), SENT)
            .await;
        app.until(|v| v["dom"]["result"] == text && v["dom"]["submits"] == 1)
            .await;
        let f = f.act(&d, f.drag(PAD, 380., 200., 600), SENT).await;
        app.until(|v| {
            v["dom"]["ink"].as_u64().unwrap_or(0) >= 200
                && v["dom"]["moves"].as_u64().unwrap_or(0) >= 4
        })
        .await;
        let f = f.act(&d, f.drag(TILE, 60., 140., 600), SENT).await;
        let s = app.until(|v| v["dom"]["ups"] == 4).await;
        let dom = &s["dom"];
        assert!((dom["position"].as_f64().unwrap() - 180.).abs() <= 2.);
        for (k, v) in [
            ("clicks", 1),
            ("meta", 0),
            ("bad", 0),
            ("submits", 1),
            ("enter", 1),
            ("downs", 4),
        ] {
            assert_eq!(dom[k], v, "{k}");
        }
        assert_eq!(dom["result"], text);
        assert_eq!(cover.state().unwrap()["events"], 0);
        assert_eq!(n.load(Ordering::SeqCst), 1);
        notice(
            "PASS receipt: ordinary click, exact text, one submit, continuous ink, held moves and tile displacement",
        );

        let action = f.drag(PAD, 380., 220., 3000);
        let args = json!({"action":action,"expectedGeneration":f.generation});
        let (stopped, ()) = tokio::join!(
            d.execute_tool("fixture", "desktop_act", args, None),
            async {
                app.until(|v| v["dom"]["held"] == "pad").await;
                d.stop_desktop_control(Some("fixture"));
            }
        );
        assert!(stopped.is_err() && d.active_lock_holder().is_none());
        app.until(|v| v["dom"]["held"] == "" && v["dom"]["ups"] == 5)
            .await;
        assert!(
            !unsafe { CGEventSourceButtonState(0, 0) },
            "mouse still held"
        );
        assert_eq!(cover.state().unwrap()["events"], 0);
        d.shutdown();
        notice("PASS interruption: one release, no residual session hold, no decoy input");
    }
}
