//! Engine and RPC tests; only synthetic metadata and the no-post sink.
use super::*;
use cypher_desktop_control::{SurfaceKind, UserDecision, WindowSurface};
use cypher_proto::{CU_CONTINUE_ACK, CU_RESUME_PREFIX, CU_STOP_OPTION, CU_SYSTEM_ACK};
use tokio::sync::oneshot;

#[tokio::test]
async fn delegated_checkpoint_matches_local_command_and_stops_three_runs_without_respawn() {
    use cypher_doc::{SessionCommandEntry, SessionCommandPayload, SessionCommandStatus};
    use std::sync::atomic::{AtomicUsize, Ordering};
    for (chat, proceed, act) in [
        ("decision-stop", false, false),
        ("decision-resume", true, true),
        ("decision-no-effect", true, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mock = build_mock_backend();
        mock.set_windows(windows(true, Some(UserDecision::Notifications)));
        let (parent, senders) = multi_chat_feed_harness(&[chat]);
        let registry = Arc::new(HarnessRegistry::new());
        registry.register(Arc::new(parent));
        let clients: Arc<Mutex<Option<Arc<RpcClient>>>> = Arc::new(Mutex::new(None));
        let slot = clients.clone();
        let starts = Arc::new(AtomicUsize::new(0));
        let launched = starts.clone();
        registry.register(Arc::new(
            TestHarness::new(HarnessId::Pi, "FixtureActor", move |req, ctrl| {
                launched.fetch_add(1, Ordering::SeqCst);
                let agent = slot.lock().unwrap().clone().unwrap();
                let token = ctrl
                    .host
                    .desktop_grant
                    .as_ref()
                    .unwrap()
                    .expose_to_driver()
                    .to_owned();
                let (tx, rx) = mpsc::unbounded_channel();
                tokio::spawn(async move {
                    let _ = tx.send(session_started(
                        HarnessId::Pi,
                        "actor",
                        &req.cwd,
                        "fixture",
                        "step",
                    ));
                    let call = |tool: &str, args: Value| {
                        agent.call_as::<DesktopToolReply>(
                            methods::DESKTOP_TOOL,
                            json!({"chatId":chat,"tool":tool,"args":args,
                    "desktopGrant":token,"toolCallId":"surface-step"}),
                        )
                    };
                    let observation = call("desktop_inspect_ui", json!({"windowId":WIN_SAFARI}))
                        .await
                        .unwrap();
                    if proceed {
                        let payload: Value = serde_json::from_str(&observation.text).unwrap();
                        assert_eq!(payload["status"], "resumed_reobserve");
                        assert_eq!(payload["dispatch"], "not_sent");
                        if act {
                            let r = call(
                                "desktop_act",
                                json!({"expectedGeneration":payload["generation"],
                            "action":{"type":"ax_press","refId":"e1"},"settleMs":0}),
                            )
                            .await
                            .unwrap();
                            assert!(!r.is_error, "{}", r.text);
                        }
                    }
                    let _ = tx.send(done_with(DoneStatus::Completed, Some("Claimed completion")));
                });
                Ok(support::channel_stream(rx))
            })
            .steering(),
        ));
        let core = EngineCore::assemble_with_desktop(
            dir.path(),
            registry,
            HarnessId::Mock,
            None,
            DesktopHostConfig::local_desktop()
                .with_backend(mock.clone())
                .with_host_pid(HOST_PID),
        )
        .unwrap();
        let agent = Arc::new(memory_client(core.agent_rpc_service()));
        *clients.lock().unwrap() = Some(agent.clone());
        core.desktop
            .set_settings(&ComputerUseSettings {
                enabled: true,
                ..Default::default()
            })
            .unwrap();
        core.workspace
            .create_chat(
                chat,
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
                        "fixture-actor",
                        None,
                    )),
                }),
                Some(dir.path().display().to_string()),
            )
            .unwrap();
        start_live_turn(&core, chat, SandboxLevel::WorkspaceWrite, &senders[chat]).await;
        let mut sub = core.sessions.subscribe(chat, 0).unwrap().1;
        let goal = json!({"goal":"Use the verified document once","app":"Safari"});
        let (reply, ()) = tokio::join!(
            call_desktop_tool(&agent, chat, "desktop_run", goal.clone()),
            async {
                answer_next_approval(&core, chat, &mut sub, cypher_proto::CU_BACKGROUND_OPTION)
                    .await;
                let (id, question) = loop {
                    let e = tokio::time::timeout(Duration::from_secs(3), sub.recv())
                        .await
                        .unwrap()
                        .unwrap();
                    if let AgentEvent::InputRequested {
                        request_id,
                        questions,
                    } = e.event
                    {
                        break (request_id, questions.into_iter().next().unwrap());
                    }
                };
                assert!(id.starts_with(CU_RESUME_PREFIX));
                assert_eq!(id, question.id);
                assert_eq!(question.options, ["Continue", "Show Safari", "Stop"]);
                let handle = core.doc_host.open(chat).unwrap();
                let forged = UserInputAnswer {
                    question_id: id.clone(),
                    labels: vec![CU_CONTINUE_ACK.into()],
                };
                assert!(
                    !core
                        .sessions
                        .respond_input(chat, &id, vec![forged.clone()])
                        .unwrap()
                );
                for attempt in ["remote", "routine", "old", "legacy", "person", "duplicate"] {
                    let mut answer = forged.clone();
                    if attempt == "legacy" {
                        answer.labels = vec!["Continue".into()];
                    }
                    if attempt == "old" {
                        answer.question_id.push_str("stale");
                    }
                    if attempt == "person" {
                        assert!(mock.recorded_actions().is_empty());
                        if proceed {
                            mock.set_windows(windows(false, None));
                        } else {
                            answer.labels = vec![CU_STOP_OPTION.into()];
                        }
                    }
                    let now = chrono::Utc::now().timestamp_millis();
                    handle
                        .doc()
                        .queue_command(&SessionCommandEntry {
                            id: attempt.into(),
                            payload: SessionCommandPayload::RespondInput {
                                request_id: id.clone(),
                                answers: vec![answer],
                            },
                            issued_by: if attempt == "remote" {
                                "phone".into()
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
                            author: (attempt == "routine").then(|| "routine".into()),
                            forwarded_from: None,
                        })
                        .unwrap();
                    core.doc_host.drain_commands(&handle).await;
                    let status = handle
                        .doc()
                        .read_commands()
                        .unwrap()
                        .into_iter()
                        .find(|c| c.id == attempt)
                        .unwrap()
                        .status;
                    assert_eq!(
                        status,
                        if attempt == "person" {
                            SessionCommandStatus::Applied
                        } else {
                            SessionCommandStatus::Rejected
                        },
                        "{attempt}"
                    );
                }
            }
        );
        let reply = reply.unwrap();
        let outcome: Value = serde_json::from_str(&reply.text).unwrap();
        assert_eq!(outcome["completed"], act, "{chat}: {}", reply.text);
        // `done_with` passes `result: None` (no textual summary), so goalVerified stays false.
        assert_eq!(outcome["goalVerified"], false);
        assert_eq!(reply.is_error, !act);
        assert_eq!(mock.recorded_actions().len(), usize::from(act));
        if !proceed {
            for next in [goal, json!({"goal":"Try focus instead","app":"Notes"})] {
                let r = call_desktop_tool(&agent, chat, "desktop_run", next)
                    .await
                    .unwrap();
                let v: Value = serde_json::from_str(&r.text).unwrap();
                assert!(r.is_error);
                assert_eq!(v["refusal"]["code"], "decision.stopped");
                assert_eq!(v["steps"], 0);
                assert!(core.desktop.active_lock_holder().is_none());
            }
        }
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(mock.sink.lock().unwrap().events.is_empty());
        senders[chat]
            .send(done_with(DoneStatus::Completed, None))
            .unwrap();
        core.shutdown().await;
    }
}

