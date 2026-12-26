//! `targetDeviceId` routing — engine A forwards device-addressed RPCs
//! to engine B through B's device-room relay (host relay on B, link cache on A), with a
//! minimal in-memory device-room standing in for the edge DO (route client→host with
//! `from` stamped, host→client by `to`).

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;

use cypher_doc::SessionCommandPayload;
use cypher_engine::{EngineCore, HarnessRegistry};
use cypher_harness::{Harness, HarnessError, RunControls};
use cypher_proto::{AgentEvent, HarnessId, Model, ReasoningLevel, RunRequest, SteeringMode};
use cypher_rpc::{LinkCache, LinkCacheConfig, StaticToken, methods};

// ---------------------------------------------------------------------------
// Engine fixtures
// ---------------------------------------------------------------------------

/// Instant mock harness so a forwarded QueueCommand fully executes on the target.
fn registry() -> Arc<HarnessRegistry> {
    let harness = support::TestHarness::scripted(
        HarnessId::Mock,
        "Instant",
        vec![
            support::session_started(HarnessId::Mock, "instant-1", "/tmp", "hs-1", "a-1"),
            support::text("remote reply"),
            support::done("hs-1"),
        ],
    )
    .reasoning(&[]);
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(harness));
    Arc::new(registry)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn target_device_id_routes_over_the_relay() {
    let (relay_url, _relay) = support::relay::fake_device_room().await;
    let dirs = tempfile::tempdir().expect("tempdir");

    // Engine B hosts its device room on the fake relay.
    let core_b = support::assemble_device(&dirs.path().join("b"), "device-b", registry());
    let _host = core_b.start_host_relay(&relay_url);

    // Engine A dials peers through the same relay.
    let core_a = support::assemble_device(&dirs.path().join("a"), "device-a", registry());
    let mut link_config =
        LinkCacheConfig::new(relay_url.clone(), Arc::new(StaticToken("test-user".into())));
    link_config.probe_timeout = Duration::from_secs(5);
    core_a.set_links(LinkCache::new(link_config));

    // Seed a transcript on B only — proves reads come from B, not A's (empty) doc.
    let handle_b = core_b.doc_host.open("chat-remote").expect("open chat on B");
    handle_b
        .write_user_message("m-b-1", "hello from B", 1_000)
        .expect("write user message");

    let client = cypher_rpc::memory_client(core_a.rpc_service());

    // Our own id in targetDeviceId: handled locally, no forward.
    let local = client
        .call(
            methods::LIST_HARNESSES,
            serde_json::json!({ "targetDeviceId": "device-a" }),
        )
        .await
        .expect("local list");
    assert!(local.is_array());

    // Unary forward: ListHarnesses answered by B through the relay. (The host relay
    // dials with backoff; retry until its session is up.)
    let deadline = tokio::time::Instant::now() + support::WAIT_BUDGET;
    let remote = loop {
        match client
            .call(
                methods::LIST_HARNESSES,
                serde_json::json!({ "targetDeviceId": "device-b" }),
            )
            .await
        {
            Ok(value) => break value,
            Err(err) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "relay never came up: {err}"
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    };
    assert!(remote.is_array());

    // The add-space picker's exact call: browse a folder ON B from A's IPC
    // surface (ListFolders + targetDeviceId, relay-forwarded).
    let browse_dir = dirs.path().join("b-folders");
    std::fs::create_dir_all(browse_dir.join("project-x")).expect("browse fixture");
    let listing = client
        .call(
            methods::LIST_FOLDERS,
            serde_json::json!({
                "path": browse_dir.to_string_lossy(),
                "targetDeviceId": "device-b",
            }),
        )
        .await
        .expect("remote ListFolders");
    let names: Vec<&str> = listing["entries"]
        .as_array()
        .expect("entries array")
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert!(
        names.contains(&"project-x"),
        "remote folder listing must come from B's filesystem: {names:?}"
    );

    // Read-only file browsing must remain on the selected host even when A
    // has a chat with the same id and a same-named file of its own.
    let a_files = dirs.path().join("a-files");
    let b_files = dirs.path().join("b-files");
    for (core, device, folder, text) in [
        (&core_a, "device-a", &a_files, "from A"),
        (&core_b, "device-b", &b_files, "from B"),
    ] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("which.txt"), text).unwrap();
        core.workspace
            .create_space("file-space", device, folder.to_str().unwrap(), None, false)
            .unwrap();
        core.workspace
            .create_chat("file-chat", Some("file-space"), None, None, None)
            .unwrap();
    }
    let file = client.call(methods::READ_WORKSPACE_FILE, serde_json::json!({
        "targetDeviceId": "device-b", "chatId": "file-chat", "cwd": b_files, "path": "which.txt",
    })).await.expect("remote read-only file");
    assert_eq!(file["text"], "from B");
    let files = client
        .call(
            methods::LIST_WORKSPACE_FILES,
            serde_json::json!({
                "targetDeviceId": "device-b", "chatId": "file-chat", "cwd": b_files, "path": "",
            }),
        )
        .await
        .expect("remote read-only directory");
    assert_eq!(files["entries"][0]["name"], "which.txt");
    assert!(client.call(methods::READ_WORKSPACE_FILE, serde_json::json!({
        "targetDeviceId": "device-b", "chatId": "file-chat", "cwd": a_files, "path": "which.txt",
    })).await.is_err(), "remote request must not fall back to A's checkout");
    assert!(client.call(methods::READ_WORKSPACE_FILE, serde_json::json!({
        "targetDeviceId": "device-b", "chatId": "file-chat", "cwd": b_files, "path": "../a-files/which.txt",
    })).await.is_err(), "remote traversal cannot escape the assigned checkout");

    // Streaming proxy: WatchDocMessages against B's doc from A's IPC surface.
    let mut stream = client
        .subscribe(
            methods::WATCH_DOC_MESSAGES,
            serde_json::json!({ "chatId": "chat-remote", "targetDeviceId": "device-b" }),
        )
        .await
        .expect("remote subscribe");
    // The watch emits its current value first ([] if B's publish pass hasn't run yet),
    // then re-emits on every doc change — read until B's entry arrives.
    let deadline = tokio::time::Instant::now() + support::WAIT_BUDGET;
    loop {
        let item = tokio::time::timeout_at(deadline, stream.recv())
            .await
            .expect("remote transcript before timeout")
            .expect("stream alive");
        if item.to_string().contains("hello from B") {
            break;
        }
    }

    // Unary forward with side effects: QueueCommand lands (and executes) on B.
    let command = serde_json::to_value(SessionCommandPayload::Run {
        request: support::run_request("run remotely"),
        message_id: "m-a-1".into(),

        agent_prompt: None,
    })
    .expect("serialize command");
    let queued = client
        .call(
            methods::QUEUE_COMMAND,
            serde_json::json!({
                "chatId": "chat-remote",
                "targetDeviceId": "device-b",
                "command": command,
            }),
        )
        .await
        .expect("queue on B");
    let command_id = queued["commandId"]
        .as_str()
        .expect("command id")
        .to_string();
    let commands = handle_b.doc().read_commands().expect("read B commands");
    assert!(
        commands.iter().any(|c| c.id == command_id),
        "command must live in B's doc"
    );

    core_a.shutdown().await;
    core_b.shutdown().await;
}

