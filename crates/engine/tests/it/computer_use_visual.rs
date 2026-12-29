//! No WindowServer, activation, real input monitoring, or native posts.
//! MockDesktopBackend always terminates at the construct-and-inspect sink.
use super::*;
use cypher_proto::{CU_BACKGROUND_OPTION, CU_SYSTEM_ACK, CU_SYSTEM_OPTION};
use std::sync::atomic::{AtomicUsize, Ordering};

fn rig(
    label: &'static str,
) -> (
    tempfile::TempDir,
    DesktopController,
    Arc<MockDesktopBackend>,
    Arc<AtomicUsize>,
) {
    let m = build_mock_backend();
    {
        let mut s = m.sink.lock().unwrap();
        s.visual = true;
        s.editor = 10;
    }
    let (dir, d) = isolated_controller(m.clone());
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    d.set_approval_bridge(Some(Arc::new(move |_, qs| {
        calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(qs.len(), 1);
        let q = &qs[0];
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (id, labels) = match label {
            "blank" => (String::new(), vec![CU_SYSTEM_ACK.to_string()]),
            "wrong" => ("other".into(), vec![CU_SYSTEM_ACK.into()]),
            "mixed" => (q.id.clone(), vec![CU_SYSTEM_ACK.into(), "Deny".into()]),
            _ => (q.id.clone(), vec![label.to_string()]),
        };
        tx.send(vec![UserInputAnswer {
            question_id: id,
            labels,
        }])
        .unwrap();
        Ok(rx)
    })));
    (dir, d, m, count)
}

async fn shot(d: &DesktopController) -> u64 {
    let r = d
        .execute_tool(
            "visual",
            "desktop_screenshot",
            json!({"windowId":WIN_SAFARI}),
            None,
        )
        .await
        .unwrap();
    serde_json::from_str::<Value>(&r.text).unwrap()["visualGeneration"]
        .as_u64()
        .unwrap()
}

fn click(g: u64) -> Value {
    json!({"expectedGeneration":g,"action":{"type":"click","x":100,"y":100}})
}

fn drag(g: u64, ms: u64) -> Value {
    json!({"expectedGeneration":g,"action":{"type":"drag","fromX":100,"fromY":100,"toX":300,"toY":100,"durationMs":ms}})
}

async fn act(d: &DesktopController, args: Value) -> Result<Value, String> {
    d.execute_tool("visual", "desktop_act", args, None)
        .await
        .map(|r| serde_json::from_str(&r.text).unwrap())
        .map_err(|e| e.to_string())
}

fn next(v: &Value) -> u64 {
    v["screenshot"]["visualGeneration"].as_u64().unwrap()
}

