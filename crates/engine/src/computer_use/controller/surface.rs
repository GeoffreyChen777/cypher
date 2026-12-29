//! The only transition from approved CG metadata to an input binding.
//! A handoff consumes the entire interrupted primitive, not just its first
//! step. No callback owns an action, a coordinate, an AX ref or a grant.
use super::*;
use cypher_desktop_control::{SurfaceKind, UserDecision, WindowSurface};
use tokio::time::Instant;

// Antigravity caps *both* nested MCP calls and the outer desktop_run at
// 180 s. Share the parent's absolute budget rather than starting a new clock.
pub(in crate::computer_use) const CALL_BUDGET: Duration = Duration::from_secs(150);
const MAX_HANDOFF: Duration = Duration::from_secs(75);

pub(super) fn same_surface(a: &WindowInfo, b: &WindowInfo) -> bool {
    same_window(a, b)
        && match (a.surface.as_ref(), b.surface.as_ref()) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.epoch == b.epoch
                    && a.root_id == b.root_id
                    && a.root_stamp == b.root_stamp
                    && a.stamp == b.stamp
                    && a.kind == b.kind
                    && a.blocking == b.blocking
                    && a.window_id == b.window_id
                    && b.decision.is_none()
            }
            _ => false,
        }
}

fn stopped(code: &'static str) -> DesktopToolError {
    DesktopToolError::ToolFailed(format!(
        "[{code}] Desktop task stopped. No further input sent. Do not retry, refocus or reopen. Ask the local user to resolve the decision and start a new turn."
    ))
}

fn decision_card(app: &str, decision: UserDecision, retry: bool) -> UserInputQuestion {
    let kind = match decision {
        UserDecision::Notifications => "notification permission",
        UserDecision::Location => "location permission",
        UserDecision::Sensitive => "privacy or access decision",
        UserDecision::System => "macOS permission or authentication",
        UserDecision::Uncertain => "unverified dialog",
    };
    let prefix = if retry {
        "Still blocked"
    } else {
        "Computer Use paused"
    };
    let id = format!("{}{}", cypher_proto::CU_RESUME_PREFIX, uuid::Uuid::new_v4());
    let mut q = app_approval_question(
        id,
        0,
        app,
        None,
        "Recheck the original window",
        "Computer Use",
        None,
    );
    q.header = prefix.into();
    let title = format!("{prefix}: {app} · {kind}");
    let why = "Make the decision yourself in the original app, then click Continue here on this Mac. Cypher will recheck the window without choosing an option or repeating the action. Stop ends this desktop task.";
    q.question = format!("{title}\n{why}");
    q.options = vec![
        cypher_proto::CU_CONTINUE_OPTION.into(),
        cypher_proto::CU_STOP_OPTION.into(),
    ];
    if let Some(card) = q.permission.as_mut().and_then(|p| p.card.as_mut()) {
        let plain = |text: String| cypher_proto::CardSegment {
            text,
            code: false,
            label: false,
            mark: None,
        };
        card.category = "desktop-checkpoint".into();
        card.text.en.title = vec![plain(title)];
        card.text.en.heading = Some("Your decision in the app".into());
        card.text.en.why = vec![plain(why.into())];
        card.text.en.more.clear();
        card.text.en.relation.clear();
        card.targets.clear();
        card.details.body = vec![plain(
            "Continue does not grant access. Esc also stops.".into(),
        )];
    }
    q
}

impl DesktopController {
    pub(in crate::computer_use) fn check_turn_stop(
        &self,
        guard: &DesktopGuard,
    ) -> Result<(), DesktopToolError> {
        let slot = lock(&self.inner.lock_state);
        let active = slot
            .as_ref()
            .filter(|s| s.lock_id == guard.lock_id)
            .ok_or_else(unauthorized)?;
        let mut stops = lock(&self.inner.turn_stops);
        if let Some(run) = stops.get(guard.chat_id()) {
            if run == &active.run {
                return Err(stopped("decision.stopped"));
            }
            stops.remove(guard.chat_id());
        }
        Ok(())
    }

    pub(in crate::computer_use) fn bound(&self, guard: &DesktopGuard) -> Option<WindowInfo> {
        lock(&self.inner.lock_state)
            .as_ref()
            .filter(|s| s.lock_id == guard.lock_id)?
            .bound
            .clone()
    }

