//! A visual ticket belongs to a single approved window observation, never to
//! a display, preview handle, AX ref, browser generation or caller-supplied PID.
use super::*;
use cypher_desktop_control::system::{SystemInput, SystemResult, VisualFrame};

pub(super) fn capture(
    backend: &dyn DesktopBackend,
    policy: &AccessPolicy,
    cancel: &CancellationToken,
    win: Option<&WindowInfo>,
    request: ScreenshotRequest,
    epoch: Option<u64>,
) -> Result<(ScreenshotOutput, Option<VisualFrame>), DesktopError> {
    let unchanged = || -> Result<(), DesktopError> {
        if let Some(w) = win.filter(|w| w.surface.is_some()) {
            let mut verified = verify_window(backend, policy, w)?;
            verified.surface = backend.resolve_surface(&verified, policy, cancel)?;
            if !surface::same_surface(w, &verified) {
                return Err(stale_window());
            }
        }
        Ok(())
    };
    unchanged()?;
    let target = win.filter(|w| w.is_on_screen && epoch.is_some() && !request.include_cursor);
    let observed = std::time::Instant::now();
    let before = target.and_then(|w| backend.system_environment(w));
    let image = approved_operation(cancel, win, None, || {
        backend.capture_screenshot(&request, policy)
    })?;
    unchanged()?;
    let frame = before
        .filter(|e| {
            Some(e.process) == epoch && target.and_then(|w| backend.system_environment(w)) == before
        })
        .map(|environment| VisualFrame {
            // JS-safe and disjoint from the isolated browser namespace.
            generation: (1 << 51) | (uuid::Uuid::new_v4().as_u128() as u64 & ((1 << 51) - 1)),
            observed,
            environment,
            request,
            image: image.clone(),
        });
    Ok((image, frame))
}

fn fresh_required() -> DesktopToolError {
    DesktopToolError::ToolFailed("[system.not-sent] No input sent. Capture this window (not display) without cursor, locate the target again and pass its visualGeneration as expectedGeneration. If unavailable, stop.".into())
}

impl DesktopController {
    /// An input can legitimately open/close a sheet. Carry the original
    /// physical-activity fence across that transition, but never refresh it
    /// from a new screenshot or silently acquire a sibling app/window.
    pub(super) async fn transition_system_target(
        &self,
        guard: &DesktopGuard,
        previous: &WindowInfo,
        selected: &WindowInfo,
    ) -> Result<(), DesktopToolError> {
        let prior = lock(&self.inner.lock_state)
            .as_ref()
            .filter(|s| s.lock_id == guard.lock_id)
            .and_then(|s| s.system_target.clone());
        let Some((old, activity)) = prior else {
            return Ok(());
        };
        if !same_window(&old, previous) {
            return self.check_handoff(guard).await;
        }
        let backend = guard.backend.clone();
        let next = selected.clone();
        let actual = tokio::task::spawn_blocking(move || backend.system_environment(&next))
            .await
            .ok()
            .flatten();
        let mut slot = lock(&self.inner.lock_state);
        let active = slot
            .as_mut()
            .filter(|s| s.lock_id == guard.lock_id)
            .ok_or_else(unauthorized)?;
        if !active.yielded
            && actual.is_some_and(|e| {
                e.activity == activity
                    && e.front == selected.pid
                    && e.focused_window == selected.window_id
                    && Some(e.process) == selected.surface.as_ref().map(|s| s.epoch)
            })
        {
            active.system_target = Some((selected.clone(), activity));
            return Ok(());
        }
        active.yielded = true;
        Err(DesktopToolError::ToolFailed("[system.yielded] User activity or focus changed during surface transition. No further input; stop.".into()))
    }

    /// Do not turn a later screenshot into permission to take control back
    /// from a user who intervened between tools. This includes explicit focus.
    pub(super) async fn check_handoff(&self, guard: &DesktopGuard) -> Result<(), DesktopToolError> {
        let yielded = || {
            DesktopToolError::ToolFailed(
            "[system.yielded] User activity or focus changed. No further input; stop and ask the user.".into())
        };
        let target = {
            let slot = lock(&self.inner.lock_state);
            let s = slot
                .as_ref()
                .filter(|s| s.lock_id == guard.lock_id && !s.yielded)
                .ok_or_else(yielded)?;
            s.system_target.clone()
        };
        if let Some((win, activity)) = target {
            let backend = guard.backend.clone();
            let epoch = self.inner.system_epoch(guard.chat_id(), &win);
            let ok = tokio::task::spawn_blocking(move || {
                backend.system_environment(&win).is_some_and(|env| {
                    env.activity == activity
                        && env.front == win.pid
                        && env.focused_window == win.window_id
                        && Some(env.process) == epoch
                })
            })
            .await
            .unwrap_or(false);
            if !ok {
                if let Some(s) = lock(&self.inner.lock_state)
                    .as_mut()
                    .filter(|s| s.lock_id == guard.lock_id)
                {
                    s.yielded = true;
                }
                return Err(yielded());
            }
        }
        Ok(())
    }

