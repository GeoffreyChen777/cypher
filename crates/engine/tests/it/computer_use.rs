//! Computer Use v1 Engine + RPC integration tests (Milestone M2a).
//!
//! Uses `MockDesktopBackend` and deterministic async synchronization (zero bare `sleep` calls).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use cypher_desktop_control::{
    AccessPolicy, ActionOutcome, AxInspectOptions, CancellationToken, DesktopAction,
    DesktopBackend, DesktopError, DesktopResult, EscMonitorGuard, FrameSignature, HitTestResult,
    HotkeySpec, HudState, ImageFormat, MockDesktopBackend, MockDisplay, MockInstalledApp,
    OverlayEffect, Rect, ResolvedAppInfo, ScreenshotOutput, ScreenshotRequest, SystemSettingsPane,
    TccPermissionRequestOutcome, TccStatus, UiNode, UiRefTable, UiTreeSnapshot, WindowInfo,
};
use cypher_engine::{
    DesktopController, DesktopHostConfig, EngineCore, HarnessRegistry, JournaledEvent,
    computer_use::{
        COMPUTER_USE_APPROVE_ALL_APPS_OPTION, COMPUTER_USE_APPROVE_OPTION, COMPUTER_USE_DENY_OPTION,
    },
};
use cypher_proto::{
    AgentEvent, ChatComputerUseConfig, ChatConfig, ComputerUsePermissionState, ComputerUseSettings,
    ComputerUseStatus, ComputerUseSystemSettingsPane, DesktopToolReply, DoneStatus, HarnessId,
    PermissionPromptKind, ReasoningLevel, RunRequest, SandboxLevel, SessionStatus,
    StopDesktopControlReply, UserInputAnswer,
};
use cypher_rpc::{ComputerUsePermissionPromptOutcome, RpcClient, RpcError, memory_client, methods};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

use crate::support::{self, TestHarness, done_with, feed_harness, session_started, wait_for};

const HOST_PID: u32 = 4242;
const SAFARI_PID: u32 = 5001;
const NOTES_PID: u32 = 5002;
const DEV_CYPHER_PID: u32 = 5003;
const ONEPASS_PID: u32 = 6001;
const EXTRA_BLOCKED_PID: u32 = 6002;

#[path = "computer_use_surface.rs"]
mod surfaces;
#[path = "computer_use_visual.rs"]
mod visual;

#[tokio::test]
async fn dropping_a_unary_rpc_sends_cancel_and_withdraws_approval_without_capture() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["drop-rpc"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    core.desktop
        .set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    create_chat(&core, "drop-rpc", "drop-rpc", SandboxLevel::WorkspaceWrite);
    start_live_turn(
        &core,
        "drop-rpc",
        SandboxLevel::WorkspaceWrite,
        &senders["drop-rpc"],
    )
    .await;
    let (_, mut events) = core.sessions.subscribe("drop-rpc", 0).unwrap();
    let client = Arc::new(memory_client(core.agent_rpc_service()));
    let in_flight = client.clone();
    let handle = tokio::spawn(async move {
        call_desktop_tool(
            &in_flight,
            "drop-rpc",
            "desktop_screenshot",
            json!({"windowId":WIN_SAFARI}),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !matches!(
            events.recv().await.unwrap().event,
            AgentEvent::InputRequested { .. }
        ) {}
    })
    .await
    .unwrap();
    handle.abort();
    assert!(handle.await.unwrap_err().is_cancelled());
    wait_for(
        || core.desktop.active_lock_holder().is_none(),
        "server received unary cancel",
    )
    .await;
    assert!(mock.recorded_screenshots().is_empty());
    assert!(mock.recorded_actions().is_empty());
    assert!(core.sessions.has_run("drop-rpc"));
    drop(client);
    core.shutdown().await;
}

#[tokio::test]
async fn journal_and_doc_only_receive_safe_projection_preview_survives_scratch_release() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["projection"]);
    let core = assemble_desktop_core(dir.path(), harness, mock, true, Duration::from_secs(60));
    core.desktop
        .set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    create_chat(
        &core,
        "projection",
        "projection",
        SandboxLevel::WorkspaceWrite,
    );
    let feed = &senders["projection"];
    start_live_turn(&core, "projection", SandboxLevel::WorkspaceWrite, feed).await;
    let (_, mut events) = core.sessions.subscribe("projection", 0).unwrap();
    let agent = memory_client(core.agent_rpc_service());
    let approval = spawn_auto_approver(core.clone(), "projection", COMPUTER_USE_APPROVE_OPTION);
    let reply = call_desktop_tool(
        &agent,
        "projection",
        "desktop_windows",
        json!({"action":"focus","windowId":WIN_SAFARI,"observe":true}),
    )
    .await
    .unwrap();
    let mut observation: Value = serde_json::from_str(&reply.text).unwrap();
    let token = observation["screenshot"]["screenshotPath"]
        .as_str()
        .unwrap()
        .to_string();
    let file = scratch_file(&core, &token);
    let bytes = std::fs::read(&file).unwrap();
    assert!(observation["outline"].is_string());
    observation["outline"] = json!("PRIVATE_AX_TEXT");
    for (name, input, output) in [
        (
            "desktop_windows",
            json!({"action":"focus","observe":true}),
            observation,
        ),
        (
            "desktop_run",
            json!({"goal":"PRIVATE_GOAL"}),
            json!({"summary":"PRIVATE_SUMMARY","steps":2}),
        ),
        (
            "desktop_act",
            json!({"actions":[{"type":"type_text","text":"PRIVATE_INPUT"},
            {"type":"ax_menu","path":["File","PRIVATE_FILE"]}]}),
            json!({"error":"/PRIVATE_PATH"}),
        ),
    ] {
        feed.send(AgentEvent::ToolCall {
            id: name.into(),
            call: cypher_proto::ToolCall::Unknown {
                name: name.into(),
                input: Some(input),
            },
        })
        .unwrap();
        feed.send(AgentEvent::ToolProgress {
            id: name.into(),
            output: "PRIVATE_PROGRESS".into(),
        })
        .unwrap();
        feed.send(AgentEvent::ToolResult {
            id: name.into(),
            is_error: false,
            output: Some(output.to_string()),
            diff: None,
            permission: None,
        })
        .unwrap();
    }
    feed.send(done_with(DoneStatus::Completed, None)).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap().event;
            assert!(!serde_json::to_string(&event).unwrap().contains("PRIVATE_"));
            if matches!(event, AgentEvent::Done { .. }) {
                break;
            }
        }
    })
    .await
    .unwrap();
    wait_for(
        || !core.sessions.has_run("projection"),
        "projection persisted",
    )
    .await;
    let doc = core.doc_host.open("projection").unwrap();
    let entries = doc.doc().read_entries().unwrap();
    let serialized = serde_json::to_string(&entries).unwrap();
    assert!(!serialized.contains("PRIVATE_") && !serialized.contains("desktop-scratch"));
    let turn = entries
        .iter()
        .find(|e| serde_json::to_string(e).unwrap().contains(&token))
        .unwrap();
    assert!(!file.exists());
    let preview = cypher_engine::computer_use::preview::lookup(
        &token,
        "projection",
        &core.device_id,
        &turn.id,
    )
    .unwrap();
    assert_eq!(preview.as_ref(), bytes.as_slice());
    assert!(
        cypher_engine::computer_use::preview::lookup(
            &token,
            "projection",
            &core.device_id,
            "wrong"
        )
        .is_none()
    );
    approval.abort();
    core.shutdown().await;
}

fn isolated_controller(mock: Arc<MockDesktopBackend>) -> (tempfile::TempDir, DesktopController) {
    let dir = tempfile::tempdir().unwrap();
    let desktop = DesktopController::new(
        dir.path(),
        DesktopHostConfig::local_desktop()
            .with_backend(mock)
            .with_host_pid(HOST_PID),
    );
    desktop
        .set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    desktop.set_approval_bridge(Some(Arc::new(|_, qs| {
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(
            qs.into_iter()
                .map(|q| UserInputAnswer {
                    question_id: q.id,
                    labels: vec![COMPUTER_USE_APPROVE_OPTION.into()],
                })
                .collect(),
        )
        .unwrap();
        Ok(rx)
    })));
    (dir, desktop)
}

#[tokio::test]
async fn semantic_press_requires_exact_generation_single_intent_and_no_replay() {
    let mock = build_mock_backend();
    let mut tree = sample_ui_tree();
    tree.children[0] = serde_json::from_value(json!({
        "role":"AXButton","title":"Submit","pressOnly":true,"actions":["AXPress"],"nativeToken":9
    }))
    .unwrap();
    mock.set_ui_tree(WIN_SAFARI, tree);
    let (_dir, desktop) = isolated_controller(mock.clone());
    let inspect = desktop
        .execute_tool(
            "safe",
            "desktop_inspect_ui",
            json!({"windowId":WIN_SAFARI}),
            None,
        )
        .await
        .unwrap();
    let observation: Value = serde_json::from_str(&inspect.text).unwrap();
    let generation = observation["generation"].as_u64().unwrap();
    let button = json!({"type":"ax_press","refId":"e1"});
    let press = json!({"action":button,"expectedGeneration":generation,"screenshotAfter":false});
    for bad in [
        json!({"action":button}),
        json!({"action":button,"expectedGeneration":generation+1}),
        json!({"action":{"type":"ax_set_value","refId":"e1","value":"PRIVATE"},"expectedGeneration":generation}),
        json!({"actions":[button,button],"expectedGeneration":generation}),
        json!({"action":{"type":"ax_press","refId":"e1","clicks":2},"expectedGeneration":generation}),
        json!({"action":{"type":"click","x":200,"y":500,"modifiers":["cmd"]}}),
    ] {
        let err = desktop
            .execute_tool("safe", "desktop_act", bad.clone(), None)
            .await
            .expect_err("must reject");
        assert!(!err.to_string().contains("PRIVATE"));
        assert!(mock.recorded_actions().is_empty(), "{bad}");
    }
    assert!(
        observation["outline"]
            .as_str()
            .unwrap()
            .contains("[ax_press only]")
    );
    let reply = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "actions": [button, {"type": "wait", "ms": 1}],
                "expectedGeneration": generation,
                "screenshotAfter": false
            }),
            None,
        )
        .await
        .expect("press_only embedded button with matching generation and trailing wait must pass");
    let result: Value = serde_json::from_str(&reply.text).unwrap();
    assert_eq!(result["deliveryRoute"], "background_ax");
    assert_eq!(result["effectVerified"], false);
    assert_eq!(result["status"], "dispatched_unverified");
    assert_eq!(result["completed"][0]["requiresObservation"], true);
    let _ = press;
    // An unrelated observation cannot unlock a retry, even by another route.
    desktop
        .execute_tool(
            "safe",
            "desktop_inspect_ui",
            json!({"windowId":WIN_NOTES}),
            None,
        )
        .await
        .unwrap();
    let another = json!({"action":{"type":"hotkey","key":"space"},"screenshotAfter":false});
    let refusal = desktop
        .execute_tool("safe", "desktop_act", another, None)
        .await
        .unwrap_err();
    assert!(refusal.to_string().contains("[effect.unobserved]"));
    let previous = desktop
        .execute_tool("safe", "desktop_inspect_ui", json!({}), None)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&previous.text).unwrap()["windowId"],
        WIN_SAFARI
    );
    assert!(
        desktop
            .execute_tool("safe", "desktop_act", press, None)
            .await
            .is_err()
    );
    assert_eq!(mock.recorded_actions().len(), 1);
}

#[tokio::test]
async fn unverified_or_reused_window_never_captures_or_rebinds_input() {
    let mock = build_mock_backend();
    let (_dir, desktop) = isolated_controller(mock.clone());
    for tool in ["desktop_screenshot", "desktop_inspect_ui"] {
        assert!(
            desktop
                .execute_tool("safe", tool, json!({"windowId":9999}), None)
                .await
                .is_err()
        );
    }
    assert!(mock.recorded_screenshots().is_empty());
    assert_eq!(mock.capture_stream_start_count(), 0);
    let swapped = mock.clone();
    desktop.set_approval_bridge(Some(Arc::new(move |_, qs| {
        let mut windows = sample_windows();
        windows
            .iter_mut()
            .find(|w| w.window_id == WIN_SAFARI)
            .unwrap()
            .pid += 100;
        swapped.set_windows(windows);
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(vec![UserInputAnswer {
            question_id: qs[0].id.clone(),
            labels: vec![COMPUTER_USE_APPROVE_OPTION.into()],
        }])
        .unwrap();
        Ok(rx)
    })));
    assert!(
        desktop
            .execute_tool(
                "safe",
                "desktop_screenshot",
                json!({"windowId":WIN_SAFARI}),
                None
            )
            .await
            .is_err()
    );
    assert!(mock.recorded_screenshots().is_empty());
    assert!(desktop.active_coordinate_space("safe").is_none());
    assert!(
        desktop
            .execute_tool(
                "safe",
                "desktop_act",
                json!({"action":{"type":"click","x":200,"y":500}}),
                None
            )
            .await
            .is_err()
    );
    assert!(mock.recorded_actions().is_empty());
}

#[tokio::test]
async fn offscreen_capture_requires_approval_and_never_enables_background_input() {
    let mock = build_mock_backend();
    let mut windows = sample_windows();
    windows
        .iter_mut()
        .find(|w| w.window_id == WIN_NOTES)
        .unwrap()
        .is_on_screen = false;
    mock.set_windows(windows);
    let (_dir, desktop) = isolated_controller(mock.clone());
    desktop.set_approval_bridge(Some(Arc::new(|_, qs| {
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(vec![UserInputAnswer {
            question_id: qs[0].id.clone(),
            labels: vec![COMPUTER_USE_DENY_OPTION.into()],
        }])
        .unwrap();
        Ok(rx)
    })));
    for tool in ["desktop_screenshot", "desktop_inspect_ui"] {
        let denial = desktop
            .execute_tool("safe", tool, json!({"windowId":WIN_NOTES}), None)
            .await
            .unwrap_err();
        assert!(denial.to_string().contains("denied"));
    }
    assert_eq!(mock.capture_stream_start_count(), 0);
    assert!(mock.recorded_screenshots().is_empty());
    desktop.shutdown();
    let (_dir, desktop) = isolated_controller(mock.clone());
    let shot = desktop
        .execute_tool(
            "safe",
            "desktop_screenshot",
            json!({"windowId":WIN_NOTES}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(shot.images.len(), 1);
    assert_eq!(mock.recorded_screenshots().len(), 1);
    assert!(
        desktop
            .execute_tool(
                "safe",
                "desktop_act",
                json!({"action":{"type":"hotkey","spec":"cmd+b"}}),
                None
            )
            .await
            .is_err()
    );
    assert!(mock.recorded_actions().is_empty());
}

#[tokio::test]
async fn paste_true_and_missing_esc_monitor_stop_before_any_side_effect() {
    let mock = build_mock_backend();
    let (_dir, desktop) = isolated_controller(mock.clone());
    let error = desktop.execute_tool("safe","desktop_act",json!({"actions":[
        {"type":"click","x":200,"y":500},{"type":"type_text","text":"private\n你好","paste":true}
    ]}),None).await.unwrap_err();
    assert!(error.to_string().contains("paste:true") && !error.to_string().contains("private"));
    assert!(desktop.active_lock_holder().is_none());
    mock.set_esc_unavailable(true);
    for args in [
        json!({"action":"focus","windowId":WIN_NOTES}),
        json!({"action":"open_app","appName":"Notes"}),
    ] {
        let error = desktop
            .execute_tool("safe", "desktop_windows", args, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Esc listener"));
    }
    desktop
        .execute_tool(
            "safe",
            "desktop_inspect_ui",
            json!({"windowId":WIN_SAFARI}),
            None,
        )
        .await
        .unwrap();
    assert!(
        desktop
            .execute_tool(
                "safe",
                "desktop_act",
                json!({"action":{"type":"ax_press","refId":"e1"}}),
                None
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("Esc listener")
    );
    assert!(mock.recorded_open_apps().is_empty());
    assert!(mock.recorded_actions().is_empty());
    assert_eq!(mock.frontmost_pid().unwrap(), Some(SAFARI_PID));
}

#[tokio::test]
async fn stale_geometry_and_pid_in_mid_batch_reject_remaining_steps_before_post() {
    for reuse_pid in [true, false] {
        let mock = build_mock_backend();
        let (_dir, desktop) = isolated_controller(mock.clone());
        desktop
            .execute_tool(
                "safe",
                "desktop_screenshot",
                json!({"windowId":WIN_SAFARI}),
                None,
            )
            .await
            .unwrap();
        let weak = Arc::downgrade(&mock);
        mock.set_action_hook(Some(Arc::new(move |_| {
            let mut windows = sample_windows();
            let win = windows
                .iter_mut()
                .find(|w| w.window_id == WIN_SAFARI)
                .unwrap();
            if reuse_pid {
                win.pid += 1;
            } else {
                win.bounds.x += 1.;
            }
            weak.upgrade().unwrap().set_windows(windows);
        })));
        let result = desktop
            .execute_tool(
                "safe",
                "desktop_act",
                json!({"actions":[
                    {"type":"click","x":200,"y":100},{"type":"type_text","text":"never"}
                ]}),
                None,
            )
            .await;
        assert!(result.is_err());
        assert_eq!(mock.recorded_actions().len(), 1);
        assert_eq!(mock.recorded_screenshots().len(), 1);
        assert!(desktop.active_coordinate_space("safe").is_none());
    }
}

#[tokio::test]
async fn dropped_call_and_revocation_cancel_worker_and_cannot_rebind_e1() {
    for revoke in [false, true] {
        let mock = build_mock_backend();
        let (_dir, desktop) = isolated_controller(mock.clone());
        desktop
            .execute_tool(
                "safe",
                "desktop_inspect_ui",
                json!({"windowId":WIN_SAFARI}),
                None,
            )
            .await
            .unwrap();
        let started = Arc::new(Notify::new());
        let signal = started.clone();
        let (resume, rx) = std::sync::mpsc::channel();
        let rx = Mutex::new(rx);
        mock.set_action_hook(Some(Arc::new(move |_| {
            signal.notify_one();
            rx.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        })));
        let worker = desktop.clone();
        let guard = desktop.acquire_guard("safe").unwrap();
        let generation = desktop.active_ref_generation("safe").unwrap();
        let handle = tokio::spawn(async move {
            worker
                .execute_tool(
                    "safe",
                    "desktop_act",
                    json!({"expectedGeneration":generation,"actions":[
                        {"type":"click","x":200,"y":500},{"type":"ax_press","refId":"e1"}
                    ]}),
                    None,
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        assert!(
            desktop
                .execute_tool(
                    "safe",
                    "desktop_inspect_ui",
                    json!({"windowId":WIN_NOTES}),
                    None
                )
                .await
                .unwrap_err()
                .to_string()
                .contains("in progress")
        );
        if revoke {
            desktop
                .set_settings(&ComputerUseSettings {
                    enabled: true,
                    blocked_bundle_ids: vec!["com.apple.Safari".into()],
                    ..Default::default()
                })
                .unwrap();
        } else {
            handle.abort();
            tokio::task::yield_now().await;
        }
        assert!(guard.is_cancelled());
        resume.send(()).unwrap();
        if revoke {
            assert!(handle.await.unwrap().is_err());
        } else {
            assert!(handle.await.unwrap_err().is_cancelled());
        }
        assert_eq!(mock.recorded_actions().len(), 1);
        assert!(mock.recorded_screenshots().is_empty());
        assert!(desktop.active_lock_holder().is_none());
    }
}

#[tokio::test]
async fn chat_id_and_a_different_live_roots_grant_are_not_rpc_authority() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["grant-a", "grant-b"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    core.desktop
        .set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    for chat in ["grant-a", "grant-b"] {
        create_chat(&core, chat, chat, SandboxLevel::WorkspaceWrite);
        start_live_turn(&core, chat, SandboxLevel::WorkspaceWrite, &senders[chat]).await;
    }
    for client in [
        memory_client(core.agent_rpc_service()),
        memory_client(core.rpc_service()),
    ] {
        for token in [None, support::desktop_grant("grant-b")] {
            let reply:DesktopToolReply=client.call_as(methods::DESKTOP_TOOL,json!({
                "chatId":"grant-a","tool":"desktop_screenshot","args":{"windowId":WIN_SAFARI},"desktopGrant":token
            })).await.unwrap();
            assert!(reply.is_error && reply.images.is_empty());
        }
    }
    assert!(core.desktop.active_lock_holder().is_none());
    assert!(mock.recorded_screenshots().is_empty());
    assert_eq!(mock.capture_stream_start_count(), 0);
    core.shutdown().await;
}

const WIN_SELF: u32 = 100;
const WIN_SAFARI: u32 = 200;
const WIN_NOTES: u32 = 201;
const WIN_DEV_CYPHER: u32 = 202;
const WIN_ONEPASS: u32 = 300;
const WIN_EXTRA_BLOCKED: u32 = 301;

fn sample_windows() -> Vec<WindowInfo> {
    vec![
        WindowInfo {
            surface: None,
            window_id: WIN_SELF,
            pid: HOST_PID,
            app_name: "Cypher".into(),
            bundle_id: Some("ai.mvp-lab.cypher".into()),
            title: "Cypher — Main".into(),
            bounds: Rect::new(0.0, 0.0, 400.0, 400.0),
            display_id: 1,
            backing_scale: 2.0,
            is_on_screen: true,
            is_focused: false,
            layer: 0,
        },
        WindowInfo {
            surface: None,
            window_id: WIN_ONEPASS,
            pid: ONEPASS_PID,
            app_name: "1Password".into(),
            bundle_id: Some("com.1password.1password".into()),
            title: "1Password Vault".into(),
            bounds: Rect::new(400.0, 0.0, 300.0, 300.0),
            display_id: 1,
            backing_scale: 2.0,
            is_on_screen: true,
            is_focused: false,
            layer: 0,
        },
        WindowInfo {
            surface: None,
            window_id: WIN_EXTRA_BLOCKED,
            pid: EXTRA_BLOCKED_PID,
            app_name: "SecretWallet".into(),
            bundle_id: Some("com.example.SecretWallet".into()),
            title: "Vault".into(),
            bounds: Rect::new(700.0, 0.0, 200.0, 200.0),
            display_id: 1,
            backing_scale: 2.0,
            is_on_screen: true,
            is_focused: false,
            layer: 0,
        },
        WindowInfo {
            surface: None,
            window_id: WIN_SAFARI,
            pid: SAFARI_PID,
            app_name: "Safari".into(),
            bundle_id: Some("com.apple.Safari".into()),
            title: "Example Docs".into(),
            bounds: Rect::new(100.0, 420.0, 600.0, 400.0),
            display_id: 1,
            backing_scale: 2.0,
            is_on_screen: true,
            is_focused: true,
            layer: 0,
        },
        WindowInfo {
            surface: None,
            window_id: WIN_NOTES,
            pid: NOTES_PID,
            app_name: "Notes".into(),
            bundle_id: Some("com.apple.Notes".into()),
            title: "Scratchpad".into(),
            bounds: Rect::new(720.0, 420.0, 500.0, 400.0),
            display_id: 1,
            backing_scale: 2.0,
            is_on_screen: true,
            is_focused: false,
            layer: 0,
        },
        WindowInfo {
            surface: None,
            window_id: WIN_DEV_CYPHER,
            pid: DEV_CYPHER_PID,
            app_name: "Cypher Dev".into(),
            bundle_id: Some("ai.mvp-lab.cypher".into()),
            title: "Cypher Dev Instance".into(),
            bounds: Rect::new(920.0, 0.0, 400.0, 350.0),
            display_id: 1,
            backing_scale: 2.0,
            is_on_screen: true,
            is_focused: false,
            layer: 0,
        },
    ]
}

fn sample_ui_tree() -> UiNode {
    UiNode::new("AXWindow")
        .with_title("Example Docs")
        .with_bounds(Rect::new(100.0, 420.0, 600.0, 400.0))
        .with_children(vec![
            UiNode::new("AXButton")
                .with_title("Submit")
                .with_actions(["AXPress"])
                .with_bounds(Rect::new(120.0, 460.0, 80.0, 30.0)),
            UiNode::new("AXTextField")
                .with_title("Search")
                .with_bounds(Rect::new(220.0, 460.0, 200.0, 30.0)),
        ])
}

fn build_mock_backend() -> Arc<MockDesktopBackend> {
    Arc::new(
        MockDesktopBackend::new()
            .with_tcc_status(TccStatus {
                accessibility: true,
                screen_recording: true,
                macos_supported: true,
            })
            .with_displays(vec![MockDisplay {
                display_id: 1,
                bounds: Rect::new(0.0, 0.0, 1440.0, 900.0),
                backing_scale: 2.0,
            }])
            .with_windows(sample_windows())
            .with_ui_tree(WIN_SAFARI, sample_ui_tree())
            .with_ui_tree(
                WIN_NOTES,
                UiNode::new("AXWindow")
                    .with_title("Scratchpad")
                    .with_children(vec![
                        UiNode::new("AXButton")
                            .with_title("New Note")
                            .with_actions(["AXPress"]),
                    ]),
            ),
    )
}

fn create_chat(core: &EngineCore, chat_id: &str, title: &str, sandbox: SandboxLevel) {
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
                sandbox,
                computer_use: None,
            }),
            Some("/tmp/cu-test".into()),
        )
        .unwrap();
    core.workspace.rename_chat(chat_id, title).unwrap();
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
                "toolCallId": format!("call-{tool}"),
                "desktopGrant": support::desktop_grant(chat_id),
            }),
        )
        .await
}

fn scratch_file(core: &EngineCore, handle: &str) -> PathBuf {
    assert!(handle.starts_with("cu-preview:") && !handle.contains('/'));
    let mut files = std::fs::read_dir(core.desktop.scratch_root())
        .unwrap()
        .flat_map(|d| std::fs::read_dir(d.unwrap().path()).unwrap())
        .map(|f| f.unwrap().path())
        .collect::<Vec<_>>();
    files.sort();
    files.pop().expect("private scratch file")
}

async fn bind_window(agent: &RpcClient, chat: &str, window: u32) {
    let reply = call_desktop_tool(
        agent,
        chat,
        "desktop_windows",
        json!({"action":"focus","windowId":window}),
    )
    .await
    .unwrap();
    assert!(!reply.is_error, "{reply:?}");
}

/// Start a controllable live turn for `chat_id` and return the feed sender used to end it.
async fn start_live_turn(
    core: &EngineCore,
    chat_id: &str,
    sandbox: SandboxLevel,
    feed_tx: &mpsc::UnboundedSender<AgentEvent>,
) {
    core.sessions
        .dispatch(
            chat_id,
            HarnessId::Mock,
            RunRequest {
                prompt: format!("turn-{chat_id}"),
                cwd: "/tmp/cu-test".into(),
                sandbox,
                model: Some("mock-1".into()),
                reasoning: None,
                model_options: Default::default(),
                harness: Some(HarnessId::Mock),
                resume: None,
                auto_approve: false,
                attachments: vec![],
                pending_attachments: vec![],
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
            "/tmp/cu-test",
            &format!("sess-{chat_id}"),
            &format!("msg-{chat_id}"),
        ))
        .unwrap();
    wait_for(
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
        "run becomes active",
    )
    .await;
}

/// Helper harness serving one feed channel per chat prompt (`turn-<chat_id>`).
fn multi_chat_feed_harness(
    chat_ids: &[&str],
) -> (
    TestHarness,
    std::collections::HashMap<String, mpsc::UnboundedSender<AgentEvent>>,
) {
    let mut senders = std::collections::HashMap::new();
    let receivers = Arc::new(Mutex::new(std::collections::HashMap::new()));
    for &chat_id in chat_ids {
        let (tx, rx) = mpsc::unbounded_channel();
        senders.insert(chat_id.to_string(), tx);
        receivers
            .lock()
            .unwrap()
            .insert(format!("turn-{chat_id}"), rx);
    }
    let rx_map = Arc::clone(&receivers);
    let harness = TestHarness::new(HarnessId::Mock, "MultiFeed", move |req, _controls| {
        if let Some(rx) = rx_map.lock().unwrap().remove(&req.prompt) {
            Ok(support::channel_stream(rx))
        } else {
            support::script(vec![done_with(DoneStatus::Completed, None)])
        }
    });
    (harness, senders)
}

/// Wait for the next `InputRequested` event on `sub`, verify it's a Computer Use permission card,
/// and respond with `choice` (`Allow for this session` or `Deny`).
async fn answer_next_approval(
    core: &EngineCore,
    chat_id: &str,
    sub: &mut tokio::sync::broadcast::Receiver<JournaledEvent>,
    choice: &str,
) -> cypher_proto::UserInputQuestion {
    loop {
        let je = tokio::time::timeout(Duration::from_secs(5), sub.recv())
            .await
            .expect("timed out waiting for InputRequested")
            .expect("broadcast closed");
        if let AgentEvent::InputRequested {
            request_id,
            questions,
        } = je.event
        {
            assert_eq!(questions.len(), 1);
            let q = questions[0].clone();
            let perm = q.permission.as_ref().expect("permission prompt metadata");
            assert_eq!(perm.kind, PermissionPromptKind::Tool);
            assert!(perm.card.is_some(), "permission card must be attached");
            let expected_options = if q.id.starts_with("computer-use-display-") {
                vec![
                    COMPUTER_USE_APPROVE_OPTION.to_string(),
                    COMPUTER_USE_DENY_OPTION.to_string(),
                ]
            } else {
                let card = perm.card.as_ref().unwrap();
                assert!(
                    card.text
                        .en
                        .why
                        .iter()
                        .any(|s| s.text.contains("system mouse & keyboard")
                            && s.text.contains("Esc"))
                );
                assert!(q.question.contains("Background-first"));
                assert!(card.lasting.is_none());
                vec![
                    COMPUTER_USE_APPROVE_OPTION.to_string(),
                    cypher_proto::CU_BACKGROUND_OPTION.to_string(),
                    COMPUTER_USE_APPROVE_ALL_APPS_OPTION.to_string(),
                    COMPUTER_USE_DENY_OPTION.to_string(),
                ]
            };
            assert_eq!(q.options, expected_options);
            let resolved = core
                .sessions
                .respond_input(
                    chat_id,
                    &request_id,
                    vec![UserInputAnswer {
                        question_id: q.id.clone(),
                        labels: vec![choice.to_string()],
                    }],
                )
                .unwrap();
            assert!(resolved, "respond_input must resolve pending approval");
            return q;
        }
    }
}

/// Auto-approve every Computer Use prompt on `chat_id` in the background, returning a stop handle.
fn spawn_auto_approver(
    core: Arc<EngineCore>,
    chat_id: &str,
    choice: &'static str,
) -> tokio::task::JoinHandle<Vec<cypher_proto::UserInputQuestion>> {
    let (_replay, mut sub) = core.sessions.subscribe(chat_id, 0).unwrap();
    let chat_id = chat_id.to_string();
    tokio::spawn(async move {
        let mut seen = Vec::new();
        while let Ok(je) = sub.recv().await {
            if let AgentEvent::InputRequested {
                request_id,
                questions,
            } = je.event
                && let Some(q) = questions.into_iter().next()
            {
                let _ = core.sessions.respond_input(
                    &chat_id,
                    &request_id,
                    vec![UserInputAnswer {
                        question_id: q.id.clone(),
                        labels: vec![choice.to_string()],
                    }],
                );
                seen.push(q);
            }
        }
        seen
    })
}

fn assemble_desktop_core(
    dir: &std::path::Path,
    harness: TestHarness,
    backend: Arc<dyn DesktopBackend>,
    local_desktop_mode: bool,
    idle_timeout: Duration,
) -> Arc<EngineCore> {
    let reg = HarnessRegistry::new();
    reg.register(Arc::new(harness));
    let core = EngineCore::assemble_with_desktop(
        dir,
        Arc::new(reg),
        HarnessId::Mock,
        None,
        DesktopHostConfig::headless()
            .with_local_desktop_mode(local_desktop_mode)
            .with_backend(backend)
            .with_host_pid(HOST_PID)
            .with_idle_timeout(idle_timeout),
    )
    .unwrap();
    Arc::new(core)
}

#[tokio::test]
async fn headless_unsupported_and_disabled_refusals_plus_settings_and_status_rpcs() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, _senders) = multi_chat_feed_harness(&["chat-h"]);
    // Default headless (`local_desktop_mode = false`).
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        false,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-h",
        "Headless chat",
        SandboxLevel::WorkspaceWrite,
    );

    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());

    // Default settings are disabled and seeded with the default blocklist.
    let settings = client.get_computer_use_settings().await.unwrap();
    assert!(!settings.enabled);
    assert_eq!(
        settings.blocked_bundle_ids,
        cypher_proto::default_computer_use_blocked_bundle_ids()
    );

    // Status reports headless ineligible even if settings are enabled.
    let status = client.get_computer_use_status().await.unwrap();
    assert!(status.platform_supported);
    assert!(!status.desktop_host_active);
    assert!(!status.enabled);
    assert!(!status.eligible);
    assert!(!status.ready);
    assert!(status.active_lock.is_none());

    // Enabling settings persists per device and retains defaults even if caller omits them.
    let saved = client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: vec!["com.example.SecretWallet".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(saved.enabled);
    assert!(
        saved
            .blocked_bundle_ids
            .iter()
            .any(|id| id == "com.1password.1password")
    );
    assert!(
        saved
            .blocked_bundle_ids
            .iter()
            .any(|id| id == "com.example.SecretWallet")
    );

    // Headless refuses DesktopTool on BOTH AgentRpc and EngineRpc, and refuses OpenSystemSettings.
    let err = call_desktop_tool(&agent, "chat-h", "desktop_windows", json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().to_lowercase().contains("headless"), "{err}");

    let err = client
        .call(
            methods::DESKTOP_TOOL,
            json!({ "chatId": "chat-h", "tool": "desktop_windows", "args": {} }),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().to_lowercase().contains("headless"), "{err}");

    let err = client
        .request_computer_use_permission(ComputerUseSystemSettingsPane::Accessibility)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("local desktop"), "{err}");

    let err = client
        .open_computer_use_system_settings(ComputerUseSystemSettingsPane::Accessibility)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("local desktop"), "{err}");

    // Flip to local desktop mode, but simulate macOS < 14 unsupported.
    mock.set_tcc_status(TccStatus {
        accessibility: false,
        screen_recording: false,
        macos_supported: false,
    });
    core.configure_desktop(
        DesktopHostConfig::headless()
            .with_local_desktop_mode(true)
            .with_backend(mock.clone())
            .with_host_pid(HOST_PID),
    );
    let status = client.get_computer_use_status().await.unwrap();
    assert!(!status.platform_supported);
    assert!(status.desktop_host_active);
    assert!(!status.eligible);
    assert_eq!(
        status.accessibility,
        ComputerUsePermissionState::Unsupported
    );
    assert_eq!(
        status.screen_recording,
        ComputerUsePermissionState::Unsupported
    );
    let err = call_desktop_tool(&agent, "chat-h", "desktop_windows", json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("macOS 14"), "{err}");
    let err = client
        .request_computer_use_permission(ComputerUseSystemSettingsPane::ScreenRecording)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("macOS 14"), "{err}");

    // Enable macOS 14+ TCC, then test disabled-in-settings refusal.
    mock.set_tcc_status(TccStatus {
        accessibility: true,
        screen_recording: false,
        macos_supported: true,
    });
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: false,
            blocked_bundle_ids: vec![],
            ..Default::default()
        })
        .await
        .unwrap();
    let status = client.get_computer_use_status().await.unwrap();
    assert!(status.platform_supported);
    assert!(status.desktop_host_active);
    assert!(!status.enabled);
    assert!(!status.eligible);
    assert_eq!(status.accessibility, ComputerUsePermissionState::Granted);
    assert_eq!(status.screen_recording, ComputerUsePermissionState::Denied);
    let err = call_desktop_tool(&agent, "chat-h", "desktop_windows", json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("disabled"), "{err}");

    // OpenComputerUseSystemSettings (both promptOnly: true and explicit System Settings)
    // works on local macOS 14+ host even while disabled so user can pre-grant TCC.
    mock.set_permission_request_outcome(
        SystemSettingsPane::ScreenRecording,
        TccPermissionRequestOutcome::NeedsSystemSettings,
    );
    mock.set_permission_request_outcome(
        SystemSettingsPane::Accessibility,
        TccPermissionRequestOutcome::PromptShown,
    );
    let sr_outcome = client
        .request_computer_use_permission(ComputerUseSystemSettingsPane::ScreenRecording)
        .await
        .unwrap();
    assert_eq!(
        sr_outcome,
        ComputerUsePermissionPromptOutcome::NeedsSystemSettings
    );
    let ax_outcome = client
        .request_computer_use_permission(ComputerUseSystemSettingsPane::Accessibility)
        .await
        .unwrap();
    assert_eq!(ax_outcome, ComputerUsePermissionPromptOutcome::PromptShown);
    assert_eq!(
        mock.requested_permissions(),
        vec![
            SystemSettingsPane::ScreenRecording,
            SystemSettingsPane::Accessibility,
        ]
    );
    assert!(
        mock.opened_settings_panes().is_empty(),
        "promptOnly: true must invoke request_tcc_permission without opening System Settings"
    );

    client
        .open_computer_use_system_settings(ComputerUseSystemSettingsPane::ScreenRecording)
        .await
        .unwrap();
    client
        .open_computer_use_system_settings(ComputerUseSystemSettingsPane::Accessibility)
        .await
        .unwrap();
    // Explicit promptOnly: false also dispatches to open_system_settings.
    client
        .call(
            methods::OPEN_COMPUTER_USE_SYSTEM_SETTINGS,
            json!({ "pane": "accessibility", "promptOnly": false }),
        )
        .await
        .unwrap();
    assert_eq!(
        mock.opened_settings_panes(),
        vec![
            SystemSettingsPane::ScreenRecording,
            SystemSettingsPane::Accessibility,
            SystemSettingsPane::Accessibility,
        ]
    );
    assert_eq!(
        mock.requested_permissions(),
        vec![
            SystemSettingsPane::ScreenRecording,
            SystemSettingsPane::Accessibility,
        ]
    );

    // Local-only RPC rejects foreign targetDeviceId.
    let err = client
        .call(
            methods::GET_COMPUTER_USE_STATUS,
            json!({ "targetDeviceId": "remote-device-xyz" }),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("only applies to this device"),
        "{err}"
    );

    // AgentRpc rejects unknown / non-local chats and targetDeviceId.
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let err = call_desktop_tool(&agent, "nonexistent-chat", "desktop_windows", json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("this device"), "{err}");

    core.shutdown().await;
}

#[tokio::test]
async fn lock_contention_hud_esc_monitor_and_turn_end_error_interrupt_release() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-a", "chat-b", "chat-err", "chat-int"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-a",
        "Alpha Session",
        SandboxLevel::WorkspaceWrite,
    );
    create_chat(
        &core,
        "chat-b",
        "Beta Session",
        SandboxLevel::WorkspaceWrite,
    );
    create_chat(
        &core,
        "chat-err",
        "Error Session",
        SandboxLevel::WorkspaceWrite,
    );
    create_chat(
        &core,
        "chat-int",
        "Interrupt Session",
        SandboxLevel::WorkspaceWrite,
    );

    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // Start live turns for chat-a and chat-b; lock is lazy (NOT held before first desktop call).
    start_live_turn(
        &core,
        "chat-a",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-a"],
    )
    .await;
    start_live_turn(
        &core,
        "chat-b",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-b"],
    )
    .await;
    assert!(
        client
            .get_computer_use_status()
            .await
            .unwrap()
            .active_lock
            .is_none()
    );
    assert!(mock.current_hud().is_none());
    assert!(!mock.is_esc_monitor_active());

    // First desktop call on chat-a lazily acquires lock, shows HUD, and starts Esc monitor.
    let reply = call_desktop_tool(
        &agent,
        "chat-a",
        "desktop_windows",
        json!({ "action": "list" }),
    )
    .await
    .unwrap();
    assert!(!reply.is_error, "{reply:?}");
    let status: ComputerUseStatus = client.get_computer_use_status().await.unwrap();
    let holder = status.active_lock.expect("chat-a should hold lock");
    assert_eq!(holder.chat_id, "chat-a");
    assert_eq!(holder.session_label.as_deref(), Some("Alpha Session"));
    assert!(mock.current_hud().is_some());
    assert!(mock.is_esc_monitor_active());

    // Concurrent session chat-b fails fast naming holder ("Alpha Session" / "chat-a").
    let busy = call_desktop_tool(
        &agent,
        "chat-b",
        "desktop_windows",
        json!({ "action": "list" }),
    )
    .await
    .unwrap();
    assert!(busy.is_error);
    assert!(
        busy.text.contains("Alpha Session") && busy.text.contains("chat-a"),
        "expected holder name/id in busy error, got: {}",
        busy.text
    );
    // chat-a still owns lock & HUD.
    assert_eq!(core.desktop.active_lock_holder().unwrap().chat_id, "chat-a");

    // Completing chat-a's turn auto-releases the lock, hides HUD, and stops Esc monitor.
    senders["chat-a"]
        .send(done_with(DoneStatus::Completed, Some("sess-chat-a")))
        .unwrap();
    wait_for(
        || core.desktop.active_lock_holder().is_none(),
        "lock released on turn completion",
    )
    .await;
    assert!(mock.current_hud().is_none());
    assert!(!mock.is_esc_monitor_active());

    // Now chat-b can acquire the lock cleanly.
    let reply_b = call_desktop_tool(&agent, "chat-b", "desktop_windows", json!({}))
        .await
        .unwrap();
    assert!(!reply_b.is_error);
    assert_eq!(core.desktop.active_lock_holder().unwrap().chat_id, "chat-b");

    // StopDesktopControl RPC releases chat-b's lock cleanly.
    let stopped: StopDesktopControlReply = client.stop_desktop_control(None).await.unwrap();
    assert!(stopped.stopped);
    assert_eq!(stopped.released_chat_id.as_deref(), Some("chat-b"));
    assert!(core.desktop.active_lock_holder().is_none());
    assert!(mock.current_hud().is_none());
    assert!(!mock.is_esc_monitor_active());
    let second_stop = client.stop_desktop_control(None).await.unwrap();
    assert!(!second_stop.stopped);
    assert!(second_stop.released_chat_id.is_none());

    // Turn error auto-releases the lock.
    start_live_turn(
        &core,
        "chat-err",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-err"],
    )
    .await;
    let r = call_desktop_tool(&agent, "chat-err", "desktop_windows", json!({}))
        .await
        .unwrap();
    assert!(!r.is_error);
    assert_eq!(
        core.desktop.active_lock_holder().unwrap().chat_id,
        "chat-err"
    );
    senders["chat-err"]
        .send(done_with(DoneStatus::Errored, None))
        .unwrap();
    wait_for(
        || core.desktop.active_lock_holder().is_none(),
        "lock released on turn error",
    )
    .await;
    assert!(mock.current_hud().is_none());
    assert!(!mock.is_esc_monitor_active());

    // Turn interrupt auto-releases the lock.
    start_live_turn(
        &core,
        "chat-int",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-int"],
    )
    .await;
    let r = call_desktop_tool(&agent, "chat-int", "desktop_windows", json!({}))
        .await
        .unwrap();
    assert!(!r.is_error);
    assert_eq!(
        core.desktop.active_lock_holder().unwrap().chat_id,
        "chat-int"
    );
    core.sessions.interrupt("chat-int").await.unwrap();
    assert!(core.desktop.active_lock_holder().is_none());
    assert!(mock.current_hud().is_none());
    assert!(!mock.is_esc_monitor_active());

    core.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn idle_expiry_releases_lock_after_60s_and_refreshes_on_activity() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let controller = DesktopController::new(
        dir.path(),
        DesktopHostConfig::headless()
            .with_local_desktop_mode(true)
            .with_backend(mock.clone())
            .with_host_pid(HOST_PID)
            .with_idle_timeout(Duration::from_secs(60)),
    );
    controller
        .set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();

    // Acquire lock for chat-1 via desktop_windows.
    let res = controller
        .execute_tool("chat-1", "desktop_windows", json!({}), None)
        .await
        .unwrap();
    assert!(!res.is_error);
    assert_eq!(controller.active_lock_holder().unwrap().chat_id, "chat-1");
    assert!(mock.current_hud().is_some());
    assert!(mock.is_esc_monitor_active());

    // Advance 45s (< 60s): lock is still held.
    tokio::time::advance(Duration::from_secs(45)).await;
    tokio::task::yield_now().await;
    assert_eq!(controller.active_lock_holder().unwrap().chat_id, "chat-1");

    // Activity at 45s resets the 60s idle clock.
    let res = controller
        .execute_tool("chat-1", "desktop_windows", json!({}), None)
        .await
        .unwrap();
    assert!(!res.is_error);

    // Advance another 45s (90s total, 45s since last activity): still held!
    tokio::time::advance(Duration::from_secs(45)).await;
    tokio::task::yield_now().await;
    assert_eq!(controller.active_lock_holder().unwrap().chat_id, "chat-1");

    // Advance 16s more (61s since last activity): idle timeout expires and releases!
    tokio::time::advance(Duration::from_secs(16)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(controller.active_lock_holder().is_none());
    assert!(mock.current_hud().is_none());
    assert!(!mock.is_esc_monitor_active());

    // Another session can immediately acquire after idle release.
    let res2 = controller
        .execute_tool("chat-2", "desktop_windows", json!({}), None)
        .await
        .unwrap();
    assert!(!res2.is_error);
    assert_eq!(controller.active_lock_holder().unwrap().chat_id, "chat-2");

    controller.shutdown();
}

#[tokio::test]
async fn pid_self_block_and_sensitive_app_blocklist_enforced_with_defense_in_depth() {
    /// Wrapper backend that intentionally fails to filter `list_windows` to prove
    /// `DesktopController`'s defense-in-depth checks still strip/block self PID & blocklist.
    struct LeakyListBackend {
        inner: Arc<MockDesktopBackend>,
        all_windows: Vec<WindowInfo>,
        focus_calls: Arc<Mutex<Vec<u32>>>,
    }

    impl DesktopBackend for LeakyListBackend {
        fn tcc_status(&self) -> DesktopResult<TccStatus> {
            self.inner.tcc_status()
        }
        fn request_tcc_permission(
            &self,
            pane: SystemSettingsPane,
        ) -> DesktopResult<TccPermissionRequestOutcome> {
            self.inner.request_tcc_permission(pane)
        }
        fn open_system_settings(&self, pane: SystemSettingsPane) -> DesktopResult<()> {
            self.inner.open_system_settings(pane)
        }
        fn list_windows(&self, _policy: &AccessPolicy) -> DesktopResult<Vec<WindowInfo>> {
            // Deliberately ignores policy!
            Ok(self.all_windows.clone())
        }
        fn focus_window(&self, window_id: u32, policy: &AccessPolicy) -> DesktopResult<WindowInfo> {
            self.focus_calls.lock().unwrap().push(window_id);
            self.inner.focus_window(window_id, policy)
        }
        fn inspect_ui(
            &self,
            window_id: u32,
            options: &AxInspectOptions,
            policy: &AccessPolicy,
        ) -> DesktopResult<(UiTreeSnapshot, UiRefTable)> {
            self.inner.inspect_ui(window_id, options, policy)
        }
        fn capture_screenshot(
            &self,
            request: &ScreenshotRequest,
            policy: &AccessPolicy,
        ) -> DesktopResult<ScreenshotOutput> {
            self.inner.capture_screenshot(request, policy)
        }
        fn hit_test(&self, x: f64, y: f64, policy: &AccessPolicy) -> DesktopResult<HitTestResult> {
            self.inner.hit_test(x, y, policy)
        }
        fn perform_action(
            &self,
            action: &DesktopAction,
            policy: &AccessPolicy,
            cancel: &CancellationToken,
        ) -> DesktopResult<ActionOutcome> {
            self.inner.perform_action(action, policy, cancel)
        }
        fn perform_action_targeted(
            &self,
            action: &DesktopAction,
            target: Option<&cypher_desktop_control::DesktopTarget>,
            policy: &AccessPolicy,
            cancel: &CancellationToken,
        ) -> DesktopResult<ActionOutcome> {
            self.inner
                .perform_action_targeted(action, target, policy, cancel)
        }
        fn invalidate_refs(&self) {
            self.inner.invalidate_refs();
        }
        fn start_esc_monitor(
            &self,
            cancel: CancellationToken,
            on_escape: Arc<dyn Fn() + Send + Sync>,
        ) -> DesktopResult<EscMonitorGuard> {
            self.inner.start_esc_monitor(cancel, on_escape)
        }
        fn show_hud(&self, state: &HudState) -> DesktopResult<()> {
            self.inner.show_hud(state)
        }
        fn hide_hud(&self) -> DesktopResult<()> {
            self.inner.hide_hud()
        }
        fn show_overlay_effect(&self, effect: &OverlayEffect) -> DesktopResult<()> {
            self.inner.show_overlay_effect(effect)
        }
        fn hide_overlay(&self) -> DesktopResult<()> {
            self.inner.hide_overlay()
        }
        fn start_capture_stream(&self, policy: &AccessPolicy) -> DesktopResult<()> {
            self.inner.start_capture_stream(policy)
        }
        fn stop_capture_stream(&self) -> DesktopResult<()> {
            self.inner.stop_capture_stream()
        }
        fn latest_frame_signature(
            &self,
        ) -> DesktopResult<Option<cypher_desktop_control::FrameSignature>> {
            self.inner.latest_frame_signature()
        }
        fn app_identity_for_pid(
            &self,
            pid: u32,
        ) -> DesktopResult<Option<cypher_desktop_control::ResolvedAppInfo>> {
            self.inner.app_identity_for_pid(pid)
        }
        fn resolve_app(
            &self,
            query: &cypher_desktop_control::AppTargetQuery,
        ) -> DesktopResult<cypher_desktop_control::ResolvedAppInfo> {
            self.inner.resolve_app(query)
        }
        fn open_app(
            &self,
            query: &cypher_desktop_control::AppTargetQuery,
            policy: &AccessPolicy,
        ) -> DesktopResult<cypher_desktop_control::OpenAppOutcome> {
            self.inner.open_app(query, policy)
        }
        fn open_app_with_options(
            &self,
            query: &cypher_desktop_control::AppTargetQuery,
            activate: bool,
            policy: &AccessPolicy,
        ) -> DesktopResult<cypher_desktop_control::OpenAppOutcome> {
            self.inner.open_app_with_options(query, activate, policy)
        }
        fn release_background_focus(&self) -> DesktopResult<()> {
            self.inner.release_background_focus()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let focus_calls = Arc::new(Mutex::new(Vec::new()));
    let leaky = Arc::new(LeakyListBackend {
        inner: mock.clone(),
        all_windows: sample_windows(),
        focus_calls: Arc::clone(&focus_calls),
    });

    let (harness, senders) = multi_chat_feed_harness(&["chat-iso"]);
    let core = assemble_desktop_core(dir.path(), harness, leaky, true, Duration::from_secs(60));
    create_chat(
        &core,
        "chat-iso",
        "Isolation Test",
        SandboxLevel::WorkspaceWrite,
    );

    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: vec!["com.example.SecretWallet".into()],
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-iso",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-iso"],
    )
    .await;
    let approver = spawn_auto_approver(Arc::clone(&core), "chat-iso", COMPUTER_USE_APPROVE_OPTION);

    // 1. desktop_windows(list) strips self PID, 1Password (default), and SecretWallet (extra),
    //    while STILL listing the separate Cypher Dev instance (different PID, same bundle ID!).
    let list_reply = call_desktop_tool(&agent, "chat-iso", "desktop_windows", json!({}))
        .await
        .unwrap();
    assert!(!list_reply.is_error);
    let parsed: Value = serde_json::from_str(&list_reply.text).unwrap();
    let ids: Vec<u32> = parsed["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["windowId"].as_u64().unwrap() as u32)
        .collect();
    assert!(!ids.contains(&WIN_SELF), "self PID window leaked: {ids:?}");
    assert!(
        !ids.contains(&WIN_ONEPASS),
        "default blocked app leaked: {ids:?}"
    );
    assert!(
        !ids.contains(&WIN_EXTRA_BLOCKED),
        "extra blocked app leaked: {ids:?}"
    );
    assert!(ids.contains(&WIN_SAFARI));
    assert!(
        ids.contains(&WIN_DEV_CYPHER),
        "separate Cypher dev PID should be visible"
    );

    // 2. Focusing self PID, 1Password, or SecretWallet is rejected BEFORE reaching backend.focus_window!
    for (win_id, expected_substr) in [
        (WIN_SELF, "current Cypher process"),
        (WIN_ONEPASS, "sensitive-app blocklist"),
        (WIN_EXTRA_BLOCKED, "sensitive-app blocklist"),
    ] {
        let reply = call_desktop_tool(
            &agent,
            "chat-iso",
            "desktop_windows",
            json!({ "action": "focus", "windowId": win_id }),
        )
        .await
        .unwrap();
        assert!(reply.is_error, "expected block for window {win_id}");
        assert!(
            reply.text.contains(expected_substr),
            "window {win_id}: expected '{expected_substr}', got '{}'",
            reply.text
        );
    }
    assert!(
        focus_calls.lock().unwrap().is_empty(),
        "defense-in-depth must reject self/blocked windows before calling backend.focus_window"
    );

    // 3. Focusing separate dev Cypher instance (different PID) succeeds!
    let dev_focus = call_desktop_tool(
        &agent,
        "chat-iso",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_DEV_CYPHER }),
    )
    .await
    .unwrap();
    assert!(!dev_focus.is_error, "{dev_focus:?}");
    assert_eq!(*focus_calls.lock().unwrap(), vec![WIN_DEV_CYPHER]);

    // 4. Inspect & window screenshot reject self PID and blocked apps.
    let self_inspect = call_desktop_tool(
        &agent,
        "chat-iso",
        "desktop_inspect_ui",
        json!({ "windowId": WIN_SELF }),
    )
    .await
    .unwrap();
    assert!(self_inspect.is_error && self_inspect.text.contains("current Cypher process"));

    let blocked_shot = call_desktop_tool(
        &agent,
        "chat-iso",
        "desktop_screenshot",
        json!({ "windowId": WIN_ONEPASS }),
    )
    .await
    .unwrap();
    assert!(blocked_shot.is_error && blocked_shot.text.contains("sensitive-app blocklist"));

    // 5. Clicking coordinates inside self PID window (50, 50) or 1Password (450, 50) is blocked!
    let self_click = call_desktop_tool(
        &agent,
        "chat-iso",
        "desktop_act",
        json!({ "actions": [{ "type": "click", "x": 50.0, "y": 50.0 }] }),
    )
    .await
    .unwrap();
    assert!(self_click.is_error && self_click.text.contains("outside bound window"));

    let blocked_click = call_desktop_tool(
        &agent,
        "chat-iso",
        "desktop_act",
        json!({ "actions": [{ "type": "click", "x": 450.0, "y": 50.0 }] }),
    )
    .await
    .unwrap();
    assert!(blocked_click.is_error && blocked_click.text.contains("outside bound window"));
    assert!(mock.recorded_actions().is_empty());

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn per_app_approval_denial_caching_and_session_isolation_via_input_requested() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-1", "chat-2"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(&core, "chat-1", "Session 1", SandboxLevel::WorkspaceWrite);
    create_chat(&core, "chat-2", "Session 2", SandboxLevel::WorkspaceWrite);

    let client = memory_client(core.rpc_service());
    let agent = Arc::new(memory_client(core.agent_rpc_service()));
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-1",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-1"],
    )
    .await;
    let (_replay1, mut sub1) = core.sessions.subscribe("chat-1", 0).unwrap();

    // 1. First attempt to inspect Safari prompts for approval; owner clicks Deny.
    let agent_c = Arc::clone(&agent);
    let call_task = tokio::spawn(async move {
        call_desktop_tool(
            &agent_c,
            "chat-1",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_SAFARI }),
        )
        .await
        .unwrap()
    });
    let question = answer_next_approval(&core, "chat-1", &mut sub1, COMPUTER_USE_DENY_OPTION).await;
    assert!(question.question.contains("Safari"));
    assert!(question.question.contains("com.apple.Safari"));

    let denied_reply = call_task.await.unwrap();
    assert!(denied_reply.is_error);
    assert!(denied_reply.text.contains("denied"), "{denied_reply:?}");

    // 2. Second attempt prompts again; owner clicks "Allow for this session".
    let agent_c = Arc::clone(&agent);
    let call_task = tokio::spawn(async move {
        call_desktop_tool(
            &agent_c,
            "chat-1",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_SAFARI }),
        )
        .await
        .unwrap()
    });
    let _ = answer_next_approval(&core, "chat-1", &mut sub1, COMPUTER_USE_APPROVE_OPTION).await;
    let allowed_reply = call_task.await.unwrap();
    assert!(!allowed_reply.is_error, "{allowed_reply:?}");
    let inspect_json: Value = serde_json::from_str(&allowed_reply.text).unwrap();
    assert_eq!(inspect_json["appName"], "Safari");
    assert!(
        inspect_json["outline"]
            .as_str()
            .unwrap()
            .contains("[e1] AXButton")
    );

    // 3. Subsequent Safari calls in chat-1 succeed immediately with NO second approval prompt!
    let act_reply = call_desktop_tool(
        &agent,
        "chat-1",
        "desktop_act",
        json!({ "expectedGeneration":inspect_json["generation"],"actions": [{ "type": "ax_press", "refId": "e1" }] }),
    )
    .await
    .unwrap();
    assert!(!act_reply.is_error, "{act_reply:?}");
    assert_eq!(mock.recorded_actions().len(), 1);

    // 4. End chat-1's turn to release the lock, then start chat-2: Safari approval MUST NOT leak to chat-2!
    senders["chat-1"]
        .send(done_with(DoneStatus::Completed, Some("sess-chat-1")))
        .unwrap();
    wait_for(
        || core.desktop.active_lock_holder().is_none(),
        "chat-1 lock released",
    )
    .await;

    start_live_turn(
        &core,
        "chat-2",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-2"],
    )
    .await;
    let (_replay2, mut sub2) = core.sessions.subscribe("chat-2", 0).unwrap();
    let agent_c = Arc::clone(&agent);
    let call_task2 = tokio::spawn(async move {
        call_desktop_tool(
            &agent_c,
            "chat-2",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_SAFARI }),
        )
        .await
        .unwrap()
    });
    // Must prompt chat-2 independently!
    let q2 = answer_next_approval(&core, "chat-2", &mut sub2, COMPUTER_USE_DENY_OPTION).await;
    assert!(q2.question.contains("com.apple.Safari"));
    let denied2 = call_task2.await.unwrap();
    assert!(denied2.is_error && denied2.text.contains("denied"));

    core.shutdown().await;
}

#[tokio::test]
async fn read_only_session_allows_observe_tools_and_blocks_act_and_focus() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-ro"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(&core, "chat-ro", "ReadOnly Session", SandboxLevel::ReadOnly);

    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-ro",
        SandboxLevel::ReadOnly,
        &senders["chat-ro"],
    )
    .await;
    let approver = spawn_auto_approver(Arc::clone(&core), "chat-ro", COMPUTER_USE_APPROVE_OPTION);
    let browser = call_desktop_tool(
        &agent,
        "chat-ro",
        "desktop_windows",
        json!({"action":"open_browser","url":"https://fixture.cu22.test/"}),
    )
    .await
    .unwrap();
    assert!(browser.is_error && browser.text.contains("read-only"));
    assert!(core.desktop.active_lock_holder().is_none());

    // Mutating desktop_act is blocked BEFORE even acquiring the lock!
    let act_blocked = call_desktop_tool(
        &agent,
        "chat-ro",
        "desktop_act",
        json!({ "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }] }),
    )
    .await
    .unwrap();
    assert!(act_blocked.is_error);
    assert!(act_blocked.text.contains("read-only"), "{act_blocked:?}");
    assert!(core.desktop.active_lock_holder().is_none());
    assert!(mock.recorded_actions().is_empty());

    // Mutating desktop_windows(focus) is also blocked in read-only mode.
    let focus_blocked = call_desktop_tool(
        &agent,
        "chat-ro",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(focus_blocked.is_error);
    assert!(
        focus_blocked.text.contains("read-only"),
        "{focus_blocked:?}"
    );

    // Read-only observation tools (windows list, inspect_ui, screenshot) ALL succeed!
    let list_ok = call_desktop_tool(
        &agent,
        "chat-ro",
        "desktop_windows",
        json!({ "action": "list" }),
    )
    .await
    .unwrap();
    assert!(!list_ok.is_error, "{list_ok:?}");

    let inspect_ok = call_desktop_tool(
        &agent,
        "chat-ro",
        "desktop_inspect_ui",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!inspect_ok.is_error, "{inspect_ok:?}");

    let shot_ok = call_desktop_tool(
        &agent,
        "chat-ro",
        "desktop_screenshot",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!shot_ok.is_error, "{shot_ok:?}");
    assert_eq!(shot_ok.images.len(), 1);
    assert_eq!(shot_ok.images[0].mime_type, "image/jpeg");

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn scratch_only_screenshots_coordinate_mapping_and_ref_invalidation() {
    let dir = tempfile::tempdir().unwrap();
    // Seed a leftover crash scratch file before engine startup to verify boot sweep.
    let stale_dir = dir.path().join("desktop-scratch").join("crashed-chat-99");
    std::fs::create_dir_all(&stale_dir).unwrap();
    let stale_file = stale_dir.join("screenshot-0001.png");
    std::fs::write(&stale_file, b"stale-bytes").unwrap();

    let mock = build_mock_backend();
    let custom_png = vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4, 5, 6, 7, 8];
    mock.set_screenshot_bytes(Some(custom_png.clone()));

    let (harness, senders) = multi_chat_feed_harness(&["chat-shot"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    // Boot sweep removed leftover crash scratch immediately!
    assert!(
        !stale_dir.exists(),
        "startup sweep must remove crashed scratch dir"
    );

    create_chat(
        &core,
        "chat-shot",
        "Shot Session",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-shot",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-shot"],
    )
    .await;
    let approver = spawn_auto_approver(Arc::clone(&core), "chat-shot", COMPUTER_USE_APPROVE_OPTION);

    // 1. Inspect Safari -> gets ref e1 (Submit button).
    let inspect = call_desktop_tool(
        &agent,
        "chat-shot",
        "desktop_inspect_ui",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!inspect.is_error);
    let gen1 = serde_json::from_str::<Value>(&inspect.text).unwrap()["generation"]
        .as_u64()
        .unwrap();

    // 2. Capture Safari window screenshot -> stored ONLY in local scratch dir + returned base64 (JPEG by default).
    let shot = call_desktop_tool(
        &agent,
        "chat-shot",
        "desktop_screenshot",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!shot.is_error, "{shot:?}");
    assert_eq!(shot.images.len(), 1);
    assert_eq!(shot.images[0].mime_type, "image/jpeg");
    let expected_b64 = BASE64_STANDARD.encode(&custom_png);
    assert_eq!(shot.images[0].data, expected_b64);

    let meta: Value = serde_json::from_str(&shot.text).unwrap();
    let scratch_path = scratch_file(&core, meta["screenshotPath"].as_str().unwrap());
    assert!(scratch_path.starts_with(core.desktop.scratch_root()));
    assert!(scratch_path.is_file());
    assert_eq!(std::fs::read(&scratch_path).unwrap(), custom_png);

    // Screenshot MUST NOT exist in synced ChatRoom doc or uploads store!
    let doc_handle = core.doc_host.open("chat-shot").unwrap();
    let entries_json = serde_json::to_string(&doc_handle.doc().read_entries().unwrap()).unwrap();
    assert!(
        !entries_json.contains(&expected_b64),
        "screenshot base64 must never enter ChatRoom CRDT"
    );

    // 3. Click using `coordinateSpace: "image"` maps image pixels -> global logical screen points.
    // Safari window bounds = (100, 420, 600, 400), backing_scale = 2.0 => native 1200x800 <= 1280.
    // So image pixel (200, 100) maps to screen logical point (100 + 200/2, 420 + 100/2) = (200, 470).
    let img_click = call_desktop_tool(
        &agent,
        "chat-shot",
        "desktop_act",
        json!({
            "coordinateSpace": "image",
            "actions": [{ "type": "click", "x": 200.0, "y": 100.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!img_click.is_error, "{img_click:?}");
    match mock.recorded_actions().last().unwrap() {
        DesktopAction::Click { x, y, .. } => {
            assert!((*x - 200.0).abs() < 1e-6, "mapped x={x}");
            assert!((*y - 470.0).abs() < 1e-6, "mapped y={y}");
        }
        other => panic!("expected Click, got {other:?}"),
    }

    // 3b. Re-inspecting Safari invalidates the previous generation (gen1 -> gen2).
    let inspect2 = call_desktop_tool(
        &agent,
        "chat-shot",
        "desktop_inspect_ui",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!inspect2.is_error);
    let gen2 = serde_json::from_str::<Value>(&inspect2.text).unwrap()["generation"]
        .as_u64()
        .unwrap();
    assert!(gen2 > gen1);
    let old_gen_err = call_desktop_tool(
        &agent,
        "chat-shot",
        "desktop_act",
        json!({
            "expectedGeneration": gen1,
            "actions": [{ "type": "ax_press", "refId": "e1" }]
        }),
    )
    .await
    .unwrap();
    assert!(old_gen_err.is_error && old_gen_err.text.contains("stale"));

    // Off-window clicks cannot switch targets or corrupt the existing observation.
    let before = mock.recorded_actions();
    let click_notes = call_desktop_tool(
        &agent,
        "chat-shot",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "actions": [{ "type": "click", "x": 800.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(click_notes.is_error && click_notes.text.contains("outside bound window"));
    assert_eq!(mock.recorded_actions(), before);
    assert!(core.desktop.active_coordinate_space("chat-shot").is_some());
    bind_window(&agent, "chat-shot", WIN_NOTES).await;
    assert!(core.desktop.active_coordinate_space("chat-shot").is_none());

    // Re-inspect and re-screenshot Safari before testing focus-based invalidation in step 4.
    let inspect3 = call_desktop_tool(
        &agent,
        "chat-shot",
        "desktop_inspect_ui",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!inspect3.is_error);
    let gen3 = serde_json::from_str::<Value>(&inspect3.text).unwrap()["generation"]
        .as_u64()
        .unwrap();
    let shot2 = call_desktop_tool(
        &agent,
        "chat-shot",
        "desktop_screenshot",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!shot2.is_error);
    assert!(core.desktop.active_coordinate_space("chat-shot").is_some());

    // 4. Focusing a different window (Notes) invalidates BOTH UiRefTable and ScreenshotCoordinateSpace!
    let focus_notes = call_desktop_tool(
        &agent,
        "chat-shot",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_NOTES }),
    )
    .await
    .unwrap();
    assert!(!focus_notes.is_error, "{focus_notes:?}");
    assert!(core.desktop.active_coordinate_space("chat-shot").is_none());

    let stale_ref = call_desktop_tool(
        &agent,
        "chat-shot",
        "desktop_act",
        json!({
            "expectedGeneration": gen3,
            "actions": [{ "type": "ax_press", "refId": "e1" }]
        }),
    )
    .await
    .unwrap();
    assert!(stale_ref.is_error);
    assert!(stale_ref.text.contains("stale"), "{stale_ref:?}");

    let stale_coord = call_desktop_tool(
        &agent,
        "chat-shot",
        "desktop_act",
        json!({
            "coordinateSpace": "image",
            "actions": [{ "type": "click", "x": 10.0, "y": 10.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(stale_coord.is_error);
    assert!(
        stale_coord
            .text
            .contains("no active screenshot coordinate space"),
        "{stale_coord:?}"
    );

    // 5. Releasing lock deletes scratch screenshot file cleanly!
    client.stop_desktop_control(None).await.unwrap();
    assert!(
        !scratch_path.exists(),
        "scratch screenshot must be deleted on lock release"
    );

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn physical_esc_aborts_in_flight_batch_releases_lock_hides_hud_and_interrupts_turn() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-esc"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-esc",
        "Escape Test",
        SandboxLevel::WorkspaceWrite,
    );

    let client = memory_client(core.rpc_service());
    let agent = Arc::new(memory_client(core.agent_rpc_service()));
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-esc",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-esc"],
    )
    .await;
    let approver = spawn_auto_approver(Arc::clone(&core), "chat-esc", COMPUTER_USE_APPROVE_OPTION);

    // Take a screenshot first so we can verify Esc also cleans up scratch files.
    let shot = call_desktop_tool(
        &agent,
        "chat-esc",
        "desktop_screenshot",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!shot.is_error);
    let scratch_path = scratch_file(
        &core,
        serde_json::from_str::<Value>(&shot.text).unwrap()["screenshotPath"]
            .as_str()
            .unwrap(),
    );
    assert!(scratch_path.is_file());

    // Arm an action hook that signals once action 0 finishes, right before Wait(5000) & action 2!
    let first_action_ran = Arc::new(Notify::new());
    let signal = Arc::clone(&first_action_ran);
    mock.set_action_hook(Some(Arc::new(move |_| {
        signal.notify_one();
    })));

    let agent_c = Arc::clone(&agent);
    let batch_task = tokio::spawn(async move {
        call_desktop_tool(
            &agent_c,
            "chat-esc",
            "desktop_act",
            json!({
                "actions": [
                    { "type": "click", "x": 200.0, "y": 500.0 },
                    { "type": "wait", "durationMs": 5000 },
                    { "type": "click", "x": 250.0, "y": 520.0 }
                ]
            }),
        )
        .await
        .unwrap()
    });

    // Wait deterministically for action 0 to execute (now blocked in Wait(5000)), then press physical Esc!
    tokio::time::timeout(Duration::from_secs(5), first_action_ran.notified())
        .await
        .expect("action 0 should run");
    assert!(mock.trigger_escape(), "Esc monitor should be active");

    let aborted = tokio::time::timeout(Duration::from_secs(3), batch_task)
        .await
        .expect("Esc must abort Wait(5000) immediately without waiting 5s")
        .unwrap();
    assert!(aborted.is_error);
    assert!(
        aborted.text.contains("aborted after 1 completed action"),
        "expected abort after 1 action, got: {}",
        aborted.text
    );
    // Action 2 must NEVER have executed!
    assert_eq!(mock.recorded_actions().len(), 1);

    // Lock released, HUD hidden, scratch screenshot deleted, Esc monitor stopped, and turn interrupted!
    assert!(core.desktop.active_lock_holder().is_none());
    assert!(mock.current_hud().is_none());
    assert!(!scratch_path.exists());
    wait_for(|| !mock.is_esc_monitor_active(), "Esc monitor torn down").await;
    wait_for(
        || !core.sessions.has_run("chat-esc"),
        "Esc interrupted active turn",
    )
    .await;

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn display_screenshot_requires_per_session_display_approval() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, feed_tx) = feed_harness("turn-display", false);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-disp",
        "Display Shot",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = Arc::new(memory_client(core.agent_rpc_service()));
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    core.sessions
        .dispatch(
            "chat-disp",
            HarnessId::Mock,
            RunRequest {
                prompt: "turn-display".into(),
                cwd: "/tmp/cu-test".into(),
                sandbox: SandboxLevel::WorkspaceWrite,
                model: Some("mock-1".into()),
                reasoning: None,
                model_options: Default::default(),
                harness: Some(HarnessId::Mock),
                resume: None,
                auto_approve: false,
                attachments: vec![],
                pending_attachments: vec![],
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
            "/tmp/cu-test",
            "sess-disp",
            "msg-disp",
        ))
        .unwrap();
    wait_for(
        || support::desktop_grant("chat-disp").is_some(),
        "chat-disp harness started",
    )
    .await;

    let (_replay, mut sub) = core.sessions.subscribe("chat-disp", 0).unwrap();
    let agent_c = Arc::clone(&agent);
    let shot_task = tokio::spawn(async move {
        call_desktop_tool(&agent_c, "chat-disp", "desktop_screenshot", json!({}))
            .await
            .unwrap()
    });
    let q = answer_next_approval(&core, "chat-disp", &mut sub, COMPUTER_USE_APPROVE_OPTION).await;
    assert!(q.question.contains("main display"), "{q:?}");

    let reply = shot_task.await.unwrap();
    assert!(!reply.is_error, "{reply:?}");
    let meta: Value = serde_json::from_str(&reply.text).unwrap();
    assert_eq!(meta["displayId"], 1);
    assert!(meta["windowId"].is_null());
    // Self PID + 1Password + (optional extras) excluded from display capture.
    assert!(meta["excludedWindowCount"].as_u64().unwrap() >= 2);
    assert_eq!(reply.images.len(), 1);

    // Second display screenshot in same session does NOT re-prompt.
    let reply2 = call_desktop_tool(&agent, "chat-disp", "desktop_screenshot", json!({}))
        .await
        .unwrap();
    assert!(!reply2.is_error, "{reply2:?}");

    core.shutdown().await;
}

#[tokio::test]
async fn stop_desktop_control_aborts_in_flight_batch_and_disabling_settings_releases_lock() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-stop"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-stop",
        "Stop Test",
        SandboxLevel::WorkspaceWrite,
    );

    let client = memory_client(core.rpc_service());
    let agent = Arc::new(memory_client(core.agent_rpc_service()));
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-stop",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-stop"],
    )
    .await;
    let approver = spawn_auto_approver(Arc::clone(&core), "chat-stop", COMPUTER_USE_APPROVE_OPTION);

    // Pre-approve Safari so the batch starts right away.
    let init = call_desktop_tool(
        &agent,
        "chat-stop",
        "desktop_inspect_ui",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!init.is_error);

    let first_action_ran = Arc::new(Notify::new());
    let signal = Arc::clone(&first_action_ran);
    mock.set_action_hook(Some(Arc::new(move |_| {
        signal.notify_one();
    })));

    let agent_c = Arc::clone(&agent);
    let batch_task = tokio::spawn(async move {
        call_desktop_tool(
            &agent_c,
            "chat-stop",
            "desktop_act",
            json!({
                "actions": [
                    { "type": "click", "x": 200.0, "y": 500.0 },
                    { "type": "wait", "durationMs": 5000 },
                    { "type": "click", "x": 250.0, "y": 520.0 }
                ]
            }),
        )
        .await
        .unwrap()
    });

    tokio::time::timeout(Duration::from_secs(5), first_action_ran.notified())
        .await
        .expect("first action should execute");

    let stop_reply = client.stop_desktop_control(None).await.unwrap();
    assert!(stop_reply.stopped);
    assert_eq!(stop_reply.released_chat_id.as_deref(), Some("chat-stop"));

    let aborted = tokio::time::timeout(Duration::from_secs(3), batch_task)
        .await
        .expect("StopDesktopControl must abort Wait(5000) immediately")
        .unwrap();
    assert!(aborted.is_error);
    assert!(aborted.text.contains("aborted after 1 completed action"));
    assert_eq!(mock.recorded_actions().len(), 1);
    assert!(core.desktop.active_lock_holder().is_none());
    assert!(mock.current_hud().is_none());

    // Re-acquire lock, then disable Computer Use in Settings -> immediately releases lock & hides HUD.
    mock.set_action_hook(None);
    let re = call_desktop_tool(&agent, "chat-stop", "desktop_windows", json!({}))
        .await
        .unwrap();
    assert!(!re.is_error);
    assert_eq!(
        core.desktop.active_lock_holder().unwrap().chat_id,
        "chat-stop"
    );

    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: false,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(core.desktop.active_lock_holder().is_none());
    assert!(mock.current_hud().is_none());
    assert!(!mock.is_esc_monitor_active());

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn keyboard_actions_blocked_when_self_or_blocked_app_is_frontmost_and_esc_cancels_pending_approval()
 {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-kbd", "chat-ro-idle"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-kbd",
        "Keyboard & Approval Test",
        SandboxLevel::WorkspaceWrite,
    );
    create_chat(
        &core,
        "chat-ro-idle",
        "ReadOnly Idle",
        SandboxLevel::ReadOnly,
    );

    let client = memory_client(core.rpc_service());
    let agent = Arc::new(memory_client(core.agent_rpc_service()));
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // Persisted SandboxLevel::ReadOnly blocks desktop_act even when no live run is active.
    let ro_idle = call_desktop_tool(
        &agent,
        "chat-ro-idle",
        "desktop_act",
        json!({ "actions": [{ "type": "type_text", "text": "nope" }] }),
    )
    .await
    .unwrap();
    assert!(ro_idle.is_error && ro_idle.text.contains("live"));
    assert!(core.desktop.active_lock_holder().is_none());

    start_live_turn(
        &core,
        "chat-kbd",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-kbd"],
    )
    .await;

    // Now test keyboard type_text / hotkey blocked when self-PID or 1Password is frontmost!
    let mut self_focused = sample_windows();
    for w in &mut self_focused {
        w.is_focused = w.window_id == WIN_SELF;
    }
    mock.set_windows(self_focused);
    let self_type = call_desktop_tool(
        &agent,
        "chat-kbd",
        "desktop_act",
        json!({ "focusMode":"foreground", "actions": [{ "type": "type_text", "text": "hello" }] }),
    )
    .await
    .unwrap();
    assert!(self_type.is_error && self_type.text.contains("current Cypher process"));

    let mut onepass_focused = sample_windows();
    for w in &mut onepass_focused {
        w.is_focused = w.window_id == WIN_ONEPASS;
    }
    mock.set_windows(onepass_focused);
    let blocked_hotkey = call_desktop_tool(
        &agent,
        "chat-kbd",
        "desktop_act",
        json!({ "focusMode":"foreground", "actions": [{ "type": "hotkey", "spec": "cmd+v" }] }),
    )
    .await
    .unwrap();
    assert!(blocked_hotkey.is_error && blocked_hotkey.text.contains("sensitive-app blocklist"));
    assert!(mock.recorded_actions().is_empty());
    mock.set_windows(sample_windows());
    // Acquire lock via windows list so Esc monitor is armed, then trigger a pending approval for Notes
    // and abort it via physical Esc (must resolve InputResolved and fail cleanly).
    let list = call_desktop_tool(&agent, "chat-kbd", "desktop_windows", json!({}))
        .await
        .unwrap();
    assert!(!list.is_error);

    // 1. StopDesktopControl while an approval prompt is pending MUST cancel the tool call,
    //    release the lock, withdraw the prompt with InputResolved, and keep the turn alive!
    let (_replay, mut sub) = core.sessions.subscribe("chat-kbd", 0).unwrap();
    let agent_c = Arc::clone(&agent);
    let pending_stop = tokio::spawn(async move {
        call_desktop_tool(
            &agent_c,
            "chat-kbd",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_NOTES }),
        )
        .await
        .unwrap()
    });
    let stop_req_id = loop {
        let je = tokio::time::timeout(Duration::from_secs(5), sub.recv())
            .await
            .expect("waiting for InputRequested (stop)")
            .expect("broadcast open");
        if let AgentEvent::InputRequested { request_id, .. } = je.event {
            break request_id;
        }
    };
    let stopped = client.stop_desktop_control(None).await.unwrap();
    assert!(stopped.stopped);
    let cancelled_by_stop = tokio::time::timeout(Duration::from_secs(3), pending_stop)
        .await
        .expect("StopDesktopControl must cancel pending approval")
        .unwrap();
    assert!(cancelled_by_stop.is_error);
    assert!(
        cancelled_by_stop.text.contains("cancelled"),
        "{cancelled_by_stop:?}"
    );
    let mut saw_resolved = false;
    while let Ok(Ok(je)) = tokio::time::timeout(Duration::from_secs(2), sub.recv()).await {
        if let AgentEvent::InputResolved { request_id, .. } = je.event
            && request_id == stop_req_id
        {
            saw_resolved = true;
            break;
        }
    }
    assert!(
        saw_resolved,
        "StopDesktopControl withdrawing a pending approval must emit InputResolved"
    );
    assert!(core.sessions.has_run("chat-kbd"));

    // 2. Physical Esc while an approval prompt is pending cancels the call, releases the lock,
    //    and interrupts the active turn!
    let agent_c = Arc::clone(&agent);
    let pending_esc = tokio::spawn(async move {
        call_desktop_tool(
            &agent_c,
            "chat-kbd",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_NOTES }),
        )
        .await
        .unwrap()
    });
    loop {
        let je = tokio::time::timeout(Duration::from_secs(5), sub.recv())
            .await
            .expect("waiting for InputRequested (esc)")
            .expect("broadcast open");
        if matches!(je.event, AgentEvent::InputRequested { .. }) {
            break;
        }
    }
    assert!(mock.trigger_escape());
    let cancelled_by_esc = tokio::time::timeout(Duration::from_secs(3), pending_esc)
        .await
        .expect("Esc must cancel pending approval")
        .unwrap();
    assert!(cancelled_by_esc.is_error);
    assert!(
        cancelled_by_esc.text.contains("cancelled"),
        "{cancelled_by_esc:?}"
    );
    wait_for(
        || !core.sessions.has_run("chat-kbd"),
        "Esc interrupts active turn after cancelling approval",
    )
    .await;

    core.shutdown().await;
}

/// Milestone M2b: `DesktopController::is_active()` and `RunHostContext` injection gating
/// across `Pi`, `ClaudeCode`, and `Antigravity` harnesses and every run kind.
#[tokio::test]
async fn desktop_controller_is_active_and_injection_gating_across_all_three_harnesses() {
    use cypher_harness::{DESKTOP_CONTROL_PROMPT, Harness, RunHostContext};
    use cypher_proto::{
        BotChat, BotOrigin, BotThread, ChatStartedBy, ChildAgentProfile, MemoryChat, MemoryScope,
        SubagentRunMode,
    };

    type Captured = Arc<Mutex<Vec<(HarnessId, String, RunHostContext)>>>;

    let build_core = |dir: &std::path::Path,
                      mock: Arc<MockDesktopBackend>,
                      local_desktop_mode: bool|
     -> (Arc<EngineCore>, Captured) {
        let captured: Captured = Arc::default();
        let reg = HarnessRegistry::new();
        for (id, label) in [
            (HarnessId::Pi, "Pi"),
            (HarnessId::ClaudeCode, "Claude"),
            (HarnessId::Antigravity, "Antigravity"),
        ] {
            let sink = Arc::clone(&captured);
            let h = TestHarness::new(id, label, move |req, controls| {
                let chat_id = controls.host.chat_id.clone().unwrap_or_default();
                sink.lock().unwrap().push((id, chat_id, controls.host));
                support::reply(id, &req, "sess-cu", "ok")
            });
            reg.register(Arc::new(h) as Arc<dyn Harness>);
        }
        let core = EngineCore::assemble_with_desktop(
            dir,
            Arc::new(reg),
            HarnessId::Pi,
            None,
            DesktopHostConfig::headless()
                .with_local_desktop_mode(local_desktop_mode)
                .with_backend(mock)
                .with_host_pid(HOST_PID),
        )
        .unwrap();
        (Arc::new(core), captured)
    };

    let run_once = |core: Arc<EngineCore>,
                    captured: Captured,
                    chat_id: &'static str,
                    harness: HarnessId| async move {
        let before = captured.lock().unwrap().len();
        core.sessions
            .dispatch(
                chat_id,
                harness,
                RunRequest {
                    prompt: format!("hi-{chat_id}"),
                    cwd: "/tmp/cu-m2b".into(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    model: Some("test-model".into()),
                    reasoning: None,
                    model_options: Default::default(),
                    harness: Some(harness),
                    resume: None,
                    auto_approve: false,
                    attachments: vec![],
                    pending_attachments: vec![],
                    worktree: None,
                },
                None,
            )
            .await
            .unwrap();
        wait_for(
            || captured.lock().unwrap().len() > before && !core.sessions.has_run(chat_id),
            "dispatched test turn completes",
        )
        .await;
        captured.lock().unwrap().last().cloned().unwrap()
    };

    // 1. Headless host (`local_desktop_mode = false`): NEVER active even with setting ON.
    {
        let dir = tempfile::tempdir().unwrap();
        let mock = build_mock_backend();
        let (core, captured) = build_core(dir.path(), mock, false);
        let client = memory_client(core.rpc_service());
        client
            .set_computer_use_settings(&ComputerUseSettings {
                enabled: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!core.desktop.is_active());
        for (chat_id, h) in [
            ("headless-pi", HarnessId::Pi),
            ("headless-claude", HarnessId::ClaudeCode),
            ("headless-agy", HarnessId::Antigravity),
        ] {
            create_chat(&core, chat_id, chat_id, SandboxLevel::WorkspaceWrite);
            if h == HarnessId::ClaudeCode {
                core.workspace
                    .set_chat_runtime(chat_id, "claude-sdk")
                    .unwrap();
            }
            let (_, _, host) = run_once(Arc::clone(&core), Arc::clone(&captured), chat_id, h).await;
            assert!(!host.desktop_control_enabled(), "headless {h:?}");
            assert!(host.desktop_prompt.is_none(), "headless {h:?}");
        }
        core.shutdown().await;
    }

    // 2. Local desktop host with macOS unsupported -> NOT active.
    {
        let dir = tempfile::tempdir().unwrap();
        let mock = build_mock_backend();
        mock.set_tcc_status(TccStatus {
            accessibility: true,
            screen_recording: true,
            macos_supported: false,
        });
        let (core, captured) = build_core(dir.path(), mock, true);
        let client = memory_client(core.rpc_service());
        client
            .set_computer_use_settings(&ComputerUseSettings {
                enabled: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!core.desktop.is_active());
        create_chat(
            &core,
            "old-macos",
            "Old macOS",
            SandboxLevel::WorkspaceWrite,
        );
        let (_, _, host) = run_once(
            Arc::clone(&core),
            Arc::clone(&captured),
            "old-macos",
            HarnessId::Pi,
        )
        .await;
        assert!(host.desktop_prompt.is_none());
        core.shutdown().await;
    }

    // 3. Local desktop host: setting OFF -> inactive; setting ON -> active ONLY for normal
    //    local interactive chats across Pi, ClaudeCode, and Antigravity.
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (core, captured) = build_core(dir.path(), mock, true);
    let client = memory_client(core.rpc_service());
    assert!(!core.desktop.is_active(), "default setting is off");

    create_chat(
        &core,
        "local-off",
        "Local Off",
        SandboxLevel::WorkspaceWrite,
    );
    let (_, _, off_host) = run_once(
        Arc::clone(&core),
        Arc::clone(&captured),
        "local-off",
        HarnessId::Pi,
    )
    .await;
    assert!(off_host.desktop_prompt.is_none());

    // Turn Computer Use ON in Settings.
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(core.desktop.is_active());

    // Normal local interactive chats on ALL 3 harnesses get desktop_prompt & enabled=true.
    for (chat_id, h) in [
        ("local-pi", HarnessId::Pi),
        ("local-claude", HarnessId::ClaudeCode),
        ("local-agy", HarnessId::Antigravity),
    ] {
        create_chat(&core, chat_id, chat_id, SandboxLevel::WorkspaceWrite);
        if h == HarnessId::ClaudeCode {
            core.workspace
                .set_chat_runtime(chat_id, "claude-sdk")
                .unwrap();
        }
        let (got_h, got_chat, host) =
            run_once(Arc::clone(&core), Arc::clone(&captured), chat_id, h).await;
        assert_eq!(got_h, h);
        assert_eq!(got_chat, chat_id);
        assert!(
            host.desktop_control_enabled(),
            "normal local interactive chat on {h:?} must enable desktop control"
        );
        assert_eq!(
            host.desktop_prompt.as_deref(),
            Some(DESKTOP_CONTROL_PROMPT),
            "normal local interactive chat on {h:?} must receive DESKTOP_CONTROL_PROMPT"
        );
    }

    // Remote-hosted chat row (`device_id != core.device_id`) -> NO desktop tools.
    core.workspace
        .create_chat(
            "remote-hosted",
            None,
            Some("other-mac"),
            Some(ChatConfig {
                harness: HarnessId::Pi,
                model: Some("test-model".into()),
                reasoning: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                computer_use: None,
            }),
            Some("/tmp/cu-m2b".into()),
        )
        .unwrap();
    let (_, _, remote_host) = run_once(
        Arc::clone(&core),
        Arc::clone(&captured),
        "remote-hosted",
        HarnessId::Pi,
    )
    .await;
    assert!(remote_host.desktop_prompt.is_none());

    // Workspace bot chats: main owner thread, routine thread, project routine session
    // (`BotThread::RoutineSession`, which runs with `RunProfile::Root`), and peer thread -> ALL excluded.
    let base_chat = core.workspace.chat("local-pi").unwrap().unwrap();
    for (chat_id, bot_chat) in [
        (
            "bot-owner",
            BotChat {
                bot_id: "bot-1".into(),
                origin: BotOrigin::Owner,
                thread: BotThread::Main,
            },
        ),
        (
            "bot-routine",
            BotChat {
                bot_id: "bot-1".into(),
                origin: BotOrigin::Routine,
                thread: BotThread::Main,
            },
        ),
        (
            "bot-project-routine",
            BotChat {
                bot_id: "bot-1".into(),
                origin: BotOrigin::Routine,
                thread: BotThread::RoutineSession {
                    routine_id: "r1".into(),
                },
            },
        ),
        (
            "bot-peer",
            BotChat {
                bot_id: "bot-1".into(),
                origin: BotOrigin::Peer,
                thread: BotThread::Main,
            },
        ),
    ] {
        let mut row = base_chat.clone();
        row.id = chat_id.into();
        row.bot = Some(bot_chat);
        row.runtime = Some("claude-sdk".into());
        core.workspace.import_chat_row(&row).unwrap();
        let (_, _, host) = run_once(
            Arc::clone(&core),
            Arc::clone(&captured),
            chat_id,
            HarnessId::ClaudeCode,
        )
        .await;
        assert!(
            host.desktop_prompt.is_none(),
            "{chat_id} must not receive desktop tools"
        );
    }

    // Child subagent chat -> excluded.
    let child_outcome = core
        .workspace
        .create_child_chat(
            &base_chat,
            "parent-run-1",
            "reviewer",
            "audit",
            SubagentRunMode::Async,
            None,
            ChildAgentProfile {
                system_prompt: "Review.".into(),
                tools: vec!["read".into()],
                model: None,
                thinking: None,
                read_only: true,
            },
            "Child",
            Some("/tmp/cu-m2b".into()),
        )
        .unwrap();
    let child_id = match child_outcome {
        cypher_engine::ChildChatOutcome::Created(id)
        | cypher_engine::ChildChatOutcome::Existing(id) => id,
    };
    let child_id_leaked: &'static str = Box::leak(child_id.into_boxed_str());
    let (_, _, child_host) = run_once(
        Arc::clone(&core),
        Arc::clone(&captured),
        child_id_leaked,
        HarnessId::Antigravity,
    )
    .await;
    assert!(child_host.desktop_prompt.is_none());

    // Memory consolidation pass chat -> excluded.
    {
        let mut mem_row = base_chat.clone();
        mem_row.id = "memory-pass-chat".into();
        mem_row.memory = Some(MemoryChat {
            store_id: "store-1".into(),
            scope: MemoryScope::You,
            pass_id: "pass-1".into(),
            topic: None,
        });
        core.workspace.import_chat_row(&mem_row).unwrap();
        let (_, _, mem_host) = run_once(
            Arc::clone(&core),
            Arc::clone(&captured),
            "memory-pass-chat",
            HarnessId::Pi,
        )
        .await;
        assert!(mem_host.desktop_prompt.is_none());
    }

    // Workspace-started session (`started_by.is_some()`) -> excluded.
    create_chat(
        &core,
        "ws-started",
        "Workspace Started",
        SandboxLevel::WorkspaceWrite,
    );
    core.workspace
        .set_chat_started_by(
            "ws-started",
            &ChatStartedBy {
                bot_id: "bot-1".into(),
                work_id: Some("work-1".into()),
            },
        )
        .unwrap();
    let (_, _, ws_host) = run_once(
        Arc::clone(&core),
        Arc::clone(&captured),
        "ws-started",
        HarnessId::Pi,
    )
    .await;
    assert!(ws_host.desktop_prompt.is_none());

    // Ephemeral side chat -> excluded.
    create_chat(
        &core,
        "ephemeral-side",
        "Side Chat",
        SandboxLevel::WorkspaceWrite,
    );
    core.sessions.register_ephemeral("ephemeral-side");
    let (_, _, eph_host) = run_once(
        Arc::clone(&core),
        Arc::clone(&captured),
        "ephemeral-side",
        HarnessId::Pi,
    )
    .await;
    assert!(eph_host.desktop_prompt.is_none());

    // Chat with no workspace row -> excluded.
    let (_, _, unreg_host) = run_once(
        Arc::clone(&core),
        Arc::clone(&captured),
        "unregistered-chat",
        HarnessId::Pi,
    )
    .await;
    assert!(unreg_host.desktop_prompt.is_none());

    core.shutdown().await;
}

/// Milestone M2b: remote-origin commands (`issued_by != local`, relayed `QueueCommand`)
/// never receive desktop tools, and a remote steer retires a parked local desktop session
/// so the remote turn respawns cleanly without desktop tools.
#[tokio::test]
async fn remote_commands_relayed_rpcs_and_parked_retirement_exclude_desktop_tools() {
    use async_trait::async_trait;
    use cypher_doc::{
        CommandAuth, SessionCommandEntry, SessionCommandPayload, SessionCommandStatus,
    };
    use cypher_engine::CommandTrust;
    use cypher_engine::rpc::RelayRpc;
    use cypher_harness::{Harness, RunHostContext};

    struct PairedTestTrust;
    #[async_trait]
    impl CommandTrust for PairedTestTrust {
        fn sign(&self, _bytes: &[u8]) -> Option<[u8; 64]> {
            None
        }
        fn is_own_signature(&self, _auth: &CommandAuth) -> bool {
            false
        }
        fn is_receive_only(&self, _device_id: &str) -> bool {
            false
        }
        async fn check(&self, _issued_by: &str, _auth: &CommandAuth) -> Result<(), String> {
            Ok(())
        }
        fn strict(&self) -> bool {
            false
        }
        fn trusts_record(&self, _signer: &str, _auth: &CommandAuth) -> bool {
            true
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let captured: Arc<Mutex<Vec<(String, RunHostContext)>>> = Arc::default();
    let park_tx_slot: Arc<Mutex<Option<mpsc::UnboundedSender<AgentEvent>>>> = Arc::default();

    let sink = Arc::clone(&captured);
    let slot = Arc::clone(&park_tx_slot);
    let pi = TestHarness::new(HarnessId::Pi, "Pi", move |req, controls| {
        let chat_id = controls.host.chat_id.clone().unwrap_or_default();
        sink.lock().unwrap().push((chat_id.clone(), controls.host));
        if req.prompt == "park-local-turn" {
            let (tx, rx) = mpsc::unbounded_channel();
            tx.send(session_started(
                HarnessId::Pi,
                "test-model",
                "/tmp/cu-m2b",
                "sess-parked",
                "msg-parked",
            ))
            .unwrap();
            tx.send(done_with(DoneStatus::Completed, None)).unwrap();
            // Keep `tx` alive in `slot` while watching `controls.interrupt` so the session parks Idle
            // and exits cleanly when retired by `retire_stale_run_with_desktop`.
            let cancel = controls.interrupt.clone();
            let hold = tx.clone();
            tokio::spawn(async move {
                cancel.cancelled().await;
                drop(hold);
            });
            *slot.lock().unwrap() = Some(tx);
            Ok(support::channel_stream(rx))
        } else {
            support::reply(HarnessId::Pi, &req, "sess-fresh", "ok")
        }
    })
    .steering();

    let reg = HarnessRegistry::new();
    reg.register(Arc::new(pi) as Arc<dyn Harness>);
    let core = Arc::new(
        EngineCore::assemble_with_desktop(
            dir.path(),
            Arc::new(reg),
            HarnessId::Pi,
            None,
            DesktopHostConfig::headless()
                .with_local_desktop_mode(true)
                .with_backend(mock)
                .with_host_pid(HOST_PID),
        )
        .unwrap(),
    );
    core.doc_host.set_command_trust(Arc::new(PairedTestTrust));
    let client = memory_client(core.rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(core.desktop.is_active());

    let make_req = |prompt: &str| RunRequest {
        prompt: prompt.into(),
        cwd: "/tmp/cu-m2b".into(),
        sandbox: SandboxLevel::WorkspaceWrite,
        model: Some("test-model".into()),
        reasoning: None,
        model_options: Default::default(),
        harness: Some(HarnessId::Pi),
        resume: None,
        auto_approve: false,
        attachments: vec![],
        pending_attachments: vec![],
        worktree: None,
    };

    let create_pi_chat = |chat_id: &str, title: &str| {
        core.workspace
            .create_chat(
                chat_id,
                None,
                Some(&core.device_id),
                Some(ChatConfig {
                    harness: HarnessId::Pi,
                    model: Some("test-model".into()),
                    reasoning: None,
                    model_options: Default::default(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    computer_use: None,
                }),
                Some("/tmp/cu-m2b".into()),
            )
            .unwrap();
        core.workspace.rename_chat(chat_id, title).unwrap();
    };

    // 1. Relayed `QueueCommand` over `RelayRpc` on a locally hosted chat -> NO desktop tools!
    create_pi_chat("chat-relayed", "Relayed Chat");
    let relay_service = Arc::new(RelayRpc::new(core.rpc_service(), core.device_id.clone()));
    let relay_client = memory_client(relay_service);
    let _: Value = relay_client
        .call(
            methods::QUEUE_COMMAND,
            json!({
                "chatId": "chat-relayed",
                "command": SessionCommandPayload::Run {
                    request: make_req("from-relay"),
                    message_id: "msg-relay-1".into(),
                    agent_prompt: None,
                }
            }),
        )
        .await
        .unwrap();
    wait_for(
        || {
            captured
                .lock()
                .unwrap()
                .iter()
                .any(|(c, _)| c == "chat-relayed")
        },
        "relayed QueueCommand drains and dispatches",
    )
    .await;
    let relayed_host = captured
        .lock()
        .unwrap()
        .iter()
        .find(|(c, _)| c == "chat-relayed")
        .unwrap()
        .1
        .clone();
    assert!(
        !relayed_host.desktop_control_enabled() && relayed_host.desktop_prompt.is_none(),
        "relayed QueueCommand must not inject desktop tools"
    );

    // 2. Remote-device CRDT command (`issued_by != core.device_id`) -> NO desktop tools!
    create_pi_chat("chat-remote-cmd", "Remote Cmd");
    let handle = core.doc_host.open("chat-remote-cmd").unwrap();
    handle
        .doc()
        .queue_command(&SessionCommandEntry {
            id: "cmd-remote-1".into(),
            payload: SessionCommandPayload::Run {
                request: make_req("from-ios"),
                message_id: "msg-ios-1".into(),
                agent_prompt: None,
            },
            issued_by: "remote-ios-device".into(),
            issued_at: chrono::Utc::now().timestamp_millis(),
            based_on: None,
            expires_at: None,
            status: SessionCommandStatus::Pending,
            resolution: None,
            sent_at: Some(chrono::Utc::now().timestamp_millis()),
            dismissed: false,
            author: None,
            forwarded_from: None,
        })
        .unwrap();
    core.doc_host.drain_commands(&handle).await;
    wait_for(
        || {
            captured
                .lock()
                .unwrap()
                .iter()
                .any(|(c, _)| c == "chat-remote-cmd")
        },
        "remote CRDT command dispatches",
    )
    .await;
    let remote_cmd_host = captured
        .lock()
        .unwrap()
        .iter()
        .find(|(c, _)| c == "chat-remote-cmd")
        .unwrap()
        .1
        .clone();
    assert!(
        remote_cmd_host.desktop_prompt.is_none(),
        "remote-issued CRDT command must not inject desktop tools"
    );

    // 3. Local parked desktop-enabled session is retired when a remote Steer arrives,
    //    so the remote turn respawns fresh WITHOUT desktop tools!
    create_pi_chat("chat-park-retire", "Park Retire");
    let _: Value = client
        .call(
            methods::QUEUE_COMMAND,
            json!({
                "chatId": "chat-park-retire",
                "command": SessionCommandPayload::Run {
                    request: make_req("park-local-turn"),
                    message_id: "msg-local-park".into(),
                    agent_prompt: None,
                }
            }),
        )
        .await
        .unwrap();
    wait_for(
        || {
            core.sessions.has_run("chat-park-retire")
                && core
                    .sessions
                    .watch_sessions()
                    .borrow()
                    .iter()
                    .any(|s| s.chat_id == "chat-park-retire" && s.status == SessionStatus::Idle)
        },
        "local turn parks Idle",
    )
    .await;
    // Drop our test clone of the feed sender so only the interrupt-watching task holds it.
    let _ = park_tx_slot.lock().unwrap().take();

    let first_park_host = captured
        .lock()
        .unwrap()
        .iter()
        .find(|(c, _)| c == "chat-park-retire")
        .unwrap()
        .1
        .clone();
    assert!(
        first_park_host.desktop_control_enabled(),
        "initial local turn must have desktop control enabled"
    );

    // Now send a remote Steer (`issued_by: "remote-ios-device"`) to the parked local chat.
    let park_handle = core.doc_host.open("chat-park-retire").unwrap();
    park_handle
        .doc()
        .queue_command(&SessionCommandEntry {
            id: "cmd-remote-steer-1".into(),
            payload: SessionCommandPayload::Steer {
                prompt: "remote-followup".into(),
                message_id: Some("msg-remote-steer".into()),
                agent_prompt: None,
            },
            issued_by: "remote-ios-device".into(),
            issued_at: chrono::Utc::now().timestamp_millis(),
            based_on: None,
            expires_at: None,
            status: SessionCommandStatus::Pending,
            resolution: None,
            sent_at: Some(chrono::Utc::now().timestamp_millis()),
            dismissed: false,
            author: None,
            forwarded_from: None,
        })
        .unwrap();
    core.doc_host.drain_commands(&park_handle).await;
    wait_for(
        || {
            captured
                .lock()
                .unwrap()
                .iter()
                .filter(|(c, _)| c == "chat-park-retire")
                .count()
                >= 2
        },
        "remote steer retires parked desktop session and respawns without desktop tools",
    )
    .await;
    let park_hosts: Vec<_> = captured
        .lock()
        .unwrap()
        .iter()
        .filter(|(c, _)| c == "chat-park-retire")
        .map(|(_, h)| h.clone())
        .collect();
    assert_eq!(park_hosts.len(), 2);
    assert!(park_hosts[0].desktop_control_enabled());
    assert!(
        !park_hosts[1].desktop_control_enabled() && park_hosts[1].desktop_prompt.is_none(),
        "respawned remote turn must NOT inherit parked local desktop tools"
    );

    core.shutdown().await;
}

// ============================================================================
// Computer Use v1.1 Optimization Integration Tests
// ============================================================================

#[tokio::test]
async fn desktop_act_auto_screenshot_after_on_off_jpeg_updates_last_screenshot_and_esc_cancels_settle()
 {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-post"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-post",
        "Post-Action Shot",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = Arc::new(memory_client(core.agent_rpc_service()));
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-post",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-post"],
    )
    .await;
    let approver = spawn_auto_approver(Arc::clone(&core), "chat-post", COMPUTER_USE_APPROVE_OPTION);

    bind_window(&agent, "chat-post", WIN_SAFARI).await;
    // 1. Default screenshotAfter=true on mutating click returns inline compact JPEG, saves to scratch,
    //    and populates last_screenshot coordinate space for the clicked window (Safari).
    let act1 = call_desktop_tool(
        &agent,
        "chat-post",
        "desktop_act",
        json!({
            "settleMs": 0,
            "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!act1.is_error, "{act1:?}");
    assert_eq!(act1.images.len(), 1, "expected inline post-action JPEG");
    assert_eq!(act1.images[0].mime_type, "image/jpeg");
    let body1: Value = serde_json::from_str(&act1.text).unwrap();
    assert_eq!(body1["completed"].as_array().unwrap().len(), 1);
    assert_eq!(body1["screenshot"]["windowId"], WIN_SAFARI);
    assert_eq!(body1["screenshot"]["mimeType"], "image/jpeg");
    let shot_path1 = scratch_file(
        &core,
        body1["screenshot"]["screenshotPath"].as_str().unwrap(),
    );
    assert!(shot_path1.starts_with(core.desktop.scratch_root()));
    assert!(shot_path1.is_file());
    assert_eq!(
        core.desktop
            .active_coordinate_space("chat-post")
            .unwrap()
            .window_id,
        Some(WIN_SAFARI)
    );
    // Verify post-action request used JPEG quality 0.75.
    match mock.recorded_screenshots().last().unwrap().format {
        ImageFormat::Jpeg { quality } => assert!((quality - 0.75).abs() < 1e-5, "q={quality}"),
        other => panic!("expected JPEG post-action format, got {other:?}"),
    }

    // 2. Opting out with screenshotAfter=false executes actions without capturing any image.
    let shots_before = mock.recorded_screenshots().len();
    let act_off = call_desktop_tool(
        &agent,
        "chat-post",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "actions": [{ "type": "click", "x": 200.0, "y": 100.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!act_off.is_error, "{act_off:?}");
    assert!(act_off.images.is_empty());
    assert_eq!(mock.recorded_screenshots().len(), shots_before);
    let body_off: Value = serde_json::from_str(&act_off.text).unwrap();
    assert!(body_off.get("screenshot").is_none());

    bind_window(&agent, "chat-post", WIN_NOTES).await;
    let act_notes = call_desktop_tool(
        &agent,
        "chat-post",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "settleMs": 0,
            "actions": [{ "type": "click", "x": 800.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!act_notes.is_error, "{act_notes:?}");
    assert_eq!(act_notes.images.len(), 1);
    assert_eq!(
        core.desktop
            .active_coordinate_space("chat-post")
            .unwrap()
            .window_id,
        Some(WIN_NOTES)
    );

    // 4. Pure `wait` batch omits post-action screenshot by default, but captures if screenshotAfter=true.
    let shots_before_wait = mock.recorded_screenshots().len();
    let wait_only = call_desktop_tool(
        &agent,
        "chat-post",
        "desktop_act",
        json!({ "actions": [{ "type": "wait", "ms": 0 }] }),
    )
    .await
    .unwrap();
    assert!(!wait_only.is_error, "{wait_only:?}");
    assert!(wait_only.images.is_empty());
    assert_eq!(mock.recorded_screenshots().len(), shots_before_wait);

    let wait_with_shot = call_desktop_tool(
        &agent,
        "chat-post",
        "desktop_act",
        json!({
            "screenshotAfter": true,
            "settleMs": 0,
            "actions": [{ "type": "wait", "ms": 0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!wait_with_shot.is_error, "{wait_with_shot:?}");
    assert_eq!(wait_with_shot.images.len(), 1);

    // 5. Physical Esc cancels post-action settleMs immediately without waiting 2000ms.
    let ran = Arc::new(Notify::new());
    let signal = Arc::clone(&ran);
    mock.set_action_hook(Some(Arc::new(move |_| signal.notify_one())));
    let agent_c = Arc::clone(&agent);
    let settle_task = tokio::spawn(async move {
        call_desktop_tool(
            &agent_c,
            "chat-post",
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                "settleMs": 2000,
                "actions": [{ "type": "click", "x": 800.0, "y": 500.0 }]
            }),
        )
        .await
        .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(5), ran.notified())
        .await
        .expect("action executes before settle");
    assert!(mock.trigger_escape());
    let aborted = tokio::time::timeout(Duration::from_secs(1), settle_task)
        .await
        .expect("Esc must cancel settleMs immediately")
        .unwrap();
    assert!(aborted.is_error, "{aborted:?}");
    assert!(aborted.text.contains("aborted"), "{aborted:?}");
    assert!(!shot_path1.exists(), "Esc cleans up scratch screenshots");

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn desktop_act_default_coordinate_space_uses_image_when_screenshot_active_and_screen_before_capture()
 {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-coords"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-coords",
        "Coords Session",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-coords",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-coords"],
    )
    .await;
    let approver = spawn_auto_approver(
        Arc::clone(&core),
        "chat-coords",
        COMPUTER_USE_APPROVE_OPTION,
    );

    // 1. Before any screenshot: omitting coordinateSpace falls back to "screen" (logical points).
    //    Explicit coordinateSpace: "image" before capture still returns a clear error.
    let explicit_img_err = call_desktop_tool(
        &agent,
        "chat-coords",
        "desktop_act",
        json!({
            "coordinateSpace": "image",
            "actions": [{ "type": "click", "x": 100.0, "y": 100.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(explicit_img_err.is_error);
    assert!(
        explicit_img_err
            .text
            .contains("no active screenshot coordinate space")
    );

    bind_window(&agent, "chat-coords", WIN_SAFARI).await;
    let before_shot = call_desktop_tool(
        &agent,
        "chat-coords",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "actions": [{ "type": "click", "x": 250.0, "y": 510.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!before_shot.is_error, "{before_shot:?}");
    match mock.recorded_actions().last().unwrap() {
        DesktopAction::Click { x, y, .. } => {
            assert!((*x - 250.0).abs() < 1e-6, "screen fallback x={x}");
            assert!((*y - 510.0).abs() < 1e-6, "screen fallback y={y}");
        }
        other => panic!("expected Click, got {other:?}"),
    }

    // 2. Capture Safari screenshot (bounds=(100, 420, 600, 400), scale=2.0 => 1200x800 px).
    //    Now omitting coordinateSpace defaults to "image": pixel (300, 200) -> screen (250, 520)!
    let shot = call_desktop_tool(
        &agent,
        "chat-coords",
        "desktop_screenshot",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!shot.is_error, "{shot:?}");

    let default_img_click = call_desktop_tool(
        &agent,
        "chat-coords",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "actions": [{ "type": "click", "x": 300.0, "y": 200.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!default_img_click.is_error, "{default_img_click:?}");
    match mock.recorded_actions().last().unwrap() {
        DesktopAction::Click { x, y, .. } => {
            assert!((*x - 250.0).abs() < 1e-6, "default image->screen x={x}");
            assert!((*y - 520.0).abs() < 1e-6, "default image->screen y={y}");
        }
        other => panic!("expected Click, got {other:?}"),
    }

    // 3. Explicit coordinateSpace: "screen" overrides active screenshot and uses logical points verbatim.
    let explicit_screen = call_desktop_tool(
        &agent,
        "chat-coords",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "actions": [{ "type": "click", "x": 260.0, "y": 530.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!explicit_screen.is_error, "{explicit_screen:?}");
    match mock.recorded_actions().last().unwrap() {
        DesktopAction::Click { x, y, .. } => {
            assert!((*x - 260.0).abs() < 1e-6, "explicit screen x={x}");
            assert!((*y - 530.0).abs() < 1e-6, "explicit screen y={y}");
        }
        other => panic!("expected Click, got {other:?}"),
    }

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn desktop_inspect_ui_compact_default_vs_verbose_true_and_screenshot_format_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    // Seed a richer AX tree so the compact vs verbose size difference is unmistakable.
    let buttons: Vec<UiNode> = (0..30)
        .map(|i| {
            UiNode::new("AXButton")
                .with_title(format!("Action {i}"))
                .with_bounds(Rect::new(110.0 + (i as f64) * 10.0, 440.0, 80.0, 28.0))
                .with_actions(["AXPress"])
        })
        .collect();
    mock.set_ui_tree(
        WIN_SAFARI,
        UiNode::new("AXWindow")
            .with_title("Safari — Rich")
            .with_bounds(Rect::new(100.0, 420.0, 600.0, 400.0))
            .with_children(buttons),
    );

    let (harness, senders) = multi_chat_feed_harness(&["chat-fmt"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-fmt",
        "Compact & Format",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-fmt",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-fmt"],
    )
    .await;
    let approver = spawn_auto_approver(Arc::clone(&core), "chat-fmt", COMPUTER_USE_APPROVE_OPTION);

    // 1. Compact default omits `tree` and stays dramatically smaller than `verbose: true`.
    let compact = call_desktop_tool(
        &agent,
        "chat-fmt",
        "desktop_inspect_ui",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!compact.is_error, "{compact:?}");
    let compact_json: Value = serde_json::from_str(&compact.text).unwrap();
    assert!(
        compact_json.get("tree").is_none(),
        "compact inspect must omit verbose tree JSON"
    );
    assert!(
        compact_json["outline"]
            .as_str()
            .unwrap()
            .contains("[e1] AXButton \"Action 0\"")
    );

    let verbose = call_desktop_tool(
        &agent,
        "chat-fmt",
        "desktop_inspect_ui",
        json!({ "windowId": WIN_SAFARI, "verbose": true }),
    )
    .await
    .unwrap();
    assert!(!verbose.is_error, "{verbose:?}");
    let verbose_json: Value = serde_json::from_str(&verbose.text).unwrap();
    assert!(
        verbose_json["tree"].is_object(),
        "verbose=true must include structured tree JSON"
    );
    assert!(
        compact.text.len() * 3 < verbose.text.len(),
        "compact ({}) should be >3x smaller than verbose ({})",
        compact.text.len(),
        verbose.text.len()
    );

    // 2. desktop_screenshot format defaults: JPEG (0.78) for full window/display, PNG for region zoom,
    //    and explicit format override works in both directions.
    let full_win = call_desktop_tool(
        &agent,
        "chat-fmt",
        "desktop_screenshot",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!full_win.is_error);
    assert_eq!(full_win.images[0].mime_type, "image/jpeg");
    match mock.recorded_screenshots().last().unwrap().format {
        ImageFormat::Jpeg { quality } => assert!((quality - 0.78).abs() < 1e-5, "q={quality}"),
        other => panic!("expected JPEG 0.78 default, got {other:?}"),
    }

    let zoomed_region = call_desktop_tool(
        &agent,
        "chat-fmt",
        "desktop_screenshot",
        json!({
            "windowId": WIN_SAFARI,
            "region": { "x": 120.0, "y": 440.0, "width": 200.0, "height": 150.0 }
        }),
    )
    .await
    .unwrap();
    assert!(!zoomed_region.is_error);
    assert_eq!(zoomed_region.images[0].mime_type, "image/png");

    let explicit_png = call_desktop_tool(
        &agent,
        "chat-fmt",
        "desktop_screenshot",
        json!({ "windowId": WIN_SAFARI, "format": "png" }),
    )
    .await
    .unwrap();
    assert!(!explicit_png.is_error);
    assert_eq!(explicit_png.images[0].mime_type, "image/png");

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn desktop_act_forgiving_action_aliases_single_action_and_hotkey_variants() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-alias"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-alias",
        "Alias Session",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-alias",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-alias"],
    )
    .await;
    let approver =
        spawn_auto_approver(Arc::clone(&core), "chat-alias", COMPUTER_USE_APPROVE_OPTION);

    bind_window(&agent, "chat-alias", WIN_SAFARI).await;
    // 1. Batch using forgiving aliases: `type` (alias for `type_text`), `key` string, `keys` array,
    //    `key` + `modifiers`, `ms` (alias for `durationMs`), and `scroll` omitting `deltaX`.
    let batch = call_desktop_tool(
        &agent,
        "chat-alias",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "actions": [
                { "type": "click", "x": 200.0, "y": 500.0 },
                { "type": "type", "text": "hello" },
                { "type": "hotkey", "key": "cmd+b" },
                { "type": "hotkey", "keys": ["cmd", "shift", "p"] },
                { "type": "hotkey", "key": "c", "modifiers": ["cmd"] },
                { "type": "scroll", "x": 200.0, "y": 500.0, "deltaY": -80 },
                { "type": "wait", "ms": 0 }
            ]
        }),
    )
    .await
    .unwrap();
    assert!(!batch.is_error, "{batch:?}");

    // 2. Single `action` field (instead of `actions` array) with `type` + `value` alias.
    let single = call_desktop_tool(
        &agent,
        "chat-alias",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "action": { "type": "type", "value": " world" }
        }),
    )
    .await
    .unwrap();
    assert!(!single.is_error, "{single:?}");

    let recorded = mock.recorded_actions();
    assert_eq!(recorded.len(), 7); // wait is handled in controller, 6 + 1 actions reach backend
    assert!(matches!(recorded[0], DesktopAction::Click { .. }));
    assert_eq!(
        recorded[1],
        DesktopAction::TypeText {
            text: "hello".into(),
            paste: None,
        }
    );
    assert_eq!(
        recorded[2],
        DesktopAction::Hotkey {
            spec: HotkeySpec::parse("cmd+b").unwrap()
        }
    );
    assert_eq!(
        recorded[3],
        DesktopAction::Hotkey {
            spec: HotkeySpec::parse("cmd+shift+p").unwrap()
        }
    );
    assert_eq!(
        recorded[4],
        DesktopAction::Hotkey {
            spec: HotkeySpec::parse("cmd+c").unwrap()
        }
    );
    assert_eq!(
        recorded[5],
        DesktopAction::Scroll {
            x: 200.0,
            y: 500.0,
            delta_x: 0,
            delta_y: -80,
        }
    );
    assert_eq!(
        recorded[6],
        DesktopAction::TypeText {
            text: " world".into(),
            paste: None,
        }
    );

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn overlay_and_persistent_scstream_lifecycle_on_lock_release_esc_and_fallback_safety() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-life"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-life",
        "Lifecycle Test",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-life",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-life"],
    )
    .await;
    let approver = spawn_auto_approver(Arc::clone(&core), "chat-life", COMPUTER_USE_APPROVE_OPTION);

    // HUD on lock, stream only after explicit display approval.
    assert!(!mock.is_capture_stream_active());
    let list = call_desktop_tool(&agent, "chat-life", "desktop_windows", json!({}))
        .await
        .unwrap();
    assert!(!list.is_error);
    assert!(mock.current_hud().is_some());
    assert!(!mock.is_capture_stream_active());
    bind_window(&agent, "chat-life", WIN_SAFARI).await;
    assert!(!mock.is_capture_stream_active());
    assert!(
        !call_desktop_tool(&agent, "chat-life", "desktop_screenshot", json!({}))
            .await
            .unwrap()
            .is_error
    );
    assert!(mock.is_capture_stream_active());

    let act = call_desktop_tool(
        &agent,
        "chat-life",
        "desktop_act",
        json!({
            "screenshotAfter": false,
        "focusMode":"foreground","coordinateSpace":"screen",
            "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!act.is_error, "{act:?}");
    assert!(mock.is_overlay_visible());
    assert!(matches!(
        mock.recorded_overlay_effects().last(),
        Some(OverlayEffect::Click { .. })
    ));

    // Stop and verify a newly authorized display can still use one-shot fallback.
    client.stop_desktop_control(None).await.unwrap();
    assert!(!mock.is_capture_stream_active());
    mock.set_stream_start_error(Some(DesktopError::Platform {
        detail: "SCStream start failed".into(),
    }));
    let shot = call_desktop_tool(&agent, "chat-life", "desktop_screenshot", json!({}))
        .await
        .unwrap();
    assert!(!shot.is_error, "fallback capture must succeed: {shot:?}");
    assert!(!mock.is_capture_stream_active());
    assert_eq!(shot.images.len(), 1);

    // Releasing lock cleanly tears down HUD and overlay even when SCStream was inactive.
    client.stop_desktop_control(None).await.unwrap();
    assert!(mock.current_hud().is_none());
    assert!(!mock.is_overlay_visible());
    mock.set_stream_start_error(None);
    assert!(
        !call_desktop_tool(&agent, "chat-life", "desktop_screenshot", json!({}))
            .await
            .unwrap()
            .is_error
    );
    assert!(mock.is_capture_stream_active());
    assert!(mock.trigger_escape());
    assert!(core.desktop.active_lock_holder().is_none());
    assert!(!mock.is_capture_stream_active());
    assert!(!mock.is_overlay_visible());
    assert!(mock.current_hud().is_none());

    approver.abort();
    core.shutdown().await;
}

// ============================================================================
// Computer Use v1.2a Integration Tests:
// Smart Settle, open_app, Click Marker + hitTest Mismatch, and Latency Trace
// ============================================================================

#[tokio::test]
async fn smart_settle_early_settle_ongoing_animation_timeout_skip_esc_and_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-smart"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-smart",
        "Smart Settle",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = Arc::new(memory_client(core.agent_rpc_service()));
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-smart",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-smart"],
    )
    .await;
    let approver =
        spawn_auto_approver(Arc::clone(&core), "chat-smart", COMPUTER_USE_APPROVE_OPTION);

    assert!(
        !call_desktop_tool(&agent, "chat-smart", "desktop_screenshot", json!({}))
            .await
            .unwrap()
            .is_error
    );
    bind_window(&agent, "chat-smart", WIN_SAFARI).await;
    // 1. Early settle: baseline frame (luma 40) -> immediate change (luma 190) -> stable.
    //    Should finish well under the 1200ms default max with `smart_settled`.
    mock.clear_frame_signatures();
    mock.push_frame_signatures([
        FrameSignature::uniform(1, 40).with_display_id(1),
        FrameSignature::uniform(2, 190).with_display_id(1),
    ]);
    let early = call_desktop_tool(
        &agent,
        "chat-smart",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!early.is_error, "{early:?}");
    let early_json: Value = serde_json::from_str(&early.text).unwrap();
    assert_eq!(early_json["timing"]["settleMode"], "smart_settled");
    let early_ms = early_json["timing"]["settleMs"].as_u64().unwrap();
    assert!(
        (200..900).contains(&early_ms),
        "early Smart Settle should finish quickly after change+stability, got {early_ms}ms"
    );

    // 2. Ongoing animation then settle: baseline (20), then 4 changing frames (60, 100, 140, 180),
    //    then holds steady at 180 -> waits for animation to stop, then settles cleanly.
    mock.clear_frame_signatures();
    mock.push_frame_signatures([
        FrameSignature::uniform(10, 20).with_display_id(1),
        FrameSignature::uniform(11, 60).with_display_id(1),
        FrameSignature::uniform(12, 100).with_display_id(1),
        FrameSignature::uniform(13, 140).with_display_id(1),
        FrameSignature::uniform(14, 180).with_display_id(1),
    ]);
    let anim = call_desktop_tool(
        &agent,
        "chat-smart",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "maxSettleMs": 2000,
            "actions": [{ "type": "click", "x": 210.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!anim.is_error, "{anim:?}");
    let anim_json: Value = serde_json::from_str(&anim.text).unwrap();
    assert_eq!(anim_json["timing"]["settleMode"], "smart_settled");
    let anim_ms = anim_json["timing"]["settleMs"].as_u64().unwrap();
    assert!(
        (350..1500).contains(&anim_ms),
        "ongoing animation should defer settle until motion stops, got {anim_ms}ms"
    );
    assert!(mock.frame_signature_probe_count() >= 5);

    // 3. Smart timeout (no visual change relative to baseline), bounded by maxSettleMs.
    mock.clear_frame_signatures();
    mock.set_frame_signature(Some(FrameSignature::uniform(20, 50).with_display_id(1)));
    let no_change = call_desktop_tool(
        &agent,
        "chat-smart",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "maxSettleMs": 320,
            "actions": [{ "type": "click", "x": 220.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!no_change.is_error, "{no_change:?}");
    let no_change_json: Value = serde_json::from_str(&no_change.text).unwrap();
    assert_eq!(no_change_json["timing"]["settleMode"], "smart_timeout");
    assert!(no_change_json["timing"]["settleMs"].as_u64().unwrap() >= 280);

    // 4. Smart timeout (endless animation alternating every poll).
    mock.clear_frame_signatures();
    mock.set_frame_signature_hook(Some(Arc::new(|idx| {
        let luma = if idx % 2 == 0 { 30 } else { 210 };
        Some(FrameSignature::uniform(100 + idx as u64, luma).with_display_id(1))
    })));
    let endless = call_desktop_tool(
        &agent,
        "chat-smart",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "settleMs": 320,
            "actions": [{ "type": "click", "x": 230.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!endless.is_error, "{endless:?}");
    let endless_json: Value = serde_json::from_str(&endless.text).unwrap();
    assert_eq!(endless_json["timing"]["settleMode"], "smart_timeout");
    assert!(endless_json["timing"]["settleMs"].as_u64().unwrap() >= 280);

    // 5. Explicit settleMs: 0 and maxSettleMs: 0 skip waiting immediately.
    for key in ["settleMs", "maxSettleMs"] {
        let skipped = call_desktop_tool(
            &agent,
            "chat-smart",
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                key: 0,
                "actions": [{ "type": "click", "x": 240.0, "y": 500.0 }]
            }),
        )
        .await
        .unwrap();
        assert!(!skipped.is_error, "{skipped:?}");
        let skipped_json: Value = serde_json::from_str(&skipped.text).unwrap();
        assert_eq!(skipped_json["timing"]["settleMode"], "skipped");
        assert_eq!(skipped_json["timing"]["settleMs"], 0);
    }

    client.stop_desktop_control(None).await.unwrap();
    // 7. Fallback sleep when SCStream is unavailable (stream fails to start).
    mock.clear_frame_signatures();
    mock.set_stream_start_error(Some(DesktopError::Unsupported {
        reason: "no stream".into(),
    }));
    assert!(
        !call_desktop_tool(&agent, "chat-smart", "desktop_screenshot", json!({}))
            .await
            .unwrap()
            .is_error
    );
    bind_window(&agent, "chat-smart", WIN_SAFARI).await;
    let fallback = call_desktop_tool(
        &agent,
        "chat-smart",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "actions": [{ "type": "click", "x": 250.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!fallback.is_error, "{fallback:?}");
    let fb_json: Value = serde_json::from_str(&fallback.text).unwrap();
    assert_eq!(fb_json["timing"]["settleMode"], "fallback_sleep");
    let fb_ms = fb_json["timing"]["settleMs"].as_u64().unwrap();
    assert!(
        (160..900).contains(&fb_ms),
        "fallback_sleep should sleep ~200ms by default, got {fb_ms}ms"
    );
    mock.set_stream_start_error(None);
    assert!(
        !call_desktop_tool(&agent, "chat-smart", "desktop_screenshot", json!({}))
            .await
            .unwrap()
            .is_error
    );
    bind_window(&agent, "chat-smart", WIN_SAFARI).await;
    // 6. Physical Esc cancels Smart Settle immediately during active polling.
    mock.clear_frame_signatures();
    mock.set_frame_signature(Some(FrameSignature::uniform(200, 80).with_display_id(1)));
    let ran = Arc::new(Notify::new());
    let sig = Arc::clone(&ran);
    mock.set_action_hook(Some(Arc::new(move |_| sig.notify_one())));
    let agent_c = Arc::clone(&agent);
    let esc_task = tokio::spawn(async move {
        call_desktop_tool(
            &agent_c,
            "chat-smart",
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                "maxSettleMs": 4000,
                "actions": [{ "type": "click", "x": 250.0, "y": 500.0 }]
            }),
        )
        .await
        .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(5), ran.notified())
        .await
        .expect("action completes before Smart Settle");
    assert!(mock.trigger_escape());
    let aborted = tokio::time::timeout(Duration::from_secs(1), esc_task)
        .await
        .expect("Esc must cancel Smart Settle immediately")
        .unwrap();
    assert!(aborted.is_error, "{aborted:?}");
    assert!(aborted.text.contains("aborted"), "{aborted:?}");
    mock.set_action_hook(None);

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn open_app_happy_path_already_running_aliases_and_all_safety_gates_before_launch() {
    const CALC_PID: u32 = 7777;
    const WIN_CALC: u32 = 777;
    const CUSTOM_HOST_PID: u32 = HOST_PID;

    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let calc_window = WindowInfo {
        surface: None,
        window_id: WIN_CALC,
        pid: CALC_PID,
        app_name: "Calculator".into(),
        bundle_id: Some("com.apple.calculator".into()),
        title: "Calculator".into(),
        bounds: Rect::new(180.0, 180.0, 320.0, 420.0),
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: true,
        layer: 0,
    };
    mock.register_installed_app(
        MockInstalledApp::new("Calculator", Some("com.apple.calculator".into()), CALC_PID)
            .with_launch_window(calc_window, 2),
    );
    // Register a sensitive app with an innocent alias name whose resolved bundle ID is blocked in Settings.
    mock.register_installed_app(MockInstalledApp::new(
        "MyInnocentAlias",
        Some("com.example.SecretWallet".into()),
        8888,
    ));
    // Register an app whose bundle resolves to our own host identity.
    mock.set_app_identity_for_pid(
        CUSTOM_HOST_PID,
        ResolvedAppInfo {
            app_name: "CypherHost".into(),
            bundle_id: Some("ai.mvp-lab.cypher.custom".into()),
            bundle_path: Some("/Applications/CypherHost.app".into()),
            pid: Some(CUSTOM_HOST_PID),
            is_running: true,
        },
    );
    mock.register_installed_app(MockInstalledApp::new(
        "CypherHost",
        Some("ai.mvp-lab.cypher.custom".into()),
        CUSTOM_HOST_PID,
    ));

    let (harness, senders) = multi_chat_feed_harness(&["chat-ro", "chat-deny", "chat-open"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(&core, "chat-ro", "ReadOnly", SandboxLevel::ReadOnly);
    create_chat(
        &core,
        "chat-deny",
        "Deny Open",
        SandboxLevel::WorkspaceWrite,
    );
    create_chat(&core, "chat-open", "Open App", SandboxLevel::WorkspaceWrite);

    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: vec!["com.example.SecretWallet".into()],
            ..Default::default()
        })
        .await
        .unwrap();

    // 1. Read-only mode blocks open_app BEFORE resolution or launch.
    start_live_turn(
        &core,
        "chat-ro",
        SandboxLevel::ReadOnly,
        &senders["chat-ro"],
    )
    .await;
    let ro_res = call_desktop_tool(
        &agent,
        "chat-ro",
        "desktop_windows",
        json!({ "action": "open_app", "appName": "Calculator" }),
    )
    .await
    .unwrap();
    assert!(ro_res.is_error, "{ro_res:?}");
    assert!(ro_res.text.contains("read-only"), "{ro_res:?}");
    assert!(mock.recorded_open_apps().is_empty());

    // 2. User denial blocks open_app BEFORE launch.
    start_live_turn(
        &core,
        "chat-deny",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-deny"],
    )
    .await;
    let denier = spawn_auto_approver(Arc::clone(&core), "chat-deny", COMPUTER_USE_DENY_OPTION);
    let deny_res = call_desktop_tool(
        &agent,
        "chat-deny",
        "desktop_windows",
        json!({ "action": "open_app", "appName": "Calculator" }),
    )
    .await
    .unwrap();
    assert!(deny_res.is_error, "{deny_res:?}");
    assert!(deny_res.text.contains("denied"), "{deny_res:?}");
    assert!(
        mock.recorded_open_apps().is_empty(),
        "denied open_app must NEVER launch or activate"
    );
    denier.abort();
    client.stop_desktop_control(None).await.unwrap();

    // 3. Sensitive-app & self-app blocks reject BEFORE approval AND BEFORE launch.
    start_live_turn(
        &core,
        "chat-open",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-open"],
    )
    .await;
    let approver = spawn_auto_approver(Arc::clone(&core), "chat-open", COMPUTER_USE_APPROVE_OPTION);

    for blocked_args in [
        // Requested sensitive bundle ID
        json!({ "action": "open_app", "bundleId": "com.1password.1password" }),
        // Requested sensitive app name
        json!({ "action": "open_app", "appName": "Keychain Access" }),
        // Innocent requested name whose resolved bundle ID is in Settings blocklist
        json!({ "action": "open_app", "appName": "MyInnocentAlias" }),
        // Self-app by built-in name & bundle ID
        json!({ "action": "open_app", "appName": "Cypher" }),
        json!({ "action": "open_app", "bundleId": "ai.mvp-lab.cypher" }),
        // Self-app by current host PID's own app name & bundle ID
        json!({ "action": "open_app", "appName": "CypherHost" }),
        json!({ "action": "open_app", "bundleId": "ai.mvp-lab.cypher.custom" }),
    ] {
        let res = call_desktop_tool(&agent, "chat-open", "desktop_windows", blocked_args.clone())
            .await
            .unwrap();
        assert!(
            res.is_error,
            "expected block for {blocked_args}, got {res:?}"
        );
        assert!(
            res.text.contains("blocked") || res.text.contains("blocklist"),
            "expected blocked reason for {blocked_args}, got: {}",
            res.text
        );
    }
    assert!(
        mock.recorded_open_apps().is_empty(),
        "blocked/self open_app calls must NEVER reach backend.open_app"
    );

    // 4. Cold launch happy path with delayed window appearance + forgiving `bundle_id` alias.
    //    In v2, `open_app` attaches in background by default (`activate: false`).
    let cold = call_desktop_tool(
        &agent,
        "chat-open",
        "desktop_windows",
        json!({ "action": "open_app", "bundle_id": "com.apple.calculator" }),
    )
    .await
    .unwrap();
    assert!(!cold.is_error, "{cold:?}");
    let cold_json: Value = serde_json::from_str(&cold.text).unwrap();
    assert_eq!(cold_json["appName"], "Calculator");
    assert_eq!(cold_json["bundleId"], "com.apple.calculator");
    assert_eq!(cold_json["pid"], CALC_PID);
    assert_eq!(cold_json["launched"], true);
    assert_eq!(cold_json["activated"], false);
    assert_eq!(cold_json["window"]["windowId"], WIN_CALC);
    assert!(cold_json["timing"]["actMs"].is_u64());
    assert!(cold_json["timing"]["settleMs"].is_u64());
    assert!(cold_json["timing"]["totalMs"].is_u64());

    // Approving open_app carried over to subsequent tools without re-asking: stop approver and screenshot!
    approver.abort();
    let calc_shot = call_desktop_tool(
        &agent,
        "chat-open",
        "desktop_screenshot",
        json!({ "windowId": WIN_CALC }),
    )
    .await
    .unwrap();
    assert!(
        !calc_shot.is_error,
        "approved open_app bundleId should avoid re-prompting for screenshot: {calc_shot:?}"
    );

    // 5. Already-running app via forgiving aliases (`action: "open"`, `app: "Notes"`):
    //    background attach by default, and explicit `activate: true` activates to foreground.
    let approver2 =
        spawn_auto_approver(Arc::clone(&core), "chat-open", COMPUTER_USE_APPROVE_OPTION);
    let warm = call_desktop_tool(
        &agent,
        "chat-open",
        "desktop_windows",
        json!({ "action": "open", "app": "Notes" }),
    )
    .await
    .unwrap();
    assert!(!warm.is_error, "{warm:?}");
    let warm_json: Value = serde_json::from_str(&warm.text).unwrap();
    assert_eq!(warm_json["appName"], "Notes");
    assert_eq!(warm_json["launched"], false);
    assert_eq!(warm_json["activated"], false);
    assert_eq!(warm_json["window"]["windowId"], WIN_NOTES);

    let warm_fg = call_desktop_tool(
        &agent,
        "chat-open",
        "desktop_windows",
        json!({ "action": "open_app", "appName": "Notes", "activate": true }),
    )
    .await
    .unwrap();
    assert!(!warm_fg.is_error, "{warm_fg:?}");
    let warm_fg_json: Value = serde_json::from_str(&warm_fg.text).unwrap();
    assert_eq!(warm_fg_json["activated"], true);
    assert_eq!(mock.frontmost_pid().unwrap(), Some(NOTES_PID));

    approver2.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn open_app_only_binds_a_single_visible_window_of_the_approved_process() {
    let mock = build_mock_backend();
    let (_dir, desktop) = isolated_controller(mock.clone());
    let mut notes = sample_windows()
        .into_iter()
        .find(|w| w.window_id == WIN_NOTES)
        .unwrap();
    let args = json!({"action":"open_app","appName":"Notes","waitMs":0,"observe":true});
    for case in ["no_visible_window", "multiple_windows", "bound"] {
        notes.is_on_screen = case != "no_visible_window";
        let mut windows = vec![notes.clone()];
        let mut other = notes.clone();
        other.window_id += 1000;
        other.title = "Notes — Secondary".into();
        other.is_on_screen = true;
        if case != "multiple_windows" {
            // Same app name and bundle, different process: never a fallback.
            other.pid += 1;
        }
        windows.push(other.clone());
        mock.set_windows(windows);
        let reply = desktop
            .execute_tool("safe", "desktop_windows", args.clone(), None)
            .await
            .unwrap();
        let result: Value = serde_json::from_str(&reply.text).unwrap();
        if case == "no_visible_window" {
            assert_eq!(result["windowStatus"], "no_visible_window");
            assert!(result["window"].is_null());
            assert!(result["hint"].is_string());
            assert!(reply.images.is_empty());
            assert!(mock.recorded_screenshots().is_empty());
            assert!(desktop.active_coordinate_space("safe").is_none());
        } else {
            // Both single-window and multi-window apps auto-bind the preferred window of the
            // approved process (never binding a different PID) and list visibleWindowIds.
            assert_eq!(result["windowStatus"], "bound");
            assert_eq!(result["window"]["windowId"], WIN_NOTES);
            assert_eq!(reply.images.len(), 1);
            let visible_ids: Vec<u64> =
                serde_json::from_value(result["visibleWindowIds"].clone()).unwrap_or_default();
            if case == "multiple_windows" {
                assert_eq!(visible_ids, vec![WIN_NOTES as u64, other.window_id as u64]);
                assert_eq!(result["windows"].as_array().unwrap().len(), 2);
            } else {
                assert_eq!(visible_ids, vec![WIN_NOTES as u64]);
            }
        }
    }
    assert_eq!(mock.recorded_open_app_activates(), vec![false; 3]);
    desktop.shutdown();
}

#[tokio::test]
async fn open_app_esc_aborts_window_wait_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    // App launches but its window takes 100 polls so it stays in the bounded wait loop.
    let slow_win = WindowInfo {
        surface: None,
        window_id: 901,
        pid: 9010,
        app_name: "SlowApp".into(),
        bundle_id: Some("com.example.SlowApp".into()),
        title: "SlowApp".into(),
        bounds: Rect::new(100.0, 100.0, 400.0, 300.0),
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: true,
        layer: 0,
    };
    mock.register_installed_app(
        MockInstalledApp::new("SlowApp", Some("com.example.SlowApp".into()), 9010)
            .with_launch_window(slow_win, 100),
    );

    let (harness, senders) = multi_chat_feed_harness(&["chat-open-esc"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-open-esc",
        "Open Esc",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = Arc::new(memory_client(core.agent_rpc_service()));
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-open-esc",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-open-esc"],
    )
    .await;
    let approver = spawn_auto_approver(
        Arc::clone(&core),
        "chat-open-esc",
        COMPUTER_USE_APPROVE_OPTION,
    );

    let agent_c = Arc::clone(&agent);
    let task = tokio::spawn(async move {
        call_desktop_tool(
            &agent_c,
            "chat-open-esc",
            "desktop_windows",
            json!({ "action": "open_app", "name": "SlowApp", "waitMs": 4500 }),
        )
        .await
        .unwrap()
    });

    // Wait until backend.open_app was called, then fire physical Esc.
    wait_for(
        || !mock.recorded_open_apps().is_empty(),
        "open_app entered window wait loop",
    )
    .await;
    assert!(mock.trigger_escape());

    let reply = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("Esc must cancel open_app window wait immediately")
        .unwrap();
    assert!(reply.is_error, "{reply:?}");
    assert!(reply.text.contains("aborted"), "{reply:?}");

    approver.abort();
    core.shutdown().await;
}

fn solid_jpeg_bytes(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
    let mut buf = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90);
    enc.encode(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    buf
}

#[tokio::test]
async fn post_action_click_marker_pixel_verification_downscaled_drag_and_multi_pointer_last_only() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    // Safari window bounds = (100, 420, 600, 400) @ 2.0 scale -> 1200x800 px image.
    mock.set_screenshot_bytes(Some(solid_jpeg_bytes(1_200, 800, [24, 28, 36])));

    let (harness, senders) = multi_chat_feed_harness(&["chat-marker"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-marker",
        "Click Marker",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-marker",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-marker"],
    )
    .await;
    let approver = spawn_auto_approver(
        Arc::clone(&core),
        "chat-marker",
        COMPUTER_USE_APPROVE_OPTION,
    );

    bind_window(&agent, "chat-marker", WIN_SAFARI).await;
    // 1. Multi-pointer batch (click + double_click): ONLY last pointer action (350, 580) is marked!
    //    (350 - 100) * 2 = 500, (580 - 420) * 2 = 320.
    //    First click (180, 480) -> (160, 120) must stay untouched.
    let multi = call_desktop_tool(
        &agent,
        "chat-marker",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "settleMs": 0,
            "actions": [
                { "type": "click", "x": 180.0, "y": 480.0 },
                { "type": "double_click", "x": 350.0, "y": 580.0 }
            ]
        }),
    )
    .await
    .unwrap();
    assert!(!multi.is_error, "{multi:?}");
    let multi_json: Value = serde_json::from_str(&multi.text).unwrap();
    assert_eq!(multi_json["screenshot"]["clickMarker"], true);
    assert_eq!(multi.images.len(), 1);
    let raw_multi = BASE64_STANDARD.decode(&multi.images[0].data).unwrap();
    let img_multi = image::load_from_memory(&raw_multi).unwrap().to_rgba8();
    assert_eq!(img_multi.dimensions(), (1_200, 800));

    let last_center = img_multi.get_pixel(500, 320);
    let last_ring = img_multi.get_pixel(510, 320);
    let last_halo = img_multi.get_pixel(513, 320);
    assert!(
        last_center[0] > 160 && last_center[0] > last_center[1] + 70,
        "last click crosshair must be coral-red, got {last_center:?}"
    );
    assert!(
        last_ring[0] > 160 && last_ring[0] > last_ring[1] + 70,
        "last click inner ring must be coral-red, got {last_ring:?}"
    );
    assert!(
        last_halo[0] > 150 && last_halo[1] > 150 && last_halo[2] > 150,
        "last click outer white halo must be bright on dark bg, got {last_halo:?}"
    );
    let first_click_px = img_multi.get_pixel(160, 120);
    assert!(
        first_click_px[0] < 50 && first_click_px[1] < 50 && first_click_px[2] < 60,
        "earlier click in multi-pointer batch must NOT be marked, got {first_click_px:?}"
    );

    // 2. Drag action inside Safari: (160, 500) -> (400, 500) maps to px (120, 160) -> (600, 160).
    let drag_res = call_desktop_tool(
        &agent,
        "chat-marker",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "settleMs": 0,
            "actions": [{
                "type": "drag",
                "fromX": 160.0,
                "fromY": 500.0,
                "toX": 400.0,
                "toY": 500.0,
                "durationMs": 10
            }]
        }),
    )
    .await
    .unwrap();
    assert!(!drag_res.is_error, "{drag_res:?}");
    let raw_drag = BASE64_STANDARD.decode(&drag_res.images[0].data).unwrap();
    let img_drag = image::load_from_memory(&raw_drag).unwrap().to_rgba8();
    let drag_start_ring = img_drag.get_pixel(125, 160);
    let drag_mid = img_drag.get_pixel(360, 160);
    let drag_end = img_drag.get_pixel(600, 160);
    assert!(
        drag_start_ring[0] > drag_start_ring[1] + 60,
        "drag start ring at (125,160) must be coral, got {drag_start_ring:?}"
    );
    assert!(
        drag_mid[0] > drag_mid[1] + 60,
        "drag line midpoint at (360,160) must be coral, got {drag_mid:?}"
    );
    assert!(
        drag_end[0] > drag_end[1] + 60,
        "drag end target at (600,160) must be coral, got {drag_end:?}"
    );

    // 3. Downscaled full-display screenshot (1440x900 @ 2x -> 1280x800):
    //    right_click on empty desktop at screen (720, 450) -> exact downscaled center px (640, 400).
    mock.set_screenshot_bytes(Some(solid_jpeg_bytes(1_280, 800, [24, 28, 36])));
    // Approve display capture first and clear active window by taking a display screenshot.
    let disp_shot = call_desktop_tool(&agent, "chat-marker", "desktop_screenshot", json!({}))
        .await
        .unwrap();
    assert!(!disp_shot.is_error, "{disp_shot:?}");
    let before = mock.recorded_actions();
    mock.set_windows(vec![]);
    let right_click = call_desktop_tool(
        &agent,
        "chat-marker",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "settleMs": 0,
            "actions": [{ "type": "right_click", "x": 720.0, "y": 450.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(right_click.is_error && right_click.text.contains("binding"));
    assert_eq!(mock.recorded_actions(), before);
    assert!(right_click.images.is_empty());
    let raw = BASE64_STANDARD.decode(&disp_shot.images[0].data).unwrap();
    let raw_disp = cypher_desktop_control::annotate_screenshot_marker(
        &raw,
        ImageFormat::Jpeg { quality: 0.75 },
        &core
            .desktop
            .active_coordinate_space("chat-marker")
            .unwrap()
            .coordinate_space,
        cypher_desktop_control::ScreenshotMarker::Click {
            point: cypher_desktop_control::Point::new(720., 450.),
        },
    )
    .unwrap()
    .unwrap();
    let img_disp = image::load_from_memory(&raw_disp).unwrap().to_rgba8();
    assert_eq!(img_disp.dimensions(), (1_280, 800));
    let disp_center = img_disp.get_pixel(640, 400);
    assert!(
        disp_center[0] > 160 && disp_center[0] > disp_center[1] + 70,
        "downscaled display right_click center (640,400) must be coral, got {disp_center:?}"
    );

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn desktop_act_rejects_desktop_dock_wrong_window_and_cross_window_drag_before_dispatch() {
    const WIN_SAFARI_2: u32 = 209;
    const WIN_DOCK: u32 = 950;
    const WIN_FINDER_DESKTOP: u32 = 951;

    let dir = tempfile::tempdir().unwrap();
    let mut windows = sample_windows();
    windows.push(WindowInfo {
        surface: None,
        window_id: WIN_SAFARI_2,
        pid: SAFARI_PID,
        app_name: "Safari".into(),
        bundle_id: Some("com.apple.Safari".into()),
        title: "Safari — Second Window".into(),
        bounds: Rect::new(420.0, 310.0, 260.0, 100.0),
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: false,
        layer: 0,
    });
    windows.push(WindowInfo {
        surface: None,
        window_id: WIN_DOCK,
        pid: 400,
        app_name: "Dock".into(),
        bundle_id: Some("com.apple.dock".into()),
        title: "".into(),
        bounds: Rect::new(0.0, 840.0, 1_440.0, 60.0),
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: false,
        layer: 20,
    });
    windows.push(WindowInfo {
        surface: None,
        window_id: WIN_FINDER_DESKTOP,
        pid: 401,
        app_name: "Finder".into(),
        bundle_id: Some("com.apple.finder".into()),
        title: "Desktop".into(),
        bounds: Rect::new(1_250.0, 420.0, 180.0, 300.0),
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: false,
        layer: 0,
    });

    let mock = Arc::new(
        MockDesktopBackend::new()
            .with_displays(vec![MockDisplay::default()])
            .with_windows(windows),
    );
    let (harness, senders) = multi_chat_feed_harness(&["chat-hit"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-hit",
        "Hit Mismatch",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-hit",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-hit"],
    )
    .await;
    let approver = spawn_auto_approver(Arc::clone(&core), "chat-hit", COMPUTER_USE_APPROVE_OPTION);

    // Focus WIN_SAFARI as the active target window.
    let foc = call_desktop_tool(
        &agent,
        "chat-hit",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!foc.is_error, "{foc:?}");

    // 1. Clicking inside active target WIN_SAFARI produces NO warning.
    let ok_click = call_desktop_tool(
        &agent,
        "chat-hit",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!ok_click.is_error);
    let ok_json: Value = serde_json::from_str(&ok_click.text).unwrap();
    assert!(ok_json.get("clickWarning").is_none());
    assert!(ok_json.get("hitMismatch").is_none());

    let accepted = mock.recorded_actions();
    assert_eq!(accepted.len(), 1);
    let desktop_click = call_desktop_tool(
        &agent,
        "chat-hit",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "actions": [{ "type": "click", "x": 50.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(
        desktop_click.is_error && desktop_click.text.contains("outside bound window"),
        "{desktop_click:?}"
    );
    assert_eq!(mock.recorded_actions(), accepted);
    let dock_click = call_desktop_tool(
        &agent,
        "chat-hit",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "actions": [{ "type": "click", "x": 500.0, "y": 860.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(
        dock_click.is_error && dock_click.text.contains("outside bound window"),
        "{dock_click:?}"
    );
    assert_eq!(mock.recorded_actions(), accepted);
    let finder_desk = call_desktop_tool(
        &agent,
        "chat-hit",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "actions": [{ "type": "click", "x": 1300.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(
        finder_desk.is_error && finder_desk.text.contains("outside bound window"),
        "{finder_desk:?}"
    );
    assert_eq!(mock.recorded_actions(), accepted);
    let same_app_other_win = call_desktop_tool(
        &agent,
        "chat-hit",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "actions": [{ "type": "click", "x": 500.0, "y": 350.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(
        same_app_other_win.is_error && same_app_other_win.text.contains("outside bound window"),
        "{same_app_other_win:?}"
    );
    assert_eq!(mock.recorded_actions(), accepted);
    let other_app = call_desktop_tool(
        &agent,
        "chat-hit",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "actions": [{ "type": "click", "x": 800.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(
        other_app.is_error && other_app.text.contains("outside bound window"),
        "{other_app:?}"
    );
    assert_eq!(mock.recorded_actions(), accepted);
    let drag_miss = call_desktop_tool(
        &agent,
        "chat-hit",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "actions": [{
                "type": "drag",
        "fromX":200.0,
                "fromY": 500.0,
                "toX": 500.0,
                "toY": 860.0,
                "durationMs": 5
            }]
        }),
    )
    .await
    .unwrap();
    assert!(
        drag_miss.is_error && drag_miss.text.contains("outside bound window"),
        "{drag_miss:?}"
    );
    assert_eq!(mock.recorded_actions(), accepted);

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn structured_latency_trace_metadata_across_all_four_desktop_tools() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    mock.set_ui_tree(
        WIN_SAFARI,
        UiNode::new("AXWindow")
            .with_title("Example Docs")
            .with_bounds(Rect::new(100.0, 420.0, 600.0, 400.0))
            .with_children(vec![
                UiNode::new("AXButton")
                    .with_title("Submit")
                    .with_bounds(Rect::new(120.0, 450.0, 80.0, 30.0))
                    .with_actions(["AXPress"]),
            ]),
    );
    let (harness, senders) = multi_chat_feed_harness(&["chat-trace"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-trace",
        "Latency Trace",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-trace",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-trace"],
    )
    .await;
    let approver =
        spawn_auto_approver(Arc::clone(&core), "chat-trace", COMPUTER_USE_APPROVE_OPTION);

    // 1. desktop_windows list -> timing.totalMs
    let list = call_desktop_tool(&agent, "chat-trace", "desktop_windows", json!({}))
        .await
        .unwrap();
    let list_json: Value = serde_json::from_str(&list.text).unwrap();
    assert!(list_json["timing"]["totalMs"].is_u64());

    // 2. desktop_windows focus -> timing.actMs & totalMs
    let focus = call_desktop_tool(
        &agent,
        "chat-trace",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    let focus_json: Value = serde_json::from_str(&focus.text).unwrap();
    assert!(focus_json["timing"]["actMs"].is_u64());
    assert!(focus_json["timing"]["totalMs"].is_u64());

    // 3. desktop_inspect_ui -> timing.axMs & totalMs
    let inspect = call_desktop_tool(
        &agent,
        "chat-trace",
        "desktop_inspect_ui",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    let inspect_json: Value = serde_json::from_str(&inspect.text).unwrap();
    assert!(inspect_json["timing"]["axMs"].is_u64());
    assert!(inspect_json["timing"]["totalMs"].is_u64());

    // 4. desktop_screenshot -> timing.captureMs & totalMs
    let shot = call_desktop_tool(
        &agent,
        "chat-trace",
        "desktop_screenshot",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    let shot_json: Value = serde_json::from_str(&shot.text).unwrap();
    assert!(shot_json["timing"]["captureMs"].is_u64());
    assert!(shot_json["timing"]["totalMs"].is_u64());

    // 5. desktop_act with ax_press + post-action screenshot -> actMs, axMs, settleMs, settleMode, captureMs, totalMs
    let act_shot = call_desktop_tool(
        &agent,
        "chat-trace",
        "desktop_act",
        json!({
            "settleMs": 0,
            "expectedGeneration": inspect_json["generation"],
            "actions": [{ "type": "ax_press", "refId": "e1" }]
        }),
    )
    .await
    .unwrap();
    assert!(!act_shot.is_error, "{act_shot:?}");
    let act_shot_json: Value = serde_json::from_str(&act_shot.text).unwrap();
    assert!(act_shot_json["timing"]["actMs"].is_u64());
    assert!(act_shot_json["timing"]["axMs"].is_u64());
    assert_eq!(act_shot_json["timing"]["settleMs"], 0);
    assert_eq!(act_shot_json["timing"]["settleMode"], "skipped");
    assert!(act_shot_json["timing"]["captureMs"].is_u64());
    assert!(act_shot_json["timing"]["totalMs"].is_u64());

    // 6. desktop_act with screenshotAfter=false -> actMs, settleMs=0, settleMode=skipped, totalMs, no captureMs
    let act_noshot = call_desktop_tool(
        &agent,
        "chat-trace",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "actions": [{ "type": "hotkey", "spec": "cmd+r" }]
        }),
    )
    .await
    .unwrap();
    assert!(!act_noshot.is_error, "{act_noshot:?}");
    let act_noshot_json: Value = serde_json::from_str(&act_noshot.text).unwrap();
    assert!(act_noshot_json["timing"]["actMs"].is_u64());
    assert_eq!(act_noshot_json["timing"]["settleMs"], 0);
    assert_eq!(act_noshot_json["timing"]["settleMode"], "skipped");
    assert!(act_noshot_json["timing"].get("captureMs").is_none());
    assert!(act_noshot_json["timing"]["totalMs"].is_u64());

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn per_session_computer_use_config_modes_and_parked_run_retirement() {
    use cypher_harness::{
        DESKTOP_CONTROL_PROMPT, DESKTOP_RUN_PROMPT, DesktopControlMode, RunHostContext,
    };

    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let captured: Arc<Mutex<Vec<(usize, RunHostContext)>>> = Arc::new(Mutex::new(Vec::new()));
    let spawn_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let captured_h = Arc::clone(&captured);
    let count_h = Arc::clone(&spawn_count);
    // Persistent steerable harness that parks after emitting Done so we can prove
    // parked-run retirement whenever `ChatConfig.computer_use` changes.
    let harness = TestHarness::new(HarnessId::Pi, "SteerablePi", move |_req, controls| {
        let idx = count_h.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        captured_h
            .lock()
            .unwrap()
            .push((idx, controls.host.clone()));
        let mut steering = controls.steering;
        let interrupt = controls.interrupt;
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let _ = tx.send(session_started(
                HarnessId::Pi,
                "pi-main",
                "/tmp/cu-v12",
                &format!("sess-{idx}"),
                &format!("msg-{idx}-0"),
            ));
            let _ = tx.send(done_with(
                DoneStatus::Completed,
                Some(&format!("spawn-{idx}")),
            ));
            let mut turn = 0usize;
            loop {
                tokio::select! {
                    biased;
                    () = interrupt.cancelled() => break,
                    maybe = steering.recv() => {
                        let Some(_msg) = maybe else { break; };
                        turn += 1;
                        let _ = tx.send(AgentEvent::Steered {
                            assistant_message_id: Some(format!("msg-{idx}-{turn}")),
                            next_assistant_message_id: None,
                        });
                        let _ = tx.send(done_with(DoneStatus::Completed, Some(&format!("steered-{idx}-{turn}"))));
                    }
                }
            }
        });
        Ok(support::channel_stream(rx))
    })
    .steering();

    let registry = Arc::new(HarnessRegistry::new());
    registry.register(Arc::new(harness));
    let core = Arc::new(
        EngineCore::assemble_with_desktop(
            dir.path(),
            registry,
            HarnessId::Pi,
            None,
            DesktopHostConfig::local_desktop()
                .with_backend(mock.clone())
                .with_host_pid(HOST_PID),
        )
        .unwrap(),
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    let chat_id = "chat-modes-v12";
    let base_cfg = |computer_use: Option<ChatComputerUseConfig>| ChatConfig {
        harness: HarnessId::Pi,
        model: Some("pi-main".into()),
        reasoning: None,
        model_options: Default::default(),
        sandbox: SandboxLevel::WorkspaceWrite,
        computer_use,
    };
    core.workspace
        .create_chat(
            chat_id,
            None,
            Some(&core.device_id),
            Some(base_cfg(None)),
            Some("/tmp/cu-v12".into()),
        )
        .unwrap();
    core.workspace.rename_chat(chat_id, "Modes Test").unwrap();

    let send_turn = |core: Arc<EngineCore>, prompt: &'static str| async move {
        let (_replay, mut sub) = core.sessions.subscribe(chat_id, 0).unwrap();
        core.sessions
            .dispatch(
                chat_id,
                HarnessId::Pi,
                RunRequest {
                    prompt: prompt.into(),
                    cwd: "/tmp/cu-v12".into(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    model: Some("pi-main".into()),
                    reasoning: None,
                    model_options: Default::default(),
                    harness: Some(HarnessId::Pi),
                    resume: None,
                    auto_approve: false,
                    attachments: vec![],
                    pending_attachments: vec![],
                    worktree: None,
                },
                None,
            )
            .await
            .unwrap();
        loop {
            let je = tokio::time::timeout(Duration::from_secs(5), sub.recv())
                .await
                .expect("turn done timeout")
                .expect("broadcast");
            if matches!(je.event, AgentEvent::Done { .. }) {
                break;
            }
        }
        wait_for(
            || {
                core.sessions
                    .watch_sessions()
                    .borrow()
                    .iter()
                    .any(|s| s.chat_id == chat_id && s.status == SessionStatus::Idle)
            },
            "session parks idle",
        )
        .await;
    };

    // 1. computer_use = None -> Mode A (Direct) with DESKTOP_CONTROL_PROMPT.
    send_turn(Arc::clone(&core), "turn-1").await;
    {
        let cap = captured.lock().unwrap();
        assert_eq!(cap.len(), 1);
        assert_eq!(
            cap[0].1.effective_desktop_mode(),
            DesktopControlMode::Direct
        );
        assert_eq!(
            cap[0].1.desktop_prompt.as_deref(),
            Some(DESKTOP_CONTROL_PROMPT)
        );
    }

    // 2. computer_use = Some(follow_chat()) is equivalent to None (Mode A Direct) -> parked run reused!
    core.workspace
        .set_chat_config(
            chat_id,
            &base_cfg(Some(ChatComputerUseConfig::follow_chat())),
        )
        .unwrap();
    send_turn(Arc::clone(&core), "turn-2").await;
    assert_eq!(
        captured.lock().unwrap().len(),
        1,
        "equivalent Mode A follow_chat config reuses parked process"
    );

    // 3. computer_use = Some(disabled()) -> retires parked run, next turn omits desktop tools,
    //    and DesktopTool RPC refuses calls for this chat.
    core.workspace
        .set_chat_config(chat_id, &base_cfg(Some(ChatComputerUseConfig::disabled())))
        .unwrap();
    send_turn(Arc::clone(&core), "turn-3").await;
    {
        let cap = captured.lock().unwrap();
        assert_eq!(cap.len(), 2, "toggling computer_use off retires parked run");
        assert_eq!(cap[1].1.effective_desktop_mode(), DesktopControlMode::Off);
        assert!(cap[1].1.desktop_prompt.is_none());
    }
    let refused = call_desktop_tool(&agent, chat_id, "desktop_windows", json!({}))
        .await
        .unwrap();
    assert!(refused.is_error, "disabled chat must refuse desktop tools");
    assert!(
        refused.text.to_lowercase().contains("disabled"),
        "{}",
        refused.text
    );

    // 4. Mode B dedicated fast model -> retires parked run, exposes DelegatedRun + DESKTOP_RUN_PROMPT.
    core.workspace
        .set_chat_config(
            chat_id,
            &base_cfg(Some(ChatComputerUseConfig::dedicated(
                Some(HarnessId::Pi),
                "openai-codex/gpt-6.1-terra",
                None,
            ))),
        )
        .unwrap();
    send_turn(Arc::clone(&core), "turn-4").await;
    {
        let cap = captured.lock().unwrap();
        assert_eq!(cap.len(), 3, "switching to Mode B retires parked run");
        assert_eq!(
            cap[2].1.effective_desktop_mode(),
            DesktopControlMode::DelegatedRun
        );
        assert_eq!(cap[2].1.desktop_prompt.as_deref(), Some(DESKTOP_RUN_PROMPT));
    }

    // 5. Changing dedicated model or reasoning via `SetChatConfig` RPC eagerly retires
    //    the parked Mode B run even before the next turn dispatches.
    let _: Value = client
        .call_as(
            methods::MUTATE,
            json!({
                "op": "setChatConfig",
                "chatId": chat_id,
                "config": base_cfg(Some(ChatComputerUseConfig::dedicated(
                    Some(HarnessId::ClaudeCode),
                    "claude-haiku-5-5",
                    Some(ReasoningLevel::Medium),
                ))),
            }),
        )
        .await
        .unwrap();
    wait_for(
        || !core.sessions.has_run(chat_id),
        "SetChatConfig RPC eagerly retires parked Mode B run",
    )
    .await;
    send_turn(Arc::clone(&core), "turn-5").await;
    assert_eq!(
        captured.lock().unwrap().len(),
        4,
        "changing dedicated harness/model/reasoning retires parked run"
    );

    core.shutdown().await;
}

#[tokio::test]
async fn desktop_run_cross_harness_end_to_end_with_approvals_lock_hud_and_final_screenshot() {
    exercise_cross_harness(false, false).await;
}

#[tokio::test]
async fn desktop_run_visual_uses_actor_grant_and_parent_approval_without_claiming_effect() {
    exercise_cross_harness(true, false).await;
}

#[tokio::test]
async fn desktop_run_background_only_restricts_even_an_enhanced_actor() {
    exercise_cross_harness(true, true).await;
}

async fn exercise_cross_harness(visual: bool, background_only: bool) {
    use cypher_harness::{
        DEFAULT_DESKTOP_IMAGE_WINDOW, DesktopControlMode, RunHostContext, RunProfile,
    };

    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    mock.sink.lock().unwrap().visual = visual;
    let desktop_slot: Arc<Mutex<Option<Arc<RpcClient>>>> = Arc::new(Mutex::new(None));
    let sub_captured: Arc<Mutex<Option<(RunRequest, RunHostContext)>>> = Arc::new(Mutex::new(None));

    // Parent coding chat runs on HarnessId::Antigravity.
    let (parent_tx, parent_rx) = mpsc::unbounded_channel();
    let parent_rx_slot = Arc::new(Mutex::new(Some(parent_rx)));
    let parent_harness = TestHarness::new(HarnessId::Antigravity, "FakeAgy", move |_req, _ctrl| {
        let rx = parent_rx_slot
            .lock()
            .unwrap()
            .take()
            .expect("parent stream once");
        Ok(support::channel_stream(rx))
    })
    .steering();

    // Dedicated fast sub-runner runs on HarnessId::Pi (cross-harness!) and invokes real
    // DesktopController tools under `controls.host.chat_id` (the parent chat).
    let sub_desktop = Arc::clone(&desktop_slot);
    let sub_cap = Arc::clone(&sub_captured);
    let sub_harness = TestHarness::new(HarnessId::Pi, "FakeFastPi", move |req, controls| {
        *sub_cap.lock().unwrap() = Some((req.clone(), controls.host.clone()));
        let desktop = sub_desktop.lock().unwrap().clone().expect("desktop ready");
        let grant = controls.host.desktop_grant.as_ref().unwrap().expose_to_driver().to_owned();
        let parent_chat = controls.host.chat_id.clone().expect("parent chat_id");
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let _ = tx.send(session_started(
                HarnessId::Pi,
                req.model.as_deref().unwrap_or("fast"),
                &req.cwd,
                "sub-sess-1",
                "sub-msg-1",
            ));
            // Step 1: list windows (no approval needed).
            let call = |tool: &str, args: Value| {
                desktop.call_as::<DesktopToolReply>(
                    methods::DESKTOP_TOOL,
                    json!({"chatId":parent_chat,"tool":tool,"args":args,
                        "desktopGrant":grant,"toolCallId":format!("sub-{tool}")}),
                )
            };
            let list = call("desktop_windows", json!({}))
                .await
                .expect("list");
            assert!(!list.is_error, "{list:?}");

            // Step 2: screenshot Safari (triggers per-session Safari approval on PARENT chat!).
            let shot = call("desktop_screenshot", json!({ "windowId": WIN_SAFARI }))
                .await
                .expect("shot");
            assert!(!shot.is_error, "{shot:?}");

            // Step 3: click + type_text in Safari (reuses shared Safari approval, produces post-action screenshot).
            let args = if visual {
                let shot: Value = serde_json::from_str(&shot.text).unwrap();
                json!({"expectedGeneration":shot["visualGeneration"],"action":{"type":"click","x":100,"y":100}})
            } else {
                json!({
                    "settleMs": 0,
                    "actions": [
                        { "type": "click", "x": 40, "y": 40 },
                        { "type": "type_text", "text": "top-secret-password" }
                    ]
                })
            };
            let act = call("desktop_act", args)
                .await
                .expect("act");
            assert!(!act.is_error, "{act:?}");
            if visual {
                let body: Value = serde_json::from_str(&act.text).unwrap();
                assert_eq!(body["deliveryRoute"], if background_only {"background_pid"} else {"system_input"});
                assert_eq!(body["effectVerified"], false);
            }

            let summary = if visual {
                "Dispatch only; result unknown."
            } else {
                "Clicked Safari and typed input."
            };
            let _ = tx.send(AgentEvent::TextDelta {
                text: summary.into(),
            });
            let _ = tx.send(done_with(
                DoneStatus::Completed,
                Some(summary),
            ));
        });
        Ok(support::channel_stream(rx))
    })
    .steering();

    let registry = Arc::new(HarnessRegistry::new());
    registry.register(Arc::new(parent_harness));
    registry.register(Arc::new(sub_harness));
    let core = Arc::new(
        EngineCore::assemble_with_desktop(
            dir.path(),
            registry,
            HarnessId::Pi,
            None,
            DesktopHostConfig::local_desktop()
                .with_backend(mock.clone())
                .with_host_pid(HOST_PID),
        )
        .unwrap(),
    );
    *desktop_slot.lock().unwrap() = Some(Arc::new(memory_client(core.agent_rpc_service())));

    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    let parent_chat_id = if background_only {
        "chat-parent-restricted"
    } else if visual {
        "chat-parent-visual"
    } else {
        "chat-parent-agy"
    };
    core.workspace
        .create_chat(
            parent_chat_id,
            None,
            Some(&core.device_id),
            Some(ChatConfig {
                harness: HarnessId::Antigravity,
                model: Some("gemini-4-neon".into()),
                reasoning: Some(ReasoningLevel::High),
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                computer_use: Some(ChatComputerUseConfig::dedicated(
                    Some(HarnessId::Pi),
                    "openai-codex/gpt-6.1-terra",
                    None, // omitted -> must default to ReasoningLevel::Low
                )),
            }),
            Some("/tmp/cu-cross".into()),
        )
        .unwrap();
    core.workspace
        .rename_chat(parent_chat_id, "Parent Agy Chat")
        .unwrap();

    // Start the parent chat's live turn on HarnessId::Antigravity.
    core.sessions
        .dispatch(
            parent_chat_id,
            HarnessId::Antigravity,
            RunRequest {
                prompt: "Run desktop task".into(),
                cwd: "/tmp/cu-cross".into(),
                sandbox: SandboxLevel::WorkspaceWrite,
                model: Some("gemini-4-neon".into()),
                reasoning: Some(ReasoningLevel::High),
                model_options: Default::default(),
                harness: Some(HarnessId::Antigravity),
                resume: None,
                auto_approve: false,
                attachments: vec![],
                pending_attachments: vec![],
                worktree: None,
            },
            None,
        )
        .await
        .unwrap();
    parent_tx
        .send(session_started(
            HarnessId::Antigravity,
            "gemini-4-neon",
            "/tmp/cu-cross",
            "agy-sess-1",
            "agy-msg-1",
        ))
        .unwrap();
    wait_for(
        || {
            core.sessions
                .watch_sessions()
                .borrow()
                .iter()
                .any(|s| s.chat_id == parent_chat_id && s.status == SessionStatus::Working)
        },
        "parent turn active",
    )
    .await;

    let chats_before = core.workspace.read_chats().unwrap().len();
    let (_replay, mut parent_events) = core.sessions.subscribe(parent_chat_id, 0).unwrap();
    let (_replay2, mut progress_events) = core.sessions.subscribe(parent_chat_id, 0).unwrap();
    let progress_seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let progress_seen_task = Arc::clone(&progress_seen);
    let progress_collector = tokio::spawn(async move {
        while let Ok(je) = progress_events.recv().await {
            if let AgentEvent::ToolProgress { id, output } = je.event {
                progress_seen_task.lock().unwrap().push((id, output));
            }
        }
    });
    let approvals_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let approvals_seen_task = Arc::clone(&approvals_seen);
    let core_for_approver = Arc::clone(&core);
    let approver = tokio::spawn(async move {
        let q = answer_next_approval(
            &core_for_approver,
            parent_chat_id,
            &mut parent_events,
            if visual {
                cypher_proto::CU_SYSTEM_ACK
            } else {
                COMPUTER_USE_APPROVE_OPTION
            },
        )
        .await;
        approvals_seen_task.lock().unwrap().push(q.question);
    });

    wait_for(
        || support::desktop_grant(parent_chat_id).is_some(),
        "parent harness started",
    )
    .await;
    // Main session invokes `desktop_run`.
    let reply = call_desktop_tool(
        &agent,
        parent_chat_id,
        "desktop_run",
        json!({
            "goal": "Click Submit in Safari and report result",
            "app": "Safari",
            "backgroundOnly": background_only,
            "maxSteps": 10
        }),
    )
    .await
    .unwrap();
    approver.await.unwrap();
    // Wait briefly for broadcast collector to drain all ToolProgress events.
    wait_for(
        || progress_seen.lock().unwrap().len() >= 4,
        "live desktop_run ToolProgress events received",
    )
    .await;
    progress_collector.abort();

    let live_progress = progress_seen.lock().unwrap().clone();
    assert!(
        live_progress
            .iter()
            .all(|(id, out)| id == "call-desktop_run" && !out.contains("top-secret-password")),
        "live progress must target parent desktop_run call and stay privacy-safe: {live_progress:?}"
    );
    assert!(
        live_progress
            .iter()
            .any(|(_, out)| out == "Step 1/10 · Listing windows"),
        "expected step 1 live progress: {live_progress:?}"
    );
    let step = if visual {
        "desktop_act(click)"
    } else {
        "desktop_act(click, type_text)"
    };
    assert!(
        live_progress
            .iter()
            .any(|(_, out)| *out == format!("Step 3/10 · {step}")),
        "expected step 3 live progress: {live_progress:?}"
    );

    assert!(!reply.is_error, "desktop_run succeeded: {reply:?}");
    let body: Value = serde_json::from_str(&reply.text).expect("structured JSON reply");
    if visual {
        assert_eq!(body["summary"], "Dispatch only; result unknown.");
        assert_eq!(body["goalVerified"], true);
        assert_eq!(
            mock.sink.lock().unwrap().events.len(),
            if background_only { 0 } else { 2 }
        );
        assert_eq!(mock.recorded_actions().len(), usize::from(background_only));
    } else {
        assert_eq!(body["summary"], "Clicked Safari and typed input.");
        assert_eq!(body["goalVerified"], true);
    }
    assert!(body.get("goal").is_none());
    assert_eq!(body["completed"], true);
    assert_eq!(body["app"], "Safari");
    assert_eq!(body["steps"], 3);
    assert_eq!(body["maxSteps"], 10);
    assert_eq!(body["limitReached"], false);
    assert_eq!(body["aborted"], false);
    assert_eq!(body["harness"], "pi");
    assert_eq!(body["model"], "openai-codex/gpt-6.1-terra");
    assert_eq!(body["reasoning"], "low");
    assert!(body["timing"]["totalMs"].is_u64());

    // Privacy-safe action log never leaks typed text!
    let actions: Vec<String> = serde_json::from_value(body["actions"].clone()).unwrap();
    assert_eq!(
        actions,
        vec![
            "desktop_windows(list)".to_string(),
            format!("desktop_screenshot(window #{WIN_SAFARI})"),
            step.to_string(),
        ]
    );
    assert!(!reply.text.contains("top-secret-password"));

    // Final local scratch screenshot exists on disk for the Desktop UI chip, while clean
    // completion omits inline base64 vision bytes so the parent model does not re-read the image.
    let final_path = body["finalScreenshotPath"]
        .as_str()
        .expect("finalScreenshotPath present");
    assert_eq!(body["screenshotPath"].as_str(), Some(final_path));
    let scratch = scratch_file(&core, final_path);
    assert!(
        scratch.is_file(),
        "final screenshot must persist on disk for parent turn preview: {final_path}"
    );
    assert!(
        reply.images.is_empty(),
        "clean desktop_run completion must omit inline parent image, got {} image(s)",
        reply.images.len()
    );

    // Sub-runner received DesktopSubRunner profile (desktop-only tools, image_window=2, non-persisted),
    // default Low reasoning, and parent chat_id for shared lock/approvals.
    let (sub_req, sub_host) = sub_captured
        .lock()
        .unwrap()
        .clone()
        .expect("sub-runner invoked");
    assert_eq!(sub_req.harness, Some(HarnessId::Pi));
    assert_eq!(sub_req.model.as_deref(), Some("openai-codex/gpt-6.1-terra"));
    assert_eq!(sub_req.reasoning, Some(ReasoningLevel::Low));
    assert_eq!(sub_host.chat_id.as_deref(), Some(parent_chat_id));
    assert_eq!(
        sub_host.effective_desktop_mode(),
        DesktopControlMode::SubRunner
    );
    assert_eq!(
        sub_host.desktop_image_window(),
        Some(DEFAULT_DESKTOP_IMAGE_WINDOW)
    );
    assert_eq!(sub_host.live_registry_chat_id(), None);
    assert!(matches!(sub_host.profile, RunProfile::DesktopSubRunner(_)));

    // Safari approval was forwarded ONCE to parent chat and reused by desktop_act.
    assert_eq!(approvals_seen.lock().unwrap().len(), 1);
    assert!(approvals_seen.lock().unwrap()[0].contains("Safari"));

    // Shared lock stays held by parent chat until parent turn ends; NO extra sidebar chat created.
    assert_eq!(
        core.desktop.active_lock_holder().unwrap().chat_id,
        parent_chat_id
    );
    assert_eq!(
        core.workspace.read_chats().unwrap().len(),
        chats_before,
        "desktop_run must not create any extra sidebar chat"
    );

    // Completing parent turn releases the shared desktop lock and sweeps scratch files.
    parent_tx
        .send(done_with(DoneStatus::Completed, None))
        .unwrap();
    wait_for(
        || core.desktop.active_lock_holder().is_none(),
        "lock released when parent turn ends",
    )
    .await;
    assert!(
        !scratch.exists(),
        "scratch screenshot swept on lock release"
    );

    core.shutdown().await;
}

#[tokio::test]
async fn desktop_run_enforces_max_steps_cap_cleanly() {
    exercise_run_cap(None).await;
}

#[tokio::test]
async fn desktop_run_refusals_override_completed_even_with_observations_between_attempts() {
    exercise_run_cap(Some(1)).await;
    exercise_run_cap(Some(5)).await;
}

async fn exercise_run_cap(rejections: Option<usize>) {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let desktop_slot: Arc<Mutex<Option<DesktopController>>> = Arc::new(Mutex::new(None));
    let step_errors = Arc::new(Mutex::new(Vec::<String>::new()));

    let (parent_tx, parent_rx) = mpsc::unbounded_channel();
    let parent_rx_slot = Arc::new(Mutex::new(Some(parent_rx)));
    let parent_harness = TestHarness::new(HarnessId::Mock, "ParentMock", move |_req, ctrl| {
        if !ctrl.host.one_shot
            && let Some(rx) = parent_rx_slot.lock().unwrap().take()
        {
            Ok(support::channel_stream(rx))
        } else {
            support::script(vec![done_with(DoneStatus::Completed, None)])
        }
    });

    let sub_desktop = Arc::clone(&desktop_slot);
    let errs_for_sub = Arc::clone(&step_errors);
    let sub_harness = TestHarness::new(HarnessId::Pi, "GreedySubRunner", move |req, controls| {
        let desktop = sub_desktop.lock().unwrap().clone().unwrap();
        let parent_chat = controls.host.chat_id.clone().unwrap();
        let errs = Arc::clone(&errs_for_sub);
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let _ = tx.send(session_started(
                HarnessId::Pi,
                req.model.as_deref().unwrap_or("fast"),
                &req.cwd,
                "sub-cap",
                "sub-cap-msg",
            ));
            // Either overflow maxSteps with successful reads or interleave
            // refused submissions and successful reads, then claim completion.
            for idx in 1..=rejections.map_or(4, |n| 2 * n) {
                let (tool, args) = if rejections.is_some() && idx % 2 == 0 {
                    (
                        "desktop_act",
                        json!({"action":{"type":"type_text","text":"PRIVATE_PROBE"}}),
                    )
                } else {
                    ("desktop_windows", json!({}))
                };
                let res = desktop
                    .execute_tool(&parent_chat, tool, args, Some(format!("c{idx}")))
                    .await;
                if let Err(err) = res {
                    errs.lock().unwrap().push(err.to_string());
                }
            }
            let _ = tx.send(done_with(
                DoneStatus::Completed,
                Some("Stopped after hitting step limit."),
            ));
        });
        Ok(support::channel_stream(rx))
    })
    .steering();

    let registry = Arc::new(HarnessRegistry::new());
    registry.register(Arc::new(parent_harness));
    registry.register(Arc::new(sub_harness));
    let core = Arc::new(
        EngineCore::assemble_with_desktop(
            dir.path(),
            registry,
            HarnessId::Mock,
            None,
            DesktopHostConfig::local_desktop()
                .with_backend(mock)
                .with_host_pid(HOST_PID),
        )
        .unwrap(),
    );
    *desktop_slot.lock().unwrap() = Some(core.desktop.clone());

    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // Test harness grants are indexed by chat across parallel tests.
    let chat_id = match rejections {
        None => "chat-max-steps",
        Some(1) => "chat-single-refusal",
        Some(_) => "chat-repeated-refusal",
    };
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
                computer_use: Some(ChatComputerUseConfig::dedicated(
                    Some(HarnessId::Pi),
                    "fast-actor",
                    None,
                )),
            }),
            Some("/tmp/cu-cap".into()),
        )
        .unwrap();
    start_live_turn(&core, chat_id, SandboxLevel::WorkspaceWrite, &parent_tx).await;

    let reply = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_run",
        json!({ "goal": "Inspect windows repeatedly", "maxSteps": if rejections.is_some() {20} else {2} }),
    )
    .await
    .unwrap();
    assert!(
        reply.is_error,
        "hitting maxSteps cannot be a clean completion: {reply:?}"
    );
    let body: Value =
        serde_json::from_str(&reply.text).unwrap_or_else(|e| panic!("{e}: {reply:?}"));
    assert_eq!(body["aborted"], false);
    assert_eq!(body["completed"], false);
    assert_eq!(body["goalVerified"], false);
    let recorded_errs = step_errors.lock().unwrap().clone();
    if let Some(attempts) = rejections {
        assert_eq!(body["steps"], 2 * attempts.min(3));
        assert_eq!(body["limitReached"], false);
        assert_eq!(body["refusal"]["code"], "window.unbound");
        assert_eq!(body["refusal"]["count"], attempts.min(3));
        assert_eq!(body["refusal"]["repeated"], attempts >= 3);
        assert!(!reply.text.contains("PRIVATE_PROBE"));
        if attempts >= 3 {
            let abort_reason = body["abortReason"]
                .as_str()
                .expect("repeated refusal must report concrete abortReason");
            assert!(
                abort_reason.contains("[window.unbound]")
                    && !abort_reason.contains("desktop control aborted"),
                "unexpected abortReason: {abort_reason}"
            );
            for _ in 0..2 {
                let retry = call_desktop_tool(
                    &agent,
                    chat_id,
                    "desktop_run",
                    json!({"goal":"Inspect windows repeatedly","maxSteps":20}),
                )
                .await
                .unwrap();
                let halted: Value = serde_json::from_str(&retry.text).unwrap();
                assert!(retry.is_error);
                assert_eq!(halted["steps"], 0);
                assert_eq!(halted["dispatch"], "not_sent");
                assert_eq!(halted["refusal"]["code"], "window.unbound");
                assert_eq!(halted["refusal"]["repeated"], true);
            }
            assert_eq!(recorded_errs.len(), step_errors.lock().unwrap().len());
        } else {
            // Single transient refusal does NOT poison TurnStall for subsequent retries in the same turn.
            let retry = call_desktop_tool(
                &agent,
                chat_id,
                "desktop_run",
                json!({"goal":"Inspect windows repeatedly","maxSteps":20}),
            )
            .await
            .unwrap();
            let retry_body: Value = serde_json::from_str(&retry.text).unwrap();
            assert!(
                retry_body["steps"].as_u64().unwrap_or(0) > 0,
                "single transient refusal should not halt follow-up retry via TurnStall: {retry_body}"
            );
        }
    } else {
        assert_eq!(body["steps"], 2);
        assert_eq!(body["maxSteps"], 2);
        assert_eq!(body["limitReached"], true);
        assert!(
            !recorded_errs.is_empty() && recorded_errs[0].contains("step limit (2) reached"),
            "expected step limit refusal, got {recorded_errs:?}"
        );
    }

    parent_tx
        .send(done_with(DoneStatus::Completed, None))
        .unwrap();
    core.shutdown().await;
}

#[tokio::test]
async fn desktop_run_propagates_stop_desktop_control_physical_esc_and_parent_interrupt() {
    #[derive(Clone, Copy)]
    enum AbortTrigger {
        StopRpc,
        PhysicalEsc,
        ParentInterrupt,
    }

    for (label, trigger) in [
        ("stop_rpc", AbortTrigger::StopRpc),
        ("physical_esc", AbortTrigger::PhysicalEsc),
        ("parent_interrupt", AbortTrigger::ParentInterrupt),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mock = build_mock_backend();
        let sub_started = Arc::new(Notify::new());
        let sub_cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let desktop_slot: Arc<Mutex<Option<DesktopController>>> = Arc::new(Mutex::new(None));

        let (parent_tx, parent_rx) = mpsc::unbounded_channel();
        let parent_rx_slot = Arc::new(Mutex::new(Some(parent_rx)));
        let parent_harness = TestHarness::new(HarnessId::Mock, "ParentMock", move |_req, ctrl| {
            if !ctrl.host.one_shot
                && let Some(rx) = parent_rx_slot.lock().unwrap().take()
            {
                Ok(support::channel_stream(rx))
            } else {
                support::script(vec![done_with(DoneStatus::Completed, None)])
            }
        });

        let started_flag = Arc::clone(&sub_started);
        let cancelled_flag = Arc::clone(&sub_cancelled);
        let sub_desktop = Arc::clone(&desktop_slot);
        let sub_harness =
            TestHarness::new(HarnessId::Pi, "WaitingSubRunner", move |req, controls| {
                let started = Arc::clone(&started_flag);
                let cancelled = Arc::clone(&cancelled_flag);
                let desktop = sub_desktop.lock().unwrap().clone().unwrap();
                let parent_chat = controls.host.chat_id.clone().unwrap();
                let interrupt = controls.interrupt;
                let (tx, rx) = mpsc::unbounded_channel();
                tokio::spawn(async move {
                    let _ = tx.send(session_started(
                        HarnessId::Pi,
                        req.model.as_deref().unwrap_or("fast"),
                        &req.cwd,
                        "sub-wait",
                        "sub-wait-msg",
                    ));
                    // Perform one quick read-only call so Esc monitor & HUD are fully active.
                    let _ = desktop
                        .execute_tool(&parent_chat, "desktop_windows", json!({}), None)
                        .await;
                    started.notify_one();
                    interrupt.cancelled().await;
                    cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = tx.send(done_with(DoneStatus::Interrupted, None));
                });
                Ok(support::channel_stream(rx))
            });

        let registry = Arc::new(HarnessRegistry::new());
        registry.register(Arc::new(parent_harness));
        registry.register(Arc::new(sub_harness));
        let core = Arc::new(
            EngineCore::assemble_with_desktop(
                dir.path(),
                registry,
                HarnessId::Mock,
                None,
                DesktopHostConfig::local_desktop()
                    .with_backend(mock.clone())
                    .with_host_pid(HOST_PID),
            )
            .unwrap(),
        );
        *desktop_slot.lock().unwrap() = Some(core.desktop.clone());

        let client = memory_client(core.rpc_service());
        client
            .set_computer_use_settings(&ComputerUseSettings {
                enabled: true,
                ..Default::default()
            })
            .await
            .unwrap();

        let chat_id = format!("chat-abort-{label}");
        core.workspace
            .create_chat(
                &chat_id,
                None,
                Some(&core.device_id),
                Some(ChatConfig {
                    harness: HarnessId::Mock,
                    model: Some("mock-1".into()),
                    reasoning: None,
                    model_options: Default::default(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    computer_use: Some(ChatComputerUseConfig::dedicated(
                        Some(HarnessId::Pi),
                        "fast-actor",
                        None,
                    )),
                }),
                Some("/tmp/cu-abort".into()),
            )
            .unwrap();
        start_live_turn(&core, &chat_id, SandboxLevel::WorkspaceWrite, &parent_tx).await;

        let agent_for_call = memory_client(core.agent_rpc_service());
        let chat_for_call = chat_id.clone();
        let run_handle = tokio::spawn(async move {
            call_desktop_tool(
                &agent_for_call,
                &chat_for_call,
                "desktop_run",
                json!({ "goal": "Wait until aborted" }),
            )
            .await
            .unwrap()
        });

        tokio::time::timeout(Duration::from_secs(5), sub_started.notified())
            .await
            .unwrap_or_else(|_| panic!("{label}: sub-runner did not start"));
        assert_eq!(
            core.desktop.active_lock_holder().unwrap().chat_id,
            chat_id,
            "{label}: shared lock held by parent"
        );

        match trigger {
            AbortTrigger::StopRpc => {
                let stop: StopDesktopControlReply = client
                    .call_as(methods::STOP_DESKTOP_CONTROL, json!({ "chatId": chat_id }))
                    .await
                    .unwrap();
                assert!(
                    stop.stopped,
                    "{label}: StopDesktopControl must stop active lock"
                );
            }
            AbortTrigger::PhysicalEsc => {
                assert!(mock.is_esc_monitor_active(), "{label}: Esc monitor active");
                mock.trigger_escape();
            }
            AbortTrigger::ParentInterrupt => {
                core.sessions.interrupt(&chat_id).await.unwrap();
            }
        }

        let reply = tokio::time::timeout(Duration::from_secs(5), run_handle)
            .await
            .unwrap_or_else(|_| panic!("{label}: desktop_run hung after abort"))
            .unwrap();
        assert!(
            sub_cancelled.load(std::sync::atomic::Ordering::SeqCst),
            "{label}: sub-runner harness interrupt token must fire"
        );
        assert!(
            reply.is_error,
            "{label}: aborted desktop_run sets isError=true"
        );
        let body: Value = serde_json::from_str(&reply.text).unwrap();
        assert_eq!(body["aborted"], true, "{label}: {body}");
        assert!(
            body["abortReason"].as_str().is_some_and(|s| !s.is_empty()),
            "{label}: abortReason present: {body}"
        );
        if matches!(trigger, AbortTrigger::PhysicalEsc) {
            assert!(
                body["abortReason"]
                    .as_str()
                    .unwrap()
                    .to_lowercase()
                    .contains("esc"),
                "{label}: {body}"
            );
        }

        let _ = parent_tx.send(done_with(DoneStatus::Interrupted, None));
        core.shutdown().await;
    }
}

#[tokio::test]
async fn hit_test_skips_transparent_notification_center_overlay_and_keeps_security_agent_blocked() {
    const WIN_NC: u32 = 28;
    const NC_PID: u32 = 500;
    const WIN_SEC: u32 = 999;
    const SEC_PID: u32 = 999;

    let dir = tempfile::tempdir().unwrap();
    let mut windows = Vec::new();
    // Notification Centre's full-height elevated transparent overlay sits ABOVE Notes!
    windows.push(WindowInfo {
        surface: None,
        window_id: WIN_NC,
        pid: NC_PID,
        app_name: "Notification Centre".into(),
        bundle_id: Some("com.apple.notificationcenterui".into()),
        title: "".into(),
        bounds: Rect::new(700.0, 0.0, 740.0, 900.0),
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: false,
        layer: 25,
    });
    windows.extend(sample_windows());

    let mock = Arc::new(
        MockDesktopBackend::new()
            .with_displays(vec![MockDisplay::default()])
            .with_windows(windows),
    );
    let (harness, senders) = multi_chat_feed_harness(&["chat-overlay"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-overlay",
        "Overlay Filter",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-overlay",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-overlay"],
    )
    .await;

    let approvals = Arc::new(Mutex::new(Vec::<String>::new()));
    let approvals_task = Arc::clone(&approvals);
    let (_replay, mut events) = core.sessions.subscribe("chat-overlay", 0).unwrap();
    let core_for_approver = Arc::clone(&core);
    let approver = tokio::spawn(async move {
        loop {
            let q = answer_next_approval(
                &core_for_approver,
                "chat-overlay",
                &mut events,
                COMPUTER_USE_APPROVE_OPTION,
            )
            .await;
            approvals_task.lock().unwrap().push(q.question);
        }
    });

    // Focus Notes (approves Notes once).
    let foc = call_desktop_tool(
        &agent,
        "chat-overlay",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_NOTES }),
    )
    .await
    .unwrap();
    assert!(!foc.is_error, "{foc:?}");

    // 1. Clicking inside Notes underneath transparent Notification Centre overlay:
    //    macOS AX reports NOTES_PID -> overlay skipped, NO Notification Centre approval, NO hitMismatch!
    mock.set_ax_hit_pid(Some(NOTES_PID));
    let click_notes = call_desktop_tool(
        &agent,
        "chat-overlay",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
        "focusMode":"foreground",
            "actions": [{ "type": "click", "x": 850.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!click_notes.is_error, "{click_notes:?}");
    let notes_json: Value = serde_json::from_str(&click_notes.text).unwrap();
    assert!(
        notes_json.get("hitMismatch").is_none(),
        "transparent overlay must not cause bogus hitMismatch: {notes_json}"
    );
    assert!(notes_json.get("clickWarning").is_none());
    assert_eq!(
        notes_json["completed"][0]["hitTest"]["windowId"], WIN_NOTES,
        "click must resolve to Notes underneath Notification Centre"
    );
    {
        let seen = approvals.lock().unwrap();
        assert_eq!(
            seen.len(),
            1,
            "only Notes should have been approved: {seen:?}"
        );
        assert!(seen[0].contains("Notes"));
    }

    // 2. Clicking an ACTUAL notification banner (AX reports NC_PID == overlay owner):
    // The banner is not the approved target.
    mock.set_ax_hit_pid(Some(NC_PID));
    let click_banner = call_desktop_tool(
        &agent,
        "chat-overlay",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
        "focusMode":"foreground",
            "actions": [{ "type": "click", "x": 850.0, "y": 50.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(click_banner.is_error);
    assert_eq!(mock.recorded_actions().len(), 1);
    assert_eq!(approvals.lock().unwrap().len(), 1);

    // 3. SecurityAgent elevated sheet above Notes MUST remain strictly blocked even if AX reports NOTES_PID.
    let mut with_sec = vec![WindowInfo {
        surface: None,
        window_id: WIN_SEC,
        pid: SEC_PID,
        app_name: "SecurityAgent".into(),
        bundle_id: Some("com.apple.SecurityAgent".into()),
        title: "Authentication".into(),
        bounds: Rect::new(700.0, 200.0, 500.0, 400.0),
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: false,
        layer: 1000,
    }];
    with_sec.extend(sample_windows());
    for w in &mut with_sec {
        w.is_focused = w.window_id == WIN_NOTES;
    }
    mock.set_windows(with_sec);
    mock.set_ax_hit_pid(Some(NOTES_PID));
    let blocked = call_desktop_tool(
        &agent,
        "chat-overlay",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
        "focusMode":"foreground",
            "actions": [{ "type": "click", "x": 850.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(
        blocked.is_error && blocked.text.contains("sensitive-app blocklist"),
        "SecurityAgent must never be skipped: {blocked:?}"
    );

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn keyboard_desktop_act_never_auto_refocuses_when_cypher_frontmost() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-refocus"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-refocus",
        "Auto Refocus",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-refocus",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-refocus"],
    )
    .await;
    let approver = spawn_auto_approver(
        Arc::clone(&core),
        "chat-refocus",
        COMPUTER_USE_APPROVE_OPTION,
    );

    let focus_self = |mock: &Arc<MockDesktopBackend>, include_notes: bool| {
        let mut wins = sample_windows();
        if !include_notes {
            wins.retain(|w| w.window_id != WIN_NOTES);
        }
        for w in &mut wins {
            w.is_focused = w.window_id == WIN_SELF;
        }
        mock.set_windows(wins);
    };

    // 1. Fail-closed when NO approved target window exists yet and Cypher is frontmost.
    focus_self(&mock, true);
    let no_target = call_desktop_tool(
        &agent,
        "chat-refocus",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "actions": [{ "type": "hotkey", "spec": "cmd+a" }]
        }),
    )
    .await
    .unwrap();
    assert!(
        no_target.is_error && no_target.text.contains("binding"),
        "without approved target window, keyboard act must fail closed: {no_target:?}"
    );
    assert!(mock.recorded_actions().is_empty());

    // Foreground approval moves focus. The original verified recipient must not receive input.
    {
        let mut wins = sample_windows();
        for w in &mut wins {
            w.is_focused = w.window_id == WIN_SAFARI;
        }
        mock.set_windows(wins);
    }
    let mock_for_bridge = mock.clone();
    core.desktop
        .set_approval_bridge(Some(Arc::new(move |_chat, qs| {
            // Simulate clicking "Allow" in Cypher bringing Cypher frontmost.
            let mut wins = sample_windows();
            for w in &mut wins {
                w.is_focused = w.window_id == WIN_SELF;
            }
            mock_for_bridge.set_windows(wins);
            let answers = qs
                .into_iter()
                .map(|q| UserInputAnswer {
                    question_id: q.id,
                    labels: vec![COMPUTER_USE_APPROVE_OPTION.into()],
                })
                .collect();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _ = tx.send(answers);
            Ok(rx)
        })));
    let preflight_kbd = call_desktop_tool(
        &agent,
        "chat-refocus",
        "desktop_act",
        json!({
            "screenshotAfter": false,
        "focusMode":"foreground",
            "actions": [{ "type": "type_text", "text": "preflight-ok" }]
        }),
    )
    .await
    .unwrap();
    core.desktop.set_approval_bridge(None);
    assert!(preflight_kbd.is_error && preflight_kbd.text.contains("current Cypher process"));
    assert_eq!(mock.frontmost_pid().unwrap(), Some(HOST_PID));
    assert!(mock.recorded_actions().is_empty());

    // 2. Capture screenshot of Notes (approves Notes and records it as active target window),
    //    then simulate Cypher staying frontmost right after clicking Allow on the approval card.
    let shot = call_desktop_tool(
        &agent,
        "chat-refocus",
        "desktop_screenshot",
        json!({ "windowId": WIN_NOTES }),
    )
    .await
    .unwrap();
    assert!(!shot.is_error, "{shot:?}");
    focus_self(&mock, true);
    assert_eq!(mock.frontmost_pid().unwrap(), Some(HOST_PID));

    // 2a. Background mode (default): delivers directly to bound Notes PID without stealing focus!
    let kbd_bg = call_desktop_tool(
        &agent,
        "chat-refocus",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "actions": [
                { "type": "hotkey", "spec": "cmd+a" },
                { "type": "type_text", "text": "bg-formatted" }
            ]
        }),
    )
    .await
    .unwrap();
    assert!(
        !kbd_bg.is_error,
        "expected background PID-targeted keyboard act to succeed without refocus: {kbd_bg:?}"
    );
    let kbd_bg_json: Value = serde_json::from_str(&kbd_bg.text).unwrap();
    assert_eq!(kbd_bg_json["deliveryRoute"], "background_pid");
    assert_eq!(
        mock.frontmost_pid().unwrap(),
        Some(HOST_PID),
        "background mode must not steal focus away from frontmost app"
    );
    assert_eq!(mock.recorded_actions().len(), 2);
    // Explicit foreground never implicitly focuses.
    let kbd_ok = call_desktop_tool(
        &agent,
        "chat-refocus",
        "desktop_act",
        json!({
            "focusMode": "foreground",
            "screenshotAfter": false,
            "actions": [
                { "type": "hotkey", "spec": "cmd+a" },
                { "type": "type_text", "text": "formatted" }
            ]
        }),
    )
    .await
    .unwrap();
    assert!(kbd_ok.is_error && kbd_ok.text.contains("current Cypher process"));
    assert_eq!(mock.frontmost_pid().unwrap(), Some(HOST_PID));
    assert_eq!(mock.recorded_actions().len(), 2);
    bind_window(&agent, "chat-refocus", WIN_NOTES).await;
    let explicit = call_desktop_tool(&agent,"chat-refocus","desktop_act",json!({"focusMode":"foreground","screenshotAfter":false,"action":{"type":"hotkey","spec":"cmd+b"}})).await.unwrap();
    assert!(!explicit.is_error);
    assert_eq!(mock.recorded_actions().len(), 3);

    // 3. Fail-closed in foreground mode if refocus attempt cannot move focus off Cypher (`focus_fails = true`).
    focus_self(&mock, true);
    mock.set_focus_fails(true);
    let refocus_failed = call_desktop_tool(
        &agent,
        "chat-refocus",
        "desktop_act",
        json!({
            "focusMode": "foreground",
            "screenshotAfter": false,
            "actions": [{ "type": "hotkey", "spec": "cmd+b" }]
        }),
    )
    .await
    .unwrap();
    assert!(
        refocus_failed.is_error && refocus_failed.text.contains("current Cypher process"),
        "failed foreground refocus must fail closed with SelfBlocked: {refocus_failed:?}"
    );
    assert_eq!(mock.recorded_actions().len(), 3);
    mock.set_focus_fails(false);

    // 4. Fail-closed if the previously approved target window closed (no longer on screen).
    focus_self(&mock, false);
    let target_gone = call_desktop_tool(
        &agent,
        "chat-refocus",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "actions": [{ "type": "type_text", "text": "nope" }]
        }),
    )
    .await
    .unwrap();
    assert!(
        target_gone.is_error && target_gone.text.contains("not found"),
        "closed target must fail: {target_gone:?}"
    );
    assert_eq!(mock.recorded_actions().len(), 3);

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn desktop_run_warm_subrunner_reuses_process_and_tears_down_on_config_stop_esc_and_ttl() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let desktop_slot: Arc<Mutex<Option<DesktopController>>> = Arc::new(Mutex::new(None));
    let spawn_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cancel_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let prompts_received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let parent_harness =
        TestHarness::new(HarnessId::Mock, "ParentWarmMock", move |_req, controls| {
            let mut steering = controls.steering;
            let interrupt = controls.interrupt;
            let (tx, rx) = mpsc::unbounded_channel();
            tokio::spawn(async move {
                let _ = tx.send(session_started(
                    HarnessId::Mock,
                    "mock-1",
                    "/tmp/cu-warm",
                    "parent-warm-sess",
                    "parent-warm-msg-0",
                ));
                loop {
                    tokio::select! {
                        biased;
                        () = interrupt.cancelled() => break,
                        maybe = steering.recv() => {
                            let Some(msg) = maybe else { break; };
                            if msg.prompt == "__END_TURN__" {
                                let _ = tx.send(done_with(DoneStatus::Completed, None));
                            } else {
                                let _ = tx.send(AgentEvent::Steered {
                                    assistant_message_id: Some("parent-warm-msg-next".into()),
                                    next_assistant_message_id: None,
                                });
                            }
                        }
                    }
                }
            });
            Ok(support::channel_stream(rx))
        })
        .steering();

    let sub_desktop = Arc::clone(&desktop_slot);
    let spawns = Arc::clone(&spawn_count);
    let cancels = Arc::clone(&cancel_count);
    let prompts_log = Arc::clone(&prompts_received);
    let sub_harness = TestHarness::new(HarnessId::Pi, "WarmSubRunner", move |req, controls| {
        let idx = spawns.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let cancels = Arc::clone(&cancels);
        let prompts_log = Arc::clone(&prompts_log);
        let desktop_slot_task = Arc::clone(&sub_desktop);
        let parent_chat = controls.host.chat_id.clone().expect("parent chat_id");
        let mut steering = controls.steering;
        let interrupt = controls.interrupt;
        let initial_prompt = req.prompt.clone();
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let _ = tx.send(session_started(
                HarnessId::Pi,
                req.model.as_deref().unwrap_or("fast"),
                &req.cwd,
                &format!("warm-sub-{idx}"),
                &format!("warm-msg-{idx}-0"),
            ));
            prompts_log.lock().unwrap().push(initial_prompt);
            let desktop = desktop_slot_task.lock().unwrap().clone();
            if let Some(desktop) = desktop {
                let _ = desktop
                    .execute_tool(&parent_chat, "desktop_windows", json!({}), None)
                    .await;
            }
            let _ = tx.send(AgentEvent::Done {
                status: DoneStatus::Completed,
                result: Some(format!("spawn-{idx}-turn-1")),
                error: None,
                session_id: None,
            });

            let mut turn = 1usize;
            loop {
                tokio::select! {
                    biased;
                    () = interrupt.cancelled() => {
                        cancels.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        break;
                    }
                    maybe = steering.recv() => {
                        let Some(msg) = maybe else { break; };
                        turn += 1;
                        prompts_log.lock().unwrap().push(msg.prompt);
                        let desktop = desktop_slot_task.lock().unwrap().clone();
                        if let Some(desktop) = desktop {
                            let _ = desktop
                                .execute_tool(&parent_chat, "desktop_windows", json!({}), None)
                                .await;
                        }
                        let _ = tx.send(AgentEvent::Done {
                            status: DoneStatus::Completed,
                            result: Some(format!("spawn-{idx}-turn-{turn}")),
                            error: None,
                            session_id: None,
                        });
                    }
                }
            }
        });
        Ok(support::channel_stream(rx))
    })
    .steering();

    let registry = Arc::new(HarnessRegistry::new());
    registry.register(Arc::new(parent_harness));
    registry.register(Arc::new(sub_harness));
    let core = Arc::new(
        EngineCore::assemble_with_desktop(
            dir.path(),
            registry,
            HarnessId::Mock,
            None,
            DesktopHostConfig::local_desktop()
                .with_backend(mock.clone())
                .with_host_pid(HOST_PID),
        )
        .unwrap(),
    );
    *desktop_slot.lock().unwrap() = Some(core.desktop.clone());

    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    let chat_id = "chat-warm-reuse";
    let make_cfg = |reasoning: ReasoningLevel| ChatConfig {
        harness: HarnessId::Mock,
        model: Some("mock-1".into()),
        reasoning: None,
        model_options: Default::default(),
        sandbox: SandboxLevel::WorkspaceWrite,
        computer_use: Some(ChatComputerUseConfig::dedicated(
            Some(HarnessId::Pi),
            "openai-codex/gpt-6.1-terra",
            Some(reasoning),
        )),
    };
    core.workspace
        .create_chat(
            chat_id,
            None,
            Some(&core.device_id),
            Some(make_cfg(ReasoningLevel::Low)),
            Some("/tmp/cu-warm".into()),
        )
        .unwrap();

    let launch_parent = || async {
        core.sessions
            .dispatch(
                chat_id,
                HarnessId::Mock,
                RunRequest {
                    prompt: "parent turn 1".into(),
                    cwd: "/tmp/cu-warm".into(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    model: Some("mock-1".into()),
                    reasoning: None,
                    model_options: Default::default(),
                    harness: Some(HarnessId::Mock),
                    resume: None,
                    auto_approve: false,
                    attachments: vec![],
                    pending_attachments: vec![],
                    worktree: None,
                },
                None,
            )
            .await
            .unwrap();
    };
    launch_parent().await;
    wait_for(
        || {
            core.sessions
                .watch_sessions()
                .borrow()
                .iter()
                .any(|s| s.chat_id == chat_id && s.status == SessionStatus::Working)
        },
        "parent turn 1 working",
    )
    .await;

    wait_for(
        || support::desktop_grant(chat_id).is_some(),
        "parent harness started",
    )
    .await;
    // 1. First desktop_run cold-spawns with default maxSteps == 25 and parks warm runner.
    let r1 = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_run",
        json!({ "goal": "First desktop goal" }),
    )
    .await
    .unwrap();
    assert!(!r1.is_error, "{r1:?}");
    let b1: Value = serde_json::from_str(&r1.text).unwrap();
    assert_eq!(b1["summary"], "spawn-1-turn-1");
    assert_eq!(b1["maxSteps"], 25, "default maxSteps must be raised to 25");
    assert_eq!(b1["timing"]["warmReused"], false);
    assert_eq!(spawn_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(core.desktop.has_warm_subrun(chat_id));

    // Completing parent turn releases active desktop lock while keeping warm runner parked.
    core.sessions
        .steer(chat_id, "__END_TURN__", None)
        .await
        .unwrap();
    wait_for(
        || core.desktop.active_lock_holder().is_none(),
        "lock released on parent turn completion",
    )
    .await;
    assert!(
        core.desktop.has_warm_subrun(chat_id),
        "warm sub-runner stays parked across parent turns"
    );
    assert_eq!(cancel_count.load(std::sync::atomic::Ordering::SeqCst), 0);

    // 2. Second desktop_run reuses the EXACT same parked warm sub-runner (zero second spawn!).
    let r2 = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_run",
        json!({ "goal": "Second desktop goal" }),
    )
    .await
    .unwrap();
    assert!(!r2.is_error, "{r2:?}");
    let b2: Value = serde_json::from_str(&r2.text).unwrap();
    assert_eq!(b2["summary"], "spawn-1-turn-2");
    assert_eq!(b2["timing"]["warmReused"], true);
    assert_eq!(spawn_count.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 3. Changing ChatConfig.computer_use via SetChatConfig RPC evicts warm runner -> Call 3 respawns.
    let _: Value = client
        .call_as(
            methods::MUTATE,
            json!({
                "op": "setChatConfig",
                "chatId": chat_id,
                "config": make_cfg(ReasoningLevel::Medium),
            }),
        )
        .await
        .unwrap();
    assert!(!core.desktop.has_warm_subrun(chat_id));
    wait_for(
        || cancel_count.load(std::sync::atomic::Ordering::SeqCst) == 1,
        "warm runner #1 cancelled on SetChatConfig",
    )
    .await;

    let r3 = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_run",
        json!({ "goal": "Third desktop goal after config change" }),
    )
    .await
    .unwrap();
    assert!(!r3.is_error, "{r3:?}");
    let b3: Value = serde_json::from_str(&r3.text).unwrap();
    assert_eq!(b3["summary"], "spawn-2-turn-1");
    assert_eq!(b3["timing"]["warmReused"], false);
    assert_eq!(spawn_count.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(core.desktop.has_warm_subrun(chat_id));

    // 4. StopDesktopControl immediately tears down warm sub-runner!
    let stop: StopDesktopControlReply = client
        .call_as(methods::STOP_DESKTOP_CONTROL, json!({ "chatId": chat_id }))
        .await
        .unwrap();
    assert!(stop.stopped);
    assert!(!core.desktop.has_warm_subrun(chat_id));
    wait_for(
        || cancel_count.load(std::sync::atomic::Ordering::SeqCst) == 2,
        "warm runner #2 cancelled on StopDesktopControl",
    )
    .await;

    // 5. Physical Esc tears down warm sub-runner immediately too!
    let r4 = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_run",
        json!({ "goal": "Fourth desktop goal before Esc" }),
    )
    .await
    .unwrap();
    assert!(!r4.is_error, "{r4:?}");
    assert!(core.desktop.has_warm_subrun(chat_id));
    assert!(mock.trigger_escape());
    wait_for(
        || {
            !core.desktop.has_warm_subrun(chat_id)
                && cancel_count.load(std::sync::atomic::Ordering::SeqCst) == 3
        },
        "warm runner #3 cancelled on physical Esc",
    )
    .await;

    wait_for(
        || !core.sessions.has_run(chat_id),
        "interrupted run retires",
    )
    .await;
    let stale = support::desktop_grant(chat_id);
    let expired = call_desktop_tool(&agent, chat_id, "desktop_run", json!({"goal":"expired"}))
        .await
        .unwrap();
    assert!(expired.is_error && expired.text.contains("live"));
    launch_parent().await;
    wait_for(
        || support::desktop_grant(chat_id) != stale,
        "fresh root grant",
    )
    .await;
    // 6. Idle TTL automatically tears down a parked warm sub-runner after timeout expires.
    core.desktop.configure(
        DesktopHostConfig::local_desktop()
            .with_backend(mock.clone())
            .with_host_pid(HOST_PID)
            .with_warm_subrun_idle_timeout(Duration::from_millis(60)),
    );
    let r5 = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_run",
        json!({ "goal": "Fifth desktop goal for TTL" }),
    )
    .await
    .unwrap();
    assert!(!r5.is_error, "{r5:?}");
    assert!(core.desktop.has_warm_subrun(chat_id));
    wait_for(
        || {
            !core.desktop.has_warm_subrun(chat_id)
                && cancel_count.load(std::sync::atomic::Ordering::SeqCst) == 4
        },
        "warm runner #4 auto-evicted after idle TTL",
    )
    .await;

    // 7. Disabling Computer Use in Settings immediately evicts parked warm sub-runner.
    core.desktop.configure(
        DesktopHostConfig::local_desktop()
            .with_backend(mock.clone())
            .with_host_pid(HOST_PID)
            .with_warm_subrun_idle_timeout(Duration::from_secs(60)),
    );
    let r6 = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_run",
        json!({ "goal": "Sixth desktop goal before SettingsDisabled" }),
    )
    .await
    .unwrap();
    assert!(!r6.is_error, "{r6:?}");
    assert!(core.desktop.has_warm_subrun(chat_id));
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: false,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!core.desktop.has_warm_subrun(chat_id));
    wait_for(
        || cancel_count.load(std::sync::atomic::Ordering::SeqCst) == 5,
        "warm runner #5 cancelled on SettingsDisabled",
    )
    .await;

    // 8. Dropping EngineCore / DesktopController without calling shutdown() tears down parked
    //    warm sub-runner immediately (proves zero Arc cycle via request_input closure).
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let r7 = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_run",
        json!({ "goal": "Seventh desktop goal before Drop" }),
    )
    .await
    .unwrap();
    assert!(!r7.is_error, "{r7:?}");
    assert!(core.desktop.has_warm_subrun(chat_id));
    assert_eq!(prompts_received.lock().unwrap().len(), 7);

    // Release external test clones so dropping `core` drops `DesktopInner` directly.
    *desktop_slot.lock().unwrap() = None;
    let weak_core = Arc::downgrade(&core);
    drop(client);
    drop(agent);
    drop(core);
    assert!(weak_core.upgrade().is_none(), "core itself must drop");
    wait_for(
        || cancel_count.load(std::sync::atomic::Ordering::SeqCst) == 6,
        "warm runner #6 cancelled immediately on DesktopController Drop without shutdown()",
    )
    .await;
}

#[tokio::test]
async fn desktop_mode_switch_injects_one_shot_system_reminder_without_polluting_visible_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let received_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let prompts_h = Arc::clone(&received_prompts);
    let harness = TestHarness::new(HarnessId::Pi, "ReminderPi", move |req, controls| {
        if controls.host.one_shot {
            let (tx, rx) = mpsc::unbounded_channel();
            let _ = tx.send(done_with(DoneStatus::Completed, None));
            return Ok(support::channel_stream(rx));
        }
        prompts_h.lock().unwrap().push(req.prompt.clone());
        let prompts_steer = Arc::clone(&prompts_h);
        let mut steering = controls.steering;
        let interrupt = controls.interrupt;
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let _ = tx.send(session_started(
                HarnessId::Pi,
                "pi-main",
                "/tmp/cu-rem",
                "rem-sess",
                "rem-msg-0",
            ));
            let _ = tx.send(done_with(DoneStatus::Completed, Some("ok")));
            let mut turn = 0usize;
            loop {
                tokio::select! {
                    biased;
                    () = interrupt.cancelled() => break,
                    maybe = steering.recv() => {
                        let Some(msg) = maybe else { break; };
                        turn += 1;
                        prompts_steer.lock().unwrap().push(msg.prompt);
                        let _ = tx.send(AgentEvent::Steered {
                            assistant_message_id: Some(format!("rem-msg-{turn}")),
                            next_assistant_message_id: None,
                        });
                        let _ = tx.send(done_with(DoneStatus::Completed, Some("ok")));
                    }
                }
            }
        });
        Ok(support::channel_stream(rx))
    })
    .steering();

    let registry = Arc::new(HarnessRegistry::new());
    registry.register(Arc::new(harness));
    let core = Arc::new(
        EngineCore::assemble_with_desktop(
            dir.path(),
            registry,
            HarnessId::Pi,
            None,
            DesktopHostConfig::local_desktop()
                .with_backend(mock)
                .with_host_pid(HOST_PID),
        )
        .unwrap(),
    );
    core.sessions.set_max_parked_sessions(8);
    let client = memory_client(core.rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    let chat_id = "chat-mode-reminder";
    let base_cfg = |computer_use: Option<ChatComputerUseConfig>| ChatConfig {
        harness: HarnessId::Pi,
        model: Some("pi-main".into()),
        reasoning: None,
        model_options: Default::default(),
        sandbox: SandboxLevel::WorkspaceWrite,
        computer_use,
    };
    core.workspace
        .create_chat(
            chat_id,
            None,
            Some(&core.device_id),
            Some(base_cfg(None)),
            Some("/tmp/cu-rem".into()),
        )
        .unwrap();

    let send_turn = |core: Arc<EngineCore>, prompt: &'static str| async move {
        let (_replay, mut sub) = core.sessions.subscribe(chat_id, 0).unwrap();
        core.sessions
            .dispatch(
                chat_id,
                HarnessId::Pi,
                RunRequest {
                    prompt: prompt.into(),
                    cwd: "/tmp/cu-rem".into(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    model: Some("pi-main".into()),
                    reasoning: None,
                    model_options: Default::default(),
                    harness: Some(HarnessId::Pi),
                    resume: None,
                    auto_approve: false,
                    attachments: vec![],
                    pending_attachments: vec![],
                    worktree: None,
                },
                None,
            )
            .await
            .unwrap();
        loop {
            let je = tokio::time::timeout(Duration::from_secs(5), sub.recv())
                .await
                .expect("turn done timeout")
                .expect("broadcast");
            if matches!(je.event, AgentEvent::Done { .. }) {
                break;
            }
        }
        wait_for(
            || {
                core.sessions
                    .watch_sessions()
                    .borrow()
                    .iter()
                    .any(|s| s.chat_id == chat_id && s.status == SessionStatus::Idle)
            },
            "session parks idle",
        )
        .await;
    };

    // Turn 1 (Direct): no reminder.
    send_turn(Arc::clone(&core), "turn-1").await;

    // Switch Direct -> DelegatedRun: Turn 2 gets one-shot delegated-mode <system-reminder>.
    core.workspace
        .set_chat_config(
            chat_id,
            &base_cfg(Some(ChatComputerUseConfig::dedicated(
                Some(HarnessId::Pi),
                "openai-codex/gpt-6.1-terra",
                None,
            ))),
        )
        .unwrap();
    send_turn(Arc::clone(&core), "turn-2").await;

    // Turn 3 (still DelegatedRun): NO repeated reminder.
    send_turn(Arc::clone(&core), "turn-3").await;

    // Switch DelegatedRun -> Direct: Turn 4 gets direct-mode <system-reminder>.
    core.workspace
        .set_chat_config(chat_id, &base_cfg(None))
        .unwrap();
    send_turn(Arc::clone(&core), "turn-4").await;

    // Switch Direct -> Off: Turn 5 gets turned-off <system-reminder>.
    core.workspace
        .set_chat_config(chat_id, &base_cfg(Some(ChatComputerUseConfig::disabled())))
        .unwrap();
    send_turn(Arc::clone(&core), "turn-5").await;

    let got = received_prompts.lock().unwrap().clone();
    assert_eq!(got.len(), 5, "{got:?}");
    assert_eq!(got[0], "turn-1");
    assert!(
        got[1].starts_with("<system-reminder>")
            && got[1].contains("delegated mode")
            && got[1].contains("desktop_run")
            && got[1].ends_with("turn-2"),
        "Direct -> DelegatedRun must inject reminder: {}",
        got[1]
    );
    assert_eq!(got[2], "turn-3", "reminder must be one-shot");
    assert!(
        got[3].starts_with("<system-reminder>")
            && got[3].contains("direct mode")
            && got[3].contains("desktop_run is no longer available")
            && got[3].ends_with("turn-4"),
        "DelegatedRun -> Direct must inject reminder: {}",
        got[3]
    );
    assert!(
        got[4].starts_with("<system-reminder>")
            && got[4].contains("turned off")
            && got[4].ends_with("turn-5"),
        "Direct -> Off must inject reminder: {}",
        got[4]
    );

    // Persisted user transcript entries must stay completely clean (no <system-reminder> leaked!).
    let doc_handle = core.doc_host.open(chat_id).unwrap();
    let user_texts: Vec<String> = doc_handle
        .doc()
        .read_entries()
        .unwrap()
        .into_iter()
        .filter(|e| e.role == cypher_doc::MessageRole::User)
        .filter_map(|e| {
            e.parts.into_iter().find_map(|p| match p {
                cypher_doc::MessagePart::Text { text, .. } => Some(text),
                _ => None,
            })
        })
        .collect();
    assert_eq!(
        user_texts,
        vec!["turn-1", "turn-2", "turn-3", "turn-4", "turn-5"]
    );

    core.shutdown().await;
}

#[tokio::test]
async fn desktop_act_trailing_wait_skips_redundant_smart_settle_initial_sleep() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-wait-settle"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-wait-settle",
        "Wait Settle Chat",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();
    start_live_turn(
        &core,
        "chat-wait-settle",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-wait-settle"],
    )
    .await;
    let approver = spawn_auto_approver(
        Arc::clone(&core),
        "chat-wait-settle",
        COMPUTER_USE_APPROVE_OPTION,
    );

    assert!(
        !call_desktop_tool(&agent, "chat-wait-settle", "desktop_screenshot", json!({}))
            .await
            .unwrap()
            .is_error
    );
    let focus = call_desktop_tool(
        &agent,
        "chat-wait-settle",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!focus.is_error);

    // 1. Batch ending with explicit Wait(120ms >= SMART_SETTLE_INITIAL_WAIT_MS=100ms):
    // Smart Settle must skip the 100ms initial sleep and probe immediately (< 60ms after wait ends).
    let act_done_at = Arc::new(Mutex::new(None::<std::time::Instant>));
    let first_probe_delay_ms = Arc::new(Mutex::new(None::<u64>));
    let act_done_for_hook = Arc::clone(&act_done_at);
    let delay_for_hook = Arc::clone(&first_probe_delay_ms);
    mock.clear_frame_signatures();
    mock.set_frame_signature_hook(Some(Arc::new(move |probe_idx| {
        if probe_idx == 0 {
            return Some(FrameSignature::uniform(1, 20).with_display_id(1));
        }
        if probe_idx == 1
            && let Some(done_at) = *act_done_for_hook.lock().unwrap()
        {
            *delay_for_hook.lock().unwrap() = Some(done_at.elapsed().as_millis() as u64);
        }
        Some(FrameSignature::uniform(2, 180).with_display_id(1))
    })));
    let act_done_for_action = Arc::clone(&act_done_at);
    mock.set_action_hook(Some(Arc::new(move |_| {
        // Record when the action before trailing Wait finishes; trailing Wait(120ms) runs right after.
        *act_done_for_action.lock().unwrap() =
            Some(std::time::Instant::now() + Duration::from_millis(120));
    })));

    let res_with_wait = call_desktop_tool(
        &agent,
        "chat-wait-settle",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "maxSettleMs": 800,
            "actions": [
                { "type": "click", "x": 150, "y": 460 },
                { "type": "wait", "durationMs": 120 }
            ]
        }),
    )
    .await
    .unwrap();
    assert!(!res_with_wait.is_error, "{res_with_wait:?}");
    let body_wait: Value = serde_json::from_str(&res_with_wait.text).unwrap();
    assert_eq!(body_wait["timing"]["settleMode"], "smart_settled");
    let delay_after_wait = first_probe_delay_ms
        .lock()
        .unwrap()
        .expect("recorded first post-action probe delay");
    assert!(
        delay_after_wait < 60,
        "trailing Wait(120ms) must skip 100ms initial Smart Settle sleep, but first probe waited {delay_after_wait}ms"
    );

    // 2. Batch WITHOUT trailing Wait: Smart Settle MUST keep the 100ms initial sleep (>= 80ms).
    *act_done_at.lock().unwrap() = None;
    *first_probe_delay_ms.lock().unwrap() = None;
    let act_done_for_hook2 = Arc::clone(&act_done_at);
    let delay_for_hook2 = Arc::clone(&first_probe_delay_ms);
    mock.clear_frame_signatures();
    mock.set_frame_signature_hook(Some(Arc::new(move |probe_idx| {
        if probe_idx == 0 {
            return Some(FrameSignature::uniform(10, 20).with_display_id(1));
        }
        if probe_idx == 1
            && let Some(done_at) = *act_done_for_hook2.lock().unwrap()
        {
            *delay_for_hook2.lock().unwrap() = Some(done_at.elapsed().as_millis() as u64);
        }
        Some(FrameSignature::uniform(11, 200).with_display_id(1))
    })));
    let act_done_for_action2 = Arc::clone(&act_done_at);
    mock.set_action_hook(Some(Arc::new(move |_| {
        *act_done_for_action2.lock().unwrap() = Some(std::time::Instant::now());
    })));

    let res_no_wait = call_desktop_tool(
        &agent,
        "chat-wait-settle",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "maxSettleMs": 800,
            "actions": [
                { "type": "click", "x": 150, "y": 460 }
            ]
        }),
    )
    .await
    .unwrap();
    assert!(!res_no_wait.is_error, "{res_no_wait:?}");
    let body_no_wait: Value = serde_json::from_str(&res_no_wait.text).unwrap();
    assert_eq!(body_no_wait["timing"]["settleMode"], "smart_settled");
    let delay_without_wait = first_probe_delay_ms
        .lock()
        .unwrap()
        .expect("recorded first post-action probe delay");
    assert!(
        delay_without_wait >= 80,
        "batch without trailing Wait must run ~100ms initial Smart Settle wait, got {delay_without_wait}ms"
    );

    mock.set_action_hook(None);
    mock.clear_frame_signatures();
    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn desktop_run_returns_inline_image_only_on_limit_reached_aborted_or_error() {
    #[derive(Clone, Copy)]
    enum Mode {
        CleanSuccess,
        BlindDispatch,
        ObservedDispatch,
        InvalidAction,
        LimitReached,
        Aborted,
        SubRunnerError,
        NoDone,
        EmptyError,
        Contradictory,
    }

    for (label, mode) in [
        ("clean", Mode::CleanSuccess),
        ("blind-dispatch", Mode::BlindDispatch),
        ("observed-dispatch", Mode::ObservedDispatch),
        ("invalid-action", Mode::InvalidAction),
        ("limit", Mode::LimitReached),
        ("abort", Mode::Aborted),
        ("error", Mode::SubRunnerError),
        ("closed", Mode::NoDone),
        ("errored-without-message", Mode::EmptyError),
        ("completed-with-error", Mode::Contradictory),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mock = build_mock_backend();
        let desktop_slot: Arc<Mutex<Option<DesktopController>>> = Arc::new(Mutex::new(None));

        let (parent_tx, parent_rx) = mpsc::unbounded_channel();
        let parent_rx_slot = Arc::new(Mutex::new(Some(parent_rx)));
        let parent_harness = TestHarness::new(HarnessId::Mock, "ParentMock", move |_req, ctrl| {
            if !ctrl.host.one_shot
                && let Some(rx) = parent_rx_slot.lock().unwrap().take()
            {
                Ok(support::channel_stream(rx))
            } else {
                support::script(vec![done_with(DoneStatus::Completed, None)])
            }
        });

        let sub_desktop = Arc::clone(&desktop_slot);
        let sub_harness = TestHarness::new(HarnessId::Pi, "SubRunner", move |req, controls| {
            let desktop = sub_desktop.lock().unwrap().clone().unwrap();
            let parent_chat = controls.host.chat_id.clone().unwrap();
            let (tx, rx) = mpsc::unbounded_channel();
            tokio::spawn(async move {
                let _ = tx.send(session_started(
                    HarnessId::Pi,
                    req.model.as_deref().unwrap_or("fast"),
                    &req.cwd,
                    "sub-img",
                    "sub-img-msg",
                ));
                // Step 1: capture screenshot so `last_screenshot` is populated in every mode.
                let shot = desktop
                    .execute_tool(
                        &parent_chat,
                        "desktop_screenshot",
                        json!({ "windowId": WIN_SAFARI }),
                        Some("s1".into()),
                    )
                    .await
                    .expect("screenshot");
                assert!(!shot.is_error, "{shot:?}");

                match mode {
                    Mode::CleanSuccess => {
                        let _ = tx.send(done_with(DoneStatus::Completed, Some("All done.")));
                    }
                    Mode::BlindDispatch | Mode::ObservedDispatch | Mode::InvalidAction => {
                        let invalid = matches!(mode, Mode::InvalidAction);
                        let action = if invalid {
                            json!({"type":"click","x":170,"y":500,"modifiers":["cmd"]})
                        } else {
                            json!({"type":"hotkey","key":"return"})
                        };
                        let sent = desktop
                            .execute_tool(
                                &parent_chat,
                                "desktop_act",
                                json!({"action":action,"screenshotAfter":false}),
                                Some("s2".into()),
                            )
                            .await;
                        assert_eq!(sent.is_err(), invalid);
                        if matches!(mode, Mode::ObservedDispatch) {
                            desktop
                                .execute_tool(
                                    &parent_chat,
                                    "desktop_inspect_ui",
                                    json!({"windowId":WIN_SAFARI}),
                                    Some("s3".into()),
                                )
                                .await
                                .unwrap();
                        }
                        let _ = tx.send(done_with(DoneStatus::Completed, Some("Claimed success.")));
                    }
                    Mode::LimitReached => {
                        // maxSteps == 1 so 2nd call hits step limit cleanly.
                        let err = desktop
                            .execute_tool(
                                &parent_chat,
                                "desktop_windows",
                                json!({}),
                                Some("s2".into()),
                            )
                            .await
                            .unwrap_err();
                        assert!(err.to_string().contains("step limit"));
                        let _ = tx.send(done_with(DoneStatus::Completed, Some("Hit limit.")));
                    }
                    Mode::Aborted => {
                        let _ = tx.send(done_with(DoneStatus::Interrupted, Some("Aborted.")));
                    }
                    Mode::NoDone => {}
                    Mode::EmptyError => {
                        let _ = tx.send(done_with(DoneStatus::Errored, None));
                    }
                    Mode::Contradictory => {
                        let _ = tx.send(AgentEvent::Done {
                            status: DoneStatus::Completed,
                            result: Some("not a success".into()),
                            error: Some("failed".into()),
                            session_id: None,
                        });
                    }
                    Mode::SubRunnerError => {
                        let _ = tx.send(AgentEvent::Done {
                            status: DoneStatus::Errored,
                            result: None,
                            error: Some("subrunner boom".into()),
                            session_id: None,
                        });
                    }
                }
            });
            Ok(support::channel_stream(rx))
        });

        let registry = Arc::new(HarnessRegistry::new());
        registry.register(Arc::new(parent_harness));
        registry.register(Arc::new(sub_harness));
        let core = Arc::new(
            EngineCore::assemble_with_desktop(
                dir.path(),
                registry,
                HarnessId::Mock,
                None,
                DesktopHostConfig::local_desktop()
                    .with_backend(mock)
                    .with_host_pid(HOST_PID),
            )
            .unwrap(),
        );
        *desktop_slot.lock().unwrap() = Some(core.desktop.clone());

        let client = memory_client(core.rpc_service());
        let agent = memory_client(core.agent_rpc_service());
        client
            .set_computer_use_settings(&ComputerUseSettings {
                enabled: true,
                ..Default::default()
            })
            .await
            .unwrap();

        let chat_id = format!("chat-img-{label}");
        core.workspace
            .create_chat(
                &chat_id,
                None,
                Some(&core.device_id),
                Some(ChatConfig {
                    harness: HarnessId::Mock,
                    model: Some("mock-1".into()),
                    reasoning: None,
                    model_options: Default::default(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    computer_use: Some(ChatComputerUseConfig::dedicated(
                        Some(HarnessId::Pi),
                        "fast-actor",
                        None,
                    )),
                }),
                Some("/tmp/cu-img".into()),
            )
            .unwrap();
        start_live_turn(&core, &chat_id, SandboxLevel::WorkspaceWrite, &parent_tx).await;
        let approver =
            spawn_auto_approver(Arc::clone(&core), &chat_id, COMPUTER_USE_APPROVE_OPTION);

        let reply = call_desktop_tool(
            &agent,
            &chat_id,
            "desktop_run",
            json!({ "goal": "Check window", "maxSteps": if matches!(mode,
                Mode::BlindDispatch|Mode::ObservedDispatch|Mode::InvalidAction) {3} else {1} }),
        )
        .await
        .unwrap();
        let body: Value = serde_json::from_str(&reply.text).unwrap();
        let final_path = body["finalScreenshotPath"]
            .as_str()
            .unwrap_or_else(|| panic!("{label}: expected finalScreenshotPath in {body}"));
        assert!(
            scratch_file(&core, final_path).is_file(),
            "{label}: screenshot must exist on disk"
        );

        match mode {
            Mode::CleanSuccess | Mode::ObservedDispatch => {
                assert!(!reply.is_error);
                assert!(
                    reply.images.is_empty(),
                    "clean completion must omit inline parent image"
                );
            }
            Mode::LimitReached
            | Mode::BlindDispatch
            | Mode::InvalidAction
            | Mode::Aborted
            | Mode::SubRunnerError
            | Mode::EmptyError
            | Mode::NoDone
            | Mode::Contradictory => {
                assert!(reply.is_error);
                assert_eq!(body["completed"], false);
                if matches!(mode, Mode::BlindDispatch | Mode::InvalidAction) {
                    assert!(!reply.text.contains("Claimed success."));
                    assert_eq!(body["steps"], 2);
                }
                assert_eq!(
                    reply.images.len(),
                    1,
                    "{label}: recovery path must return inline parent image"
                );
                let disk_bytes = std::fs::read(scratch_file(&core, final_path)).unwrap();
                let inline_bytes = BASE64_STANDARD.decode(&reply.images[0].data).unwrap();
                assert_eq!(inline_bytes, disk_bytes);
            }
        }

        approver.abort();
        let _ = parent_tx.send(done_with(DoneStatus::Completed, None));
        core.shutdown().await;
    }
}

#[tokio::test]
async fn desktop_windows_observe_open_app_and_focus_direct_and_subrunner_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    mock.register_installed_app(MockInstalledApp::new(
        "Safari",
        Some("com.apple.Safari".into()),
        SAFARI_PID,
    ));
    let desktop_slot: Arc<Mutex<Option<DesktopController>>> = Arc::new(Mutex::new(None));
    let sub_results: Arc<Mutex<Vec<(String, DesktopToolReply)>>> = Arc::new(Mutex::new(Vec::new()));

    let (parent_tx, parent_rx) = mpsc::unbounded_channel();
    let parent_rx_slot = Arc::new(Mutex::new(Some(parent_rx)));
    let parent_harness = TestHarness::new(HarnessId::Mock, "ParentMock", move |_req, ctrl| {
        if !ctrl.host.one_shot
            && let Some(rx) = parent_rx_slot.lock().unwrap().take()
        {
            Ok(support::channel_stream(rx))
        } else {
            support::script(vec![done_with(DoneStatus::Completed, None)])
        }
    });

    let sub_desktop = Arc::clone(&desktop_slot);
    let sub_out = Arc::clone(&sub_results);
    let sub_harness = TestHarness::new(HarnessId::Pi, "ObserveSubRunner", move |req, controls| {
        let desktop = sub_desktop.lock().unwrap().clone().unwrap();
        let parent_chat = controls.host.chat_id.clone().unwrap();
        let results = Arc::clone(&sub_out);
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let _ = tx.send(session_started(
                HarnessId::Pi,
                req.model.as_deref().unwrap_or("fast"),
                &req.cwd,
                "sub-obs",
                "sub-obs-msg",
            ));
            // 1. Omitted `observe` inside DesktopSubRunner defaults to true on open_app.
            let open_auto = desktop
                .execute_tool(
                    &parent_chat,
                    "desktop_windows",
                    json!({ "action": "open_app", "appName": "Safari" }),
                    Some("o1".into()),
                )
                .await
                .unwrap();
            results
                .lock()
                .unwrap()
                .push(("open_auto".into(), open_auto));

            // 2. Explicit `observe: false` inside DesktopSubRunner skips observation.
            let focus_off = desktop
                .execute_tool(
                    &parent_chat,
                    "desktop_windows",
                    json!({ "action": "focus", "windowId": WIN_SAFARI, "observe": false }),
                    Some("o2".into()),
                )
                .await
                .unwrap();
            results
                .lock()
                .unwrap()
                .push(("focus_off".into(), focus_off));

            let _ = tx.send(done_with(DoneStatus::Completed, Some("Observed.")));
        });
        Ok(support::channel_stream(rx))
    });

    let registry = Arc::new(HarnessRegistry::new());
    registry.register(Arc::new(parent_harness));
    registry.register(Arc::new(sub_harness));
    let core = Arc::new(
        EngineCore::assemble_with_desktop(
            dir.path(),
            registry,
            HarnessId::Mock,
            None,
            DesktopHostConfig::local_desktop()
                .with_backend(mock.clone())
                .with_host_pid(HOST_PID),
        )
        .unwrap(),
    );
    *desktop_slot.lock().unwrap() = Some(core.desktop.clone());

    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    let chat_id = "chat-observe";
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
                computer_use: Some(ChatComputerUseConfig::dedicated(
                    Some(HarnessId::Pi),
                    "fast-actor",
                    None,
                )),
            }),
            Some("/tmp/cu-obs".into()),
        )
        .unwrap();
    start_live_turn(&core, chat_id, SandboxLevel::WorkspaceWrite, &parent_tx).await;
    let approver = spawn_auto_approver(Arc::clone(&core), chat_id, COMPUTER_USE_APPROVE_OPTION);

    let forbidden = call_desktop_tool(&agent, chat_id, "desktop_windows", json!({}))
        .await
        .unwrap();
    assert!(forbidden.is_error && forbidden.text.contains("correct mode"));
    assert!(core.desktop.active_lock_holder().is_none());
    // Exercise the trusted controller seam independently of the delegated agent socket.
    let direct_default = core
        .desktop
        .execute_tool(
            chat_id,
            "desktop_windows",
            json!({ "action": "focus", "windowId": WIN_SAFARI }),
            None,
        )
        .await
        .unwrap();
    assert!(!direct_default.is_error);
    assert!(direct_default.images.is_empty());
    let default_json: Value = serde_json::from_str(&direct_default.text).unwrap();
    assert!(default_json.get("screenshot").is_none());
    assert!(default_json.get("outline").is_none());

    // Direct mode: explicit `observe: true` on open_app returns JPEG screenshot + AX outline + updates refs & coord space.
    let direct_obs = core
        .desktop
        .execute_tool(
            chat_id,
            "desktop_windows",
            json!({ "action": "open_app", "appName": "Safari", "observe": true }),
            None,
        )
        .await
        .unwrap();
    assert!(!direct_obs.is_error, "{direct_obs:?}");
    assert_eq!(direct_obs.images.len(), 1);
    assert_eq!(direct_obs.images[0].mime_type, "image/jpeg");
    let obs_json: Value = serde_json::from_str(&direct_obs.text).unwrap();
    assert!(obs_json["generation"].as_u64().unwrap_or(0) > 0);
    assert!(
        obs_json["outline"]
            .as_str()
            .unwrap_or("")
            .contains("AXButton")
    );
    assert!(obs_json["screenshot"]["screenshotPath"].is_string());
    assert!(core.desktop.active_coordinate_space(chat_id).is_some());
    assert!(core.desktop.active_ref_generation(chat_id).unwrap_or(0) > 0);

    // Best-effort guarantee: if Screen Recording is denied, `open_app(observe: true)` STILL succeeds with AX outline only!
    mock.set_tcc_status(TccStatus {
        accessibility: true,
        screen_recording: false,
        macos_supported: true,
    });
    let partial_obs = core
        .desktop
        .execute_tool(
            chat_id,
            "desktop_windows",
            json!({ "action": "focus", "windowId": WIN_SAFARI, "observe": true }),
            None,
        )
        .await
        .unwrap();
    assert!(
        !partial_obs.is_error,
        "observe failure must never fail focus: {partial_obs:?}"
    );
    assert!(partial_obs.images.is_empty());
    assert!(core.desktop.active_coordinate_space(chat_id).is_none());
    let partial_json: Value = serde_json::from_str(&partial_obs.text).unwrap();
    assert!(partial_json.get("screenshot").is_none());
    assert!(
        partial_json["outline"]
            .as_str()
            .unwrap_or("")
            .contains("AXButton")
    );

    // Restore full TCC and verify DesktopSubRunner automatic default (`observe` omitted => true, `observe: false` => skipped).
    mock.set_tcc_status(TccStatus {
        accessibility: true,
        screen_recording: true,
        macos_supported: true,
    });
    let run_reply = call_desktop_tool(
        &agent,
        chat_id,
        "desktop_run",
        json!({ "goal": "Open Safari and inspect", "app": "Safari", "maxSteps": 5 }),
    )
    .await
    .unwrap();
    assert!(!run_reply.is_error, "{run_reply:?}");
    let run_json: Value = serde_json::from_str(&run_reply.text).unwrap();
    // Screenshot captured by open_app's automatic observe also populated finalScreenshotPath!
    assert!(run_json["finalScreenshotPath"].is_string());

    let captured = sub_results.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].0, "open_auto");
    assert_eq!(captured[0].1.images.len(), 1);
    let auto_json: Value = serde_json::from_str(&captured[0].1.text).unwrap();
    assert!(auto_json["screenshot"]["screenshotPath"].is_string());
    assert!(
        auto_json["outline"]
            .as_str()
            .unwrap_or("")
            .contains("AXButton")
    );

    assert_eq!(captured[1].0, "focus_off");
    assert!(captured[1].1.images.is_empty());
    let off_json: Value = serde_json::from_str(&captured[1].1.text).unwrap();
    assert!(off_json.get("screenshot").is_none());
    assert!(off_json.get("outline").is_none());

    approver.abort();
    let _ = parent_tx.send(done_with(DoneStatus::Completed, None));
    core.shutdown().await;
}

#[tokio::test]
async fn desktop_act_ax_menu_aliases_security_auto_refocus_and_read_only_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-menu", "chat-menu-ro"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-menu",
        "Menu Chat",
        SandboxLevel::WorkspaceWrite,
    );
    create_chat(
        &core,
        "chat-menu-ro",
        "Menu RO Chat",
        SandboxLevel::ReadOnly,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // Read-only session blocks desktop_act(ax_menu).
    start_live_turn(
        &core,
        "chat-menu-ro",
        SandboxLevel::ReadOnly,
        &senders["chat-menu-ro"],
    )
    .await;
    let ro = call_desktop_tool(
        &agent,
        "chat-menu-ro",
        "desktop_act",
        json!({ "action": { "type": "ax_menu", "path": ["Format", "Bulleted List"] } }),
    )
    .await
    .unwrap();
    assert!(ro.is_error);
    assert!(ro.text.contains("read-only"));

    // Interactive workspace-write session: test path / menuPath / menu aliases and auto-refocus when Cypher is frontmost.
    start_live_turn(
        &core,
        "chat-menu",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-menu"],
    )
    .await;
    let approver = spawn_auto_approver(Arc::clone(&core), "chat-menu", COMPUTER_USE_APPROVE_OPTION);

    // Focus & approve Safari first.
    let focus = call_desktop_tool(
        &agent,
        "chat-menu",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!focus.is_error);

    // Simulate Cypher stealing focus right before ax_menu -> must cooperatively auto-refocus Safari!
    let mut windows = sample_windows();
    for w in &mut windows {
        w.is_focused = w.window_id == WIN_SELF;
    }
    mock.set_windows(windows.clone());

    let res = call_desktop_tool(
        &agent,
        "chat-menu",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "actions": [
                { "type": "ax_menu", "path": ["Format", "Bulleted List"] },
                { "type": "ax_menu", "menuPath": ["Edit", "Copy"] },
                { "type": "ax_menu", "menu": ["File", "New"] }
            ]
        }),
    )
    .await
    .unwrap();
    assert!(!res.is_error, "ax_menu batch should succeed: {res:?}");
    let body: Value = serde_json::from_str(&res.text).unwrap();
    assert!(body["timing"]["axMs"].is_u64());
    assert_eq!(body["deliveryRoute"], "background_ax");
    let targets = mock.recorded_action_targets();
    assert_eq!(targets.len(), 3);
    for t in &targets {
        assert_eq!(
            t.as_ref().map(|x| x.pid),
            Some(SAFARI_PID),
            "background ax_menu must pass explicit bound target PID"
        );
    }
    let recorded = mock.recorded_actions();
    assert_eq!(
        recorded,
        vec![
            DesktopAction::AxMenu {
                path: vec!["Format".into(), "Bulleted List".into()],
            },
            DesktopAction::AxMenu {
                path: vec!["Edit".into(), "Copy".into()],
            },
            DesktopAction::AxMenu {
                path: vec!["File".into(), "New".into()],
            },
        ]
    );

    // In foreground mode (or unbound), if a blocked sensitive app (1Password) is frontmost,
    // ax_menu MUST be hard-blocked!
    for w in &mut windows {
        w.is_focused = w.window_id == WIN_ONEPASS;
    }
    mock.set_windows(windows);
    let blocked = call_desktop_tool(
        &agent,
        "chat-menu",
        "desktop_act",
        json!({
            "focusMode": "foreground",
            "screenshotAfter": false,
            "action": { "type": "ax_menu", "path": ["Edit", "Copy"] }
        }),
    )
    .await
    .unwrap();
    assert!(blocked.is_error);
    assert!(
        blocked.text.contains("1password") || blocked.text.contains("blocked"),
        "expected blocked app refusal: {}",
        blocked.text
    );

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn session_wide_allow_all_non_sensitive_apps_skips_reprompt_while_enforcing_hard_invariants()
{
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    mock.register_installed_app(MockInstalledApp::new(
        "Notes",
        Some("com.apple.Notes".into()),
        NOTES_PID,
    ));
    mock.register_installed_app(MockInstalledApp::new(
        "1Password",
        Some("com.1password.1password".into()),
        ONEPASS_PID,
    ));
    mock.register_installed_app(MockInstalledApp::new(
        "SecretWallet",
        Some("com.example.SecretWallet".into()),
        EXTRA_BLOCKED_PID,
    ));
    let (harness, senders) = multi_chat_feed_harness(&["chat-all-apps", "chat-all-apps-ro"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-all-apps",
        "All Apps Chat",
        SandboxLevel::WorkspaceWrite,
    );
    create_chat(
        &core,
        "chat-all-apps-ro",
        "All Apps RO Chat",
        SandboxLevel::ReadOnly,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            blocked_bundle_ids: vec!["com.example.SecretWallet".into()],
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-all-apps",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-all-apps"],
    )
    .await;

    let (_replay, mut sub) = core.sessions.subscribe("chat-all-apps", 0).unwrap();
    let prompt_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let prompt_count_bg = Arc::clone(&prompt_count);
    let core_bg = Arc::clone(&core);
    let first_approver = tokio::spawn(async move {
        // Answer the FIRST app prompt (Safari) with "Allow all non-sensitive apps (this session)".
        let q = answer_next_approval(
            &core_bg,
            "chat-all-apps",
            &mut sub,
            COMPUTER_USE_APPROVE_ALL_APPS_OPTION,
        )
        .await;
        assert!(q.question.contains("Safari"));
        prompt_count_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        // Next prompt MUST be the explicit full-display screenshot prompt (deny it to verify it wasn't bypassed).
        let q_disp = answer_next_approval(
            &core_bg,
            "chat-all-apps",
            &mut sub,
            COMPUTER_USE_DENY_OPTION,
        )
        .await;
        assert!(q_disp.id.starts_with("computer-use-display-"));
        prompt_count_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });

    // 1. Touch Safari -> prompts once -> user approves all non-sensitive apps for this session.
    let s1 = call_desktop_tool(
        &agent,
        "chat-all-apps",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!s1.is_error, "{s1:?}");
    assert_eq!(prompt_count.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 2. Switch to Notes (open_app, focus, inspect_ui, window screenshot, act) -> ZERO extra prompts!
    for (tool, args) in [
        (
            "desktop_windows",
            json!({ "action": "open_app", "appName": "Notes" }),
        ),
        (
            "desktop_windows",
            json!({ "action": "focus", "windowId": WIN_NOTES }),
        ),
        ("desktop_inspect_ui", json!({ "windowId": WIN_NOTES })),
        ("desktop_screenshot", json!({ "windowId": WIN_NOTES })),
        (
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                "screenshotAfter": false,
                "action": { "type": "type_text", "text": "hello notes" }
            }),
        ),
    ] {
        let rep = call_desktop_tool(&agent, "chat-all-apps", tool, args)
            .await
            .unwrap();
        assert!(
            !rep.is_error,
            "Notes {tool} should succeed without prompt: {rep:?}"
        );
    }
    assert_eq!(
        prompt_count.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "switching to a second normal app must not re-prompt"
    );

    // 3. Hard invariant: SelfBlocked (Cypher PID) is STILL strictly blocked!
    let self_focus = call_desktop_tool(
        &agent,
        "chat-all-apps",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_SELF }),
    )
    .await
    .unwrap();
    assert!(self_focus.is_error);
    assert!(self_focus.text.contains("blocked") || self_focus.text.contains("not found"));

    let self_open = call_desktop_tool(
        &agent,
        "chat-all-apps",
        "desktop_windows",
        json!({ "action": "open_app", "bundleId": "ai.mvp-lab.cypher" }),
    )
    .await
    .unwrap();
    assert!(self_open.is_error);
    assert!(self_open.text.contains("blocked"));

    // 4. Hard invariant: built-in & user-configured blockedBundleIds are STILL strictly blocked!
    for (label, wid, bid) in [
        ("1Password", WIN_ONEPASS, "com.1password.1password"),
        (
            "SecretWallet",
            WIN_EXTRA_BLOCKED,
            "com.example.SecretWallet",
        ),
    ] {
        let f = call_desktop_tool(
            &agent,
            "chat-all-apps",
            "desktop_windows",
            json!({ "action": "focus", "windowId": wid }),
        )
        .await
        .unwrap();
        assert!(f.is_error, "{label} focus must stay blocked");

        let o = call_desktop_tool(
            &agent,
            "chat-all-apps",
            "desktop_windows",
            json!({ "action": "open_app", "bundleId": bid }),
        )
        .await
        .unwrap();
        assert!(o.is_error, "{label} open_app must stay blocked");
    }

    // 5. Hard invariant: full-display screenshot STILL requires explicit DisplayCapture approval!
    let disp = call_desktop_tool(&agent, "chat-all-apps", "desktop_screenshot", json!({}))
        .await
        .unwrap();
    assert!(
        disp.is_error && disp.text.contains("User denied"),
        "display capture must still prompt explicitly and honor denial: {disp:?}"
    );
    first_approver.await.unwrap();
    assert_eq!(prompt_count.load(std::sync::atomic::Ordering::SeqCst), 2);

    // Release chat-all-apps's single-session lock before verifying the ReadOnly session invariant.
    let _ = client.stop_desktop_control(Some("chat-all-apps")).await;

    // 6. Hard invariant: ReadOnly session STILL blocks mutating actions even after approving all apps on inspect!
    start_live_turn(
        &core,
        "chat-all-apps-ro",
        SandboxLevel::ReadOnly,
        &senders["chat-all-apps-ro"],
    )
    .await;
    let ro_approver = spawn_auto_approver(
        Arc::clone(&core),
        "chat-all-apps-ro",
        COMPUTER_USE_APPROVE_ALL_APPS_OPTION,
    );
    let ro_inspect = call_desktop_tool(
        &agent,
        "chat-all-apps-ro",
        "desktop_inspect_ui",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!ro_inspect.is_error);
    let ro_act = call_desktop_tool(
        &agent,
        "chat-all-apps-ro",
        "desktop_act",
        json!({ "action": { "type": "type_text", "text": "blocked" } }),
    )
    .await
    .unwrap();
    assert!(ro_act.is_error && ro_act.text.contains("read-only"));
    let ro_focus = call_desktop_tool(
        &agent,
        "chat-all-apps-ro",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_NOTES }),
    )
    .await
    .unwrap();
    assert!(ro_focus.is_error && ro_focus.text.contains("read-only"));

    ro_approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn v2_occluded_background_control_routing_preflight_smart_settle_and_security() {
    const DECOY_PID: u32 = 6_100;
    const WIN_DECOY: u32 = 610;
    const CHROME_PID: u32 = 6_200;
    const WIN_CHROME: u32 = 620;

    // Decoy sits directly IN FRONT of and fully occludes Notes (identical screen rect)!
    let occluded_rect = Rect::new(100.0, 100.0, 700.0, 500.0);
    let decoy_win = WindowInfo {
        surface: None,
        window_id: WIN_DECOY,
        pid: DECOY_PID,
        app_name: "DecoyFront".into(),
        bundle_id: Some("com.example.DecoyFront".into()),
        title: "Decoy Front Window".into(),
        bounds: occluded_rect,
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: true,
        layer: 0,
    };
    let bg_notes = WindowInfo {
        surface: None,
        window_id: WIN_NOTES,
        pid: NOTES_PID,
        app_name: "Notes".into(),
        bundle_id: Some("com.apple.Notes".into()),
        title: "Background Notes".into(),
        bounds: occluded_rect,
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: false,
        layer: 0,
    };
    let bg_chrome = WindowInfo {
        surface: None,
        window_id: WIN_CHROME,
        pid: CHROME_PID,
        app_name: "Google Chrome".into(),
        bundle_id: Some("com.google.Chrome".into()),
        title: "Background Chrome".into(),
        bounds: occluded_rect,
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: false,
        layer: 0,
    };
    let self_win = WindowInfo {
        surface: None,
        window_id: WIN_SELF,
        pid: HOST_PID,
        app_name: "Cypher".into(),
        bundle_id: Some("ai.mvp-lab.cypher".into()),
        title: "Cypher".into(),
        bounds: Rect::new(900.0, 100.0, 400.0, 400.0),
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: false,
        layer: 0,
    };
    let onepass_win = WindowInfo {
        surface: None,
        window_id: WIN_ONEPASS,
        pid: ONEPASS_PID,
        app_name: "1Password".into(),
        bundle_id: Some("com.1password.1password".into()),
        title: "1Password".into(),
        bounds: Rect::new(900.0, 520.0, 300.0, 200.0),
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: false,
        layer: 0,
    };

    let dir = tempfile::tempdir().unwrap();
    let mock = Arc::new(
        MockDesktopBackend::new()
            .with_windows(vec![
                decoy_win.clone(),
                bg_notes.clone(),
                bg_chrome.clone(),
                self_win,
                onepass_win,
            ])
            .with_ui_tree(
                WIN_NOTES,
                UiNode::new("AXWindow")
                    .with_title("Background Notes")
                    .with_children(vec![
                        UiNode::new("AXButton")
                            .with_title("Submit")
                            .with_actions(["AXPress"]),
                    ]),
            ),
    );
    mock.register_installed_app(MockInstalledApp::new(
        "Notes",
        Some("com.apple.Notes".into()),
        NOTES_PID,
    ));
    mock.register_installed_app(MockInstalledApp::new(
        "Google Chrome",
        Some("com.google.Chrome".into()),
        CHROME_PID,
    ));

    let (harness, senders) = multi_chat_feed_harness(&["chat-v2-bg"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-v2-bg",
        "V2 Background",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-v2-bg",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-v2-bg"],
    )
    .await;
    let approver =
        spawn_auto_approver(Arc::clone(&core), "chat-v2-bg", COMPUTER_USE_APPROVE_OPTION);

    // 1. open_app defaults to activate=false (background attach) and observes occluded Notes
    //    while keeping DecoyFront as the frontmost window.
    let open = call_desktop_tool(
        &agent,
        "chat-v2-bg",
        "desktop_windows",
        json!({ "action": "open_app", "appName": "Notes", "observe": true }),
    )
    .await
    .unwrap();
    assert!(!open.is_error, "{open:?}");
    let open_json: Value = serde_json::from_str(&open.text).unwrap();
    assert_eq!(open_json["activated"], false);
    assert_eq!(open_json["window"]["windowId"], WIN_NOTES);
    assert_eq!(mock.frontmost_pid().unwrap(), Some(DECOY_PID));
    assert_eq!(mock.recorded_open_app_activates(), vec![false]);

    // 2. desktop_inspect_ui without windowId inspects the bound background window (Notes),
    //    NOT the frontmost DecoyFront window!
    let inspect = call_desktop_tool(&agent, "chat-v2-bg", "desktop_inspect_ui", json!({}))
        .await
        .unwrap();
    assert!(!inspect.is_error, "{inspect:?}");
    let inspect_json: Value = serde_json::from_str(&inspect.text).unwrap();
    assert_eq!(inspect_json["windowId"], WIN_NOTES);
    assert!(inspect_json["outline"].as_str().unwrap().contains("Submit"));

    // 3. Background click + type_text inside occluded Notes bounds passes preflight WITHOUT
    //    getting blocked/warned by DecoyFront, delivers via `background_pid`, uses bounded
    //    background_delay (not a stability guarantee),
    //    and keeps DecoyFront frontmost!
    let act_start = std::time::Instant::now();
    let bg_act = call_desktop_tool(
        &agent,
        "chat-v2-bg",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "maxSettleMs": 3500,
            "actions": [
                { "type": "click", "x": 300.0, "y": 250.0 },
                { "type": "type_text", "text": "Hello background" }
            ]
        }),
    )
    .await
    .unwrap();
    let bg_elapsed = act_start.elapsed();
    assert!(!bg_act.is_error, "{bg_act:?}");
    let bg_json: Value = serde_json::from_str(&bg_act.text).unwrap();
    assert_eq!(bg_json["deliveryRoute"], "background_pid");
    assert!(
        bg_json.get("clickWarning").is_none(),
        "PID-targeted background click inside bound window must not emit clickWarning: {bg_json}"
    );
    assert_eq!(bg_json["timing"]["settleMode"], "background_delay");
    assert!(
        bg_elapsed < Duration::from_millis(1200),
        "background settle must stay bounded instead of stalling for maxSettleMs=3500 (took {bg_elapsed:?})"
    );
    assert_eq!(mock.frontmost_pid().unwrap(), Some(DECOY_PID));

    // Verify both actions targeted Notes PID in background mode.
    let targets = mock.recorded_action_targets();
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].as_ref().map(|t| t.pid), Some(NOTES_PID));
    assert_eq!(targets[1].as_ref().map(|t| t.pid), Some(NOTES_PID));

    // 4. Background ax_menu targets bound Notes PID (`background_ax`) without stealing focus.
    let bg_menu = call_desktop_tool(
        &agent,
        "chat-v2-bg",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "action": { "type": "ax_menu", "path": ["Actions", "Mark Verified"] }
        }),
    )
    .await
    .unwrap();
    assert!(!bg_menu.is_error, "{bg_menu:?}");
    let bg_menu_json: Value = serde_json::from_str(&bg_menu.text).unwrap();
    assert_eq!(bg_menu_json["deliveryRoute"], "background_ax");
    assert_eq!(mock.frontmost_pid().unwrap(), Some(DECOY_PID));
    assert_eq!(
        mock.recorded_action_targets()
            .last()
            .unwrap()
            .as_ref()
            .map(|t| t.pid),
        Some(NOTES_PID)
    );

    let before = mock.recorded_actions();
    let self_click = call_desktop_tool(
        &agent,
        "chat-v2-bg",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "action": { "type": "click", "x": 1000.0, "y": 200.0 }
        }),
    )
    .await
    .unwrap();
    assert!(
        self_click.is_error && self_click.text.contains("outside bound window"),
        "off-window click onto Cypher must still be SelfBlocked: {self_click:?}"
    );
    let op_click = call_desktop_tool(
        &agent,
        "chat-v2-bg",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "action": { "type": "click", "x": 1000.0, "y": 600.0 }
        }),
    )
    .await
    .unwrap();
    assert!(
        op_click.is_error && op_click.text.contains("outside bound window"),
        "off-window click onto 1Password must still be AppBlocked: {op_click:?}"
    );

    // 6. Switching to a Chromium-family background window releases prior bg focus and
    //    rejects first-mouse clicks without foreground fallback.
    let open_chrome = call_desktop_tool(
        &agent,
        "chat-v2-bg",
        "desktop_windows",
        json!({ "action": "open_app", "bundleId": "com.google.Chrome" }),
    )
    .await
    .unwrap();
    assert!(!open_chrome.is_error, "{open_chrome:?}");
    assert!(
        mock.bg_focus_release_count() >= 1,
        "switching target window should release prior background synthetic focus"
    );

    let chrome_click = call_desktop_tool(
        &agent,
        "chat-v2-bg",
        "desktop_act",
        json!({
            "coordinateSpace": "screen",
            "screenshotAfter": false,
            "action": { "type": "click", "x": 300.0, "y": 250.0 }
        }),
    )
    .await
    .unwrap();
    assert!(
        chrome_click.is_error && chrome_click.text.contains("first-mouse"),
        "{chrome_click:?}"
    );
    assert_eq!(mock.recorded_actions(), before);
    assert_eq!(mock.frontmost_pid().unwrap(), Some(DECOY_PID));

    // 7. Releasing desktop lock invokes `release_background_focus`.
    let releases_before = mock.bg_focus_release_count();
    client
        .stop_desktop_control(Some("chat-v2-bg"))
        .await
        .unwrap();
    assert!(
        mock.bg_focus_release_count() > releases_before,
        "lock teardown must call release_background_focus"
    );

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn v3_three_tier_fallback_on_focus_unconfirmed_and_background_only_guard() {
    use cypher_proto::{CU_ALLOW_SESSION_ACK, CU_BACKGROUND_OPTION};

    // 1. Under normal local session authorization (`CU_ALLOW_SESSION_ACK`):
    //    Tier 1 (AX) -> Tier 2 (bg window events) -> Tier 3 (auto system fallback when
    //    bg click reports `focus_confirmed == Some(false)`).
    let mock = build_mock_backend();
    let (_dir, desktop) = isolated_controller(mock.clone());
    desktop.set_approval_bridge(Some(Arc::new(|_, qs| {
        let q = &qs[0];
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(vec![UserInputAnswer {
            question_id: q.id.clone(),
            labels: vec![CU_ALLOW_SESSION_ACK.into()],
        }])
        .unwrap();
        Ok(rx)
    })));
    // Keep Safari behind Notes so Tier 2 runs in the background and Tier 3 must activate.
    let mut wins = sample_windows();
    for w in &mut wins {
        w.is_focused = w.window_id == WIN_NOTES;
    }
    mock.set_windows(wins);

    let inspected = desktop
        .execute_tool(
            "cu-v3-tiers",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_SAFARI }),
            None,
        )
        .await
        .unwrap();
    let ax_gen = serde_json::from_str::<Value>(&inspected.text).unwrap()["generation"]
        .as_u64()
        .unwrap();

    // Tier 1: AX press succeeds in background with zero system events.
    let tier1 = desktop
        .execute_tool(
            "cu-v3-tiers",
            "desktop_act",
            json!({
                "expectedGeneration": ax_gen,
                "action": { "type": "ax_press", "refId": "e1" },
                "settleMs": 0
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!tier1.is_error, "{tier1:?}");
    let t1_json: Value = serde_json::from_str(&tier1.text).unwrap();
    assert_eq!(t1_json["deliveryRoute"], "background_ax");
    assert!(mock.sink.lock().unwrap().events.is_empty());

    // Tier 2: Background click with confirmed focus stays on `background_pid` without activating.
    mock.set_bg_click_focus_confirmed(Some(true));
    let tier2 = desktop
        .execute_tool(
            "cu-v3-tiers",
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                "action": { "type": "click", "x": 150.0, "y": 470.0 },
                "settleMs": 0
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!tier2.is_error, "{tier2:?}");
    let t2_json: Value = serde_json::from_str(&tier2.text).unwrap();
    assert_eq!(t2_json["deliveryRoute"], "background_pid");
    assert_eq!(mock.sink.lock().unwrap().activations, 0);
    assert!(mock.sink.lock().unwrap().events.is_empty());

    // Tier 2 -> Tier 3 seamless escalation: when bg click reports `focus_confirmed == Some(false)`,
    // automatically activates and executes system click in the SAME step with is_error=false!
    mock.set_bg_click_focus_confirmed(Some(false));
    let tier3 = desktop
        .execute_tool(
            "cu-v3-tiers",
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                "action": { "type": "click", "x": 150.0, "y": 470.0 },
                "settleMs": 0
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!tier3.is_error, "{tier3:?}");
    let t3_json: Value = serde_json::from_str(&tier3.text).unwrap();
    assert_eq!(t3_json["deliveryRoute"], "system_input");
    assert_eq!(mock.sink.lock().unwrap().activations, 1);
    assert_eq!(mock.sink.lock().unwrap().events.len(), 2);
    desktop.shutdown();

    // 2. Under `Background only`: strictly forbids activation & system mouse/keyboard input
    //    even when `focus_confirmed == Some(false)`.
    let mock_bg = build_mock_backend();
    let mut wins_bg = sample_windows();
    for w in &mut wins_bg {
        w.is_focused = w.window_id == WIN_NOTES;
    }
    mock_bg.set_windows(wins_bg);
    mock_bg.set_bg_click_focus_confirmed(Some(false));
    let (_dir_bg, desktop_bg) = isolated_controller(mock_bg.clone());
    desktop_bg.set_approval_bridge(Some(Arc::new(|_, qs| {
        let q = &qs[0];
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(vec![UserInputAnswer {
            question_id: q.id.clone(),
            labels: vec![CU_BACKGROUND_OPTION.into()],
        }])
        .unwrap();
        Ok(rx)
    })));
    desktop_bg
        .execute_tool(
            "cu-v3-bg-only",
            "desktop_screenshot",
            json!({ "windowId": WIN_SAFARI }),
            None,
        )
        .await
        .unwrap();
    let bg_click = desktop_bg
        .execute_tool(
            "cu-v3-bg-only",
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                "actions": [
                    { "type": "click", "x": 150.0, "y": 470.0 },
                    { "type": "type_text", "text": "must-not-run-unfocused" }
                ],
                "settleMs": 0
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!bg_click.is_error, "{bg_click:?}");
    let bg_json: Value = serde_json::from_str(&bg_click.text).unwrap();
    assert_eq!(bg_json["deliveryRoute"], "background_pid");
    // Stopped before dependent typing after unconfirmed bg click, and NEVER activated or sent system events.
    assert_eq!(bg_json["completed"].as_array().unwrap().len(), 1);
    assert_eq!(mock_bg.sink.lock().unwrap().activations, 0);
    assert!(mock_bg.sink.lock().unwrap().events.is_empty());
    // Explicit foreground mode and focus window are strictly refused under Background only.
    assert!(
        desktop_bg
            .execute_tool(
                "cu-v3-bg-only",
                "desktop_act",
                json!({ "focusMode": "foreground", "action": { "type": "hotkey", "spec": "return" } }),
                None,
            )
            .await
            .is_err()
    );
    assert!(
        desktop_bg
            .execute_tool(
                "cu-v3-bg-only",
                "desktop_windows",
                json!({ "action": "focus", "windowId": WIN_SAFARI }),
                None,
            )
            .await
            .is_err()
    );
    desktop_bg.shutdown();
}

#[tokio::test]
async fn v3_short_action_batches_across_tier2_and_tier3_without_generation_barriers() {
    use cypher_proto::CU_ALLOW_SESSION_ACK;

    let mock = build_mock_backend();
    mock.sink.lock().unwrap().visual = true;
    let (_dir, desktop) = isolated_controller(mock.clone());
    desktop.set_approval_bridge(Some(Arc::new(|_, qs| {
        let q = &qs[0];
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(vec![UserInputAnswer {
            question_id: q.id.clone(),
            labels: vec![CU_ALLOW_SESSION_ACK.into()],
        }])
        .unwrap();
        Ok(rx)
    })));

    desktop
        .execute_tool(
            "cu-v3-batch",
            "desktop_screenshot",
            json!({ "windowId": WIN_SAFARI }),
            None,
        )
        .await
        .unwrap();

    // Batch 1: [click, type_text, hotkey(Return)] — succeeds in ONE call with NO expectedGeneration!
    let b1 = desktop
        .execute_tool(
            "cu-v3-batch",
            "desktop_act",
            json!({
                "actions": [
                    { "type": "click", "x": 100, "y": 100 },
                    { "type": "type_text", "text": "Golden Gate Bridge" },
                    { "type": "hotkey", "spec": "return" }
                ],
                "settleMs": 0
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!b1.is_error, "{b1:?}");
    let b1_json: Value = serde_json::from_str(&b1.text).unwrap();
    assert_eq!(b1_json["deliveryRoute"], "system_input");
    assert_eq!(b1_json["completed"].as_array().unwrap().len(), 3);

    // Batch 2: [click, hotkey(Cmd+A), type_text] — reuses active binding immediately without re-inspecting!
    let b2 = desktop
        .execute_tool(
            "cu-v3-batch",
            "desktop_act",
            json!({
                "actions": [
                    { "type": "click", "x": 100, "y": 100 },
                    { "type": "hotkey", "spec": "cmd+a" },
                    { "type": "type_text", "text": "Cupertino" }
                ],
                "settleMs": 0
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!b2.is_error, "{b2:?}");
    let b2_json: Value = serde_json::from_str(&b2.text).unwrap();
    assert_eq!(b2_json["completed"].as_array().unwrap().len(), 3);
    assert!(
        mock.sink.lock().unwrap().events.len() >= 10,
        "all Tier 3 batch events dispatched"
    );

    // Ordinary AX ref actions auto-validate against the latest active generation when
    // expectedGeneration is omitted, while an explicitly wrong expectedGeneration still fails!
    let ins = desktop
        .execute_tool(
            "cu-v3-batch",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_SAFARI }),
            None,
        )
        .await
        .unwrap();
    let ax_gen = serde_json::from_str::<Value>(&ins.text).unwrap()["generation"]
        .as_u64()
        .unwrap();
    assert!(
        desktop
            .execute_tool(
                "cu-v3-batch",
                "desktop_act",
                json!({
                    "expectedGeneration": ax_gen + 1,
                    "action": { "type": "ax_press", "refId": "e1" },
                    "settleMs": 0
                }),
                None,
            )
            .await
            .is_err(),
        "AX ref action with wrong expectedGeneration must fail"
    );
    let ax_omitted_ok = desktop
        .execute_tool(
            "cu-v3-batch",
            "desktop_act",
            json!({
                "action": { "type": "ax_press", "refId": "e1" },
                "screenshotAfter": true,
                "settleMs": 0
            }),
            None,
        )
        .await
        .expect("ordinary AX ref omitting expectedGeneration must auto-validate against latest generation");
    assert!(!ax_omitted_ok.is_error, "{ax_omitted_ok:?}");
    let ax_gen2 = serde_json::from_str::<Value>(&ax_omitted_ok.text).unwrap()["generation"]
        .as_u64()
        .expect("post-action AX refresh should return fresh generation");
    let ax_ok = desktop
        .execute_tool(
            "cu-v3-batch",
            "desktop_act",
            json!({
                "expectedGeneration": ax_gen2,
                "action": { "type": "ax_press", "refId": "e1" },
                "settleMs": 0
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!ax_ok.is_error, "{ax_ok:?}");
    desktop.shutdown();
}

#[tokio::test]
async fn v3_open_app_multi_window_preferred_binding_and_natural_activation() {
    let mock = build_mock_backend();
    let (_dir, desktop) = isolated_controller(mock.clone());
    let mut primary = sample_windows()
        .into_iter()
        .find(|w| w.window_id == WIN_NOTES)
        .unwrap();
    primary.is_focused = false;
    primary.title = "Notes — Main".into();

    let mut secondary = primary.clone();
    secondary.window_id = WIN_NOTES + 500;
    secondary.title = "Notes — Active Draft".into();
    secondary.is_focused = true;

    // Order primary before secondary in z-order while secondary is focused:
    // preferred_window_id picks secondary, and open_app honestly reports activated=true without erroring.
    mock.set_windows(vec![primary.clone(), secondary.clone()]);
    let reply = desktop
        .execute_tool(
            "cu-v3-open",
            "desktop_windows",
            json!({ "action": "open_app", "appName": "Notes", "observe": true }),
            None,
        )
        .await
        .unwrap();
    assert!(!reply.is_error, "{reply:?}");
    let body: Value = serde_json::from_str(&reply.text).unwrap();
    assert_eq!(body["windowStatus"], "bound");
    assert_eq!(body["activated"], true);
    assert_eq!(body["window"]["windowId"], secondary.window_id);
    assert_eq!(body["window"]["title"], "Notes — Active Draft");
    let visible_ids: Vec<u64> = serde_json::from_value(body["visibleWindowIds"].clone()).unwrap();
    assert_eq!(
        visible_ids,
        vec![primary.window_id as u64, secondary.window_id as u64]
    );
    let titles: Vec<&str> = body["windows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["title"].as_str())
        .collect();
    assert_eq!(titles, vec!["Notes — Main", "Notes — Active Draft"]);
    assert_eq!(reply.images.len(), 1);
    desktop.shutdown();
}

#[tokio::test]
async fn v3_session_approvals_persist_across_user_turns_and_clear_on_stop_esc_disable() {
    use cypher_proto::CU_ALLOW_SESSION_ACK;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    mock.sink.lock().unwrap().visual = true;

    // Multi-turn controllable harness: each turn mints a fresh feed sender so we can run
    // multiple consecutive user turns (different run_ids) on the same chat!
    let turn_txs: Arc<Mutex<std::collections::HashMap<String, mpsc::UnboundedSender<AgentEvent>>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    let turn_txs_for_harness = Arc::clone(&turn_txs);
    let harness = TestHarness::new(HarnessId::Mock, "MultiTurnMock", move |req, ctrl| {
        if ctrl.host.one_shot {
            return support::script(vec![done_with(DoneStatus::Completed, None)]);
        }
        let chat_id = ctrl
            .host
            .chat_id
            .clone()
            .unwrap_or_else(|| req.prompt.trim_start_matches("turn-").to_string());
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(session_started(
            HarnessId::Mock,
            "mock-1",
            "/tmp/cu-test",
            &format!("sess-{chat_id}"),
            &format!("msg-{chat_id}"),
        ))
        .unwrap();
        turn_txs_for_harness.lock().unwrap().insert(chat_id, tx);
        Ok(support::channel_stream(rx))
    });
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-persist-a",
        "Persist A",
        SandboxLevel::WorkspaceWrite,
    );
    create_chat(
        &core,
        "chat-persist-b",
        "Persist B",
        SandboxLevel::WorkspaceWrite,
    );

    let start_turn = |chat_id: &'static str| {
        let core = Arc::clone(&core);
        let turn_txs = Arc::clone(&turn_txs);
        async move {
            turn_txs.lock().unwrap().remove(chat_id);
            core.sessions
                .dispatch(
                    chat_id,
                    HarnessId::Mock,
                    RunRequest {
                        prompt: format!("turn-{chat_id}"),
                        cwd: "/tmp/cu-test".into(),
                        sandbox: SandboxLevel::WorkspaceWrite,
                        model: Some("mock-1".into()),
                        reasoning: None,
                        model_options: Default::default(),
                        harness: Some(HarnessId::Mock),
                        resume: None,
                        auto_approve: false,
                        attachments: vec![],
                        pending_attachments: vec![],
                        worktree: None,
                    },
                    None,
                )
                .await
                .unwrap();
            wait_for(
                || {
                    turn_txs.lock().unwrap().contains_key(chat_id)
                        && support::desktop_grant(chat_id).is_some()
                        && core.sessions.has_run(chat_id)
                        && core
                            .sessions
                            .watch_sessions()
                            .borrow()
                            .iter()
                            .any(|s| s.chat_id == chat_id && s.status == SessionStatus::Working)
                },
                "multi-turn run becomes active",
            )
            .await;
            turn_txs.lock().unwrap().remove(chat_id).unwrap()
        }
    };

    let prompt_count_a = Arc::new(AtomicUsize::new(0));
    let prompt_count_b = Arc::new(AtomicUsize::new(0));
    let pca = Arc::clone(&prompt_count_a);
    let pcb = Arc::clone(&prompt_count_b);
    core.desktop
        .set_approval_bridge(Some(Arc::new(move |chat, qs| {
            if chat == "chat-persist-a" {
                pca.fetch_add(1, Ordering::SeqCst);
            } else if chat == "chat-persist-b" {
                pcb.fetch_add(1, Ordering::SeqCst);
            }
            let q = &qs[0];
            let (tx, rx) = tokio::sync::oneshot::channel();
            tx.send(vec![UserInputAnswer {
                question_id: q.id.clone(),
                labels: vec![CU_ALLOW_SESSION_ACK.into()],
            }])
            .unwrap();
            Ok(rx)
        })));

    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // Turn 1 on Chat A: approve Safari once (with system input).
    let tx_a1 = start_turn("chat-persist-a").await;
    let shot1 = call_desktop_tool(
        &agent,
        "chat-persist-a",
        "desktop_screenshot",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!shot1.is_error, "{shot1:?}");
    assert_eq!(prompt_count_a.load(Ordering::SeqCst), 1);

    // End Turn 1 cleanly (TurnCompleted), then start Turn 2 on Chat A (new run_id!).
    tx_a1.send(done_with(DoneStatus::Completed, None)).unwrap();
    wait_for(
        || !core.sessions.has_run("chat-persist-a"),
        "turn 1 finished",
    )
    .await;
    let tx_a2 = start_turn("chat-persist-a").await;

    // Turn 2 on Chat A: ZERO extra prompts AND system input approval persists across the turn boundary!
    let shot2 = call_desktop_tool(
        &agent,
        "chat-persist-a",
        "desktop_screenshot",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!shot2.is_error, "{shot2:?}");
    let act2 = call_desktop_tool(
        &agent,
        "chat-persist-a",
        "desktop_act",
        json!({ "action": { "type": "click", "x": 100, "y": 100 }, "settleMs": 0 }),
    )
    .await
    .unwrap();
    assert!(!act2.is_error, "{act2:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&act2.text).unwrap()["deliveryRoute"],
        "system_input"
    );
    assert_eq!(
        prompt_count_a.load(Ordering::SeqCst),
        1,
        "SessionApprovals must persist across user turns in the same session"
    );

    // Release Chat A lock via TurnCompleted so Chat B can run — Chat B MUST prompt independently (session isolation).
    tx_a2.send(done_with(DoneStatus::Completed, None)).unwrap();
    wait_for(
        || !core.sessions.has_run("chat-persist-a"),
        "turn 2 finished",
    )
    .await;
    let tx_b1 = start_turn("chat-persist-b").await;
    let shot_b = call_desktop_tool(
        &agent,
        "chat-persist-b",
        "desktop_screenshot",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(!shot_b.is_error, "{shot_b:?}");
    assert_eq!(prompt_count_b.load(Ordering::SeqCst), 1);
    tx_b1.send(done_with(DoneStatus::Completed, None)).unwrap();
    wait_for(
        || !core.sessions.has_run("chat-persist-b"),
        "chat B finished",
    )
    .await;

    // Back to Chat A Turn 3: STILL approved (count still 1). Then explicit Stop clears approvals -> count becomes 2.
    let tx_a3 = start_turn("chat-persist-a").await;
    assert!(
        !call_desktop_tool(
            &agent,
            "chat-persist-a",
            "desktop_screenshot",
            json!({ "windowId": WIN_SAFARI }),
        )
        .await
        .unwrap()
        .is_error
    );
    assert_eq!(prompt_count_a.load(Ordering::SeqCst), 1);

    client
        .stop_desktop_control(Some("chat-persist-a"))
        .await
        .unwrap();
    assert!(
        !call_desktop_tool(
            &agent,
            "chat-persist-a",
            "desktop_screenshot",
            json!({ "windowId": WIN_SAFARI }),
        )
        .await
        .unwrap()
        .is_error
    );
    assert_eq!(
        prompt_count_a.load(Ordering::SeqCst),
        2,
        "explicit Stop must clear session approvals"
    );

    // Physical Esc clears approvals -> next turn prompts again (count becomes 3).
    assert!(mock.trigger_escape());
    wait_for(
        || !core.sessions.has_run("chat-persist-a"),
        "Esc interrupted turn 3",
    )
    .await;
    drop(tx_a3);
    let tx_a4 = start_turn("chat-persist-a").await;
    assert!(
        !call_desktop_tool(
            &agent,
            "chat-persist-a",
            "desktop_screenshot",
            json!({ "windowId": WIN_SAFARI }),
        )
        .await
        .unwrap()
        .is_error
    );
    assert_eq!(
        prompt_count_a.load(Ordering::SeqCst),
        3,
        "physical Esc must clear session approvals"
    );

    // Disabling & re-enabling Computer Use clears approvals -> count becomes 4.
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: false,
            ..Default::default()
        })
        .await
        .unwrap();
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        !call_desktop_tool(
            &agent,
            "chat-persist-a",
            "desktop_screenshot",
            json!({ "windowId": WIN_SAFARI }),
        )
        .await
        .unwrap()
        .is_error
    );
    assert_eq!(
        prompt_count_a.load(Ordering::SeqCst),
        4,
        "disabling Computer Use must clear session approvals"
    );

    tx_a4.send(done_with(DoneStatus::Completed, None)).unwrap();
    core.shutdown().await;
}

#[tokio::test]
async fn v3_remote_and_forwarded_commands_cannot_approve_system_input_or_present_pause_window() {
    use cypher_doc::{SessionCommandEntry, SessionCommandPayload, SessionCommandStatus};
    use cypher_proto::{
        CU_ALLOW_ALL_ACK, CU_ALLOW_ALL_OPTION, CU_ALLOW_SESSION_ACK, CU_ALLOW_SESSION_OPTION,
    };

    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-remote-guard"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-remote-guard",
        "Remote Guard",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();
    start_live_turn(
        &core,
        "chat-remote-guard",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-remote-guard"],
    )
    .await;

    // PresentDesktopPauseWindow rejects when no matching pause is active or invalid requestId.
    assert!(
        client
            .present_desktop_pause_window("chat-remote-guard", "not-a-resume-id")
            .await
            .is_err()
    );
    let no_pause = client
        .present_desktop_pause_window("chat-remote-guard", "computer-use-resume-missing")
        .await
        .unwrap();
    assert!(!no_pause.presented);

    // Remote, routine-authored, and forwarded commands cannot submit any v3 system-input approval.
    let (_replay, mut sub) = core.sessions.subscribe("chat-remote-guard", 0).unwrap();
    let (reply, ()) = tokio::join!(
        call_desktop_tool(
            &agent,
            "chat-remote-guard",
            "desktop_screenshot",
            json!({ "windowId": WIN_SAFARI }),
        ),
        async {
            let (req_id, q) = loop {
                let je = tokio::time::timeout(Duration::from_secs(3), sub.recv())
                    .await
                    .unwrap()
                    .unwrap();
                if let AgentEvent::InputRequested {
                    request_id,
                    questions,
                } = je.event
                {
                    break (request_id, questions.into_iter().next().unwrap());
                }
            };
            let handle = core.doc_host.open("chat-remote-guard").unwrap();
            let now = chrono::Utc::now().timestamp_millis();
            for (idx, (issued_by, author, forwarded, label)) in [
                ("remote-phone", None, None, CU_ALLOW_SESSION_ACK),
                ("remote-phone", None, None, CU_ALLOW_ALL_ACK),
                ("remote-phone", None, None, CU_ALLOW_SESSION_OPTION),
                ("remote-phone", None, None, CU_ALLOW_ALL_OPTION),
                (
                    core.device_id.as_str(),
                    Some("routine"),
                    None,
                    CU_ALLOW_SESSION_ACK,
                ),
                (
                    core.device_id.as_str(),
                    None,
                    Some("peer-chat"),
                    CU_ALLOW_ALL_ACK,
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let cmd_id = format!("reject-{idx}");
                handle
                    .doc()
                    .queue_command(&SessionCommandEntry {
                        id: cmd_id.clone(),
                        payload: SessionCommandPayload::RespondInput {
                            request_id: req_id.clone(),
                            answers: vec![UserInputAnswer {
                                question_id: q.id.clone(),
                                labels: vec![label.into()],
                            }],
                        },
                        issued_by: issued_by.into(),
                        issued_at: now,
                        based_on: None,
                        expires_at: None,
                        status: SessionCommandStatus::Pending,
                        resolution: None,
                        sent_at: Some(now),
                        dismissed: false,
                        author: author.map(str::to_owned),
                        forwarded_from: forwarded.map(|chat_id| cypher_doc::ForwardedFrom {
                            chat_id: chat_id.to_owned(),
                            command_id: "fwd-cmd".into(),
                        }),
                    })
                    .unwrap();
                core.doc_host.drain_commands(&handle).await;
                let status = handle
                    .doc()
                    .read_commands()
                    .unwrap()
                    .into_iter()
                    .find(|c| c.id == cmd_id)
                    .unwrap()
                    .status;
                assert_eq!(
                    status,
                    SessionCommandStatus::Rejected,
                    "attempt {idx} ({label}) must be rejected"
                );
            }
            // Finally approve locally so the call completes cleanly.
            handle
                .doc()
                .queue_command(&SessionCommandEntry {
                    id: "local-ok".into(),
                    payload: SessionCommandPayload::RespondInput {
                        request_id: req_id.clone(),
                        answers: vec![UserInputAnswer {
                            question_id: q.id.clone(),
                            labels: vec![CU_ALLOW_SESSION_ACK.into()],
                        }],
                    },
                    issued_by: core.device_id.clone(),
                    issued_at: now,
                    based_on: None,
                    expires_at: None,
                    status: SessionCommandStatus::Pending,
                    resolution: None,
                    sent_at: Some(now),
                    dismissed: false,
                    author: None,
                    forwarded_from: None,
                })
                .unwrap();
            core.doc_host.drain_commands(&handle).await;
        }
    );
    assert!(!reply.unwrap().is_error);
    senders["chat-remote-guard"]
        .send(done_with(DoneStatus::Completed, None))
        .unwrap();
    core.shutdown().await;
}

#[tokio::test]
async fn v3_runner_goal_verified_and_transient_recovery_preserves_final_summary() {
    use cypher_proto::CU_ALLOW_SESSION_ACK;

    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    // Safari starts unfocused + geometry changes on first activation, then user is active once,
    // then click succeeds cleanly.
    let mut wins = sample_windows();
    for w in &mut wins {
        w.is_focused = w.window_id == WIN_NOTES;
    }
    mock.set_windows(wins);
    mock.sink.lock().unwrap().visual = true;
    mock.sink.lock().unwrap().activate_geometry_changes = true;

    let agent_slot: Arc<Mutex<Option<Arc<RpcClient>>>> = Arc::new(Mutex::new(None));
    let (parent_tx, parent_rx) = mpsc::unbounded_channel();
    let parent_rx_slot = Arc::new(Mutex::new(Some(parent_rx)));
    let parent_harness = TestHarness::new(HarnessId::Mock, "ParentV3", move |_req, ctrl| {
        if !ctrl.host.one_shot
            && let Some(rx) = parent_rx_slot.lock().unwrap().take()
        {
            Ok(support::channel_stream(rx))
        } else {
            support::script(vec![done_with(DoneStatus::Completed, None)])
        }
    });

    let sub_agent = Arc::clone(&agent_slot);
    let sub_mock = mock.clone();
    let sub_harness = TestHarness::new(HarnessId::Pi, "SubV3", move |req, controls| {
        let agent = sub_agent.lock().unwrap().clone().unwrap();
        let mock = sub_mock.clone();
        let parent_chat = controls.host.chat_id.clone().unwrap();
        let token = controls
            .host
            .desktop_grant
            .as_ref()
            .unwrap()
            .expose_to_driver()
            .to_owned();
        let is_zero_step = req.prompt.contains("zero-step");
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let _ = tx.send(session_started(
                HarnessId::Pi,
                "fast",
                &req.cwd,
                "sub-v3",
                "sub-v3-msg",
            ));
            if is_zero_step {
                let _ = tx.send(AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: Some("Done without touching desktop.".into()),
                    error: None,
                    session_id: None,
                });
                return;
            }
            let call = |tool: &str, args: Value, id: &str| {
                agent.call_as::<DesktopToolReply>(
                    methods::DESKTOP_TOOL,
                    json!({
                        "chatId": parent_chat,
                        "tool": tool,
                        "args": args,
                        "desktopGrant": token,
                        "toolCallId": id
                    }),
                )
            };
            // Step 1: initial screenshot.
            let s1 = call(
                "desktop_screenshot",
                json!({ "windowId": WIN_SAFARI }),
                "s1",
            )
            .await
            .unwrap();
            assert!(!s1.is_error, "{s1:?}");
            // Step 2: activation geometry change -> not_sent_reobserve (must NOT count as refusal!).
            let reobs = call(
                "desktop_act",
                json!({ "action": { "type": "click", "x": 100, "y": 100 }, "settleMs": 0 }),
                "s2",
            )
            .await
            .unwrap();
            assert!(!reobs.is_error, "{reobs:?}");
            assert_eq!(
                serde_json::from_str::<Value>(&reobs.text).unwrap()["status"],
                "not_sent_reobserve"
            );
            // Step 3: transient UserActive (must NOT count as refusal or poison approvals!).
            mock.sink.lock().unwrap().activate_geometry_changes = false;
            mock.sink.lock().unwrap().busy = true;
            let active = call(
                "desktop_act",
                json!({ "action": { "type": "click", "x": 100, "y": 100 }, "settleMs": 0 }),
                "s3",
            )
            .await
            .unwrap();
            assert!(!active.is_error, "{active:?}");
            assert_eq!(
                serde_json::from_str::<Value>(&active.text).unwrap()["status"],
                "user_active"
            );
            // Step 4: actual click succeeds with post-action screenshot!
            mock.sink.lock().unwrap().busy = false;
            let ok = call(
                "desktop_act",
                json!({ "action": { "type": "click", "x": 100, "y": 100 }, "settleMs": 0 }),
                "s4",
            )
            .await
            .unwrap();
            assert!(!ok.is_error, "{ok:?}");
            assert_eq!(
                serde_json::from_str::<Value>(&ok.text).unwrap()["status"],
                "dispatched_unverified"
            );
            let _ = tx.send(AgentEvent::Done {
                status: DoneStatus::Completed,
                result: Some(
                    "Successfully clicked Submit in Safari and confirmed the page updated.".into(),
                ),
                error: None,
                session_id: None,
            });
        });
        Ok(support::channel_stream(rx))
    });

    let registry = Arc::new(HarnessRegistry::new());
    registry.register(Arc::new(parent_harness));
    registry.register(Arc::new(sub_harness));
    let core = Arc::new(
        EngineCore::assemble_with_desktop(
            dir.path(),
            registry,
            HarnessId::Mock,
            None,
            DesktopHostConfig::local_desktop()
                .with_backend(mock.clone())
                .with_host_pid(HOST_PID),
        )
        .unwrap(),
    );
    core.desktop.set_approval_bridge(Some(Arc::new(|_, qs| {
        let q = &qs[0];
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(vec![UserInputAnswer {
            question_id: q.id.clone(),
            labels: vec![CU_ALLOW_SESSION_ACK.into()],
        }])
        .unwrap();
        Ok(rx)
    })));
    let client = memory_client(core.rpc_service());
    let agent = Arc::new(memory_client(core.agent_rpc_service()));
    *agent_slot.lock().unwrap() = Some(Arc::clone(&agent));
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();
    core.workspace
        .create_chat(
            "chat-v3-runner",
            None,
            Some(&core.device_id),
            Some(ChatConfig {
                harness: HarnessId::Mock,
                model: Some("mock-1".into()),
                reasoning: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                computer_use: Some(ChatComputerUseConfig::dedicated(
                    Some(HarnessId::Pi),
                    "fast",
                    None,
                )),
            }),
            Some("/tmp/cu-v3-runner".into()),
        )
        .unwrap();
    start_live_turn(
        &core,
        "chat-v3-runner",
        SandboxLevel::WorkspaceWrite,
        &parent_tx,
    )
    .await;

    let reply = call_desktop_tool(
        &agent,
        "chat-v3-runner",
        "desktop_run",
        json!({ "goal": "Click Submit in Safari", "app": "Safari", "maxSteps": 10 }),
    )
    .await
    .unwrap();
    assert!(!reply.is_error, "{reply:?}");
    let body: Value = serde_json::from_str(&reply.text).unwrap();
    assert_eq!(body["completed"], true);
    assert_eq!(body["goalVerified"], true);
    assert_eq!(
        body["summary"],
        "Successfully clicked Submit in Safari and confirmed the page updated."
    );
    assert!(body.get("refusal").is_none());

    // Zero-step run with no desktop observation must report goalVerified=false.
    let zero_reply = call_desktop_tool(
        &agent,
        "chat-v3-runner",
        "desktop_run",
        json!({ "goal": "zero-step check", "maxSteps": 5 }),
    )
    .await
    .unwrap();
    let zero_body: Value = serde_json::from_str(&zero_reply.text).unwrap();
    assert_eq!(zero_body["steps"], 0);
    assert_eq!(zero_body["goalVerified"], false);

    let _ = parent_tx.send(done_with(DoneStatus::Completed, None));
    core.shutdown().await;
}

#[tokio::test]
async fn desktop_act_parallel_post_action_ax_refresh_and_opt_out() {
    let mock = build_mock_backend();
    let (_dir, desktop) = isolated_controller(mock.clone());

    // 1. Initial inspect binds Safari and returns gen1.
    let inspect = desktop
        .execute_tool(
            "safe",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_SAFARI }),
            None,
        )
        .await
        .unwrap();
    assert!(!inspect.is_error, "{inspect:?}");
    let inspect_json: Value = serde_json::from_str(&inspect.text).unwrap();
    let gen1 = inspect_json["generation"].as_u64().unwrap();

    // 2. Default desktop_act (mutating) runs post-action screenshot + parallel AX refresh,
    //    returning BOTH screenshot AND refreshed generation/outline + preserving action axMs alongside postAxMs.
    let act1 = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "expectedGeneration": gen1,
                "actions": [{ "type": "ax_press", "refId": "e1" }]
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!act1.is_error, "{act1:?}");
    assert_eq!(act1.images.len(), 1, "expected post-action screenshot");
    let body1: Value = serde_json::from_str(&act1.text).unwrap();
    let gen2 = body1["generation"].as_u64().expect("refreshed generation");
    assert!(gen2 > gen1, "post-action AX generation must advance");
    assert!(
        body1["outline"]
            .as_str()
            .is_some_and(|o| o.contains("[e1] AXButton")),
        "expected refreshed compact AX outline, got {body1}"
    );
    assert!(body1["nodeCount"].as_u64().is_some_and(|n| n > 0));
    assert!(body1["refCount"].as_u64().is_some_and(|n| n > 0));
    assert_eq!(body1["truncated"], false);
    assert!(body1["timing"]["axMs"].is_u64(), "action axMs preserved");
    assert!(
        body1["timing"]["postAxMs"].is_u64(),
        "postAxMs recorded separately"
    );
    assert!(body1["timing"]["captureMs"].is_u64());
    assert_eq!(desktop.active_ref_generation("safe"), Some(gen2));

    // Old gen1 must STILL be rejected as stale.
    let stale = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "expectedGeneration": gen1,
                "actions": [{ "type": "ax_press", "refId": "e1" }]
            }),
            None,
        )
        .await
        .expect_err("stale gen1 must fail");
    assert!(stale.to_string().contains("stale"), "{stale}");

    // Follow-up ax_press using gen2 directly succeeds WITHOUT calling desktop_inspect_ui!
    let act2 = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "expectedGeneration": gen2,
                "actions": [{ "type": "ax_press", "refId": "e1" }]
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!act2.is_error, "{act2:?}");
    let body2: Value = serde_json::from_str(&act2.text).unwrap();
    let gen3 = body2["generation"].as_u64().expect("second refreshed gen");
    assert!(gen3 > gen2);

    // 3. Explicit inspectAfter=false omits AX fields while keeping screenshot and clearing refs.
    let act_no_ax = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "inspectAfter": false,
                "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }],
                "coordinateSpace": "screen"
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!act_no_ax.is_error, "{act_no_ax:?}");
    assert_eq!(act_no_ax.images.len(), 1);
    let body_no_ax: Value = serde_json::from_str(&act_no_ax.text).unwrap();
    assert!(body_no_ax.get("generation").is_none());
    assert!(body_no_ax.get("outline").is_none());
    assert!(body_no_ax["timing"].get("postAxMs").is_none());
    assert_ne!(desktop.active_ref_generation("safe"), Some(gen3));
    let no_ax_stale = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "expectedGeneration": gen3,
                "actions": [{ "type": "ax_press", "refId": "e1" }]
            }),
            None,
        )
        .await
        .expect_err("refs must stay invalidated after inspectAfter=false");
    assert!(no_ax_stale.to_string().contains("stale"), "{no_ax_stale}");

    // 4. screenshotAfter=false with omitted inspectAfter skips BOTH screenshot and AX.
    let act_neither = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "screenshotAfter": false,
                "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }],
                "coordinateSpace": "screen"
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!act_neither.is_error, "{act_neither:?}");
    assert!(act_neither.images.is_empty());
    let body_neither: Value = serde_json::from_str(&act_neither.text).unwrap();
    assert!(body_neither.get("screenshot").is_none());
    assert!(body_neither.get("generation").is_none());
    assert!(body_neither.get("outline").is_none());
    assert!(body_neither["timing"].get("postAxMs").is_none());
    let neither_stale = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "expectedGeneration": desktop.active_ref_generation("safe").unwrap(),
                "actions": [{ "type": "ax_press", "refId": "e1" }]
            }),
            None,
        )
        .await
        .expect_err("refs must stay empty after screenshotAfter=false");
    assert!(
        neither_stale.to_string().contains("stale")
            || neither_stale.to_string().contains("unknown"),
        "{neither_stale}"
    );

    // 5. screenshotAfter=false with explicit inspectAfter=true refreshes AX without capturing a screenshot.
    let act_ax_only = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "screenshotAfter": false,
                "inspectAfter": true,
                "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }],
                "coordinateSpace": "screen"
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!act_ax_only.is_error, "{act_ax_only:?}");
    assert!(act_ax_only.images.is_empty());
    let body_ax_only: Value = serde_json::from_str(&act_ax_only.text).unwrap();
    assert!(body_ax_only.get("screenshot").is_none());
    let gen4 = body_ax_only["generation"].as_u64().expect("ax-only gen");
    assert!(body_ax_only["outline"].as_str().is_some());
    assert!(body_ax_only["timing"]["postAxMs"].is_u64());
    assert!(body_ax_only["timing"].get("captureMs").is_none());
    assert_eq!(desktop.active_ref_generation("safe"), Some(gen4));

    // Follow-up ax_press using gen4 from AX-only refresh succeeds.
    let after_ax_only = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "expectedGeneration": gen4,
                "screenshotAfter": false,
                "actions": [{ "type": "ax_press", "refId": "e1" }]
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!after_ax_only.is_error, "{after_ax_only:?}");

    // 6. Pure `wait` batch omits AX by default (even if screenshotAfter=true), but runs AX when inspectAfter=true.
    let wait_shot = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "screenshotAfter": true,
                "actions": [{ "type": "wait", "ms": 0 }]
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!wait_shot.is_error, "{wait_shot:?}");
    assert_eq!(wait_shot.images.len(), 1);
    let wait_shot_body: Value = serde_json::from_str(&wait_shot.text).unwrap();
    assert!(wait_shot_body.get("generation").is_none());
    assert!(wait_shot_body.get("outline").is_none());

    let wait_ax = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "inspectAfter": true,
                "actions": [{ "type": "wait", "ms": 0 }]
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!wait_ax.is_error, "{wait_ax:?}");
    assert!(wait_ax.images.is_empty());
    let wait_ax_body: Value = serde_json::from_str(&wait_ax.text).unwrap();
    assert!(wait_ax_body["generation"].is_u64());
    assert!(wait_ax_body["outline"].is_string());

    desktop.shutdown();
}

#[tokio::test]
async fn desktop_act_post_action_ax_graceful_fallback_and_identity_policy_rejection() {
    #[derive(Clone, Copy)]
    enum InspectMode {
        Normal,
        FailError,
        MismatchedIdentity,
        BlockedBundle,
        MutateWindowBounds,
    }

    struct PostAxTestBackend {
        inner: Arc<MockDesktopBackend>,
        mode: Arc<Mutex<InspectMode>>,
    }

    impl DesktopBackend for PostAxTestBackend {
        fn tcc_status(&self) -> DesktopResult<TccStatus> {
            self.inner.tcc_status()
        }
        fn request_tcc_permission(
            &self,
            pane: SystemSettingsPane,
        ) -> DesktopResult<TccPermissionRequestOutcome> {
            self.inner.request_tcc_permission(pane)
        }
        fn open_system_settings(&self, pane: SystemSettingsPane) -> DesktopResult<()> {
            self.inner.open_system_settings(pane)
        }
        fn list_windows(&self, policy: &AccessPolicy) -> DesktopResult<Vec<WindowInfo>> {
            self.inner.list_windows(policy)
        }
        fn focus_window(&self, window_id: u32, policy: &AccessPolicy) -> DesktopResult<WindowInfo> {
            self.inner.focus_window(window_id, policy)
        }
        fn inspect_ui(
            &self,
            window_id: u32,
            options: &AxInspectOptions,
            policy: &AccessPolicy,
        ) -> DesktopResult<(UiTreeSnapshot, UiRefTable)> {
            let mode = *self.mode.lock().unwrap();
            match mode {
                InspectMode::Normal => self.inner.inspect_ui(window_id, options, policy),
                InspectMode::FailError => Err(DesktopError::Platform {
                    detail: "simulated AX failure".into(),
                }),
                InspectMode::MismatchedIdentity => {
                    let (mut snap, refs) = self.inner.inspect_ui(window_id, options, policy)?;
                    snap.window_id = Some(WIN_NOTES);
                    snap.pid = 7002;
                    snap.bundle_id = Some("com.apple.Notes".into());
                    Ok((snap, refs))
                }
                InspectMode::BlockedBundle => {
                    let (mut snap, refs) = self.inner.inspect_ui(window_id, options, policy)?;
                    snap.bundle_id = Some("com.1password.1password".into());
                    Ok((snap, refs))
                }
                InspectMode::MutateWindowBounds => {
                    let res = self.inner.inspect_ui(window_id, options, policy)?;
                    let mut wins = self.inner.list_windows(&AccessPolicy::default())?;
                    for w in &mut wins {
                        if w.window_id == window_id {
                            w.bounds.x += 50.0;
                        }
                    }
                    self.inner.set_windows(wins);
                    Ok(res)
                }
            }
        }
        fn capture_screenshot(
            &self,
            request: &ScreenshotRequest,
            policy: &AccessPolicy,
        ) -> DesktopResult<ScreenshotOutput> {
            self.inner.capture_screenshot(request, policy)
        }
        fn hit_test(&self, x: f64, y: f64, policy: &AccessPolicy) -> DesktopResult<HitTestResult> {
            self.inner.hit_test(x, y, policy)
        }
        fn perform_action(
            &self,
            action: &DesktopAction,
            policy: &AccessPolicy,
            cancel: &CancellationToken,
        ) -> DesktopResult<ActionOutcome> {
            self.inner.perform_action(action, policy, cancel)
        }
        fn perform_action_targeted(
            &self,
            action: &DesktopAction,
            target: Option<&cypher_desktop_control::DesktopTarget>,
            policy: &AccessPolicy,
            cancel: &CancellationToken,
        ) -> DesktopResult<ActionOutcome> {
            self.inner
                .perform_action_targeted(action, target, policy, cancel)
        }
        fn invalidate_refs(&self) {
            self.inner.invalidate_refs();
        }
        fn start_esc_monitor(
            &self,
            cancel: CancellationToken,
            on_escape: Arc<dyn Fn() + Send + Sync>,
        ) -> DesktopResult<EscMonitorGuard> {
            self.inner.start_esc_monitor(cancel, on_escape)
        }
        fn show_hud(&self, state: &HudState) -> DesktopResult<()> {
            self.inner.show_hud(state)
        }
        fn hide_hud(&self) -> DesktopResult<()> {
            self.inner.hide_hud()
        }
        fn show_overlay_effect(&self, effect: &OverlayEffect) -> DesktopResult<()> {
            self.inner.show_overlay_effect(effect)
        }
        fn hide_overlay(&self) -> DesktopResult<()> {
            self.inner.hide_overlay()
        }
        fn start_capture_stream(&self, policy: &AccessPolicy) -> DesktopResult<()> {
            self.inner.start_capture_stream(policy)
        }
        fn stop_capture_stream(&self) -> DesktopResult<()> {
            self.inner.stop_capture_stream()
        }
        fn latest_frame_signature(
            &self,
        ) -> DesktopResult<Option<cypher_desktop_control::FrameSignature>> {
            self.inner.latest_frame_signature()
        }
        fn app_identity_for_pid(
            &self,
            pid: u32,
        ) -> DesktopResult<Option<cypher_desktop_control::ResolvedAppInfo>> {
            self.inner.app_identity_for_pid(pid)
        }
        fn resolve_app(
            &self,
            query: &cypher_desktop_control::AppTargetQuery,
        ) -> DesktopResult<cypher_desktop_control::ResolvedAppInfo> {
            self.inner.resolve_app(query)
        }
        fn open_app(
            &self,
            query: &cypher_desktop_control::AppTargetQuery,
            policy: &AccessPolicy,
        ) -> DesktopResult<cypher_desktop_control::OpenAppOutcome> {
            self.inner.open_app(query, policy)
        }
        fn open_app_with_options(
            &self,
            query: &cypher_desktop_control::AppTargetQuery,
            activate: bool,
            policy: &AccessPolicy,
        ) -> DesktopResult<cypher_desktop_control::OpenAppOutcome> {
            self.inner.open_app_with_options(query, activate, policy)
        }
    }

    let inner = build_mock_backend();
    let mode = Arc::new(Mutex::new(InspectMode::Normal));
    let backend = Arc::new(PostAxTestBackend {
        inner: inner.clone(),
        mode: Arc::clone(&mode),
    });
    let dir = tempfile::tempdir().unwrap();
    let desktop = DesktopController::new(
        dir.path(),
        DesktopHostConfig::local_desktop()
            .with_backend(backend)
            .with_host_pid(HOST_PID),
    );
    desktop
        .set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    desktop.set_approval_bridge(Some(Arc::new(|_, qs| {
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(
            qs.into_iter()
                .map(|q| UserInputAnswer {
                    question_id: q.id,
                    labels: vec![COMPUTER_USE_APPROVE_OPTION.into()],
                })
                .collect(),
        )
        .unwrap();
        Ok(rx)
    })));

    // Initial inspect binds Safari and populates refs (gen1).
    let init = desktop
        .execute_tool(
            "safe",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_SAFARI }),
            None,
        )
        .await
        .unwrap();
    assert!(!init.is_error);
    let gen1 = serde_json::from_str::<Value>(&init.text).unwrap()["generation"]
        .as_u64()
        .unwrap();
    assert_eq!(desktop.active_ref_generation("safe"), Some(gen1));

    // 1. inspect_ui error degrades gracefully: screenshot still returned, AX omitted, stale refs cleared.
    *mode.lock().unwrap() = InspectMode::FailError;
    let err_fallback = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "coordinateSpace": "screen",
                "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!err_fallback.is_error, "{err_fallback:?}");
    assert_eq!(err_fallback.images.len(), 1);
    let err_body: Value = serde_json::from_str(&err_fallback.text).unwrap();
    assert!(err_body.get("generation").is_none());
    assert!(err_body.get("outline").is_none());
    assert!(err_body["timing"].get("postAxMs").is_none());
    assert_ne!(desktop.active_ref_generation("safe"), Some(gen1));
    assert!(
        desktop
            .execute_tool(
                "safe",
                "desktop_act",
                json!({
                    "settleMs": 0,
                    "expectedGeneration": desktop.active_ref_generation("safe").unwrap(),
                    "actions": [{ "type": "ax_press", "refId": "e1" }]
                }),
                None,
            )
            .await
            .is_err(),
        "stale/empty refs must not resolve after failed post-action AX"
    );

    // 2. Snapshot identity mismatch (different window/PID/bundle) is rejected; no foreign/stale refs installed.
    *mode.lock().unwrap() = InspectMode::MismatchedIdentity;
    let mismatch = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "coordinateSpace": "screen",
                "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!mismatch.is_error, "{mismatch:?}");
    assert_eq!(mismatch.images.len(), 1);
    let mismatch_body: Value = serde_json::from_str(&mismatch.text).unwrap();
    assert!(mismatch_body.get("generation").is_none());
    assert!(mismatch_body.get("outline").is_none());
    assert!(
        desktop
            .execute_tool(
                "safe",
                "desktop_act",
                json!({
                    "settleMs": 0,
                    "expectedGeneration": desktop.active_ref_generation("safe").unwrap(),
                    "actions": [{ "type": "ax_press", "refId": "e1" }]
                }),
                None,
            )
            .await
            .is_err(),
        "mismatched-identity refs must not be installed"
    );

    // 3. Snapshot with blocked sensitive bundle is rejected by policy; never attached or installed.
    *mode.lock().unwrap() = InspectMode::BlockedBundle;
    let blocked = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "coordinateSpace": "screen",
                "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!blocked.is_error, "{blocked:?}");
    assert_eq!(blocked.images.len(), 1);
    let blocked_body: Value = serde_json::from_str(&blocked.text).unwrap();
    assert!(blocked_body.get("generation").is_none());
    assert!(blocked_body.get("outline").is_none());
    assert!(
        desktop
            .execute_tool(
                "safe",
                "desktop_act",
                json!({
                    "settleMs": 0,
                    "expectedGeneration": desktop.active_ref_generation("safe").unwrap(),
                    "actions": [{ "type": "ax_press", "refId": "e1" }]
                }),
                None,
            )
            .await
            .is_err(),
        "blocked-bundle refs must not be installed"
    );

    // 4. Live window bounds changing during post-action inspect discards AX snapshot and leaves refs cleared.
    *mode.lock().unwrap() = InspectMode::MutateWindowBounds;
    let moved = desktop
        .execute_tool(
            "safe",
            "desktop_act",
            json!({
                "settleMs": 0,
                "screenshotAfter": false,
                "inspectAfter": true,
                "coordinateSpace": "screen",
                "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!moved.is_error, "{moved:?}");
    let moved_body: Value = serde_json::from_str(&moved.text).unwrap();
    assert!(moved_body.get("generation").is_none());
    assert!(moved_body.get("outline").is_none());
    assert!(
        desktop
            .execute_tool(
                "safe",
                "desktop_act",
                json!({
                    "settleMs": 0,
                    "expectedGeneration": desktop.active_ref_generation("safe").unwrap(),
                    "actions": [{ "type": "ax_press", "refId": "e1" }]
                }),
                None,
            )
            .await
            .is_err(),
        "moved-window post-action AX refs must not be installed"
    );

    desktop.shutdown();
}

#[tokio::test]
async fn fallback_sleep_is_capped_when_max_settle_ms_is_large_and_subtracts_trailing_wait() {
    let mock = build_mock_backend();
    // Ensure SCStream is unavailable so foreground actions take SettleMode::FallbackSleep.
    mock.set_stream_start_error(Some(DesktopError::Unsupported {
        reason: "no display stream".into(),
    }));
    let dir = tempfile::tempdir().unwrap();
    let desktop = DesktopController::new(
        dir.path(),
        DesktopHostConfig::local_desktop()
            .with_backend(mock.clone())
            .with_host_pid(HOST_PID),
    );
    desktop
        .set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    desktop.set_approval_bridge(Some(Arc::new(|_, qs| {
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(
            qs.into_iter()
                .map(|q| UserInputAnswer {
                    question_id: q.id,
                    labels: vec![COMPUTER_USE_APPROVE_OPTION.into()],
                })
                .collect(),
        )
        .unwrap();
        Ok(rx)
    })));

    // Bind Safari window (which is focused in build_mock_backend -> foreground path, not background_delay).
    let open = desktop
        .execute_tool(
            "chat-fb-cap",
            "desktop_windows",
            json!({ "action": "focus", "windowId": WIN_SAFARI, "observe": true }),
            None,
        )
        .await
        .unwrap();
    assert!(!open.is_error, "{open:?}");

    // 1. maxSettleMs: 2000 without stream must cap FallbackSleep near 350ms (NEVER 2000ms!).
    let t0 = std::time::Instant::now();
    let capped = desktop
        .execute_tool(
            "chat-fb-cap",
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                "maxSettleMs": 2000,
                "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
            }),
            None,
        )
        .await
        .unwrap();
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    assert!(!capped.is_error, "{capped:?}");
    let capped_body: Value = serde_json::from_str(&capped.text).unwrap();
    assert_eq!(capped_body["timing"]["settleMode"], "fallback_sleep");
    let settle_ms = capped_body["timing"]["settleMs"].as_u64().unwrap();
    assert!(
        (280..900).contains(&settle_ms) && elapsed_ms < 1200,
        "FallbackSleep with maxSettleMs=2000 must cap at ~350ms (not 2000ms); settleMs={settle_ms}ms wall={elapsed_ms}ms"
    );

    // 2. Trailing wait(250) subtracts cleanly from the 350ms cap (~100ms remaining).
    let subtracted = desktop
        .execute_tool(
            "chat-fb-cap",
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                "maxSettleMs": 2000,
                "actions": [
                    { "type": "click", "x": 200.0, "y": 500.0 },
                    { "type": "wait", "durationMs": 250 }
                ]
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!subtracted.is_error, "{subtracted:?}");
    let sub_body: Value = serde_json::from_str(&subtracted.text).unwrap();
    assert_eq!(sub_body["timing"]["settleMode"], "fallback_sleep");
    let sub_settle_ms = sub_body["timing"]["settleMs"].as_u64().unwrap();
    assert!(
        sub_settle_ms <= 260,
        "trailing wait(250) should subtract from 350ms cap to ~100ms, got {sub_settle_ms}ms"
    );

    // 3. Explicit settleMs: 0 still returns Skipped (0ms).
    let skipped = desktop
        .execute_tool(
            "chat-fb-cap",
            "desktop_act",
            json!({
                "coordinateSpace": "screen",
                "settleMs": 0,
                "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!skipped.is_error, "{skipped:?}");
    let skip_body: Value = serde_json::from_str(&skipped.text).unwrap();
    assert_eq!(skip_body["timing"]["settleMode"], "skipped");
    assert_eq!(skip_body["timing"]["settleMs"], 0);

    desktop.shutdown();
}

#[tokio::test]
async fn desktop_act_post_action_ax_soft_timeout_omits_ax_without_stalling_or_corrupting_refs() {
    enum InspectMode {
        Immediate,
        BlockUntilReleased { released: bool },
        Delay(Duration),
    }

    struct InspectGate {
        mode: Mutex<InspectMode>,
        cvar: std::sync::Condvar,
        finished: tokio::sync::Notify,
    }

    impl InspectGate {
        fn new() -> Self {
            Self {
                mode: Mutex::new(InspectMode::Immediate),
                cvar: std::sync::Condvar::new(),
                finished: tokio::sync::Notify::new(),
            }
        }

        fn set_mode(&self, next: InspectMode) {
            *self.mode.lock().unwrap() = next;
            self.cvar.notify_all();
        }

        fn release(&self) {
            let mut guard = self.mode.lock().unwrap();
            if let InspectMode::BlockUntilReleased { released } = &mut *guard {
                *released = true;
            }
            self.cvar.notify_all();
        }
    }

    struct SlowAxBackend {
        inner: Arc<MockDesktopBackend>,
        gate: Arc<InspectGate>,
    }

    impl DesktopBackend for SlowAxBackend {
        fn tcc_status(&self) -> DesktopResult<TccStatus> {
            self.inner.tcc_status()
        }
        fn request_tcc_permission(
            &self,
            pane: SystemSettingsPane,
        ) -> DesktopResult<TccPermissionRequestOutcome> {
            self.inner.request_tcc_permission(pane)
        }
        fn open_system_settings(&self, pane: SystemSettingsPane) -> DesktopResult<()> {
            self.inner.open_system_settings(pane)
        }
        fn list_windows(&self, policy: &AccessPolicy) -> DesktopResult<Vec<WindowInfo>> {
            self.inner.list_windows(policy)
        }
        fn focus_window(&self, window_id: u32, policy: &AccessPolicy) -> DesktopResult<WindowInfo> {
            self.inner.focus_window(window_id, policy)
        }
        fn inspect_ui(
            &self,
            window_id: u32,
            options: &AxInspectOptions,
            policy: &AccessPolicy,
        ) -> DesktopResult<(UiTreeSnapshot, UiRefTable)> {
            let mut notify_finished = false;
            {
                let mut guard = self.gate.mode.lock().unwrap();
                match *guard {
                    InspectMode::Immediate => {}
                    InspectMode::BlockUntilReleased { .. } => {
                        notify_finished = true;
                        let safety_deadline = std::time::Instant::now() + Duration::from_secs(10);
                        while matches!(*guard, InspectMode::BlockUntilReleased { released: false })
                        {
                            let Some(rem) =
                                safety_deadline.checked_duration_since(std::time::Instant::now())
                            else {
                                break;
                            };
                            if rem.is_zero() {
                                break;
                            }
                            let (g, _) = self.gate.cvar.wait_timeout(guard, rem).unwrap();
                            guard = g;
                        }
                    }
                    InspectMode::Delay(dur) => {
                        let deadline = std::time::Instant::now() + dur;
                        while let Some(rem) =
                            deadline.checked_duration_since(std::time::Instant::now())
                        {
                            if rem.is_zero() {
                                break;
                            }
                            let (g, _) = self.gate.cvar.wait_timeout(guard, rem).unwrap();
                            guard = g;
                            if !matches!(*guard, InspectMode::Delay(_)) {
                                break;
                            }
                        }
                    }
                }
            }
            let res = self.inner.inspect_ui(window_id, options, policy);
            if notify_finished {
                self.gate.finished.notify_one();
            }
            res
        }
        fn capture_screenshot(
            &self,
            request: &ScreenshotRequest,
            policy: &AccessPolicy,
        ) -> DesktopResult<ScreenshotOutput> {
            self.inner.capture_screenshot(request, policy)
        }
        fn hit_test(&self, x: f64, y: f64, policy: &AccessPolicy) -> DesktopResult<HitTestResult> {
            self.inner.hit_test(x, y, policy)
        }
        fn perform_action(
            &self,
            action: &DesktopAction,
            policy: &AccessPolicy,
            cancel: &CancellationToken,
        ) -> DesktopResult<ActionOutcome> {
            self.inner.perform_action(action, policy, cancel)
        }
        fn perform_action_targeted(
            &self,
            action: &DesktopAction,
            target: Option<&cypher_desktop_control::DesktopTarget>,
            policy: &AccessPolicy,
            cancel: &CancellationToken,
        ) -> DesktopResult<ActionOutcome> {
            self.inner
                .perform_action_targeted(action, target, policy, cancel)
        }
        fn invalidate_refs(&self) {
            self.inner.invalidate_refs();
        }
        fn start_esc_monitor(
            &self,
            cancel: CancellationToken,
            on_escape: Arc<dyn Fn() + Send + Sync>,
        ) -> DesktopResult<EscMonitorGuard> {
            self.inner.start_esc_monitor(cancel, on_escape)
        }
        fn show_hud(&self, state: &HudState) -> DesktopResult<()> {
            self.inner.show_hud(state)
        }
        fn hide_hud(&self) -> DesktopResult<()> {
            self.inner.hide_hud()
        }
        fn show_overlay_effect(&self, effect: &OverlayEffect) -> DesktopResult<()> {
            self.inner.show_overlay_effect(effect)
        }
        fn hide_overlay(&self) -> DesktopResult<()> {
            self.inner.hide_overlay()
        }
        fn start_capture_stream(&self, policy: &AccessPolicy) -> DesktopResult<()> {
            self.inner.start_capture_stream(policy)
        }
        fn stop_capture_stream(&self) -> DesktopResult<()> {
            self.inner.stop_capture_stream()
        }
        fn latest_frame_signature(
            &self,
        ) -> DesktopResult<Option<cypher_desktop_control::FrameSignature>> {
            self.inner.latest_frame_signature()
        }
        fn app_identity_for_pid(
            &self,
            pid: u32,
        ) -> DesktopResult<Option<cypher_desktop_control::ResolvedAppInfo>> {
            self.inner.app_identity_for_pid(pid)
        }
        fn resolve_app(
            &self,
            query: &cypher_desktop_control::AppTargetQuery,
        ) -> DesktopResult<cypher_desktop_control::ResolvedAppInfo> {
            self.inner.resolve_app(query)
        }
        fn open_app(
            &self,
            query: &cypher_desktop_control::AppTargetQuery,
            policy: &AccessPolicy,
        ) -> DesktopResult<cypher_desktop_control::OpenAppOutcome> {
            self.inner.open_app(query, policy)
        }
        fn open_app_with_options(
            &self,
            query: &cypher_desktop_control::AppTargetQuery,
            activate: bool,
            policy: &AccessPolicy,
        ) -> DesktopResult<cypher_desktop_control::OpenAppOutcome> {
            self.inner.open_app_with_options(query, activate, policy)
        }
    }

    let inner = build_mock_backend();
    // Seed a large AX tree with bounds so we also verify @(x,y) and outlineTruncated on inspect_ui!
    let mut big_children: Vec<UiNode> = (0..180)
        .map(|i| {
            UiNode::new("AXStaticText").with_value(format!(
                "Long itinerary entry {i}: {}",
                "Northern Line southbound via Camden Town ".repeat(4)
            ))
        })
        .collect();
    big_children.push(
        UiNode::new("AXButton")
            .with_title("Final Confirm")
            .with_actions(["AXPress"])
            .with_bounds(Rect::new(200.0, 480.0, 120.0, 36.0)),
    );
    inner.set_ui_tree(
        WIN_SAFARI,
        UiNode::new("AXWindow")
            .with_title("Safari")
            .with_bounds(Rect::new(100.0, 400.0, 600.0, 400.0))
            .with_children(big_children),
    );

    let gate = Arc::new(InspectGate::new());
    let backend = Arc::new(SlowAxBackend {
        inner: inner.clone(),
        gate: Arc::clone(&gate),
    });
    let dir = tempfile::tempdir().unwrap();
    let desktop = DesktopController::new(
        dir.path(),
        DesktopHostConfig::local_desktop()
            .with_backend(backend)
            .with_host_pid(HOST_PID),
    );
    desktop
        .set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    desktop.set_approval_bridge(Some(Arc::new(|_, qs| {
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(
            qs.into_iter()
                .map(|q| UserInputAnswer {
                    question_id: q.id,
                    labels: vec![COMPUTER_USE_APPROVE_OPTION.into()],
                })
                .collect(),
        )
        .unwrap();
        Ok(rx)
    })));

    // 1. open_app(observe: true) emits @(x,y) coordinates and caps outline to <= 4000 bytes.
    let obs = desktop
        .execute_tool(
            "chat-soft-ax",
            "desktop_windows",
            json!({ "action": "focus", "windowId": WIN_SAFARI, "observe": true }),
            None,
        )
        .await
        .unwrap();
    assert!(!obs.is_error, "{obs:?}");
    let obs_body: Value = serde_json::from_str(&obs.text).unwrap();
    let obs_outline = obs_body["outline"].as_str().unwrap();
    assert!(
        obs_outline.len() <= cypher_desktop_control::POST_ACTION_OUTLINE_MAX_BYTES,
        "observe outline must stay <= 4000 bytes, got {}",
        obs_outline.len()
    );
    assert_eq!(obs_body["outlineTruncated"], true);
    assert!(
        obs_outline.contains("Final Confirm") && obs_outline.contains("@("),
        "prioritized button must retain @(x,y) in budgeted outline:\n{obs_outline}"
    );

    // 2. Slow post-action AX hits 800ms soft timeout without stalling desktop_act
    //    and leaves active.ui_refs cleanly cleared (never corrupted when slow task wakes up!).
    gate.set_mode(InspectMode::BlockUntilReleased { released: false });
    let t0 = std::time::Instant::now();
    let act = desktop
        .execute_tool(
            "chat-soft-ax",
            "desktop_act",
            json!({
                "settleMs": 0,
                "coordinateSpace": "screen",
                "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
            }),
            None,
        )
        .await
        .unwrap();
    let act_wall = t0.elapsed();
    assert!(!act.is_error, "{act:?}");
    assert_eq!(act.images.len(), 1, "screenshot must still be returned");
    assert!(
        act_wall < Duration::from_millis(1_300),
        "post-action AX soft timeout must stop waiting around 800ms instead of blocking indefinitely; took {act_wall:?}"
    );
    let act_body: Value = serde_json::from_str(&act.text).unwrap();
    assert!(
        act_body.get("outline").is_none(),
        "timed-out AX outline must be omitted"
    );
    assert!(
        act_body.get("generation").is_none(),
        "timed-out AX generation must be omitted"
    );
    assert!(act_body["timing"].get("postAxMs").is_none());

    // Release the detached slow inspect_ui and wait deterministically for it to finish,
    // then verify active.ui_refs was NOT corrupted!
    gate.release();
    support::within(
        "detached slow inspect_ui to finish",
        gate.finished.notified(),
    )
    .await;
    let gen_after_slow = desktop.active_ref_generation("chat-soft-ax").unwrap();
    assert!(
        desktop
            .execute_tool(
                "chat-soft-ax",
                "desktop_act",
                json!({
                    "settleMs": 0,
                    "expectedGeneration": gen_after_slow,
                    "actions": [{ "type": "ax_press", "refId": "e1" }]
                }),
                None,
            )
            .await
            .is_err(),
        "timed-out post-action AX task must never silently repopulate active.ui_refs"
    );

    // 3. Explicit desktop_inspect_ui is NOT cut off by the 800ms post-action soft timeout!
    gate.set_mode(InspectMode::Delay(Duration::from_millis(950)));
    let explicit = desktop
        .execute_tool(
            "chat-soft-ax",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_SAFARI }),
            None,
        )
        .await
        .unwrap();
    assert!(!explicit.is_error, "{explicit:?}");
    let exp_body: Value = serde_json::from_str(&explicit.text).unwrap();
    let exp_outline = exp_body["outline"].as_str().unwrap();
    assert!(
        exp_outline.len() <= cypher_desktop_control::INSPECT_UI_OUTLINE_MAX_BYTES,
        "inspect_ui outline must stay <= 6000 bytes, got {}",
        exp_outline.len()
    );
    assert_eq!(exp_body["outlineTruncated"], true);
    assert!(exp_outline.contains("Final Confirm") && exp_outline.contains("@("));

    desktop.shutdown();
}

#[tokio::test]
async fn host_default_model_inheritance_overrides_and_parked_run_retirement() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let seen_modes: Arc<Mutex<Vec<(String, cypher_harness::DesktopControlMode)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let launch_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let modes_h = Arc::clone(&seen_modes);
    let launches_h = Arc::clone(&launch_count);
    let harness = TestHarness::new(HarnessId::Pi, "HostDefaultPi", move |_req, controls| {
        if controls.host.one_shot {
            let (tx, rx) = mpsc::unbounded_channel();
            let _ = tx.send(done_with(DoneStatus::Completed, None));
            return Ok(support::channel_stream(rx));
        }
        let launch_ix = launches_h.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        modes_h.lock().unwrap().push((
            controls.host.chat_id.clone().unwrap_or_default(),
            controls.host.desktop_mode,
        ));
        let mut steering = controls.steering;
        let interrupt = controls.interrupt;
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let _ = tx.send(session_started(
                HarnessId::Pi,
                "pi-main",
                "/tmp/cu-host-default",
                &format!("host-default-sess-{launch_ix}"),
                &format!("msg-{launch_ix}-0"),
            ));
            let _ = tx.send(done_with(DoneStatus::Completed, Some("ok")));
            let mut turn = 0usize;
            loop {
                tokio::select! {
                    biased;
                    () = interrupt.cancelled() => break,
                    maybe = steering.recv() => {
                        let Some(_) = maybe else { break; };
                        turn += 1;
                        let _ = tx.send(AgentEvent::Steered {
                            assistant_message_id: Some(format!("msg-{launch_ix}-{turn}")),
                            next_assistant_message_id: None,
                        });
                        let _ = tx.send(done_with(DoneStatus::Completed, Some("ok")));
                    }
                }
            }
        });
        Ok(support::channel_stream(rx))
    })
    .steering();

    let registry = Arc::new(HarnessRegistry::new());
    registry.register(Arc::new(harness));
    let core = Arc::new(
        EngineCore::assemble_with_desktop(
            dir.path(),
            registry,
            HarnessId::Pi,
            None,
            DesktopHostConfig::local_desktop()
                .with_backend(mock)
                .with_host_pid(HOST_PID),
        )
        .unwrap(),
    );
    core.sessions.set_max_parked_sessions(8);
    let client = memory_client(core.rpc_service());

    // 1. Configure host-default dedicated CU model in Settings -> Computer Use.
    let host_choice = cypher_proto::ComputerUseModelChoice::new(
        Some(HarnessId::Pi),
        "openai-codex/gpt-6.1-terra",
        Some(cypher_proto::ReasoningLevel::Low),
    );
    let saved = client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            default_model: Some(host_choice.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(saved.default_model.as_ref(), Some(&host_choice));
    let status = client.get_computer_use_status().await.unwrap();
    assert_eq!(status.default_model.as_ref(), Some(&host_choice));

    let make_cfg = |computer_use: Option<ChatComputerUseConfig>| ChatConfig {
        harness: HarnessId::Pi,
        model: Some("pi-main".into()),
        reasoning: None,
        model_options: Default::default(),
        sandbox: SandboxLevel::WorkspaceWrite,
        computer_use,
    };

    // Create 4 chats: inherit(None), explicit Follow chat, explicit Off, explicit Dedicated override.
    for (id, cu) in [
        ("chat-inherit", None),
        ("chat-follow", Some(ChatComputerUseConfig::follow_chat())),
        ("chat-off", Some(ChatComputerUseConfig::disabled())),
        (
            "chat-override",
            Some(ChatComputerUseConfig::dedicated(
                Some(HarnessId::Pi),
                "anthropic/claude-haiku-5-5",
                Some(cypher_proto::ReasoningLevel::Minimal),
            )),
        ),
    ] {
        core.workspace
            .create_chat(
                id,
                None,
                Some(&core.device_id),
                Some(make_cfg(cu)),
                Some("/tmp/cu-host-default".into()),
            )
            .unwrap();
    }

    let send_turn = |core: Arc<EngineCore>, cid: &'static str, prompt: &'static str| async move {
        let (_replay, mut sub) = core.sessions.subscribe(cid, 0).unwrap();
        core.sessions
            .dispatch(
                cid,
                HarnessId::Pi,
                RunRequest {
                    prompt: prompt.into(),
                    cwd: "/tmp/cu-host-default".into(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    model: Some("pi-main".into()),
                    reasoning: None,
                    model_options: Default::default(),
                    harness: Some(HarnessId::Pi),
                    resume: None,
                    auto_approve: false,
                    attachments: vec![],
                    pending_attachments: vec![],
                    worktree: None,
                },
                None,
            )
            .await
            .unwrap();
        loop {
            let je = tokio::time::timeout(Duration::from_secs(5), sub.recv())
                .await
                .expect("turn event timeout")
                .expect("channel open");
            if matches!(je.event, AgentEvent::Done { .. }) {
                break;
            }
        }
        wait_for(
            || {
                core.sessions
                    .session_status(cid)
                    .is_some_and(|s| s.status == SessionStatus::Idle)
            },
            "session returns to idle/parked",
        )
        .await;
    };

    // Dispatch one turn per chat and verify resolved DesktopControlMode.
    send_turn(Arc::clone(&core), "chat-inherit", "turn 1").await;
    send_turn(Arc::clone(&core), "chat-follow", "turn 1").await;
    send_turn(Arc::clone(&core), "chat-off", "turn 1").await;
    send_turn(Arc::clone(&core), "chat-override", "turn 1").await;

    assert_eq!(
        *seen_modes.lock().unwrap(),
        vec![
            (
                "chat-inherit".into(),
                cypher_harness::DesktopControlMode::DelegatedRun
            ),
            (
                "chat-follow".into(),
                cypher_harness::DesktopControlMode::Direct
            ),
            ("chat-off".into(), cypher_harness::DesktopControlMode::Off),
            (
                "chat-override".into(),
                cypher_harness::DesktopControlMode::DelegatedRun
            ),
        ]
    );
    assert_eq!(launch_count.load(std::sync::atomic::Ordering::SeqCst), 4);

    // 2. Changing host default back to Follow chat (`default_model: None`) via RPC
    //    must immediately retire the stale parked `chat-inherit` run, while keeping
    //    `chat-follow`, `chat-off`, and `chat-override` parked!
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            default_model: None,
            ..Default::default()
        })
        .await
        .unwrap();

    // `chat-inherit` must respawn in Direct mode (launch #5).
    send_turn(Arc::clone(&core), "chat-inherit", "turn 2").await;
    assert_eq!(launch_count.load(std::sync::atomic::Ordering::SeqCst), 5);
    assert_eq!(
        seen_modes.lock().unwrap().last(),
        Some(&(
            "chat-inherit".into(),
            cypher_harness::DesktopControlMode::Direct
        ))
    );

    // `chat-follow` and `chat-override` were unaffected and stay parked (steered without respawn).
    send_turn(Arc::clone(&core), "chat-follow", "turn 2").await;
    send_turn(Arc::clone(&core), "chat-override", "turn 2").await;
    assert_eq!(
        launch_count.load(std::sync::atomic::Ordering::SeqCst),
        5,
        "explicit per-session follow/override chats must stay parked when host default changes"
    );

    // 3. Re-enable host default and confirm `chat-inherit` respawns in DelegatedRun mode.
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            default_model: Some(host_choice.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    send_turn(Arc::clone(&core), "chat-inherit", "turn 3").await;
    assert_eq!(launch_count.load(std::sync::atomic::Ordering::SeqCst), 6);
    assert_eq!(
        seen_modes.lock().unwrap().last(),
        Some(&(
            "chat-inherit".into(),
            cypher_harness::DesktopControlMode::DelegatedRun
        ))
    );

    core.desktop.shutdown();
}

#[tokio::test]
async fn background_only_and_show_cursor_session_and_host_options_take_effect_live() {
    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let (harness, senders) = multi_chat_feed_harness(&["chat-cu-opts"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-cu-opts",
        "CU Options Test",
        SandboxLevel::WorkspaceWrite,
    );
    let client = memory_client(core.rpc_service());
    let agent = memory_client(core.agent_rpc_service());
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    start_live_turn(
        &core,
        "chat-cu-opts",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-cu-opts"],
    )
    .await;
    let approver = spawn_auto_approver(
        Arc::clone(&core),
        "chat-cu-opts",
        cypher_proto::CU_ALLOW_SESSION_ACK,
    );

    bind_window(&agent, "chat-cu-opts", WIN_SAFARI).await;
    assert!(mock.current_hud().is_some());

    // 1. Default (`show_cursor: true`): foreground click renders click overlay + keeps HUD active.
    let click1 = call_desktop_tool(
        &agent,
        "chat-cu-opts",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "focusMode": "foreground",
            "coordinateSpace": "screen",
            "actions": [{ "type": "click", "x": 200.0, "y": 500.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!click1.is_error, "{click1:?}");
    assert!(mock.is_overlay_visible());
    assert!(mock.current_hud().is_some());
    let overlays_after_click1 = mock.recorded_overlay_effects().len();
    assert!(overlays_after_click1 >= 1);

    // 2. Host `show_cursor: Some(false)`: hides overlay immediately WITHOUT dropping active lock,
    //    skips overlay on subsequent clicks, and ALWAYS keeps safety HUD active!
    let saved = client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            show_cursor: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(saved.show_cursor, Some(false));
    assert_eq!(core.desktop.status().show_cursor, Some(false));
    assert!(
        core.desktop.active_lock_holder().is_some(),
        "toggling show_cursor must not drop the active desktop lock"
    );
    assert!(!mock.is_overlay_visible());
    assert!(mock.current_hud().is_some());

    let click2 = call_desktop_tool(
        &agent,
        "chat-cu-opts",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "focusMode": "foreground",
            "coordinateSpace": "screen",
            "actions": [{ "type": "click", "x": 210.0, "y": 505.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!click2.is_error, "{click2:?}");
    assert!(!mock.is_overlay_visible());
    assert_eq!(
        mock.recorded_overlay_effects().len(),
        overlays_after_click1,
        "show_cursor: false must skip overlay recording"
    );
    assert!(
        mock.current_hud().is_some(),
        "safety HUD must remain active even when show_cursor is false"
    );

    // 3. Per-session override `show_cursor: Some(true)` via SetChatConfig re-enables overlay
    //    on the very next click WITHOUT dropping the active lock!
    let set_session_cu = |cu: Option<ChatComputerUseConfig>| {
        let rpc = core.rpc_service();
        async move {
            let c = memory_client(rpc);
            let _: Value = c
                .call_as(
                    methods::MUTATE,
                    json!({
                        "op": "setChatConfig",
                        "chatId": "chat-cu-opts",
                        "config": {
                            "harness": "pi",
                            "model": "pi-main",
                            "sandbox": "workspace-write",
                            "computerUse": cu,
                        }
                    }),
                )
                .await
                .unwrap();
        }
    };
    let mut show_on = ChatComputerUseConfig::follow_chat();
    show_on.show_cursor = Some(true);
    set_session_cu(Some(show_on)).await;
    assert!(
        core.desktop.active_lock_holder().is_some(),
        "per-session show_cursor override must not drop active lock"
    );
    let click3 = call_desktop_tool(
        &agent,
        "chat-cu-opts",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "focusMode": "foreground",
            "coordinateSpace": "screen",
            "actions": [{ "type": "click", "x": 220.0, "y": 510.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!click3.is_error, "{click3:?}");
    assert!(mock.is_overlay_visible());
    assert!(mock.recorded_overlay_effects().len() > overlays_after_click1);

    // 4. Per-session `background_only: Some(true)` takes effect immediately WITHOUT dropping
    //    the lock: blocks `focus`, activating `open_app`, foreground `desktop_act`, AND Tier 3
    //    system input escalation while keeping background delivery working.
    let mut bg_only = ChatComputerUseConfig::follow_chat();
    bg_only.background_only = Some(true);
    bg_only.show_cursor = Some(false);
    set_session_cu(Some(bg_only)).await;
    assert!(core.desktop.active_lock_holder().is_some());
    assert!(!mock.is_overlay_visible());
    assert!(mock.current_hud().is_some());

    let focus_err = call_desktop_tool(
        &agent,
        "chat-cu-opts",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(
        focus_err.is_error && focus_err.text.contains("forbids activation"),
        "expected activation block, got: {focus_err:?}"
    );

    let open_act_err = call_desktop_tool(
        &agent,
        "chat-cu-opts",
        "desktop_windows",
        json!({ "action": "open_app", "appName": "Safari", "activate": true }),
    )
    .await
    .unwrap();
    assert!(
        open_act_err.is_error && open_act_err.text.contains("forbids activation"),
        "expected open_app activate block, got: {open_act_err:?}"
    );

    // Re-bind non-activatingly via desktop_inspect_ui (which works in background_only mode!).
    let rebind = call_desktop_tool(
        &agent,
        "chat-cu-opts",
        "desktop_inspect_ui",
        json!({ "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(
        !rebind.is_error,
        "background inspect_ui must bind cleanly: {rebind:?}"
    );

    let fg_err = call_desktop_tool(
        &agent,
        "chat-cu-opts",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "focusMode": "foreground",
            "coordinateSpace": "screen",
            "actions": [{ "type": "click", "x": 220.0, "y": 510.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(
        fg_err.is_error && fg_err.text.contains("Background-only"),
        "expected foreground desktop_act block, got: {fg_err:?}"
    );

    // Even when target reports visual/unconfirmed focus, background_only blocks Tier 3 escalation.
    mock.sink.lock().unwrap().visual = true;
    mock.set_bg_click_focus_confirmed(Some(false));
    let bg_click = call_desktop_tool(
        &agent,
        "chat-cu-opts",
        "desktop_act",
        json!({
            "screenshotAfter": false,
            "coordinateSpace": "screen",
            "actions": [{ "type": "click", "x": 220.0, "y": 510.0 }]
        }),
    )
    .await
    .unwrap();
    assert!(!bg_click.is_error, "{bg_click:?}");
    let bg_json: Value = serde_json::from_str(&bg_click.text).unwrap();
    assert_eq!(bg_json["deliveryRoute"], "background_pid");
    assert_eq!(mock.sink.lock().unwrap().activations, 0);
    assert!(mock.sink.lock().unwrap().events.is_empty());

    // 5. Host-level `background_only: Some(true)` applies when session override is cleared (`None`).
    client
        .set_computer_use_settings(&ComputerUseSettings {
            enabled: true,
            background_only: Some(true),
            show_cursor: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    set_session_cu(None).await;
    assert_eq!(core.desktop.status().background_only, Some(true));
    let host_focus_err = call_desktop_tool(
        &agent,
        "chat-cu-opts",
        "desktop_windows",
        json!({ "action": "focus", "windowId": WIN_SAFARI }),
    )
    .await
    .unwrap();
    assert!(
        host_focus_err.is_error && host_focus_err.text.contains("forbids activation"),
        "host background_only must block focus when session inherits default: {host_focus_err:?}"
    );

    approver.abort();
    core.shutdown().await;
}

#[tokio::test]
async fn open_app_adopts_process_started_during_approval_and_rejects_pid_change() {
    use cypher_desktop_control::{MockInstalledApp, ResolvedAppInfo};

    let mock = build_mock_backend();
    mock.register_installed_app(MockInstalledApp {
        app_name: "Weather".into(),
        bundle_id: Some("com.apple.weather".into()),
        bundle_path: Some("/System/Applications/Weather.app".into()),
        launch_pid: 7777,
        launch_window: None,
        window_appear_delay_polls: 0,
    });
    let (_dir, desktop) = isolated_controller(mock.clone());

    // Case 1: Weather is NOT running when open_app resolves it, then launches during the
    // user approval wait with the same bundle_id and bundle_path -> smoothly adopted!
    let m1 = mock.clone();
    desktop.set_approval_bridge(Some(Arc::new(move |_chat, qs| {
        let q = &qs[0];
        let mut wins = m1.list_windows(&AccessPolicy::default()).unwrap();
        wins.push(WindowInfo {
            window_id: 7701,
            pid: 7777,
            app_name: "Weather".into(),
            bundle_id: Some("com.apple.weather".into()),
            title: "London".into(),
            bounds: Rect::new(100.0, 100.0, 900.0, 700.0),
            display_id: 1,
            backing_scale: 2.0,
            is_on_screen: true,
            is_focused: true,
            layer: 0,
            surface: None,
        });
        m1.set_windows(wins);
        m1.set_app_identity_for_pid(
            7777,
            ResolvedAppInfo {
                app_name: "Weather".into(),
                bundle_id: Some("com.apple.weather".into()),
                bundle_path: Some("/System/Applications/Weather.app".into()),
                pid: Some(7777),
                is_running: true,
            },
        );
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _ = tx.send(vec![UserInputAnswer {
            question_id: q.id.clone(),
            labels: vec![cypher_proto::CU_SYSTEM_ACK.to_string()],
        }]);
        Ok(rx)
    })));
    let opened = desktop
        .execute_tool(
            "adopt-ok",
            "desktop_windows",
            json!({
                "action": "open_app",
                "bundleId": "com.apple.weather",
                "activate": false,
                "observe": false
            }),
            None,
        )
        .await
        .expect("process started during cold-launch approval with same bundle must be adopted");
    assert!(!opened.is_error, "{opened:?}");
    let body: Value = serde_json::from_str(&opened.text).unwrap();
    assert_eq!(body["pid"], 7777);

    // Case 2: Weather IS already running (PID 7777), and during approval in a separate session
    // its PID swaps to 8888 -> MUST still be strictly rejected!
    let m2 = mock.clone();
    desktop.set_approval_bridge(Some(Arc::new(move |_chat, qs| {
        let q = &qs[0];
        let mut wins = m2.list_windows(&AccessPolicy::default()).unwrap();
        for w in &mut wins {
            if w.pid == 7777 {
                w.pid = 8888;
            }
        }
        m2.set_windows(wins);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let _ = tx.send(vec![UserInputAnswer {
            question_id: q.id.clone(),
            labels: vec![cypher_proto::CU_SYSTEM_ACK.to_string()],
        }]);
        Ok(rx)
    })));
    let swapped = desktop
        .execute_tool(
            "adopt-pid-swap",
            "desktop_windows",
            json!({
                "action": "open_app",
                "bundleId": "com.apple.weather",
                "activate": false,
                "observe": false
            }),
            None,
        )
        .await;
    assert!(
        swapped.is_err(),
        "PID swap when app was already running must still be strictly rejected: {swapped:?}"
    );
    desktop.shutdown();
}

#[tokio::test]
async fn desktop_act_exposes_observation_skipped_when_post_shot_and_ax_unavailable() {
    let mock = build_mock_backend();
    let (_dir, desktop) = isolated_controller(mock.clone());

    let ins = desktop
        .execute_tool(
            "obs-skip",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_SAFARI }),
            None,
        )
        .await
        .unwrap();
    assert!(!ins.is_error, "{ins:?}");

    // During the action, simulate post-action capture + AX both becoming unavailable while
    // the window remains present (e.g., transient ScreenRecording/AX timeout).
    let hook_mock = mock.clone();
    mock.set_action_hook(Some(Arc::new(move |_| {
        hook_mock.set_tcc_status(TccStatus {
            accessibility: false,
            screen_recording: false,
            macos_supported: true,
        });
    })));

    let res = desktop
        .execute_tool(
            "obs-skip",
            "desktop_act",
            json!({
                "action": { "type": "click", "x": 220.0, "y": 510.0 },
                "screenshotAfter": true,
                "settleMs": 0
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!res.is_error, "{res:?}");
    let body: Value = serde_json::from_str(&res.text).unwrap();
    assert_eq!(body["observationSkipped"], true, "{body}");
    assert!(
        body["guidance"]
            .as_str()
            .is_some_and(|g| g.contains("desktop_screenshot") && g.contains("desktop_inspect_ui")),
        "guidance must instruct re-observing before next desktop_act: {body}"
    );
    desktop.shutdown();
}