/// `WatchPlanBody` forwards like `WatchDocMessages`: with `targetDeviceId`
/// the work page reads the plan's body from that device's copy of the
/// workspace chat, through the relay, and hears when its result lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plan_body_watch_forwards_over_the_relay() {
    let (relay_url, _relay) = support::relay::fake_device_room().await;
    let dirs = tempfile::tempdir().expect("tempdir");
    let core_b = support::assemble_device(&dirs.path().join("b"), "device-b", registry());
    let _host = core_b.start_host_relay(&relay_url);
    let core_a = support::assemble_device(&dirs.path().join("a"), "device-a", registry());
    let mut link_config =
        LinkCacheConfig::new(relay_url.clone(), Arc::new(StaticToken("test-user".into())));
    link_config.probe_timeout = Duration::from_secs(5);
    core_a.set_links(LinkCache::new(link_config));

    // The body is on B only.
    let handle_b = core_b.doc_host.open("ws-chat").expect("open chat on B");
    let plan = cypher_proto::PlanBody::new(
        "Rewrite the billing exports".into(),
        [("1".to_string(), "设".repeat(9_000))].into(),
        1_000,
    );
    handle_b.doc().put_plan_body("w1", &plan).unwrap();

    let client = cypher_rpc::memory_client(core_a.rpc_service());
    let params = serde_json::json!({
        "chatId": "ws-chat", "workId": "w1", "targetDeviceId": "device-b",
    });
    // The host relay dials with backoff; retry until its session is up.
    let deadline = tokio::time::Instant::now() + support::WAIT_BUDGET;
    let mut stream = loop {
        match client
            .subscribe(methods::WATCH_PLAN_BODY, params.clone())
            .await
        {
            Ok(stream) => break stream,
            Err(err) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "relay never came up: {err}"
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    };
    let frame = |item: Option<serde_json::Value>| -> cypher_proto::WorkBodies {
        serde_json::from_value(item.expect("stream alive")).expect("a body frame")
    };
    let first = support::within("the body before timeout", stream.recv()).await;
    assert_eq!(frame(first).plan, Some(plan.clone()), "read from B's doc");

    let result = cypher_proto::PlanResult::new("Done.".into(), 2_000);
    handle_b.doc().put_plan_result("w1", &result).unwrap();
    let second = support::within("the result before timeout", stream.recv()).await;
    let second = frame(second);
    assert_eq!(second.plan, Some(plan));
    assert_eq!(second.result, Some(result));
    assert!(
        core_a
            .doc_host
            .open("ws-chat")
            .unwrap()
            .doc()
            .plan_bodies()
            .is_empty(),
        "A's own copy was never written"
    );

    core_a.shutdown().await;
    core_b.shutdown().await;
}