    /// Resolution never grants access. Also prove ownership of the *returned*
    /// CG target, which need not be the originally requested host.
    pub(in crate::computer_use) async fn probe_surface(
        &self,
        guard: &DesktopGuard,
        original: &WindowInfo,
    ) -> Result<WindowInfo, DesktopToolError> {
        guard.ensure_not_cancelled()?;
        let key = ApprovalKey::window(original);
        if !self.inner.is_approved(guard.chat_id(), &key) {
            return Err(unauthorized());
        }
        let epoch = lock(&self.inner.approvals)
            .get(guard.chat_id())
            .and_then(|set| set.epochs.get(&key))
            .copied();
        let backend = guard.backend.clone();
        let policy = guard.policy.clone();
        let cancel = guard.cancel.clone();
        let requested = original.clone();
        let selected = tokio::task::spawn_blocking(move || {
            let mut live = verify_window(backend.as_ref(), &policy, &requested)?;
            if epoch.is_some() && backend.process_epoch(live.pid) != epoch {
                return Err(stale_window());
            }
            let Some(surface) = backend.resolve_surface(&live, &policy, &cancel)? else {
                if requested.surface.is_some() {
                    return Err(stale_window());
                }
                return Ok(live);
            };
            if surface.window_id != live.window_id {
                live = backend.resolve_window(surface.window_id, &policy)?;
            }
            policy.check_window(&live)?;
            if surface.window_id != live.window_id
                || surface.root_id == 0
                || surface.stamp == 0
                || surface.root_stamp == 0
                || surface.epoch == 0
                || backend.process_epoch(live.pid) != Some(surface.epoch)
                || !live.is_on_screen
                || !same_window(&live, &live)
                || ApprovalKey::window(&live) != ApprovalKey::window(&requested)
            {
                return Err(stale_window());
            }
            let focused_id = surface.focused_id;
            live.surface = Some(surface);
            live.is_focused = focused_id == live.window_id
                && backend.frontmost_pid().ok().flatten() == Some(live.pid);
            Ok(live)
        })
        .await
        .map_err(|_| failed(stale_window()))?
        .map_err(failed)?;
        guard.ensure_not_cancelled()?;
        if let Some(ref s) = selected.surface {
            let mut approvals = lock(&self.inner.approvals);
            let set = approvals
                .get_mut(guard.chat_id())
                .ok_or_else(unauthorized)?;
            if *set.epochs.entry(key).or_insert(s.epoch) != s.epoch {
                return Err(failed(stale_window()));
            }
        }
        Ok(selected)
    }

    pub(super) async fn select_surface(
        &self,
        guard: &DesktopGuard,
        original: &WindowInfo,
    ) -> Result<WindowInfo, DesktopToolError> {
        let win = self.probe_surface(guard, original).await.inspect_err(|_| {
            if let Some(tracker) = lock(&self.inner.active_subruns).get(guard.chat_id()) {
                lock(tracker).note_target(original);
            }
            let _ = self.inner.bind(guard, None, true);
        })?;
        if let Some(tracker) = lock(&self.inner.active_subruns).get(guard.chat_id()) {
            lock(tracker).note_target(&win);
        }
        if win.surface.as_ref().is_some_and(|s| s.decision.is_some()) {
            self.inner.bind(guard, None, true)?;
            let mut slot = lock(&self.inner.lock_state);
            let s = slot
                .as_mut()
                .filter(|s| s.lock_id == guard.lock_id)
                .ok_or_else(unauthorized)?;
            s.decision = Some(win);
            return Err(stopped("decision.required"));
        }
        Ok(win)
    }