const CHILD: u32 = 403;
const CHAT: &str = "surface-fixture";

fn windows(child: bool, decision: Option<UserDecision>) -> Vec<WindowInfo> {
    let mut list = sample_windows();
    let host = list.iter_mut().find(|w| w.window_id == WIN_SAFARI).unwrap();
    host.is_focused = !child;
    host.surface = Some(WindowSurface {
        root_id: WIN_SAFARI,
        window_id: if child { CHILD } else { WIN_SAFARI },
        focused_id: if child { CHILD } else { WIN_SAFARI },
        blocking: child,
        kind: if child {
            SurfaceKind::Sheet
        } else {
            SurfaceKind::Window
        },
        epoch: SAFARI_PID.into(),
        stamp: if child { 12 } else { 11 },
        root_stamp: 7,
        decision,
        decision_prompt: None,
    });
    if child {
        let mut sheet = host.clone();
        sheet.window_id = CHILD;
        sheet.bounds = Rect::new(200., 500., 240., 150.);
        sheet.is_focused = true;
        list.insert(0, sheet);
    }
    list
}

type Answer = (String, oneshot::Sender<Vec<UserInputAnswer>>);

fn rig(
    mock: &Arc<MockDesktopBackend>,
) -> (
    tempfile::TempDir,
    DesktopController,
    mpsc::UnboundedReceiver<Answer>,
) {
    let (dir, d) = isolated_controller(mock.clone());
    let (tx, rx) = mpsc::unbounded_channel();
    d.set_approval_bridge(Some(Arc::new(move |_, qs| {
        assert_eq!(qs.len(), 1);
        let q = &qs[0];
        let (sender, receiver) = oneshot::channel();
        if q.id.starts_with(CU_RESUME_PREFIX) {
            assert_eq!(q.options, ["Continue", "Show Safari", "Stop"]);
            assert!(q.question.contains("com.apple.Safari"));
            tx.send((q.id.clone(), sender)).unwrap();
        } else {
            assert!(q.id.starts_with("computer-use-app-"));
            sender
                .send(vec![UserInputAnswer {
                    question_id: q.id.clone(),
                    labels: vec![CU_SYSTEM_ACK.into()],
                }])
                .unwrap();
        }
        Ok(receiver)
    })));
    (dir, d, rx)
}

