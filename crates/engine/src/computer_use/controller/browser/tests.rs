use super::*;
use crate::computer_use::DesktopHostConfig;
use cypher_desktop_control::MockDesktopBackend;
use cypher_proto::{ComputerUseSettings, UserInputAnswer};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

const URL: &str = "https://fixture.cu22.test/";
pub(super) static FIXTURE_CHROME: OnceLock<PathBuf> = OnceLock::new();
pub(super) static DRAGGING: tokio::sync::Notify = tokio::sync::Notify::const_new();

// A one-request loopback HTTP *origin*, not a debug endpoint. The browser
// never learns its address. Production has neither this resolver nor HTTP.
pub(super) async fn fixture(mut url: Url) -> Result<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    assert_eq!(url.domain(), Some("fixture.cu22.test"));
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    url.set_scheme("http").unwrap();
    url.set_port(Some(addr.port())).unwrap();
    let path = url.path().to_owned();
    let serve = async move {
        let (mut socket, peer) = server.accept().await.unwrap();
        assert!(peer.ip().is_loopback());
        let mut buf = vec![];
        while !buf.ends_with(b"\r\n\r\n") && buf.len() < 4096 {
            buf.push(socket.read_u8().await.unwrap());
        }
        let req = String::from_utf8(buf).unwrap().to_ascii_lowercase();
        assert!(req.starts_with(&format!("get {path} http/1.1\r\n")));
        assert!(!req.contains("cookie:") && !req.contains("authorization:"));
        let headers = match path.as_str() {
            "/http-redirect" => "302 Found\r\nLocation: /unapproved",
            "/attachment" => "200 OK\r\nContent-Disposition: attachment",
            "/http-refresh" => "200 OK\r\nRefresh: 0;url=/unapproved",
            _ => "200 OK",
        };
        let html = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/cu-e2e/IsolatedPage.html"
        ));
        let response = format!(
            "HTTP/1.1 {headers}\r\nContent-Type: text/html; charset=UTF-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
            html.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    };
    let (_, response) = tokio::join!(
        serve,
        fetch(
            url,
            addr,
            reqwest::Client::builder().tls_built_in_root_certs(false),
        )
    );
    response
}

fn pinned_fixture() -> tempfile::TempDir {
    // mac-arm64 CfT is ad-hoc signed, NOT a Developer ID. This exception is
    // test-only and authenticates the whole archive, never just the launcher.
    let archive = std::env::var_os("CU_TEST_CFT_ZIP")
        .expect("supply official CfT 159.0.8154.112 mac-arm64 archive");
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let copy = dir.path().join("chrome.zip");
    std::fs::copy(archive, &copy).unwrap();
    let mut sha = Sha256::new();
    std::io::copy(&mut std::fs::File::open(&copy).unwrap(), &mut sha).unwrap();
    assert_eq!(
        format!("{:x}", sha.finalize()),
        "5e17989f49537c43cc79c976d395f59fdae24d3e5c819922fd7ead662d9ad743"
    );
    assert!(
        std::process::Command::new("/usr/bin/ditto")
            .env_clear()
            .args(["-x", "-k"])
            .arg(copy)
            .arg(dir.path())
            .status()
            .unwrap()
            .success()
    );
    FIXTURE_CHROME.set(dir.path().join("chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing")).unwrap();
    dir
}

struct Witness(std::process::Child);
impl Witness {
    fn start(dir: &std::path::Path) -> Self {
        use std::{
            io::Read,
            process::{Command, Stdio},
        };
        let exe = dir.join("watch");
        assert!(
            Command::new("/usr/bin/swiftc")
                .args(["-j", "2"])
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../scripts/cu-e2e/ChromeWatch.swift"
                ))
                .arg("-o")
                .arg(&exe)
                .status()
                .unwrap()
                .success()
        );
        let mut witness = Self(
            Command::new(exe)
                .env_clear()
                .current_dir(dir)
                .env("HOME", dir)
                .env("CFFIXED_USER_HOME", dir)
                .env("TMPDIR", dir)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut ready = [0];
        witness
            .0
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut ready)
            .unwrap();
        assert_eq!(ready, [1]);
        witness
    }
    fn finish(mut self, dir: &std::path::Path) {
        use std::io::Read;
        std::fs::write(dir.join("finished"), []).unwrap();
        let status = self.0.wait().unwrap();
        let mut report = String::new();
        self.0
            .stdout
            .as_mut()
            .unwrap()
            .read_to_string(&mut report)
            .unwrap();
        print!("{report}");
        assert!(status.success());
    }
}
impl Drop for Witness {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn host() -> (
    tempfile::TempDir,
    DesktopController,
    Arc<MockDesktopBackend>,
) {
    let dir = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockDesktopBackend::new());
    let desktop = DesktopController::new(
        dir.path(),
        DesktopHostConfig::local_desktop().with_backend(mock.clone()),
    );
    desktop
        .set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    desktop.set_approval_bridge(Some(Arc::new(|chat, qs| {
        assert_eq!(chat, "fixture");
        assert_eq!(qs.len(), 1);
        let q = &qs[0];
        let targets = &q
            .permission
            .as_ref()
            .unwrap()
            .card
            .as_ref()
            .unwrap()
            .targets;
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].kind, "url");
        assert!(targets[0].value.starts_with(URL));
        assert_eq!(
            q.options,
            [tools::BROWSER_ALLOW, tools::COMPUTER_USE_DENY_OPTION]
        );
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(vec![UserInputAnswer {
            question_id: q.id.clone(),
            labels: vec![tools::BROWSER_ALLOW.into()],
        }])
        .unwrap();
        Ok(rx)
    })));
    (dir, desktop, mock)
}