    /// Detect changes even when the last action closed its own sheet. Never
    /// promote old input to a newly discovered surface.
    pub(super) async fn reconcile(
        &self,
        guard: &DesktopGuard,
        previous: &WindowInfo,
        dispatch: &'static str,
    ) -> Result<Option<DesktopToolReply>, DesktopToolError> {
        let Some(ref old) = previous.surface else {
            return Ok(None);
        };
        let requested = if old.kind == SurfaceKind::Popover && !old.blocking {
            previous.window_id
        } else {
            old.root_id
        };
        let root = match self.require_window(guard, requested).await {
            Err(_) if requested != old.root_id => self.require_window(guard, old.root_id).await,
            result => result,
        }
        .inspect_err(|_| {
            let _ = self.inner.bind(guard, None, true);
        })?;
        if ApprovalKey::window(&root) != ApprovalKey::window(previous)
            || guard.backend.process_epoch(root.pid) != Some(old.epoch)
        {
            self.inner.bind(guard, None, true)?;
            return Err(failed(stale_window()));
        }
        let selected = self.select_surface(guard, &root).await?;
        if same_surface(previous, &selected) {
            return Ok(None);
        }
        if selected
            .surface
            .as_ref()
            .is_none_or(|s| s.root_id != old.root_id || s.root_stamp != old.root_stamp)
        {
            self.inner.bind(guard, None, true)?;
            return Err(failed(stale_window()));
        }
        self.transition_system_target(guard, previous, &selected)
            .await
            .inspect_err(|_| {
                let _ = self.inner.bind(guard, None, true);
            })?;
        self.fresh_observation(guard, &selected, "surface_changed", dispatch)
            .await
            .map(Some)
    }

    async fn fresh_observation(
        &self,
        guard: &DesktopGuard,
        win: &WindowInfo,
        status: &str,
        dispatch: &str,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        self.inner.bind(guard, None, true)?;
        {
            let mut slot = lock(&self.inner.lock_state);
            let s = slot
                .as_mut()
                .filter(|s| s.lock_id == guard.lock_id)
                .ok_or_else(unauthorized)?;
            s.awaiting_observation = Some((win.pid, win.window_id));
            s.require_generation = true;
        }
        let obs = self.observe_window(guard, win).await;
        guard.ensure_not_cancelled()?;
        let fresh = self.probe_surface(guard, win).await.inspect_err(|_| {
            let _ = self.inner.bind(guard, None, true);
        })?;
        if !same_surface(win, &fresh)
            || (obs.generation.is_none() && obs.image.is_none())
            || (status == "resumed_reobserve"
                && fresh.surface.is_none_or(|s| s.focused_id != win.window_id))
        {
            self.inner.bind(guard, None, true)?;
            return Err(stopped("surface.unverified"));
        }
        let mut payload = serde_json::Map::new();
        payload.insert("window".into(), serde_json::json!(win));
        payload.insert("status".into(), status.into());
        payload.insert("dispatch".into(), dispatch.into());
        payload.insert("completed".into(), false.into());
        payload.insert("goalVerified".into(), false.into());
        payload.insert("effectVerified".into(), false.into());
        payload.insert("guidance".into(),"Old actions retired. Check this fresh observation; continue the original goal with a new action and its matching expectedGeneration. Never repeat uncertain input.".into());
        let image = attach_window_observation(&mut payload, obs);
        Ok(DesktopToolReply {
            text: Value::Object(payload).to_string(),
            images: image.into_iter().collect(),
            is_error: false,
        })
    }

    fn validate_checkpoint(
        &self,
        guard: &DesktopGuard,
        tool: &str,
        grant: Option<&str>,
        blocked: &WindowInfo,
    ) -> Result<(), DesktopToolError> {
        guard.ensure_not_cancelled()?;
        let run = grant
            .map(|token| self.verify_rpc(guard.chat_id(), tool, token))
            .transpose()?;
        let (backend, policy, _) = self.inner.resolve_eligible_context()?;
        self.inner
            .ensure_session_computer_use_enabled(guard.chat_id())?;
        if (run.is_none() && self.inner.runtime_links().is_some())
            || !Arc::ptr_eq(&backend, &guard.backend)
            || policy != guard.policy
            || !backend.tcc_status().is_ok_and(|t| t.accessibility)
            || self.inner.is_read_only_session(guard.chat_id())
            || !self
                .inner
                .is_approved(guard.chat_id(), &ApprovalKey::window(blocked))
            || backend.process_epoch(blocked.pid) != blocked.surface.as_ref().map(|s| s.epoch)
            || !lock(&self.inner.lock_state).as_ref().is_some_and(|s| {
                s.lock_id == guard.lock_id && s.run == run && s.esc_guard.is_some() && !s.yielded
            })
        {
            return Err(stopped("decision.session-changed"));
        }
        Ok(())
    }

