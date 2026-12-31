//! Visual frame capture and Tier 3 foreground system mouse/keyboard driver glue.
//!
//! A `VisualFrame` belongs to a single approved window observation, never to
//! a display, preview handle, AX ref, browser generation, or caller-supplied PID.
use super::*;
use cypher_desktop_control::system::{SystemInput, SystemResult, VisualFrame};

pub(super) fn clone_visual_frame(frame: &VisualFrame) -> VisualFrame {
    VisualFrame {
        generation: frame.generation,
        observed: frame.observed,
        environment: frame.environment,
        request: frame.request.clone(),
        image: frame.image.clone(),
    }
}

pub(super) fn capture(
    backend: &dyn DesktopBackend,
    policy: &AccessPolicy,
    cancel: &CancellationToken,
    win: Option<&WindowInfo>,
    request: ScreenshotRequest,
    epoch: Option<u64>,
) -> Result<(ScreenshotOutput, Option<VisualFrame>), DesktopError> {
    if let Some(w) = win.filter(|w| w.surface.is_some()) {
        let _ = verify_window(backend, policy, w)?;
    }
    let target = win.filter(|w| w.is_on_screen && epoch.is_some() && !request.include_cursor);
    let observed = std::time::Instant::now();
    let before = target.and_then(|w| backend.system_environment(w));
    let image = approved_operation(cancel, win, None, || {
        backend.capture_screenshot(&request, policy)
    })?;
    if let Some(w) = win.filter(|w| w.surface.is_some()) {
        let _ = verify_window(backend, policy, w)?;
    }
    let after = target.and_then(|w| backend.system_environment(w));
    let frame = before
        .filter(|b| {
            Some(b.process) == epoch
                && after.is_some_and(|a| a.process == b.process && a.layout == b.layout)
        })
        .map(|environment| VisualFrame {
            // JS-safe and disjoint from the isolated browser namespace.
            generation: (1 << 51) | (uuid::Uuid::new_v4().as_u128() as u64 & ((1 << 51) - 1)),
            observed,
            environment: after.unwrap_or(environment),
            request,
            image: image.clone(),
        });
    Ok((image, frame))
}

/// Outcome of a single Tier 3 system-input dispatch attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tier3Outcome {
    /// Action events dispatched cleanly to the bound window.
    Dispatched,
    /// Bound window geometry moved/resized on activation; zero action events sent.
    Reobserve,
    /// User is actively using mouse/keyboard; recoverable without poisoning session state.
    UserActive,
}

impl DesktopController {
    /// Carry system-target tracking across legitimate sheet/dialog transitions without
    /// poisoning the session when user activity occurred between tool calls.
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
        let Some((old, _activity)) = prior else {
            return Ok(());
        };
        if !same_window(&old, previous) {
            if let Some(active) = lock(&self.inner.lock_state)
                .as_mut()
                .filter(|s| s.lock_id == guard.lock_id)
            {
                active.system_target = None;
            }
            return Ok(());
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
        if let Some(env) = actual {
            active.system_target = Some((selected.clone(), env.activity));
        } else {
            active.system_target = None;
        }
        Ok(())
    }

    /// Block blind follow-up actions only if a mid-dispatch interruption (`SystemResult::Interrupted`)
    /// previously yielded this lock. Normal between-turn cursor movement is handled recoverably
    /// by `system.rs`'s pre-dispatch idle wait (`UserActive`).
    pub(super) async fn check_handoff(&self, guard: &DesktopGuard) -> Result<(), DesktopToolError> {
        let yielded = lock(&self.inner.lock_state)
            .as_ref()
            .filter(|s| s.lock_id == guard.lock_id)
            .is_some_and(|s| s.yielded);
        if yielded {
            return Err(DesktopToolError::ToolFailed(
                "[system.yielded] Previous system input was interrupted by user activity. No further input; observe or start a new turn.".into(),
            ));
        }
        Ok(())
    }