async fn run(desktop: &DesktopController, args: Value) -> (Value, Vec<u8>) {
    let tool = if args["action"].is_object() {
        "desktop_act"
    } else {
        "desktop_windows"
    };
    let reply = desktop
        .execute_tool("fixture", tool, args, None)
        .await
        .unwrap();
    assert!(!reply.is_error);
    assert_eq!(reply.images.len(), 1);
    let data: Value = serde_json::from_str(&reply.text).unwrap();
    assert_eq!(data["deliveryRoute"], "isolated_chrome");
    assert_eq!(data["effectVerified"], false);
    assert!(!reply.text.contains("sessionId") && !reply.text.contains("targetId"));
    (data, STANDARD.decode(&reply.images[0].data).unwrap())
}

fn act(state: &Value, action: Value) -> Value {
    json!({"target":"isolated_browser","expectedGeneration":state["generation"],"action":action})
}
fn receipt(state: &Value) -> &str {
    state["outline"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["name"].as_str())
        .find(|s| s.starts_with("result="))
        .expect("missing page receipt")
}
fn identity(desktop: &DesktopController) -> (u32, PathBuf) {
    lock(&desktop.inner.lock_state)
        .as_ref()
        .unwrap()
        .browser
        .as_ref()
        .unwrap()
        .pipe
        .identity()
}
fn cleaned((pid, path): (u32, PathBuf)) {
    assert!(!path.exists());
    // SAFETY: signal zero only checks existence of our recorded child.
    assert_eq!(unsafe { libc::kill(pid as i32, 0) }, -1);
}

#[test]
fn private_addresses_and_unapproved_destinations() {
    for ip in [
        "127.0.0.1",
        "10.0.0.1",
        "0.0.0.0",
        "100.64.0.1",
        "172.20.1.1",
        "169.254.169.254",
        "192.0.2.1",
        "192.168.1.1",
        "198.18.1.1",
        "224.0.0.1",
        "168.63.129.16",
    ] {
        assert!(!public(ip.parse().unwrap()), "{ip}");
    }
    for url in [
        "file:///tmp/x",
        "javascript:print()",
        "http://localhost/",
        "https://127.1/",
        "https://[::1]/",
        "https://localhost/",
        "https://a.local/",
        "https://a.internal/",
        "https://a.org:443/",
        "https://user@a.org/",
        "data:text/html,test",
        "https://a.org/?token=x",
        "https://a.org/%2f",
        "https://a.org/../x",
        "https://a.org/#x",
        "https://a.org/login",
        "https://a.org/ --no-sandbox",
        "https://a.org:3000/",
        "https://xn--bad.org/",
    ] {
        assert!(tools::browser_url(url).is_err(), "{url}");
    }
    assert!(tools::browser_url("https://a.org/page.html").is_ok());
}

#[tokio::test]
async fn deny_redirects_and_attachments_at_origin() {
    for path in ["http-redirect", "attachment", "http-refresh"] {
        let url = Url::parse(&format!("{URL}{path}")).unwrap();
        let response = tokio::time::timeout(Duration::from_secs(3), document(url))
            .await
            .unwrap();
        assert_eq!(response.unwrap_err(), error(FETCH));
    }
}