fn answer((id, tx): Answer, labels: &[&str]) {
    tx.send(vec![UserInputAnswer {
        question_id: id,
        labels: labels.iter().map(|s| s.to_string()).collect(),
    }])
    .unwrap();
}

async fn inspect(d: &DesktopController) -> Value {
    let reply = d
        .execute_tool(
            CHAT,
            "desktop_inspect_ui",
            json!({"windowId":WIN_SAFARI}),
            None,
        )
        .await
        .unwrap();
    serde_json::from_str(&reply.text).unwrap()
}

#[tokio::test]
async fn permission_preempts_any_target_and_ack_reobserves_without_replaying() {
    for (tool, args) in [
        (
            "desktop_act",
            json!({"action":{"type":"hotkey","key":"return"}}),
        ),
        (
            "desktop_act",
            json!({"action":{"type":"ax_press","refId":"e1"},"expectedGeneration":1}),
        ),
        (
            "desktop_act",
            json!({"actions":[{"type":"click","x":205,"y":505},{"type":"type_text","text":"old"}]}),
        ),
        (
            "desktop_windows",
            json!({"action":"focus","windowId":WIN_NOTES}),
        ),
        (
            "desktop_windows",
            json!({"action":"open_app","bundleId":"com.apple.Notes","activate":true}),
        ),
        ("desktop_screenshot", json!({"windowId":WIN_NOTES})),
        (
            "desktop_windows",
            json!({"action":"open_browser","url":"https://example.com/"}),
        ),
    ] {
        let m = build_mock_backend();
        m.set_windows(windows(false, None));
        m.sink.lock().unwrap().visual = true;
        let (_dir, d, mut rx) = rig(&m);
        let old = inspect(&d).await;
        m.set_windows(windows(true, Some(UserDecision::Notifications)));
        let (reply, ()) = tokio::join!(d.execute_tool(CHAT, tool, args, None), async {
            let first = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let old_id = first.0.clone();
            assert!(d.active_coordinate_space(CHAT).is_none());
            assert!(m.recorded_actions().is_empty());
            answer(first, &[CU_CONTINUE_ACK]);
            let second = rx.recv().await.unwrap();
            assert_ne!(second.0, old_id);
            assert!(m.sink.lock().unwrap().events.is_empty());
            m.sink.lock().unwrap().activity += 1;
            m.set_windows(windows(false, None));
            answer(second, &[CU_CONTINUE_ACK]);
        });
        let reply = reply.unwrap();
        assert!(!reply.is_error);
        let body: Value = serde_json::from_str(&reply.text).unwrap();
        assert_eq!(body["status"], "resumed_reobserve");
        assert_eq!(body["completed"], false);
        assert_eq!(body["dispatch"], "not_sent");
        assert_ne!(body["generation"], old["generation"]);
        assert_eq!(body["window"]["windowId"], WIN_SAFARI);
        assert!(m.recorded_actions().is_empty());
        assert!(m.recorded_open_app_activates().is_empty());
        assert!(m.sink.lock().unwrap().events.is_empty());
        let before = json!({"action":{"type":"ax_press","refId":"e1"},"expectedGeneration":old["generation"]});
        assert!(
            d.execute_tool(CHAT, "desktop_act", before, None)
                .await
                .is_err()
        );
        let action = json!({"action":{"type":"ax_press","refId":"e1"},"expectedGeneration":body["generation"],"settleMs":0});
        d.execute_tool(CHAT, "desktop_act", action.clone(), None)
            .await
            .unwrap();
        assert!(
            d.execute_tool(CHAT, "desktop_act", action, None)
                .await
                .is_err()
        );
        assert_eq!(m.recorded_actions().len(), 1);
        d.shutdown();
    }
}