/// Terminals are device-addressable — OpenTerminal/WriteTerminal forward as
/// unary calls and SubscribeTerminal proxies its stream through the relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_stream_proxies_over_the_relay() {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;

    let (relay_url, _relay) = support::relay::fake_device_room().await;
    let dirs = tempfile::tempdir().expect("tempdir");
    let cwd = dirs.path().join("work");
    std::fs::create_dir_all(&cwd).expect("cwd");

    // Engine B hosts its device room; its chat row (via its space) pins the
    // terminal cwd.
    let core_b = support::assemble_device(&dirs.path().join("b"), "device-b", registry());
    core_b
        .workspace
        .create_space(
            "space-term",
            "device-b",
            &cwd.to_string_lossy(),
            None,
            false,
        )
        .expect("space row on B");
    core_b
        .workspace
        .create_chat("chat-term", Some("space-term"), None, None, None)
        .expect("chat row on B");
    let _host = core_b.start_host_relay(&relay_url);

    let core_a = support::assemble_device(&dirs.path().join("a"), "device-a", registry());
    let mut link_config =
        LinkCacheConfig::new(relay_url.clone(), Arc::new(StaticToken("test-user".into())));
    link_config.probe_timeout = Duration::from_secs(5);
    core_a.set_links(LinkCache::new(link_config));
    let client = cypher_rpc::memory_client(core_a.rpc_service());

    // OpenTerminal forwards to B once the relay session is up.
    let deadline = tokio::time::Instant::now() + support::WAIT_BUDGET;
    let session = loop {
        match client
            .call(
                methods::OPEN_TERMINAL,
                serde_json::json!({
                    "chatId": "chat-term",
                    "cols": 80,
                    "rows": 24,
                    "targetDeviceId": "device-b",
                }),
            )
            .await
        {
            Ok(session) => break session,
            Err(err) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "relay never came up: {err}"
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    };
    let terminal_id = session["id"].as_str().expect("terminal id").to_string();
    assert_eq!(
        session["cwd"].as_str(),
        Some(&*cwd.to_string_lossy()),
        "cwd from B's chat row"
    );

    // SubscribeTerminal: the stream is proxied item-by-item through the relay.
    let mut stream = client
        .subscribe(
            methods::SUBSCRIBE_TERMINAL,
            serde_json::json!({ "terminalId": terminal_id, "targetDeviceId": "device-b" }),
        )
        .await
        .expect("remote subscribe");
    client
        .call(
            methods::WRITE_TERMINAL,
            serde_json::json!({
                "terminalId": terminal_id,
                "data": BASE64.encode("echo r3lay-$((20+2))\n"),
                "targetDeviceId": "device-b",
            }),
        )
        .await
        .expect("remote write");
    let deadline = tokio::time::Instant::now() + support::WAIT_BUDGET;
    let mut transcript = Vec::new();
    loop {
        let item = tokio::time::timeout_at(deadline, stream.recv())
            .await
            .expect("proxied terminal output before timeout")
            .expect("stream alive");
        if item["type"] == "data" {
            let bytes = BASE64
                .decode(item["data"].as_str().expect("data"))
                .expect("valid base64");
            transcript.extend(bytes);
        }
        if String::from_utf8_lossy(&transcript).contains("r3lay-22") {
            break;
        }
    }

    client
        .call(
            methods::CLOSE_TERMINAL,
            serde_json::json!({ "terminalId": terminal_id, "targetDeviceId": "device-b" }),
        )
        .await
        .expect("remote close");

    core_a.shutdown().await;
    core_b.shutdown().await;
}

#[tokio::test]
async fn remote_target_without_links_fails_clearly() {
    let dirs = tempfile::tempdir().expect("tempdir");
    let core = support::assemble_device(&dirs.path().join("solo"), "device-solo", registry());
    let client = cypher_rpc::memory_client(core.rpc_service());
    let err = client
        .call(
            methods::LIST_HARNESSES,
            serde_json::json!({ "targetDeviceId": "device-elsewhere" }),
        )
        .await
        .expect_err("offline forward must fail");
    assert!(
        err.to_string().contains("remote routing unavailable"),
        "got: {err}"
    );
    core.shutdown().await;
}