#[tokio::test]
async fn browser_scope_never_inherits_native_approval_or_arguments() {
    let (_dir, desktop, mock) = host();
    for field in [
        "path",
        "target",
        "sessionId",
        "targetId",
        "args",
        "profile",
        "method",
        "evaluate",
        "activate",
        "javascript",
        "command",
    ] {
        let open = json!({"action":"open_browser","url":URL,field:"anything"});
        assert!(Request::parse("desktop_windows", open).is_err());
    }
    for action in [
        json!({"type":"click","x":-1,"y":0}),
        json!({"type":"click","x":1024,"y":0}),
        json!({"type":"click","x":1,"y":0,"modifiers":["cmd"]}),
        json!({"type":"hotkey","spec":"cmd+v"}),
        json!({"type":"hotkey","spec":"cmd+l"}),
        json!({"type":"type_text","text":"x","paste":true}),
        json!({"type":"ax_press","refId":"e1"}),
        json!({"type":"drag","fromX":1,"fromY":5,"toX":200,"toY":768}),
    ] {
        assert!(Request::parse("desktop_act", act(&json!({"generation":1}), action)).is_err());
    }
    for label in [
        tools::COMPUTER_USE_APPROVE_ALL_APPS_OPTION,
        tools::COMPUTER_USE_APPROVE_OPTION,
        tools::COMPUTER_USE_DENY_OPTION,
        tools::BROWSER_ALLOW,
    ] {
        desktop.set_approval_bridge(Some(Arc::new(move |_, qs| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let question_id = if label == tools::BROWSER_ALLOW {
                String::new()
            } else {
                qs[0].id.clone()
            };
            tx.send(vec![UserInputAnswer {
                question_id,
                labels: vec![label.into()],
            }])
            .unwrap();
            Ok(rx)
        })));
        let e = desktop
            .execute_tool(
                "fixture",
                "desktop_windows",
                json!({"action":"open_browser","url":URL}),
                None,
            )
            .await
            .unwrap_err();
        assert!(e.to_string().contains("denied"));
    }
    assert!(mock.recorded_actions().is_empty());
}

#[tokio::test]
async fn browser_requires_esc_and_respects_blocklist_before_prompting() {
    for deny_esc in [true, false] {
        let (_dir, desktop, mock) = host();
        desktop.set_approval_bridge(Some(Arc::new(|_, _| panic!("policy precedes approval"))));
        if deny_esc {
            mock.set_esc_unavailable(true);
        } else {
            let mut settings = desktop.settings().unwrap();
            settings.blocked_bundle_ids.push("com.google.Chrome".into());
            desktop.set_settings(&settings).unwrap();
        }
        let result = desktop
            .execute_tool(
                "fixture",
                "desktop_windows",
                json!({"action":"open_browser","url":URL}),
                None,
            )
            .await;
        assert!(result.is_err());
        assert!(mock.recorded_actions().is_empty());
    }
}

#[tokio::test]
async fn isolated_subrun_forbids_native_and_mismatched_page_before_approval() {
    let (_dir, desktop, mock) = host();
    let guard = desktop.acquire_guard("fixture").unwrap();
    let mut tracker = super::super::SubRunTracker::new(4, None, None, guard.cancel_token().clone());
    tracker.browser_url = Some(URL.into());
    let tracker = Arc::new(std::sync::Mutex::new(tracker));
    lock(&desktop.inner.active_subruns).insert("fixture".into(), tracker.clone());
    desktop.set_approval_bridge(Some(Arc::new(|_, _| {
        panic!("wrong target must never prompt")
    })));
    for (tool, args) in [
        ("desktop_screenshot", json!({})),
        (
            "desktop_windows",
            json!({"action":"open_browser","url":format!("{URL}different")}),
        ),
    ] {
        let err = desktop
            .execute_tool("fixture", tool, args, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("target mismatch"));
    }
    let state = lock(&tracker);
    assert_eq!(state.steps_executed, 2);
    assert!(!state.actions.join(" ").contains("different"));
    assert!(mock.recorded_screenshots().is_empty());
}