#[tokio::test]
async fn old_generic_or_ambiguous_answers_never_arm_system_input() {
    for label in [
        "blank",
        "wrong",
        "mixed",
        CU_SYSTEM_OPTION,
        COMPUTER_USE_DENY_OPTION,
        COMPUTER_USE_APPROVE_ALL_APPS_OPTION,
        COMPUTER_USE_APPROVE_OPTION,
        CU_BACKGROUND_OPTION,
    ] {
        let (_dir, d, m, _) = rig(label);
        let r = d
            .execute_tool(
                "visual",
                "desktop_screenshot",
                json!({"windowId":WIN_SAFARI}),
                None,
            )
            .await;
        if [
            COMPUTER_USE_APPROVE_ALL_APPS_OPTION,
            COMPUTER_USE_APPROVE_OPTION,
            CU_BACKGROUND_OPTION,
        ]
        .contains(&label)
        {
            assert!(!r.unwrap().text.contains("visualGeneration"));
            let _ = act(&d, click(1)).await;
            if label == CU_BACKGROUND_OPTION {
                assert!(
                    d.execute_tool(
                        "visual",
                        "desktop_windows",
                        json!({"action":"focus","windowId":WIN_SAFARI}),
                        None
                    )
                    .await
                    .is_err()
                );
            }
        } else {
            assert!(r.is_err(), "{label}");
        }
        let sink = m.sink.lock().unwrap();
        assert_eq!(sink.warnings, 0);
        assert!(sink.events.is_empty());
    }
    let (_dir, d, m, count) = rig(CU_SYSTEM_ACK);
    shot(&d).await;
    assert!(
        d.execute_tool("visual", "desktop_screenshot", json!({}), None)
            .await
            .is_err()
    );
    assert!(
        d.execute_tool(
            "other",
            "desktop_screenshot",
            json!({"windowId":WIN_SAFARI}),
            None
        )
        .await
        .is_err()
    );
    d.stop_desktop_control(Some("visual"));
    shot(&d).await;
    assert_eq!(count.load(Ordering::SeqCst), 3);
    m.sink.lock().unwrap().process_change += 1;
    assert!(
        d.execute_tool(
            "visual",
            "desktop_screenshot",
            json!({"windowId":WIN_SAFARI}),
            None
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn activation_is_not_a_click_relocalize_then_dispatch_once() {
    // Part A: When window geometry is unchanged on activation (`ReadyUnchanged`), v3 activates
    // and dispatches the action in the SAME step with is_error=false.
    let (_dir, d, m, count) = rig(cypher_proto::CU_ALLOW_SESSION_ACK);
    let mut windows = sample_windows();
    for w in &mut windows {
        w.is_focused = w.window_id == WIN_NOTES;
    }
    m.set_windows(windows.clone());
    let first = shot(&d).await;
    let sent = act(&d, click(first)).await.unwrap();
    assert_eq!(sent["status"], "dispatched_unverified");
    assert_eq!(sent["effectVerified"], false);
    assert_eq!(sent["deliveryRoute"], "system_input");
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert!(m.recorded_actions().is_empty());
    {
        let sink = m.sink.lock().unwrap();
        assert_eq!(sink.activations, 1);
        assert_eq!(
            sink.events.iter().map(|e| e.kind).collect::<Vec<_>>(),
            ["down", "up"]
        );
        assert!(
            sink.events
                .iter()
                .all(|e| e.flags == 0 && !e.cleanup && e.point.x == 150. && e.point.y == 470.)
        );
    }

    // Part B: When activation changes window geometry (`ReadyGeometryChanged`), v3 returns
    // `not_sent_reobserve` cleanly (is_error=false) with zero events dispatched, then succeeds
    // on the follow-up click without re-prompting.
    let (_dir2, d2, m2, count2) = rig(cypher_proto::CU_ALLOW_SESSION_ACK);
    m2.set_windows(windows);
    m2.sink.lock().unwrap().activate_geometry_changes = true;
    let g2 = shot(&d2).await;
    let changed = act(&d2, click(g2)).await.unwrap();
    assert_eq!(changed["status"], "not_sent_reobserve");
    assert_eq!(changed["completed"], json!([]));
    assert_eq!(m2.sink.lock().unwrap().activations, 1);
    assert!(m2.sink.lock().unwrap().events.is_empty());
    m2.sink.lock().unwrap().activate_geometry_changes = false;
    let sent2 = act(&d2, click(next(&changed))).await.unwrap();
    assert_eq!(sent2["status"], "dispatched_unverified");
    assert_eq!(sent2["deliveryRoute"], "system_input");
    assert_eq!(count2.load(Ordering::SeqCst), 1);
    assert_eq!(m2.sink.lock().unwrap().events.len(), 2);
}

#[tokio::test]
async fn visual_drag_keyboard_scroll_and_move_are_single_intents() {
    let (_dir, d, m, count) = rig(CU_SYSTEM_ACK);
    let mut g = shot(&d).await;
    let text = "abc中文🙂 — split UTF16 chunks 🙂";
    for action in [
        json!({"type":"move_mouse","x":100,"y":100}),
        json!({"type":"scroll","x":100,"y":100,"deltaY":-40}),
        drag(g, 180)["action"].clone(),
        json!({"type":"hotkey","spec":"cmd+a"}),
        json!({"type":"type_text","text":text}),
        json!({"type":"hotkey","spec":"return"}),
    ] {
        let result = act(&d, json!({"action":action,"expectedGeneration":g}))
            .await
            .unwrap();
        assert_eq!(result["deliveryRoute"], "system_input", "{action}");
        assert_eq!(result["effectVerified"], false);
        g = next(&result);
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert!(m.recorded_actions().is_empty());
    let sink = m.sink.lock().unwrap();
    let events = &sink.events;
    assert_eq!(events[0].kind, "move");
    assert_eq!(events[1].kind, "scroll");
    assert_eq!(events[2].kind, "down");
    assert!(events[3..12].iter().all(|e| e.kind == "drag" && !e.cleanup));
    assert_eq!(events[12].kind, "up");
    assert_eq!(events[12].point.x - events[2].point.x, 100.);
    assert_eq!(events[13].flags, 0x100000);
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "keyDown" && e.code == 36)
            .count(),
        1
    );
    assert_eq!(
        String::from_utf16(
            &events
                .iter()
                .flat_map(|e| e.units.clone())
                .collect::<Vec<_>>()
        )
        .unwrap(),
        text
    );
}

#[tokio::test]
async fn changed_targets_and_unsafe_combinations_fail_before_down() {
    // UserActive returns a clean recoverable non-error status without sending events or poisoning.
    {
        let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
        let g = shot(&d).await;
        m.sink.lock().unwrap().busy = true;
        let active = act(&d, click(g)).await.unwrap();
        assert_eq!(active["status"], "user_active");
        assert_eq!(active["completed"], json!([]));
        assert!(m.sink.lock().unwrap().events.is_empty());
        // Recoverable: once user stops moving mouse/keyboard, next click succeeds with same approval.
        m.sink.lock().unwrap().busy = false;
        let ok = act(&d, click(g)).await.unwrap();
        assert_eq!(ok["status"], "dispatched_unverified");
        assert_eq!(m.sink.lock().unwrap().events.len(), 2);
    }

    for case in [
        "hidden",
        "layout",
        "move",
        "pid",
        "overlay",
        "popup",
        "activation",
        "sensitive",
        "shortcut",
        "tcc",
    ] {
        let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
        let mut windows = sample_windows();
        if case == "activation" {
            for w in &mut windows {
                w.is_focused = w.window_id == WIN_NOTES;
            }
            m.set_windows(windows.clone());
            m.set_focus_fails(true);
        }
        let g = shot(&d).await;
        let mut args = click(g);
        let pos = windows
            .iter()
            .position(|w| w.window_id == WIN_SAFARI)
            .unwrap();
        match case {
            "hidden" => m.sink.lock().unwrap().hide_notice = true,
            "layout" => m.sink.lock().unwrap().layout_change += 1,
            "move" => windows[pos].bounds.x += 1.,
            "pid" => m.sink.lock().unwrap().process_change += 1,
            "overlay" | "popup" | "sensitive" => {
                let mut top = windows[pos].clone();
                top.window_id += 111;
                top.is_focused = false;
                if case != "popup" {
                    top.pid = NOTES_PID;
                    top.bundle_id = Some("com.apple.Notes".into());
                    top.layer = 20;
                }
                if case == "sensitive" {
                    top.bundle_id = Some("com.1password.1password".into());
                }
                windows.insert(0, top);
            }
            "shortcut" => args["action"] = json!({"type":"hotkey","spec":"cmd+tab"}),
            "tcc" => m.set_tcc_status(TccStatus {
                accessibility: false,
                screen_recording: true,
                macos_supported: true,
            }),
            _ => {}
        }
        m.set_windows(windows);
        let err = act(&d, args).await.expect_err(case);
        assert!(!err.contains("not-for-diagnostics"));
        assert!(m.sink.lock().unwrap().events.is_empty(), "{case}");
        assert!(m.recorded_actions().is_empty(), "{case}");
    }
}

#[tokio::test]
async fn stale_mapping_physical_intervention_and_no_replay() {
    let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
    let g = shot(&d).await;
    // Unknown top-level fields remain rejected upfront.
    for bad in [
        json!({"action":click(g)["action"],"expectedGeneration":g,"system":true}),
        json!({"action":click(g)["action"],"expectedGeneration":g,"activate":false}),
    ] {
        assert!(act(&d, bad).await.is_err());
    }
    assert_eq!(m.sink.lock().unwrap().warnings, 0);
    // Mid-drag user intervention releases mouse cleanly (cleanup up) and sets yielded=true
    // so blind follow-up actions are blocked until re-observed / new turn.
    m.sink.lock().unwrap().intervene_after = Some(3);
    let err = act(&d, drag(g, 240)).await.unwrap_err();
    assert!(err.contains("interrupted"), "{err}");
    let g = shot(&d).await;
    assert!(act(&d, click(g)).await.is_err());
    let sink = m.sink.lock().unwrap();
    assert_eq!(sink.events.len(), 4);
    assert_eq!(sink.events[3].kind, "up");
    assert!(sink.events[3].cleanup);
    assert_eq!(sink.events[3].point, sink.events[2].point);
    assert!(sink.events[3].point.x < 250.);
}

#[tokio::test]
async fn cancel_during_hold_releases_once_without_resuming() {
    for reason in ["esc", "stop", "disable", "drop"] {
        let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
        let g = shot(&d).await;
        let task = tokio::spawn({
            let d = d.clone();
            async move { act(&d, drag(g, 3500)).await }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while m.sink.lock().unwrap().events.len() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        match reason {
            "esc" => assert!(m.trigger_escape()),
            "stop" => {
                d.stop_desktop_control(Some("visual"));
            }
            "disable" => {
                d.set_settings(&ComputerUseSettings {
                    enabled: false,
                    ..Default::default()
                })
                .unwrap();
            }
            _ => task.abort(),
        }
        assert!(!matches!(task.await, Ok(Ok(_))));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !m
                .sink
                .lock()
                .unwrap()
                .events
                .last()
                .is_some_and(|e| e.cleanup)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(d.active_lock_holder().is_none());
        let sink = m.sink.lock().unwrap();
        assert_eq!(sink.events.iter().filter(|e| e.kind == "up").count(), 1);
        assert_eq!(sink.events.last().unwrap().kind, "up");
    }
}

#[tokio::test]
async fn real_agent_rpc_principal_app_card_and_native_event_sink() {
    let dir = tempfile::tempdir().unwrap();
    let m = build_mock_backend();
    m.sink.lock().unwrap().visual = true;
    let chat = "visual-rpc";
    let (harness, senders) = multi_chat_feed_harness(&[chat]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        m.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(&core, chat, "CU", SandboxLevel::WorkspaceWrite);
    core.desktop
        .set_settings(&ComputerUseSettings {
            enabled: true,
            ..Default::default()
        })
        .unwrap();
    start_live_turn(&core, chat, SandboxLevel::WorkspaceWrite, &senders[chat]).await;
    let agent = memory_client(core.agent_rpc_service());
    let mut sub = core.sessions.subscribe(chat, 0).unwrap().1;
    let (reply, q) = tokio::join!(
        call_desktop_tool(
            &agent,
            chat,
            "desktop_screenshot",
            json!({"windowId":WIN_SAFARI})
        ),
        async {
            use cypher_doc::{SessionCommandEntry, SessionCommandPayload, SessionCommandStatus};
            let (request_id, question) = loop {
                let event = tokio::time::timeout(Duration::from_secs(5), sub.recv())
                    .await
                    .unwrap()
                    .unwrap();
                if let AgentEvent::InputRequested {
                    request_id,
                    questions,
                } = event.event
                {
                    break (request_id, questions.into_iter().next().unwrap());
                }
            };
            let handle = core.doc_host.open(chat).unwrap();
            for (id, remote, author) in [
                ("remote", true, None),
                ("routine", false, Some("routine")),
                ("person", false, None),
            ] {
                let now = chrono::Utc::now().timestamp_millis();
                handle
                    .doc()
                    .queue_command(&SessionCommandEntry {
                        id: id.into(),
                        payload: SessionCommandPayload::RespondInput {
                            request_id: request_id.clone(),
                            answers: vec![UserInputAnswer {
                                question_id: question.id.clone(),
                                labels: vec![CU_SYSTEM_ACK.into()],
                            }],
                        },
                        issued_by: if remote {
                            "remote-phone".into()
                        } else {
                            core.device_id.clone()
                        },
                        issued_at: now,
                        based_on: None,
                        expires_at: None,
                        status: SessionCommandStatus::Pending,
                        resolution: None,
                        sent_at: Some(now),
                        dismissed: false,
                        author: author.map(str::to_owned),
                        forwarded_from: None,
                    })
                    .unwrap();
                core.doc_host.drain_commands(&handle).await;
                let status = handle
                    .doc()
                    .read_commands()
                    .unwrap()
                    .into_iter()
                    .find(|c| c.id == id)
                    .unwrap()
                    .status;
                assert_eq!(
                    status,
                    if remote || author.is_some() {
                        SessionCommandStatus::Rejected
                    } else {
                        SessionCommandStatus::Applied
                    }
                );
                assert!(m.sink.lock().unwrap().events.is_empty());
            }
            question
        }
    );
    assert_eq!(
        q.options,
        [
            cypher_proto::CU_ALLOW_SESSION_OPTION,
            cypher_proto::CU_BACKGROUND_OPTION,
            cypher_proto::CU_ALLOW_ALL_OPTION,
            cypher_proto::CU_DENY_OPTION,
        ]
    );
    let g = serde_json::from_str::<Value>(&reply.unwrap().text).unwrap()["visualGeneration"]
        .as_u64()
        .unwrap();
    let r = call_desktop_tool(&agent, chat, "desktop_act", click(g))
        .await
        .unwrap();
    assert!(!r.is_error, "{}", r.text);
    assert_eq!(m.sink.lock().unwrap().events.len(), 2);
    assert!(m.recorded_actions().is_empty());
    // Follow-up coordinate clicks reuse the active window binding cleanly without needing a new
    // generation bitmask.
    let r2 = call_desktop_tool(&agent, chat, "desktop_act", json!({"action":{"type":"click","x":100,"y":100}}))
        .await
        .unwrap();
    assert!(!r2.is_error, "{}", r2.text);
    assert_eq!(m.sink.lock().unwrap().events.len(), 4);
    core.desktop.stop_desktop_control(Some(chat));
}

#[tokio::test]
async fn zoomed_retina_negative_origin_is_bound_to_the_newest_crop() {
    let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
    let mut windows = sample_windows();
    let win = windows
        .iter_mut()
        .find(|w| w.window_id == WIN_SAFARI)
        .unwrap();
    win.bounds = Rect::new(-1200., -180., 600., 400.);
    win.display_id = 19;
    m.set_windows(windows);
    let _old = shot(&d).await;
    let r = d
        .execute_tool(
            "visual",
            "desktop_screenshot",
            json!({
                "windowId":WIN_SAFARI,"maxDimension":300,
                "region":{"x":-1100.,"y":-120.,"width":200.,"height":120.}
            }),
            None,
        )
        .await
        .unwrap();
    let crop: Value = serde_json::from_str(&r.text).unwrap();
    assert_eq!(crop["displayId"], 19);
    assert_eq!(crop["coordinateSpace"]["imageWidth"], 300);
    // Out-of-bounds image pixel against the newest crop is rejected.
    assert!(
        act(&d, json!({"action":{"type":"click","x":300,"y":90}}))
            .await
            .is_err()
    );
    // In-bounds pixel maps through the newest negative-origin crop cleanly without needing expectedGeneration.
    let r = act(&d, json!({"action":{"type":"click","x":150,"y":90}}))
        .await
        .unwrap();
    assert_eq!(r["deliveryRoute"], "system_input");
    let sink = m.sink.lock().unwrap();
    assert_eq!(sink.events.len(), 2);
    assert!(
        sink.events
            .iter()
            .all(|e| e.point.x == -1000. && e.point.y == -60.)
    );
}

#[tokio::test]
async fn intervening_during_notice_or_after_dispatch_cannot_reacquire() {
    // 1. UserActive during bounded pre-dispatch wait is recoverable: once idle, follow-up succeeds
    //    without poisoning session approvals or setting yielded=true.
    {
        let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
        let g = shot(&d).await;
        m.sink.lock().unwrap().busy = true;
        let active = act(&d, click(g)).await.unwrap();
        assert_eq!(active["status"], "user_active");
        assert!(m.sink.lock().unwrap().events.is_empty());
        m.sink.lock().unwrap().busy = false;
        let ok = act(&d, click(g)).await.unwrap();
        assert_eq!(ok["status"], "dispatched_unverified");
        assert_eq!(m.sink.lock().unwrap().events.len(), 2);
    }
    // 2. Mid-dispatch interruption (`SystemResult::Interrupted`) yields the lock and prevents
    //    blind follow-up actions without re-acquiring.
    {
        let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
        let g = shot(&d).await;
        m.sink.lock().unwrap().intervene_after = Some(1);
        assert!(act(&d, drag(g, 240)).await.is_err());
        let count = m.sink.lock().unwrap().events.len();
        assert_eq!(count, 2);
        let g2 = shot(&d).await;
        assert!(act(&d, click(g2)).await.is_err());
        assert_eq!(m.sink.lock().unwrap().events.len(), count);
        assert_eq!(m.sink.lock().unwrap().activations, 0);
    }
}

#[tokio::test]
async fn capabilities_do_not_override_explicit_mode_or_denied_end_point() {
    for mode in ["background", "foreground"] {
        let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
        let g = shot(&d).await;
        let mut args = click(g);
        args["focusMode"] = mode.into();
        let r = act(&d, args).await.unwrap();
        assert_eq!(
            r["deliveryRoute"],
            if mode == "background" {
                "background_pid"
            } else {
                "foreground"
            }
        );
        assert_eq!(m.sink.lock().unwrap().warnings, 0);
    }
    let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
    let mut windows = sample_windows();
    let mut popup = windows
        .iter()
        .find(|w| w.window_id == WIN_SAFARI)
        .unwrap()
        .clone();
    popup.window_id += 777;
    popup.bounds = Rect::new(230., 450., 100., 100.);
    popup.is_focused = false;
    windows.insert(0, popup);
    m.set_windows(windows);
    let g = shot(&d).await;
    assert!(act(&d, drag(g, 100)).await.is_err());
    assert!(m.sink.lock().unwrap().events.is_empty());
}

#[tokio::test]
async fn explicit_nonactivating_open_restricts_later_input_and_chromium_is_selected_before_post() {
    let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
    let mut windows = sample_windows();
    for w in &mut windows {
        if w.window_id == WIN_SAFARI {
            w.bundle_id = Some("com.google.Chrome".into());
        }
    }
    m.set_windows(windows);
    m.sink.lock().unwrap().visual = false;
    let g = shot(&d).await;
    assert_eq!(
        act(&d, click(g)).await.unwrap()["deliveryRoute"],
        "system_input"
    );
    assert!(m.recorded_actions().is_empty());
    let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
    let open = d
        .execute_tool(
            "visual",
            "desktop_windows",
            json!({
                "action":"open_app","appName":"Notes","activate":false,"observe":true
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!open.text.contains("visualGeneration"));
    let _ = act(&d, click(1)).await;
    assert_eq!(m.sink.lock().unwrap().warnings, 0);
    assert!(
        d.execute_tool(
            "visual",
            "desktop_windows",
            json!({"action":"focus","windowId":WIN_NOTES}),
            None
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn denied_chords_or_mid_text_input_cannot_spill_into_a_second_field() {
    // Destructive / system-escaping chords remain strictly denied in Tier 3 system input.
    for spec in [
        "cmd+q",
        "cmd+tab",
        "cmd+space",
        "ctrl+left",
        "cmd+shift+3",
        "cmd+h",
        "cmd+m",
    ] {
        let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
        let g = shot(&d).await;
        assert!(
            act(
                &d,
                json!({"expectedGeneration":g,"action":{"type":"hotkey","spec":spec}})
            )
            .await
            .is_err(),
            "destructive chord {spec} must remain denied"
        );
        assert!(m.sink.lock().unwrap().events.is_empty());
    }
    // Non-destructive editing/navigation chords (cmd+a, cmd+c, cmd+v, escape) are allowed in v3.
    {
        let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
        let _g = shot(&d).await;
        for spec in ["cmd+c", "cmd+v", "escape"] {
            let res = act(&d, json!({"action":{"type":"hotkey","spec":spec}}))
                .await
                .unwrap();
            assert_eq!(res["deliveryRoute"], "system_input", "{spec}");
        }
        assert!(m.sink.lock().unwrap().events.len() >= 6);
    }
    let (_dir, d, m, _) = rig(CU_SYSTEM_ACK);
    let g = shot(&d).await;
    m.sink.lock().unwrap().intervene_after = Some(1);
    let action = json!({"type":"type_text","text":"not-for-diagnostics, and another chunk"});
    let err = act(&d, json!({"expectedGeneration":g,"action":action}))
        .await
        .unwrap_err();
    assert!(err.contains("interrupted") && !err.contains("diagnostics"));
    let s = m.sink.lock().unwrap();
    assert_eq!(s.events.len(), 2);
    assert_eq!(s.events[1].kind, "keyUp");
    assert!(s.events[1].cleanup);
    assert_eq!(s.events[1].flags, 0);
}