#[tokio::test]
async fn stop_timeout_cancel_revocation_and_identity_changes_never_resume() {
    for case in [
        "stop", "stale", "mixed", "drop", "timeout", "esc", "revoke", "cancel", "pid", "epoch",
        "closed", "focus", "root",
    ] {
        let m = build_mock_backend();
        m.set_windows(windows(true, Some(UserDecision::Location)));
        let (_dir, d, mut rx) = rig(&m);
        let wrapped = d.clone();
        let pending = tokio::spawn(async move {
            wrapped
                .execute_tool(
                    CHAT,
                    "desktop_inspect_ui",
                    json!({"windowId":WIN_SAFARI}),
                    None,
                )
                .await
        });
        let mut q = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        match case {
            "stop" => answer(q, &[CU_STOP_OPTION]),
            "stale" => {
                q.0.push_str("-old");
                answer(q, &[CU_CONTINUE_ACK]);
            }
            "mixed" => answer(q, &[CU_CONTINUE_ACK, CU_STOP_OPTION]),
            "drop" => drop(q),
            "timeout" => {
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(76)).await;
                q.1.closed().await;
                tokio::time::resume();
            }
            "esc" => {
                assert!(m.trigger_escape());
                q.1.closed().await;
            }
            "cancel" => {
                d.stop_desktop_control(Some(CHAT));
                q.1.closed().await;
            }
            "revoke" => {
                d.set_settings(&ComputerUseSettings::default()).unwrap();
                q.1.closed().await;
            }
            _ => {
                let mut live = windows(false, None);
                let w = live.iter_mut().find(|w| w.window_id == WIN_SAFARI).unwrap();
                match case {
                    "epoch" => m.sink.lock().unwrap().process_change = 1,
                    "pid" => w.pid += 1,
                    "focus" => w.surface.as_mut().unwrap().focused_id = WIN_NOTES,
                    "closed" => live.clear(),
                    "root" => w.surface.as_mut().unwrap().root_stamp += 1,
                    _ => unreachable!(),
                }
                m.set_windows(live);
                answer(q, &[CU_CONTINUE_ACK]);
            }
        }
        let outcome = tokio::time::timeout(Duration::from_secs(2), pending)
            .await
            .unwrap()
            .unwrap();
        let err_text = outcome.expect_err(&format!("{case}: expected error")).to_string();
        let expected_code = match case {
            "stop" | "stale" | "mixed" | "drop" => "decision.stopped",
            "timeout" => "decision.timeout",
            "esc" => "decision.escape",
            "cancel" | "revoke" => "decision.cancelled",
            "epoch" | "pid" | "closed" => "decision.session-changed",
            "root" => "decision.target-changed",
            "focus" => "decision.focus-changed",
            _ => unreachable!(),
        };
        assert!(
            err_text.contains(expected_code),
            "{case}: expected {expected_code}, got {err_text}"
        );
        // Never misattribute a permission-prompt timeout as StopRequested / stopped by user!
        if case == "timeout" {
            assert!(!err_text.contains("decision.stopped"));
            assert!(!err_text.contains("stopped by user"));
        }
        assert!(d.active_lock_holder().is_none(), "{case}");
        assert!(!m.is_esc_monitor_active(), "{case}");
        assert!(m.recorded_actions().is_empty());
        assert!(m.sink.lock().unwrap().events.is_empty());
        if case != "revoke" {
            for _ in 0..3 {
                let r = d
                    .execute_tool(
                        CHAT,
                        "desktop_windows",
                        json!({"action":"focus","windowId":WIN_NOTES}),
                        None,
                    )
                    .await
                    .unwrap();
                assert!(
                    r.is_error && r.text.contains(expected_code),
                    "{case}: follow-up expected {expected_code}, got {}",
                    r.text
                );
                assert!(d.active_lock_holder().is_none());
            }
            assert!(rx.try_recv().is_err());
            d.release_for_chat(
                CHAT,
                cypher_engine::computer_use::ReleaseReason::TurnCompleted,
            );
            m.sink.lock().unwrap().process_change = 0;
            m.set_windows(windows(false, None));
            assert!(inspect(&d).await["generation"].is_u64());
        }
        d.shutdown();
    }
}