async fn exercise_interrupts() {
    for mode in ["escape", "stop", "revoke", "drop", "actor_end"] {
        let (_dir, desktop, mock) = host();
        let (s, _) = run(
            &desktop,
            json!({"action":"open_browser","url":format!("{URL}cancel")}),
        )
        .await;
        let child = identity(&desktop);
        let drag = act(
            &s,
            json!({"type":"drag","fromX":50,"fromY":150,"toX":251,"toY":150,"durationMs":3000}),
        );
        let worker = desktop.clone();
        let task = tokio::spawn(async move {
            worker
                .execute_tool("fixture", "desktop_act", drag, None)
                .await
        });
        tokio::time::timeout(Duration::from_secs(3), DRAGGING.notified())
            .await
            .unwrap();
        assert!(
            desktop
                .execute_tool(
                    "fixture",
                    "desktop_windows",
                    json!({"action":"observe_browser"}),
                    None
                )
                .await
                .is_err()
        );
        match mode {
            "escape" => assert!(mock.trigger_escape()),
            "stop" => assert!(desktop.stop_desktop_control(Some("fixture")).stopped),
            "revoke" => {
                desktop
                    .set_settings(&ComputerUseSettings::default())
                    .unwrap();
            }
            "drop" => task.abort(),
            "actor_end" => {
                let guard = desktop.acquire_guard("fixture").unwrap();
                desktop.retire_browser_run(&guard);
                assert!(guard.is_cancelled());
            }
            _ => unreachable!(),
        }
        if mode == "drop" {
            assert!(task.await.unwrap_err().is_cancelled());
        } else {
            assert!(task.await.unwrap().is_err());
        }
        assert!(desktop.active_lock_holder().is_none());
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut tick = tokio::time::interval(Duration::from_millis(10));
            while child.1.exists() {
                tick.tick().await;
            }
        })
        .await
        .unwrap();
        cleaned(child);
        println!(
            "interrupted={mode} after held moves; released lock, reaped child and removed profile"
        );
    }
}

async fn exercise_tab_and_button() {
    let (_dir, desktop, _mock) = host();
    let (state, _) = run(&desktop, json!({"action":"open_browser","url":URL})).await;
    let child = identity(&desktop);
    let text = json!({"type":"type_text","text":"按钮🙂"});
    let refused = desktop
        .execute_tool("fixture", "desktop_act", act(&state, text.clone()), None)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("No key sent"));
    let (s, _) = run(&desktop, act(&state, json!({"type":"hotkey","spec":"tab"}))).await;
    assert_eq!(s["focusedRole"], "textbox");
    let (s, _) = run(&desktop, act(&s, text)).await;
    let (s, _) = run(&desktop, act(&s, json!({"type":"click","x":250,"y":40}))).await;
    assert_eq!(
        receipt(&s),
        "result=按钮🙂; submits=1; down=1; held=0; up=1; bad=0; ink=0; dx=0; keys=0; y=0"
    );
    desktop.release_for_chat("fixture", crate::computer_use::ReleaseReason::TurnCompleted);
    cleaned(child);
    println!(
        "confirmed Tab focus and exactly one trusted pointer submit after refused unfocused typing"
    );
}

async fn exercise_denials() {
    for path in [
        "upload",
        "download",
        "popup",
        "permission",
        "sensitive",
        "redirect",
        "hash",
        "exit",
        "timeout",
    ] {
        let (_dir, desktop, mock) = host();
        let open = json!({"action":"open_browser","url":format!("{URL}{path}")});
        if matches!(path, "upload" | "download" | "popup") {
            let err = desktop
                .execute_tool("fixture", "desktop_windows", open, None)
                .await
                .unwrap_err();
            assert!(err.to_string().contains("Sensitive"));
        } else {
            let (s, _) = run(&desktop, open).await;
            let child = identity(&desktop);
            if path == "permission" {
                mock.set_tcc_status(cypher_desktop_control::TccStatus {
                    accessibility: false,
                    screen_recording: true,
                    macos_supported: true,
                });
            }
            if matches!(path, "timeout" | "exit") {
                let mut slot = lock(&desktop.inner.lock_state);
                let pipe = &mut slot.as_mut().unwrap().browser.as_mut().unwrap().pipe;
                if path == "exit" {
                    pipe.simulate_exit();
                } else {
                    pipe.simulate_wedged_child();
                }
            }
            let action = act(&s, json!({"type":"click","x":50,"y":470}));
            let err = desktop
                .execute_tool("fixture", "desktop_act", action, None)
                .await
                .unwrap_err()
                .to_string();
            let expected = match path {
                "permission" => "Accessibility",
                "exit" => "pipe closed",
                "timeout" => "timed out",
                "sensitive" => "Sensitive",
                _ => "changed",
            };
            assert!(err.contains(expected), "{path}: {err}");
            cleaned(child);
        }
        assert!(
            desktop
                .execute_tool(
                    "fixture",
                    "desktop_windows",
                    json!({"action":"observe_browser"}),
                    None
                )
                .await
                .is_err()
        );
        assert!(mock.recorded_screenshots().is_empty() && mock.recorded_actions().is_empty());
        println!("fail-closed={path}; no fallback");
    }
}