    pub(super) async fn handoff(
        &self,
        guard: &DesktopGuard,
        tool: &str,
        grant: Option<&str>,
        blocked: WindowInfo,
        deadline: Instant,
        dispatch: &'static str,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        let WindowSurface {
            root_id,
            root_stamp,
            decision: Some(decision),
            ..
        } = *blocked.surface.as_ref().ok_or_else(unauthorized)?
        else {
            return Err(unauthorized());
        };
        // A dropped tool, Esc, Stop or timeout must not allow the same live
        // parent to start over with another actor. Only a verified resume
        // below, or the end of the user turn, retires this latch.
        {
            let mut slot = lock(&self.inner.lock_state);
            let active = slot
                .as_mut()
                .filter(|s| s.lock_id == guard.lock_id)
                .ok_or_else(unauthorized)?;
            lock(&self.inner.turn_stops).insert(guard.chat_id.clone(), active.run.clone());
            active.system_target = None;
            active.awaiting_observation = None;
            active.require_generation = true;
            if active.stream_active {
                let _ = active.backend.stop_capture_stream();
                active.stream_active = false;
            }
        }
        let _ = guard.backend.hide_overlay();
        let _ = guard.backend.release_background_focus();
        let _ = guard.backend.hide_hud();
        let finished = lock(&self.inner.active_subruns)
            .get(guard.chat_id())
            .map(|tracker| {
                let mut state = lock(tracker);
                state.last_screenshot = None;
                state.finished.clone()
            })
            .unwrap_or_default();
        let until = deadline.min(Instant::now() + MAX_HANDOFF);
        for retry in [false, true] {
            self.validate_checkpoint(guard, tool, grant, &blocked)?;
            if Instant::now() >= until {
                return Err(stopped("decision.timeout"));
            }
            guard.update_hud(
                "Paused · decide in the app, then Continue",
                blocked.bundle_id.clone(),
            );
            let q = decision_card(
                blocked.bundle_id.as_deref().ok_or_else(unauthorized)?,
                decision,
                retry,
            );
            let id = q.id.clone();
            let rx = self
                .inner
                .dispatch_approval(guard.chat_id(), vec![q])
                .map_err(|_| stopped("decision.unavailable"))?;
            let answers = tokio::select! {
                biased;
                _ = guard.async_cancel_token().cancelled() => return Err(stopped("decision.cancelled")),
                _ = finished.cancelled() => return Err(stopped("decision.cancelled")),
                _ = tokio::time::sleep_until(until) => return Err(stopped("decision.timeout")),
                res = rx => res.unwrap_or_default()
            };
            if !matches!(answers.as_slice(), [answer] if answer.question_id==id && answer.labels==[cypher_proto::CU_CONTINUE_ACK])
            {
                return Err(stopped("decision.stopped"));
            }
            self.validate_checkpoint(guard, tool, grant, &blocked)?;
            let host = self
                .require_window(guard, root_id)
                .await
                .map_err(|_| stopped("decision.target-changed"))?;
            if ApprovalKey::window(&host) != ApprovalKey::window(&blocked) {
                return Err(stopped("decision.target-changed"));
            }
            let selected = self
                .probe_surface(guard, &host)
                .await
                .map_err(|_| stopped("decision.target-changed"))?;
            let now = selected
                .surface
                .as_ref()
                .ok_or_else(|| stopped("decision.target-changed"))?;
            if now.root_id != root_id || now.root_stamp != root_stamp {
                return Err(stopped("decision.target-changed"));
            }
            if now.decision.is_some() {
                if !retry && Some(now) == blocked.surface.as_ref() {
                    continue;
                }
                return Err(stopped("decision.still-blocked"));
            }
            if now.window_id != root_id
                || now.kind != SurfaceKind::Window
                || now.focused_id != root_id
            {
                return Err(stopped("decision.focus-changed"));
            }
            let reply = self
                .fresh_observation(guard, &selected, "resumed_reobserve", dispatch)
                .await?;
            self.validate_checkpoint(guard, tool, grant, &blocked)?;
            lock(&self.inner.turn_stops).remove(guard.chat_id());
            guard.update_hud("Rechecked · ready for a new action", None);
            return Ok(reply);
        }
        Err(stopped("decision.still-blocked"))
    }
}