#[tokio::test]
async fn focus_failure_retires_old_context_and_movement_requires_fresh_observation() {
    let m = build_mock_backend();
    m.set_windows(windows(false, None));
    let (_dir, d, _rx) = rig(&m);
    let old = inspect(&d).await;
    let mut moved = windows(false, None);
    moved
        .iter_mut()
        .find(|w| w.window_id == WIN_SAFARI)
        .unwrap()
        .bounds
        .x += 43.;
    m.set_windows(moved);
    let press =
        json!({"action":{"type":"ax_press","refId":"e1"},"expectedGeneration":old["generation"]});
    let moved = d
        .execute_tool(CHAT, "desktop_act", press.clone(), None)
        .await
        .unwrap();
    let state: Value = serde_json::from_str(&moved.text).unwrap();
    assert_eq!(state["status"], "surface_changed");
    assert_eq!(state["dispatch"], "not_sent");
    assert_ne!(state["generation"], old["generation"]);
    assert!(
        d.execute_tool(CHAT, "desktop_act", press, None)
            .await
            .is_err()
    );
    m.set_focus_fails(true);
    assert!(
        d.execute_tool(
            CHAT,
            "desktop_windows",
            json!({"action":"focus","windowId":WIN_NOTES}),
            None
        )
        .await
        .is_err()
    );
    assert!(d.active_coordinate_space(CHAT).is_none());
    assert!(
        d.execute_tool(
            CHAT,
            "desktop_act",
            json!({"expectedGeneration":state["generation"],
        "action":{"type":"ax_press","refId":"e1"}}),
            None
        )
        .await
        .is_err()
    );
    assert!(m.recorded_actions().is_empty());
    assert!(m.sink.lock().unwrap().events.is_empty());
}

#[tokio::test]
async fn post_visual_activity_is_not_cleared_by_an_ordinary_sheet_transition() {
    let m = build_mock_backend();
    m.set_windows(windows(false, None));
    m.sink.lock().unwrap().visual = true;
    let (_dir, d, _rx) = rig(&m);
    let r = d
        .execute_tool(
            CHAT,
            "desktop_screenshot",
            json!({"windowId":WIN_SAFARI}),
            None,
        )
        .await
        .unwrap();
    let state: Value = serde_json::from_str(&r.text).unwrap();
    let intent = json!({"expectedGeneration":state["visualGeneration"],"action":{"type":"click","x":50,"y":50}});
    let click = d
        .execute_tool(CHAT, "desktop_act", intent.clone(), None)
        .await
        .unwrap();
    assert!(!click.is_error, "{}", click.text);
    // Harmless cursor movement between tool calls does not poison the session; an ordinary sheet
    // opening cleanly returns `surface_changed` without sending any click to the new sheet.
    m.sink.lock().unwrap().activity += 1;
    m.set_windows(windows(true, None));
    let transitioned = d
        .execute_tool(CHAT, "desktop_act", intent, None)
        .await
        .unwrap();
    assert!(!transitioned.is_error);
    let body: Value = serde_json::from_str(&transitioned.text).unwrap();
    assert_eq!(body["status"], "surface_changed");
    assert_eq!(body["dispatch"], "not_sent");
    assert_eq!(body["window"]["windowId"], CHILD);
    assert_eq!(m.sink.lock().unwrap().events.len(), 2);
}

#[tokio::test]
async fn ordinary_sheet_auto_visual_is_child_relative_and_switches_retire_generations() {
    let m = build_mock_backend();
    m.set_windows(windows(true, None));
    m.sink.lock().unwrap().visual = true;
    let (_dir, d, _rx) = rig(&m);
    let shot = d
        .execute_tool(
            CHAT,
            "desktop_screenshot",
            json!({"windowId":WIN_SAFARI}),
            None,
        )
        .await
        .unwrap();
    let img: Value = serde_json::from_str(&shot.text).unwrap();
    assert_eq!(img["windowId"], CHILD);
    assert_eq!(img["coordinateSpace"]["originX"], 200.);
    assert_eq!(img["coordinateSpace"]["originY"], 500.);
    assert_eq!(img["surface"]["rootId"], WIN_SAFARI);
    let action = json!({"action":{"type":"click","x":40,"y":40}});
    let r = d
        .execute_tool(CHAT, "desktop_act", action.clone(), None)
        .await
        .unwrap();
    assert!(!r.is_error, "{}", r.text);
    {
        let sink = m.sink.lock().unwrap();
        assert_eq!(sink.events.len(), 2);
        assert_eq!(
            sink.events[0].point,
            cypher_desktop_control::Point::new(220., 520.)
        );
        assert_eq!(sink.activations, 0);
    }
    // When the sheet closes, the next desktop_act returns `surface_changed` without sending input
    // and refreshes the observation onto the host window; AX refs from the old surface are retired.
    let sheet_ax = d
        .execute_tool(CHAT, "desktop_inspect_ui", json!({}), None)
        .await
        .unwrap();
    let old_ax_gen = serde_json::from_str::<Value>(&sheet_ax.text).unwrap()["generation"]
        .as_u64()
        .unwrap();
    m.set_windows(windows(false, None));
    let transitioned = d
        .execute_tool(CHAT, "desktop_act", action, None)
        .await
        .unwrap();
    let body: Value = serde_json::from_str(&transitioned.text).unwrap();
    assert_eq!(body["status"], "surface_changed");
    assert_eq!(body["dispatch"], "not_sent");
    assert_eq!(body["window"]["windowId"], WIN_SAFARI);
    assert!(
        d.execute_tool(
            CHAT,
            "desktop_act",
            json!({"action":{"type":"ax_press","refId":"e1"},"expectedGeneration":old_ax_gen}),
            None
        )
        .await
        .is_err(),
        "AX refs from retired child surface must be invalidated"
    );
    assert_eq!(m.sink.lock().unwrap().events.len(), 2);
}