    pub(super) async fn plan_visual(
        &self,
        guard: &DesktopGuard,
        win: &WindowInfo,
        actions: &[DesktopAction],
    ) -> Result<bool, DesktopToolError> {
        let continuing = lock(&self.inner.lock_state)
            .as_ref()
            .and_then(|s| s.system_target.as_ref())
            .is_some_and(|(w, _)| same_window(w, win));
        let backend = guard.backend.clone();
        let win = win.clone();
        let policy = guard.policy.clone();
        let cancel = guard.cancel.clone();
        let actions = actions.to_vec();
        tokio::task::spawn_blocking(move || {
            verify_window(backend.as_ref(), &policy, &win)?;
            for action in &actions {
                if matches!(
                    action,
                    DesktopAction::AxPress { .. }
                        | DesktopAction::AxMenu { .. }
                        | DesktopAction::AxSetValue { .. }
                        | DesktopAction::Wait { .. }
                ) {
                    continue;
                }
                if (continuing
                    && matches!(
                        action,
                        DesktopAction::TypeText { .. } | DesktopAction::Hotkey { .. }
                    ))
                    || cypher_desktop_control::is_chromium_family_bundle_id(
                        win.bundle_id.as_deref(),
                    )
                    || backend.needs_system_input(&win, action, &policy, &cancel)?
                {
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .await
        .map_err(|_| failed(stale_window()))?
        .map_err(failed)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_visual(
        &self,
        guard: &DesktopGuard,
        win: &WindowInfo,
        action: &DesktopAction,
        epoch: u64,
        generation: Option<u64>,
        grant: Option<&str>,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        let id = (win.pid, win.window_id);
        let lock_id = guard.lock_id;
        let (frame, run, worker) = {
            let mut slot = lock(&self.inner.lock_state);
            let s = slot
                .as_mut()
                .filter(|s| s.lock_id == lock_id && !s.yielded)
                .ok_or_else(fresh_required)?;
            let frame = s
                .visual
                .as_ref()
                .filter(|f| {
                    Some(f.generation) == generation
                        && f.environment.process == epoch
                        && f.image.window_id == Some(win.window_id)
                        && s.last_screenshot.is_some_and(|shot| {
                            shot.coordinate_space == f.image.coordinate_space
                                && shot.window_id == f.image.window_id
                                && shot.display_id == f.image.display_id
                        })
                })
                .ok_or_else(fresh_required)?;
            // Once this window has been brought forward there is no second
            // activation on loss of focus, even with a newer observation.
            if s.system_target
                .as_ref()
                .is_some_and(|(w, _)| (w.pid, w.window_id) == id)
                && (frame.environment.front, frame.environment.focused_window) != id
            {
                s.yielded = true;
                return Err(DesktopToolError::ToolFailed(
                    "[system.yielded] Focus changed; no input sent.".into(),
                ));
            }
            let worker = self
                .inner
                .input_worker
                .clone()
                .try_lock_owned()
                .map_err(|_| fresh_required())?;
            let frame = s.visual.take().ok_or_else(fresh_required)?;
            s.last_screenshot = None;
            s.image_generation = None;
            s.awaiting_observation = Some(id);
            (frame, s.run.clone(), worker)
        };
        self.inner.clear_refs(guard);
        let backend = guard.backend.clone();
        let policy = guard.policy.clone();
        let cancel = guard.cancel.clone();
        let chat = guard.chat_id.clone();
        let controller = self.clone();
        let expected = win.clone();
        let step = action.clone();
        let grant = grant.map(str::to_owned);
        let activity = frame.environment.activity;
        let input_attempted = guard.input_attempted.clone();
        let stream = lock(&self.inner.lock_state)
            .as_ref()
            .is_some_and(|s| s.lock_id == lock_id && s.stream_active);
        let baseline = if stream {
            self.probe_frame_signature(guard).await
        } else {
            None
        };
        let result = tokio::task::spawn_blocking(move || {
            let _worker = worker;
            let inner = &controller.inner;
            let started = std::time::Instant::now();
            let authorized = || {
                if started.elapsed() >= Duration::from_secs(8)
                    || frame.observed.elapsed() >= Duration::from_secs(45)
                {
                    return false;
                }
                let principal = match &grant {
                    Some(token) => controller
                        .verify_rpc(&chat, "desktop_act", token)
                        .is_ok_and(|r| Some(r) == run),
                    None => run.is_none() && inner.runtime_links().is_none(),
                };
                principal
                    && !cancel.is_cancelled()
                    && inner.system_epoch(&chat, &expected) == Some(epoch)
                    && backend.process_epoch(expected.pid) == Some(epoch)
                    && !inner.is_read_only_session(&chat)
                    && inner.ensure_session_computer_use_enabled(&chat).is_ok()
                    && inner
                        .resolve_eligible_context()
                        .is_ok_and(|(b, p, _)| Arc::ptr_eq(&b, &backend) && p == policy)
                    && backend
                        .tcc_status()
                        .is_ok_and(|t| t.accessibility && t.screen_recording)
                    && verify_window(backend.as_ref(), &policy, &expected).is_ok()
                    && lock(&inner.lock_state).as_ref().is_some_and(|s| {
                        s.lock_id == lock_id
                            && s.run == run
                            && s.esc_guard.is_some()
                            && !s.yielded
                            && s.bound.as_ref().is_some_and(|w| same_window(w, &expected))
                    })
            };
            if !authorized() {
                return Err(stale_window());
            }
            input_attempted.store(true, std::sync::atomic::Ordering::Release);
            let result = backend.perform_system_input(&SystemInput {
                window: &expected,
                action: &step,
                policy: &policy,
                cancel: &cancel,
                frame: &frame,
                authorized: &authorized,
            });
            if matches!(
                result,
                Ok(SystemResult::Reobserve | SystemResult::UserActive) | Err(_)
            ) {
                input_attempted.store(false, std::sync::atomic::Ordering::Release);
            }
            result
        })
        .await;
        guard.update_hud("System input ended", None);
        let result = {
            let mut slot = lock(&self.inner.lock_state);
            let s = slot
                .as_mut()
                .filter(|s| s.lock_id == lock_id)
                .ok_or_else(|| {
                    DesktopToolError::ToolFailed(
                        "[system.interrupted] Delivery unknown. Never replay.".into(),
                    )
                })?;
            s.system_target = Some((win.clone(), activity));
            match result {
                Ok(Ok(SystemResult::UserActive)) => {
                    s.awaiting_observation = None;
                    return Err(DesktopToolError::ToolFailed(
                        "[system.user-active] User is currently using mouse or keyboard. Pause briefly and retry without re-requesting approval.".into(),
                    ));
                }
                Ok(Ok(outcome)) if outcome != SystemResult::Interrupted => outcome,
                Ok(Err(_)) => {
                    s.yielded = true;
                    s.awaiting_observation = None;
                    return Err(DesktopToolError::ToolFailed("[system.not-sent] No input sent. Focus, activity, permission or safety check failed. Control yielded; inspect or stop.".into()));
                }
                _ => {
                    s.yielded = true;
                    return Err(DesktopToolError::ToolFailed("[system.interrupted] Input may be partial. Control yielded. Observe this window; never replay.".into()));
                }
            }
        };
        let sent = result == SystemResult::Dispatched;
        let (ms, mode) = self
            .wait_for_post_action_settle(guard, baseline, Some(win.display_id), false, None, 0)
            .await?;
        guard.ensure_not_cancelled()?;
        let obs = self.observe_window(guard, win).await;
        let mut payload = serde_json::Map::new();
        let image = attach_window_observation(&mut payload, obs);
        payload.insert("effectVerified".into(), false.into());
        payload.insert(
            "timing".into(),
            serde_json::json!({"settleMs": ms, "settleMode": mode.as_str()}),
        );
        if sent {
            payload.insert("status".into(), "dispatched_unverified".into());
            payload.insert("deliveryRoute".into(), "system_input".into());
            payload.insert("completed".into(), serde_json::json!([{
                "actionKind": action.kind_name(), "index":0, "deliveryRoute":"system_input", "requiresObservation":true
            }]));
            payload.insert("guidance".into(), DISPATCH_GUIDANCE.into());
        } else {
            payload.insert("status".into(), "not_sent_reobserve".into());
            payload.insert("completed".into(), serde_json::json!([]));
            payload.insert("guidance".into(), "No action events sent. Focus or pixels changed. Locate the intended target in the new image before deciding on a new action. Do not reuse old coordinates.".into());
        }
        let missing = image.is_none();
        Ok(DesktopToolReply {
            text: Value::Object(payload).to_string(),
            images: image.into_iter().collect(),
            is_error: missing || !sent,
        })
    }
}