#[tokio::test]
#[ignore = "real SHA-256-pinned isolated Chrome, no live model, no real web"]
async fn real_isolated_chrome() {
    let chrome = pinned_fixture();
    let witness = Witness::start(chrome.path());
    let rounds: usize = std::env::var("CU_ROUNDS")
        .unwrap_or_else(|_| "1".into())
        .parse()
        .unwrap();
    assert!((1..=30).contains(&rounds));
    for i in 1..=rounds {
        let (_dir, desktop, mock) = host();
        let start = std::time::Instant::now();
        let (state, _) = run(&desktop, json!({"action":"open_browser","url":URL})).await;
        let cold = start.elapsed().as_millis();
        let child = identity(&desktop);
        assert!(receipt(&state).starts_with("result=; submits=0; down=0;"));
        assert!(
            desktop
                .execute_tool("fixture", "desktop_screenshot", json!({}), None)
                .await
                .is_err()
        );
        assert!(
            desktop
                .execute_tool(
                    "fixture",
                    "desktop_act",
                    json!({"action":{"type":"click","x":80,"y":40}}),
                    None
                )
                .await
                .is_err()
        );
        let click = act(&state, json!({"type":"click","x":80,"y":40}));
        let (s, _) = run(&desktop, click.clone()).await;
        assert_eq!(s["focusedRole"], "textbox");
        assert!(
            desktop
                .execute_tool("fixture", "desktop_act", click, None)
                .await
                .is_err()
        );
        assert!(
            desktop
                .execute_tool(
                    "other",
                    "desktop_windows",
                    json!({"action":"observe_browser"}),
                    None
                )
                .await
                .is_err()
        );
        let (s, _) = run(
            &desktop,
            act(&s, json!({"type":"type_text","text":"abc中文🙂"})),
        )
        .await;
        let (s, _) = run(&desktop, act(&s, json!({"type":"hotkey","spec":"enter"}))).await;
        assert!(
            receipt(&s).starts_with("result=abc中文🙂; submits=1; down=1;"),
            "{}",
            receipt(&s)
        );
        // Canvas' default butt cap covers [50,251): 201 full pixel columns.
        let (s, img) = run(
            &desktop,
            act(
                &s,
                json!({"type":"drag","fromX":50,"fromY":150,"toX":251,"toY":150,"durationMs":240}),
            ),
        )
        .await;
        assert!(receipt(&s).contains("ink=201;"), "{}", receipt(&s));
        let image = image::load_from_memory(&img).unwrap().to_rgb8();
        assert_eq!(image.dimensions(), (1024, 768));
        assert!((50..=250).all(|x| image[(x, 150)].0 == [255, 0, 0]));
        let (s, img) = run(
            &desktop,
            act(
                &s,
                json!({"type":"drag","fromX":50,"fromY":265,"toX":190,"toY":265,"durationMs":240}),
            ),
        )
        .await;
        let image = image::load_from_memory(&img).unwrap().to_rgb8();
        assert_eq!(image[(190, 265)].0, [0, 136, 153]);
        assert_ne!(image[(50, 265)].0, [0, 136, 153]);
        let (s, _) = run(
            &desktop,
            act(&s, json!({"type":"scroll","x":300,"y":400,"deltaY":120})),
        )
        .await;
        let result = receipt(&s);
        assert!(
            result.starts_with("result=abc中文🙂; submits=1; down=3; held=")
                && result.ends_with("up=3; bad=0; ink=201; dx=140; keys=1; y=120"),
            "{result}"
        );
        assert!(
            result
                .split("held=")
                .nth(1)
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .parse::<usize>()
                .unwrap()
                >= 12
        );
        let (again, _) = run(&desktop, json!({"action":"observe_browser"})).await;
        assert_eq!(receipt(&again), result);
        assert_ne!(again["generation"], s["generation"]);
        if i % 2 == 0 {
            desktop
                .execute_tool(
                    "fixture",
                    "desktop_windows",
                    json!({"action":"close_browser"}),
                    None,
                )
                .await
                .unwrap();
        } else {
            assert!(desktop.stop_desktop_control(Some("fixture")).stopped);
        }
        cleaned(child);
        assert!(mock.recorded_actions().is_empty() && mock.recorded_screenshots().is_empty());
        println!("round={i} openMs={cold} {result} clean");
    }
    exercise_tab_and_button().await;
    exercise_interrupts().await;
    exercise_denials().await;
    witness.finish(chrome.path());
}