#[tokio::test]
async fn sheet_between_batch_steps_stops_at_boundary_and_never_resends() {
    let m = build_mock_backend();
    m.set_windows(windows(false, None));
    let (_dir, d, mut rx) = rig(&m);
    inspect(&d).await;
    let weak = Arc::downgrade(&m);
    m.set_action_hook(Some(Arc::new(move |_| {
        weak.upgrade()
            .unwrap()
            .set_windows(windows(true, Some(UserDecision::System)))
    })));
    let (result,())=tokio::join!(d.execute_tool(CHAT,"desktop_act",
        json!({"focusMode":"background","actions":[{"type":"hotkey","key":"tab"},{"type":"hotkey","key":"return"}]}),None),
        async {
            let q=tokio::time::timeout(Duration::from_secs(2),rx.recv()).await.unwrap().unwrap();
            m.set_windows(windows(false,None));
            answer(q,&[CU_CONTINUE_ACK]);
        });
    let body: Value = serde_json::from_str(&result.unwrap().text).unwrap();
    assert_eq!(body["dispatch"], "possibly_partial");
    assert_eq!(m.recorded_actions().len(), 1);
    assert!(m.sink.lock().unwrap().events.is_empty());
}

#[tokio::test]
async fn v3_permission_prompt_summary_show_app_polling_auto_resume_and_gentle_continue() {
    use cypher_desktop_control::DecisionPrompt;

    let dir = tempfile::tempdir().unwrap();
    let mock = build_mock_backend();
    let maps_windows = |with_prompt: bool| -> Vec<WindowInfo> {
        let mut list = sample_windows();
        let host = list.iter_mut().find(|w| w.window_id == WIN_SAFARI).unwrap();
        host.app_name = "Maps".into();
        host.bundle_id = Some("com.apple.Maps".into());
        host.title = "Maps".into();
        host.is_focused = !with_prompt;
        host.surface = Some(WindowSurface {
            root_id: WIN_SAFARI,
            window_id: if with_prompt { CHILD } else { WIN_SAFARI },
            focused_id: if with_prompt { CHILD } else { WIN_SAFARI },
            blocking: with_prompt,
            kind: if with_prompt {
                SurfaceKind::Dialog
            } else {
                SurfaceKind::Window
            },
            decision: with_prompt.then_some(UserDecision::Notifications),
            decision_prompt: with_prompt.then(|| DecisionPrompt {
                title: Some("Notifications".into()),
                buttons: vec!["Not Now".into(), "Enable Notifications".into()],
                summary: "Maps · Notifications (Not Now / Enable Notifications)".into(),
            }),
            stamp: if with_prompt { 91 } else { 90 },
            root_stamp: 90,
            epoch: mock.process_epoch(SAFARI_PID).unwrap_or(1),
        });
        if with_prompt {
            let mut dialog = host.clone();
            dialog.window_id = CHILD;
            dialog.is_focused = true;
            list.insert(0, dialog);
        }
        list
    };
    mock.set_windows(maps_windows(true));

    let (harness, senders) = multi_chat_feed_harness(&["chat-maps-pause"]);
    let core = assemble_desktop_core(
        dir.path(),
        harness,
        mock.clone(),
        true,
        Duration::from_secs(60),
    );
    create_chat(
        &core,
        "chat-maps-pause",
        "Maps Pause",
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
        "chat-maps-pause",
        SandboxLevel::WorkspaceWrite,
        &senders["chat-maps-pause"],
    )
    .await;

    let (_replay, mut sub) = core.sessions.subscribe("chat-maps-pause", 0).unwrap();
    let (reply, ()) = tokio::join!(
        call_desktop_tool(
            &agent,
            "chat-maps-pause",
            "desktop_inspect_ui",
            json!({ "windowId": WIN_SAFARI }),
        ),
        async {
            // 1. Approve Maps first.
            let (app_req_id, app_q) = loop {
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
            assert!(app_q.id.starts_with("computer-use-app-"));
            core.sessions
                .respond_input(
                    "chat-maps-pause",
                    &app_req_id,
                    vec![UserInputAnswer {
                        question_id: app_q.id,
                        labels: vec![cypher_proto::CU_ALLOW_SESSION_ACK.into()],
                    }],
                )
                .unwrap();

            // 2. Permission prompt pause card appears with sanitized summary + [Continue, Show Maps, Stop].
            async fn next_pause_card(
                sub: &mut tokio::sync::broadcast::Receiver<JournaledEvent>,
            ) -> (String, cypher_proto::UserInputQuestion) {
                loop {
                    let je = tokio::time::timeout(Duration::from_secs(3), sub.recv())
                        .await
                        .unwrap()
                        .unwrap();
                    if let AgentEvent::InputRequested {
                        request_id,
                        questions,
                    } = je.event
                    {
                        return (request_id, questions.into_iter().next().unwrap());
                    }
                }
            }
            let (mut req_id, q0) = next_pause_card(&mut sub).await;
            assert!(req_id.starts_with(CU_RESUME_PREFIX));
            assert_eq!(q0.options, ["Continue", "Show Maps", "Stop"]);
            assert!(
                q0.question
                    .contains("Maps · Notifications (Not Now / Enable Notifications)"),
                "pause card must display sanitized prompt summary: {}",
                q0.question
            );

            // 3. Clicking `Show Maps` invokes `present_window_for_user` WITHOUT dismissing the pause wait!
            let shown = client
                .present_desktop_pause_window("chat-maps-pause", &req_id)
                .await
                .unwrap();
            assert!(shown.presented);
            assert_eq!(
                mock.recorded_present_windows(),
                vec![(SAFARI_PID, Some(CHILD))]
            );

            // 4. Clicking `Continue` 3 times via the real local SessionCommand path while the
            //    prompt is STILL open keeps waiting gently with non-fatal feedback (NEVER
            //    hard-terminating after 2 clicks!).
            let handle = core.doc_host.open("chat-maps-pause").unwrap();
            for attempt in 1..=3 {
                let now = chrono::Utc::now().timestamp_millis();
                let cmd_id = format!("continue-attempt-{attempt}");
                handle
                    .doc()
                    .queue_command(&cypher_doc::SessionCommandEntry {
                        id: cmd_id.clone(),
                        payload: cypher_doc::SessionCommandPayload::RespondInput {
                            request_id: req_id.clone(),
                            answers: vec![UserInputAnswer {
                                question_id: req_id.clone(),
                                labels: vec![CU_CONTINUE_ACK.into()],
                            }],
                        },
                        issued_by: core.device_id.clone(),
                        issued_at: now,
                        based_on: None,
                        expires_at: None,
                        status: cypher_doc::SessionCommandStatus::Pending,
                        resolution: None,
                        sent_at: Some(now),
                        dismissed: false,
                        author: None,
                        forwarded_from: None,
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
                    cypher_doc::SessionCommandStatus::Applied,
                    "continue attempt {attempt} must be applied via local command"
                );
                let (new_id, new_q) = next_pause_card(&mut sub).await;
                assert_ne!(new_id, req_id);
                assert_eq!(new_q.options, ["Continue", "Show Maps", "Stop"]);
                assert!(
                    new_q.question.contains("still open") && new_q.question.contains("Show Maps"),
                    "gentle retry hint expected on attempt {attempt}: {}",
                    new_q.question
                );
                req_id = new_id;
            }

            // 5. User handles the permission prompt directly in Maps WITHOUT clicking Continue:
            //    ~500ms background polling detects prompt closed, drops rx (emitting InputResolved
            //    so the UI card auto-dismisses!), and resumes seamlessly!
            mock.set_windows(maps_windows(false));
            let resolved_id = loop {
                let je = tokio::time::timeout(Duration::from_secs(3), sub.recv())
                    .await
                    .unwrap()
                    .unwrap();
                if let AgentEvent::InputResolved { request_id } = je.event {
                    break request_id;
                }
            };
            assert_eq!(
                resolved_id, req_id,
                "background polling must auto-dismiss the active pause card via InputResolved"
            );
        }
    );

    let reply = reply.unwrap();
    assert!(!reply.is_error, "{reply:?}");
    let body: Value = serde_json::from_str(&reply.text).unwrap();
    assert_eq!(body["status"], "resumed_reobserve");
    assert_eq!(body["dispatch"], "not_sent");
    assert_eq!(body["window"]["windowId"], WIN_SAFARI);
    assert!(
        mock.recorded_actions().is_empty(),
        "auto-resume must not replay any stale click"
    );

    senders["chat-maps-pause"]
        .send(done_with(DoneStatus::Completed, None))
        .unwrap();
    core.shutdown().await;
}

#[tokio::test]
async fn dismissing_ordinary_sheet_clears_awaiting_observation_for_host_window() {
    let m = build_mock_backend();
    m.set_windows(windows(true, None));
    m.set_ui_tree(
        CHILD,
        UiNode::new("AXSheet")
            .with_title("Find Options")
            .with_bounds(Rect::new(200.0, 500.0, 200.0, 160.0))
            .with_children(vec![
                UiNode::new("AXButton")
                    .with_title("OK")
                    .with_actions(["AXPress"])
                    .with_bounds(Rect::new(260.0, 610.0, 80.0, 30.0)),
            ]),
    );
    let (_dir, d, _rx) = rig(&m);

    // 1. Inspect the host window while an ordinary non-permission sheet (CHILD) is attached.
    let sheet_obs = inspect(&d).await;
    assert_eq!(sheet_obs["windowId"], CHILD);
    assert_eq!(sheet_obs["surface"]["rootId"], WIN_SAFARI);

    // 2. Pressing OK on the sheet dismisses CHILD, leaving only host WIN_SAFARI.
    let dismiss_mock = m.clone();
    m.set_action_hook(Some(Arc::new(move |action| {
        if matches!(action, cypher_desktop_control::DesktopAction::AxPress { .. }) {
            dismiss_mock.set_windows(windows(false, None));
        }
    })));
    let dismissed = d
        .execute_tool(
            CHAT,
            "desktop_act",
            json!({
                "expectedGeneration": sheet_obs["generation"],
                "action": {"type": "ax_press", "refId": "e1"}
            }),
            None,
        )
        .await
        .unwrap();
    assert!(!dismissed.is_error, "{}", dismissed.text);
    let body: Value = serde_json::from_str(&dismissed.text).unwrap();
    assert_eq!(body["status"], "surface_changed");
    assert_eq!(body["dispatch"], "dispatched_unverified");
    assert_eq!(body["window"]["windowId"], WIN_SAFARI);

    // 3. The fresh observation of host WIN_SAFARI must satisfy the pending observation barrier
    //    set for the dismissed sheet CHILD — the very next desktop_act must NOT hit [effect.unobserved].
    m.set_action_hook(None);
    let next = d
        .execute_tool(
            CHAT,
            "desktop_act",
            json!({"action":{"type":"click","x":120,"y":120},"screenshotAfter":false}),
            None,
        )
        .await;
    assert!(
        next.is_ok(),
        "acting on host window after sheet dismissal must not deadlock on [effect.unobserved]: {next:?}"
    );
    assert_eq!(m.recorded_actions().len(), 2);

    // 4. Closing a standalone window (where window_id == root_id) and listing windows also
    //    clears awaiting_observation once neither the window nor its root exists anymore.
    let close_mock = m.clone();
    m.set_action_hook(Some(Arc::new(move |action| {
        if matches!(action, cypher_desktop_control::DesktopAction::AxPress { .. }) {
            let remaining: Vec<_> = windows(false, None)
                .into_iter()
                .filter(|w| w.window_id != WIN_SAFARI)
                .collect();
            close_mock.set_windows(remaining);
        }
    })));
    let host_obs = inspect(&d).await;
    assert_eq!(host_obs["windowId"], WIN_SAFARI);
    let _ = d
        .execute_tool(
            CHAT,
            "desktop_act",
            json!({
                "expectedGeneration": host_obs["generation"],
                "action": {"type": "ax_press", "refId": "e1"},
                "screenshotAfter": false
            }),
            None,
        )
        .await;
    m.set_action_hook(None);
    let list_reply = d
        .execute_tool(CHAT, "desktop_windows", json!({"action":"list"}), None)
        .await
        .unwrap();
    assert!(!list_reply.is_error, "{}", list_reply.text);
    // Now inspect & act on surviving WIN_NOTES without deadlocking on closed WIN_SAFARI.
    let notes_obs = d
        .execute_tool(
            CHAT,
            "desktop_inspect_ui",
            json!({"windowId": WIN_NOTES}),
            None,
        )
        .await
        .unwrap();
    assert!(!notes_obs.is_error, "{}", notes_obs.text);
    let notes_act = d
        .execute_tool(
            CHAT,
            "desktop_act",
            json!({"action":{"type":"click","x":760,"y":460},"screenshotAfter":false}),
            None,
        )
        .await;
    assert!(
        notes_act.is_ok(),
        "acting on another window after standalone window closed and windows were listed must succeed: {notes_act:?}"
    );
}