    /// Execute one action via Tier 3 foreground activation + system mouse/keyboard input.
    ///
    /// Reuses an existing fresh `VisualFrame` for `win` when valid, or captures a fresh
    /// window frame on demand so multi-action batches and Tier 2 -> Tier 3 escalations
    /// succeed without forcing extra round trips or generation bitmasks.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn execute_tier3_action(
        &self,
        guard: &DesktopGuard,
        win: &WindowInfo,
        action: &DesktopAction,
        epoch: u64,
        cached_frame: &mut Option<VisualFrame>,
        grant: Option<&str>,
    ) -> Result<Tier3Outcome, DesktopToolError> {
        let lock_id = guard.lock_id;
        let run = {
            let slot = lock(&self.inner.lock_state);
            let s = slot
                .as_ref()
                .filter(|s| s.lock_id == lock_id && !s.yielded)
                .ok_or_else(|| {
                    DesktopToolError::ToolFailed(
                        "[system.yielded] Control was interrupted; observe before acting.".into(),
                    )
                })?;
            s.run.clone()
        };

        // Reuse fresh frame if valid for this window and process epoch; otherwise capture one now.
        let need_fresh_frame = !cached_frame.as_ref().is_some_and(|f| {
            f.environment.process == epoch
                && f.image.window_id == Some(win.window_id)
                && f.image.display_id == win.display_id
                && !f.request.include_cursor
                && f.observed.elapsed() < Duration::from_secs(110)
        });
        if need_fresh_frame {
            let backend = guard.backend.clone();
            let policy = guard.policy.clone();
            let cancel = guard.cancel.clone();
            let target = win.clone();
            let req = ScreenshotRequest {
                target: ScreenshotTarget::Window {
                    window_id: win.window_id,
                },
                region: None,
                max_dimension: MAX_SCREENSHOT_DIMENSION,
                format: ImageFormat::Jpeg {
                    quality: POST_ACTION_JPEG_QUALITY,
                },
                include_cursor: false,
                include_child_windows: true,
            };
            let req_retry = req.clone();
            let (image, mut frame_opt) = tokio::task::spawn_blocking(move || {
                verify_window(backend.as_ref(), &policy, &target)?;
                capture(
                    backend.as_ref(),
                    &policy,
                    &cancel,
                    Some(&target),
                    req,
                    Some(epoch),
                )
            })
            .await
            .map_err(|_| failed(stale_window()))?
            .map_err(failed)?;
            if frame_opt.is_none() && !guard.is_cancelled() && win.is_on_screen {
                tokio::select! {
                    biased;
                    _ = guard.async_cancel_token().cancelled() => {
                        guard.ensure_not_cancelled()?;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(150)) => {}
                }
                guard.ensure_not_cancelled()?;
                let backend = guard.backend.clone();
                let policy = guard.policy.clone();
                let cancel = guard.cancel.clone();
                let target = win.clone();
                frame_opt = tokio::task::spawn_blocking(move || {
                    if cancel.is_cancelled() {
                        return None;
                    }
                    if verify_window(backend.as_ref(), &policy, &target).is_err() {
                        return None;
                    }
                    let env = backend.system_environment(&target)?;
                    if env.process != epoch || env.layout == 0 {
                        return None;
                    }
                    Some(VisualFrame {
                        generation: (1 << 51)
                            | (uuid::Uuid::new_v4().as_u128() as u64 & ((1 << 51) - 1)),
                        observed: std::time::Instant::now(),
                        environment: env,
                        request: req_retry,
                        image,
                    })
                })
                .await
                .ok()
                .flatten();
            }
            *cached_frame = frame_opt;
        }
        let frame = cached_frame
            .as_ref()
            .map(clone_visual_frame)
            .ok_or_else(|| {
                DesktopToolError::ToolFailed(
                "[system.not-sent] Could not obtain a verified window observation for system input."
                    .into(),
            )
            })?;

        let worker = tokio::select! {
            biased;
            _ = guard.async_cancel_token().cancelled() => {
                guard.ensure_not_cancelled()?;
                return Err(DesktopToolError::ToolFailed(
                    "Desktop control aborted: cancelled while waiting for system input worker.".into(),
                ));
            }
            acquired = tokio::time::timeout(
                Duration::from_millis(500),
                self.inner.input_worker.clone().lock_owned(),
            ) => {
                acquired.map_err(|_| {
                    DesktopToolError::ToolFailed(
                        "[system.not-sent] Another system input operation is still winding down.".into(),
                    )
                })?
            }
        };

        let backend = guard.backend.clone();
        let policy = guard.policy.clone();
        let cancel = guard.cancel.clone();
        let chat = guard.chat_id.clone();
        let controller = self.clone();
        let expected = win.clone();
        let step = action.clone();
        let grant_owned = grant.map(str::to_owned);
        let input_attempted = guard.input_attempted.clone();

        let result = tokio::task::spawn_blocking(move || {
            let _worker = worker;
            let inner = &controller.inner;
            let started = std::time::Instant::now();
            // Full TCC / context / live-window / epoch check: runs once at action entry
            // and re-validates periodically (every 250ms) during long actions (e.g. drags),
            // avoiding redundant per-CGEvent TCC/window IPC churn while keeping fast atomic
            // & lock checks on every single posted event.
            let full_authorized = || {
                inner.resolve_system_epoch(&chat, &expected, backend.as_ref()) == Some(epoch)
                    && inner
                        .resolve_eligible_context()
                        .is_ok_and(|(b, p, _)| Arc::ptr_eq(&b, &backend) && p == policy)
                    && backend
                        .tcc_status()
                        .is_ok_and(|t| t.accessibility && t.screen_recording)
                    && verify_window(backend.as_ref(), &policy, &expected).is_ok()
            };
            let fast_authorized = || {
                if started.elapsed() >= Duration::from_secs(15)
                    || frame.observed.elapsed() >= Duration::from_secs(115)
                {
                    return false;
                }
                let principal = match &grant_owned {
                    Some(token) => controller
                        .verify_rpc(&chat, "desktop_act", token)
                        .is_ok_and(|r| Some(r) == run),
                    None => run.is_none() && inner.runtime_links().is_none(),
                };
                principal
                    && !cancel.is_cancelled()
                    && !inner.is_read_only_session(&chat)
                    && inner.ensure_session_computer_use_enabled(&chat).is_ok()
                    && lock(&inner.lock_state).as_ref().is_some_and(|s| {
                        s.lock_id == lock_id
                            && s.run == run
                            && s.esc_guard.is_some()
                            && !s.yielded
                            && s.bound.as_ref().is_some_and(|w| same_window(w, &expected))
                    })
            };
            if !fast_authorized() || !full_authorized() {
                return Err(stale_window());
            }
            let last_full_check = std::cell::Cell::new(std::time::Instant::now());
            let authorized = || {
                if !fast_authorized() {
                    return false;
                }
                let now = std::time::Instant::now();
                if now.saturating_duration_since(last_full_check.get())
                    >= Duration::from_millis(250)
                {
                    if !full_authorized() {
                        return false;
                    }
                    last_full_check.set(now);
                }
                true
            };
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
            result.map(|outcome| (outcome, Some(frame.environment.activity)))
        })
        .await;

        match result {
            Ok(Ok((SystemResult::Dispatched, live_activity))) => {
                if let Some(s) = lock(&self.inner.lock_state)
                    .as_mut()
                    .filter(|s| s.lock_id == lock_id)
                {
                    if let Some(act) = live_activity {
                        s.system_target = Some((win.clone(), act));
                    }
                    s.visual = None;
                }
                Ok(Tier3Outcome::Dispatched)
            }
            Ok(Ok((SystemResult::Reobserve, _))) => {
                // Geometry moved/resized on activation. Do not poison approvals or set yielded.
                *cached_frame = None;
                Ok(Tier3Outcome::Reobserve)
            }
            Ok(Ok((SystemResult::UserActive, _))) => {
                // User is currently moving mouse or typing. Recoverable: do not set yielded or poison approvals.
                Ok(Tier3Outcome::UserActive)
            }
            Ok(Ok((SystemResult::Interrupted, _))) => {
                if let Some(s) = lock(&self.inner.lock_state)
                    .as_mut()
                    .filter(|s| s.lock_id == lock_id)
                {
                    s.yielded = true;
                    s.awaiting_observation = Some(AwaitingObservation::for_window(win));
                }
                Err(DesktopToolError::ToolFailed(
                    "[system.interrupted] Input may be partial due to physical Esc or user interference. Observe this window; never replay.".into(),
                ))
            }
            Ok(Err(DesktopError::Aborted { reason, .. })) => Err(DesktopToolError::ToolFailed(
                format!("Desktop control aborted: {reason}"),
            )),
            Ok(Err(err)) => {
                if guard.is_cancelled() {
                    guard.ensure_not_cancelled()?;
                }
                let detail = err.to_string();
                if detail.contains("[system.not-sent]") {
                    Err(DesktopToolError::ToolFailed(detail))
                } else {
                    Err(DesktopToolError::ToolFailed(format!(
                        "[system.not-sent] No input sent. {detail}"
                    )))
                }
            }
            Err(_) => {
                if let Some(s) = lock(&self.inner.lock_state)
                    .as_mut()
                    .filter(|s| s.lock_id == lock_id)
                {
                    s.yielded = true;
                    s.awaiting_observation = Some(AwaitingObservation::for_window(win));
                }
                Err(DesktopToolError::ToolFailed(
                    "[system.interrupted] System input task interrupted. Observe this window; never replay.".into(),
                ))
            }
        }
    }
}