// Distinct catalogs prove each settings page resolves the selected host,
// including when both hosts offer the same harness.
struct DeviceCatalog(&'static str);
#[async_trait]
impl Harness for DeviceCatalog {
    async fn run_slash_interactive(
        &self,
        _: &str,
        mut ui: cypher_harness::SlashUi,
    ) -> Result<String, HarnessError> {
        // Pi's `/mcp login`: the link in a notify, then the paste dialog.
        ui.requests.send(("link".into(), serde_json::json!({"method":"notify","message":"Sign in to MCP server \"wiki\" in your browser:\nhttps://auth.example/authorize?state=fixture&redirect_uri=http%3A%2F%2Flocalhost%3A8976%2Fcallback"}))).await.unwrap();
        ui.requests
            .send((
                "dialog".into(),
                serde_json::json!({"method":"input","title":"Waiting for sign-in to \"wiki\"."}),
            ))
            .await
            .unwrap();
        tokio::select! {
            _ = ui.cancel.cancelled() => {},
            _ = ui.responses.recv() => { ui.cancel.cancelled().await; },
        }
        Err(HarnessError::Protocol("cancelled".into()))
    }
    fn id(&self) -> HarnessId {
        HarnessId::Pi
    }
    fn display_name(&self) -> &str {
        self.0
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
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(vec![Model {
            group_detail: None,
            id: format!("{}/model", self.0),
            label: self.0.into(),
            description: None,
            reasoning_levels: vec![],
            options: vec![],
        }])
    }
    async fn commands(&self) -> Result<Vec<cypher_proto::SlashCommand>, HarnessError> {
        Ok(vec![cypher_proto::SlashCommand {
            name: format!("{}-command", self.0),
            description: String::new(),
            input_hint: None,
            ..Default::default()
        }])
    }
    async fn run(
        &self,
        _: RunRequest,
        _: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        Ok(futures::stream::empty().boxed())
    }
}

#[cfg(unix)]
fn settings_engine(dir: &std::path::Path, device: &'static str) -> EngineCore {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("device-id"), device).unwrap();
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(DeviceCatalog(device)));
    let core =
        support::test_engine(|| EngineCore::assemble(dir, Arc::new(registry), HarnessId::Pi, None));
    let current = dir.join("pi-runtime/current");
    for folder in ["bin", "pi/dist/extensions/mcp", "npm"] {
        std::fs::create_dir_all(current.join(folder)).unwrap();
    }
    std::fs::write(current.join("pi/dist/extensions/mcp/index.js"), "").unwrap();
    std::fs::write(
        current.join("runtime.json"),
        r#"{"version":"1","piVersion":"0.85.0","plugins":{}}"#,
    )
    .unwrap();
    std::fs::write(
        current.join("pi/package.json"),
        r#"{"name":"fixture-pi","version":"1"}"#,
    )
    .unwrap();
    std::fs::write(current.join("npm/package.json"), r#"{"private":true}"#).unwrap();
    std::fs::write(current.join("bin/pi"), "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(current.join("bin/node"), "#!/bin/sh\nexec python3 \"$@\"\n").unwrap();
    for exe in ["bin/pi", "bin/node"] {
        std::fs::set_permissions(current.join(exe), std::fs::Permissions::from_mode(0o700))
            .unwrap();
    }
    // Test-only transport fixture. Observe no secret values; the real Runtime
    // credential lifecycle is covered by provider-service.test.mjs.
    let helper = format!(
        r#"import json,os,sys
p=json.load(sys.stdin)
agent=os.environ["PI_CODING_AGENT_DIR"]
with open(os.path.join(agent,"observed.json"),"w") as f:
    json.dump({{"action":p["action"],"id":p.get("id"),
      "credentialReceived":p.get("apiKey")=="fixture-key",
      "routingStripped":"targetDeviceId" not in p}},f)
print(json.dumps({{"ok":True,"data":{{"providers":[{{
  "id":"{device}","baseUrl":"https://example.com","providerType":"newapi",
  "credentialSaved":p["action"]=="save","state":"unverified","modelCount":1
}}]}}}}))
"#
    );
    std::fs::write(current.join("provider-service.mjs"), helper).unwrap();
    let runtime =
        cypher_engine::pi::runtime::PiRuntimeManager::spawn("http://127.0.0.1:1".into(), dir);
    std::fs::write(
        runtime.paths().agent_dir.join("mcp.json"),
        serde_json::to_vec(&serde_json::json!({
            "mcpServers": { format!("{device}-mcp"): {
                "url": "https://user:fixture-secret@example.com/mcp?token=fixture-secret"
            }}
        }))
        .unwrap(),
    )
    .unwrap();
    core.set_pi_runtime(runtime);
    core
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn mcp_login_is_shared_across_services_and_expires_without_a_viewer() {
    let dir = tempfile::tempdir().unwrap();
    let core = settings_engine(dir.path(), "device-a");
    std::fs::write(
        dir.path().join("pi-runtime/agent/mcp.json"),
        r#"{"mcpServers":{"wiki":{"url":"https://example.com/mcp"}}}"#,
    )
    .unwrap();
    let first = cypher_rpc::memory_client(core.rpc_service());
    let second = cypher_rpc::memory_client(core.rpc_service());
    let started = first
        .call(methods::BEGIN_MCP_LOGIN, serde_json::json!({"name":"wiki"}))
        .await
        .unwrap();
    let params = serde_json::json!({"attemptId":started["attemptId"]});
    for _ in 0..100 {
        let status = second
            .call(methods::MCP_LOGIN_STATUS, params.clone())
            .await
            .unwrap();
        if status["phase"] == "awaiting_callback" {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        second
            .call(methods::MCP_LOGIN_STATUS, params.clone())
            .await
            .unwrap()["phase"],
        "awaiting_callback"
    );
    assert!(
        first
            .call(methods::BEGIN_MCP_LOGIN, serde_json::json!({"name":"wiki"}))
            .await
            .is_err()
    );
    let mut callback = params.clone();
    callback["callbackUrl"] = "http://localhost:8976/callback?state=wrong&code=fixture".into();
    assert!(
        second
            .call(methods::COMPLETE_MCP_LOGIN, callback.clone())
            .await
            .is_err()
    );
    callback["callbackUrl"] = "http://localhost:8976/callback?state=fixture&code=fixture".into();
    assert_eq!(
        second
            .call(methods::COMPLETE_MCP_LOGIN, callback)
            .await
            .unwrap()["phase"],
        "completing"
    );
    second
        .call(methods::CANCEL_MCP_LOGIN, params.clone())
        .await
        .unwrap();
    for _ in 0..100 {
        if first
            .call(methods::MCP_LOGIN_STATUS, params.clone())
            .await
            .unwrap()["phase"]
            == "cancelled"
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        first.call(methods::MCP_LOGIN_STATUS, params).await.unwrap()["phase"],
        "cancelled"
    );
    let started = first
        .call(methods::BEGIN_MCP_LOGIN, serde_json::json!({"name":"wiki"}))
        .await
        .unwrap();
    let params = serde_json::json!({"attemptId":started["attemptId"]});
    // Allow the worker to establish its deadline before advancing time.
    for _ in 0..100 {
        if second
            .call(methods::MCP_LOGIN_STATUS, params.clone())
            .await
            .unwrap()["phase"]
            == "awaiting_callback"
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_secs(601)).await;
    for _ in 0..100 {
        if second
            .call(methods::MCP_LOGIN_STATUS, params.clone())
            .await
            .unwrap()["phase"]
            == "failed"
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    let status = second
        .call(methods::MCP_LOGIN_STATUS, params)
        .await
        .unwrap();
    assert_eq!(status["phase"], "failed");
    assert!(status["error"].as_str().unwrap().contains("timed out"));
    assert!(status["authorizationUrl"].is_null());
    core.shutdown().await;
}

/// Two settings engines, device-b hosting its relay and device-a linked to
/// it; the client talks to device-a.
#[cfg(unix)]
struct SettingsPair {
    a: EngineCore,
    b: EngineCore,
    a_dir: std::path::PathBuf,
    b_dir: std::path::PathBuf,
    client: cypher_rpc::RpcClient,
    relay: tokio::task::JoinHandle<()>,
    _host: cypher_rpc::HostRelay,
    _dirs: tempfile::TempDir,
}

#[cfg(unix)]
async fn settings_pair() -> SettingsPair {
    let (url, relay) = support::relay::fake_device_room().await;
    let dirs = tempfile::tempdir().unwrap();
    let a_dir = dirs.path().join("a");
    let b_dir = dirs.path().join("b");
    let b = settings_engine(&b_dir, "device-b");
    let _host = b.start_host_relay(&url);
    let a = settings_engine(&a_dir, "device-a");
    let config = LinkCacheConfig::new(url, Arc::new(StaticToken("test-user".into())));
    a.set_links(LinkCache::new(config));
    let client = cypher_rpc::memory_client(a.rpc_service());
    let deadline = tokio::time::Instant::now() + support::WAIT_BUDGET;
    loop {
        if client
            .call(
                methods::LIST_HARNESSES,
                serde_json::json!({"targetDeviceId":"device-b"}),
            )
            .await
            .is_ok()
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "relay did not become ready"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    SettingsPair {
        a,
        b,
        a_dir,
        b_dir,
        client,
        relay,
        _host,
        _dirs: dirs,
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_settings_route_catalogs_titles_and_web_search_to_the_target() {
    let SettingsPair {
        a,
        b,
        client,
        relay,
        _host,
        _dirs,
        ..
    } = settings_pair().await;
    for device in ["device-a", "device-b"] {
        let commands = client
            .call(
                methods::LIST_COMMANDS,
                serde_json::json!({"harness":"pi","targetDeviceId":device}),
            )
            .await
            .unwrap();
        assert_eq!(commands[0]["name"], format!("{device}-command"));
        let models = client
            .call(
                methods::LIST_MODELS,
                serde_json::json!({"harness":"pi","targetDeviceId":device}),
            )
            .await
            .unwrap();
        assert_eq!(models[0]["id"], format!("{device}/model"));
        let packages = client
            .call(
                methods::LIST_PI_PACKAGES,
                serde_json::json!({"targetDeviceId":device}),
            )
            .await
            .unwrap();
        assert!(packages.is_object());
    }
    // Title settings persist only on the addressed device and validate against
    // THAT device's model catalog, never the UI/local engine catalog.
    let selected = client
        .call(
            methods::SET_TITLE_MODEL_SETTINGS,
            serde_json::json!({"targetDeviceId":"device-b","model":"device-b/model"}),
        )
        .await
        .unwrap();
    assert_eq!(selected["model"], "device-b/model");
    assert_eq!(
        b.title_settings.load().unwrap().model.as_deref(),
        Some("device-b/model")
    );
    assert_eq!(a.title_settings.load().unwrap().model, None);
    assert_eq!(
        client
            .call(
                methods::GET_TITLE_MODEL_SETTINGS,
                serde_json::json!({"targetDeviceId":"device-b"})
            )
            .await
            .unwrap()["model"],
        "device-b/model"
    );
    for params in [
        serde_json::json!({"targetDeviceId":"device-b","model":"device-a/model"}),
        serde_json::json!({"targetDeviceId":"device-b","model":" "}),
        serde_json::json!({"targetDeviceId":"device-b"}),
        serde_json::json!({"targetDeviceId":"missing-device","model":null}),
    ] {
        assert!(
            client
                .call(methods::SET_TITLE_MODEL_SETTINGS, params)
                .await
                .is_err()
        );
    }
    assert_eq!(
        b.title_settings.load().unwrap().model.as_deref(),
        Some("device-b/model")
    );
    client
        .call(
            methods::SET_TITLE_MODEL_SETTINGS,
            serde_json::json!({"targetDeviceId":"device-b","model":null}),
        )
        .await
        .unwrap();
    assert_eq!(b.title_settings.load().unwrap().model, None);
    assert_eq!(a.title_settings.load().unwrap().model, None);

    // Antigravity models (`antigravity/<id>`) validate against the target
    // device's Antigravity catalog for Automatic titles, while Context recovery
    // continues rejecting Antigravity models (ToS cl. 6).
    {
        struct AgyCatalogFixture;
        #[async_trait::async_trait]
        impl cypher_harness::Harness for AgyCatalogFixture {
            fn id(&self) -> HarnessId {
                HarnessId::Antigravity
            }
            fn display_name(&self) -> &str {
                "Antigravity fixture"
            }
            fn supports_steering(&self) -> bool {
                false
            }
            fn steering_mode(&self) -> cypher_proto::SteeringMode {
                cypher_proto::SteeringMode::TurnBoundary
            }
            fn reasoning_levels(&self) -> &[cypher_proto::ReasoningLevel] {
                &[]
            }
            async fn models(
                &self,
            ) -> Result<Vec<cypher_proto::Model>, cypher_harness::HarnessError> {
                Ok(vec![cypher_proto::Model {
                    id: "gemini-4-hydrogen".into(),
                    label: "Gemini 4 Hydrogen".into(),
                    description: None,
                    reasoning_levels: vec![],
                    options: vec![],
                    group_detail: None,
                }])
            }
            async fn run(
                &self,
                _: cypher_proto::RunRequest,
                _: cypher_harness::RunControls,
            ) -> Result<
                futures::stream::BoxStream<
                    'static,
                    Result<cypher_proto::AgentEvent, cypher_harness::HarnessError>,
                >,
                cypher_harness::HarnessError,
            > {
                Err(cypher_harness::HarnessError::Unsupported("fixture".into()))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(HarnessRegistry::new());
        registry.register(Arc::new(AgyCatalogFixture));
        let core = support::assemble_device(dir.path(), "agy-host", registry);
        let agy_client = cypher_rpc::memory_client(core.rpc_service());
        let saved = agy_client
            .call(
                methods::SET_TITLE_MODEL_SETTINGS,
                serde_json::json!({"model": "antigravity/gemini-4-hydrogen"}),
            )
            .await
            .expect("valid antigravity title model accepted");
        assert_eq!(saved["model"], "antigravity/gemini-4-hydrogen");
        assert_eq!(
            core.title_settings.load().unwrap().model.as_deref(),
            Some("antigravity/gemini-4-hydrogen")
        );
        for bad in ["antigravity/missing", "antigravity/"] {
            assert!(
                agy_client
                    .call(
                        methods::SET_TITLE_MODEL_SETTINGS,
                        serde_json::json!({"model": bad}),
                    )
                    .await
                    .is_err(),
                "expected rejection for {bad}"
            );
        }
        assert!(
            agy_client
                .call(
                    methods::SET_CONTEXT_RECOVERY_SETTINGS,
                    serde_json::json!({
                        "model": "antigravity/gemini-4-hydrogen",
                        "enabledModels": [],
                        "triggers": ["rate_limit"],
                        "instruction": ""
                    }),
                )
                .await
                .is_err(),
            "Context recovery must still reject Antigravity models"
        );
        core.shutdown().await;
    }

    // The web-search fallback went with pi-claude-bridge (phase 4b): a host,
    // local or remote, answers a desktop that still asks (0.4.10's
    // Settings → Providers → Claude) with the reason, which it shows.
    for device in ["device-a", "device-b"] {
        for (method, params) in [
            (
                methods::GET_WEB_SEARCH_FALLBACK,
                serde_json::json!({"targetDeviceId": device}),
            ),
            (
                methods::SET_WEB_SEARCH_FALLBACK,
                serde_json::json!({"targetDeviceId": device, "enabled": true, "model": null}),
            ),
        ] {
            let err = client.call(method, params).await.unwrap_err().to_string();
            assert!(
                err.contains("Claude Code's own web search"),
                "{method} {device}: {err}"
            );
        }
    }

    // The appended system prompt is the target device's own file.
    for device in ["device-a", "device-b"] {
        let saved = client
            .call(
                methods::SET_APPEND_SYSTEM_PROMPT,
                serde_json::json!({"targetDeviceId": device, "text": format!("  {device} rules\n")}),
            )
            .await
            .unwrap();
        assert_eq!(saved["text"], format!("{device} rules"));
    }
    assert_eq!(
        client
            .call(
                methods::GET_APPEND_SYSTEM_PROMPT,
                serde_json::json!({"targetDeviceId":"device-b"})
            )
            .await
            .unwrap()["text"],
        "device-b rules"
    );
    let cleared = client
        .call(
            methods::SET_APPEND_SYSTEM_PROMPT,
            serde_json::json!({"targetDeviceId":"device-b","text":""}),
        )
        .await
        .unwrap();
    assert_eq!(cleared["text"], "");
    assert_eq!(
        client
            .call(methods::GET_APPEND_SYSTEM_PROMPT, serde_json::json!({}))
            .await
            .unwrap()["text"],
        "device-a rules",
        "the other device keeps its prompt"
    );

    relay.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_settings_keep_provider_credentials_and_mcp_changes_on_the_target() {
    let SettingsPair {
        a: _a,
        b: _b,
        a_dir,
        b_dir,
        client,
        relay,
        _host,
        _dirs,
    } = settings_pair().await;
    for (method, action) in [
        (methods::LIST_PI_PROVIDERS, "list"),
        (methods::SAVE_PI_PROVIDER, "save"),
        (methods::REFRESH_PI_PROVIDER, "refresh"),
        (methods::LOGOUT_PI_PROVIDER, "logout"),
        (methods::REMOVE_PI_PROVIDER, "remove"),
    ] {
        let mut params = serde_json::json!({"id":"gateway","targetDeviceId":"device-b"});
        if method == methods::SAVE_PI_PROVIDER {
            params["baseUrl"] = "https://example.com".into();
            params["apiKey"] = "fixture-key".into();
        }
        let reply = client.call(method, params).await.unwrap();
        // The target's snapshot: the Claude Code CLI row is prepended on the
        // host, the fixture gateway carries the host's device id.
        assert_eq!(reply["providers"][0]["id"], "claude-code");
        assert_eq!(reply["providers"][1]["id"], "device-b");
        assert!(!reply.to_string().contains("fixture-key"));
        let observed: serde_json::Value = serde_json::from_slice(
            &std::fs::read(b_dir.join("pi-runtime/agent/observed.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(observed["action"], action);
        assert_eq!(observed["routingStripped"], true);
        if action == "save" {
            assert_eq!(observed["credentialReceived"], true);
        }
        assert!(
            !a_dir.join("pi-runtime/agent/observed.json").exists(),
            "remote call touched local provider state"
        );
    }
    let local = client.call(methods::SAVE_PI_PROVIDER, serde_json::json!({
        "id":"local-gateway","baseUrl":"https://example.com","apiKey":"fixture-key","targetDeviceId":"device-a"
    })).await.unwrap();
    assert_eq!(local["providers"][0]["id"], "claude-code");
    assert_eq!(
        local["providers"][1]["id"], "device-a",
        "explicit local routing is accepted"
    );
    let mcp = client
        .call(
            methods::LIST_MCP_SERVERS,
            serde_json::json!({"targetDeviceId":"device-b"}),
        )
        .await
        .unwrap();
    assert_eq!(mcp["servers"][0]["name"], "device-b-mcp");
    for method in [
        methods::MCP_LOGIN_STATUS,
        methods::COMPLETE_MCP_LOGIN,
        methods::CANCEL_MCP_LOGIN,
    ] {
        let error = client.call(method, serde_json::json!({
            "targetDeviceId":"device-b", "attemptId":"unknown-attempt", "callbackUrl":"http://localhost:8976/callback?code=fixture-secret"
        })).await.unwrap_err();
        assert!(
            error.to_string().contains("attempt not found"),
            "{method}: {error}"
        );
        assert!(!error.to_string().contains("fixture-secret"));
    }
    assert!(
        !mcp.to_string().contains("fixture-secret"),
        "MCP list exposed URL credentials"
    );
    let changed = client
        .call(
            methods::SET_MCP_SERVER_ENABLED,
            serde_json::json!({"targetDeviceId":"device-b","name":"device-b-mcp","enabled":false}),
        )
        .await
        .unwrap();
    assert_eq!(changed["servers"][0]["enabled"], false);
    let local_mcp = client
        .call(methods::LIST_MCP_SERVERS, serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(local_mcp["servers"][0]["enabled"], true);
    let added = client.call(methods::ADD_MCP_SERVERS, serde_json::json!({
        "targetDeviceId":"device-b", "servers":{
            "new-web":{"url":"https://example.com/mcp","auth":"bearer","bearerToken":"fixture-mcp-key"},
            "new-docs":{"url":"https://example.com/docs"}
        }
    })).await.unwrap();
    assert_eq!(added["servers"].as_array().unwrap().len(), 3);
    assert!(!added.to_string().contains("fixture-mcp-key"));
    let local_after = client
        .call(methods::LIST_MCP_SERVERS, serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(local_after["servers"].as_array().unwrap().len(), 1);
    let remote_bytes = std::fs::read(b_dir.join("pi-runtime/agent/mcp.json")).unwrap();
    assert!(
        String::from_utf8(remote_bytes)
            .unwrap()
            .contains("fixture-mcp-key")
    );
    assert!(
        client
            .call(
                methods::ADD_MCP_SERVERS,
                serde_json::json!({
                    "servers":{"missing-target":{"command":"node"}}
                })
            )
            .await
            .is_err()
    );
    let malformed = client
        .call(
            methods::ADD_MCP_SERVERS,
            serde_json::json!({
                "targetDeviceId":"device-b", "servers":{"bad":{"command":{"key":"fixture-mcp-key"}}}
            }),
        )
        .await
        .unwrap_err();
    assert!(!malformed.to_string().contains("fixture-mcp-key"));
    // Pi's credential store, keyed by tool namespace and URL.
    let key = "mcp__new_docs|https://example.com/docs";
    for folder in [&a_dir, &b_dir] {
        std::fs::write(
            folder.join("pi-runtime/agent/mcp-auth.json"),
            serde_json::json!({ key: {"tokens": {"access_token": "fixture-oauth"}} }).to_string(),
        )
        .unwrap();
    }
    let removed = client
        .call(
            methods::REMOVE_MCP_SERVER,
            serde_json::json!({
                "targetDeviceId":"device-b","name":"new-docs"
            }),
        )
        .await
        .unwrap();
    assert_eq!(removed["servers"].as_array().unwrap().len(), 2);
    let credentials = |folder: &std::path::Path| {
        std::fs::read_to_string(folder.join("pi-runtime/agent/mcp-auth.json")).unwrap()
    };
    assert!(!credentials(&b_dir).contains(key));
    assert!(credentials(&a_dir).contains(key));
    assert!(
        client
            .call(
                methods::REMOVE_MCP_SERVER,
                serde_json::json!({"name":"device-a-mcp"})
            )
            .await
            .is_err()
    );
    let bad = client
        .call(
            methods::SAVE_PI_PROVIDER,
            serde_json::json!({
                "id":"gateway","baseUrl":"https://example.com","apiKey":{"secret":"must-not-echo"},
                "targetDeviceId":"device-b"
            }),
        )
        .await
        .unwrap_err();
    assert!(!bad.to_string().contains("must-not-echo"));
    for target in [
        serde_json::Value::Null,
        serde_json::json!(123),
        serde_json::json!(""),
    ] {
        for method in [
            methods::LIST_PI_PROVIDERS,
            methods::LIST_PI_PACKAGES,
            methods::LIST_MCP_SERVERS,
            methods::LIST_COMMANDS,
        ] {
            assert!(
                client
                    .call(
                        method,
                        serde_json::json!({"targetDeviceId":target,"harness":"pi"})
                    )
                    .await
                    .is_err(),
                "{method} must reject invalid routing instead of falling back locally"
            );
        }
    }
    relay.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn remote_provider_errors_never_fall_back_to_local_and_insecure_relays_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let core = settings_engine(dir.path(), "device-a");
    let client = cypher_rpc::memory_client(core.rpc_service());
    let params = serde_json::json!({
        "id":"gateway","baseUrl":"https://example.com","apiKey":"fixture-key","targetDeviceId":"device-b"
    });
    let error = client
        .call(methods::SAVE_PI_PROVIDER, params.clone())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("remote routing unavailable"));
    core.set_links(LinkCache::new(LinkCacheConfig::new(
        "http://insecure.example.com",
        Arc::new(StaticToken("test-user".into())),
    )));
    let client = cypher_rpc::memory_client(core.rpc_service());
    let error = client
        .call(methods::SAVE_PI_PROVIDER, params)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("HTTPS/WSS"));
    assert!(!dir.path().join("pi-runtime/agent/observed.json").exists());
    let before = std::fs::read(dir.path().join("pi-runtime/agent/mcp.json")).unwrap();
    for method in [
        methods::BEGIN_MCP_LOGIN,
        methods::MCP_LOGIN_STATUS,
        methods::COMPLETE_MCP_LOGIN,
        methods::CANCEL_MCP_LOGIN,
    ] {
        let error = client.call(method, serde_json::json!({
            "targetDeviceId":"device-b", "name":"wiki", "attemptId":"attempt", "callbackUrl":"http://localhost:8976/callback?code=fixture-secret"
        })).await.unwrap_err();
        assert!(error.to_string().contains("HTTPS/WSS"), "{method}: {error}");
        assert!(!error.to_string().contains("fixture-secret"));
    }
    let error = client.call(methods::ADD_MCP_SERVERS, serde_json::json!({
        "targetDeviceId":"device-b","servers":{"test":{"command":"node","env":{"KEY":"fixture-mcp-key"}}}
    })).await.unwrap_err();
    assert!(error.to_string().contains("HTTPS/WSS"));
    assert!(!error.to_string().contains("fixture-mcp-key"));
    let error = client
        .call(
            methods::REMOVE_MCP_SERVER,
            serde_json::json!({
                "targetDeviceId":"device-b","name":"device-a-mcp"
            }),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("HTTPS/WSS"));
    assert_eq!(
        std::fs::read(dir.path().join("pi-runtime/agent/mcp.json")).unwrap(),
        before
    );
}
