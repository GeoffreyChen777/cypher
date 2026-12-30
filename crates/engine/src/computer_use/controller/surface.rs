//! Surface resolution and permission-prompt pause/handoff lifecycle.
//!
//! Handles genuine user-decision surfaces (TCC / notifications / location /
//! auth prompts) with sanitized prompt summaries, interactive `Show <App>`
//! presentation, ~500ms read-only polling for seamless auto-resume, gentle
//! Continue retries while still blocked, and honest error attribution.
use super::*;
use cypher_desktop_control::{SurfaceKind, UserDecision, WindowSurface};
use tokio::time::{Instant, MissedTickBehavior};

// Antigravity caps *both* nested MCP calls and the outer desktop_run at
// 180 s. Share the parent's absolute budget rather than starting a new clock.
pub(in crate::computer_use) const CALL_BUDGET: Duration = Duration::from_secs(150);
const MAX_HANDOFF: Duration = Duration::from_secs(75);
/// Read-only background poll cadence while paused waiting for the user to
/// handle a macOS permission/privacy prompt in the target app.
pub(in crate::computer_use) const HANDOFF_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Delay before retrying a transient `[surface.unverified]` probe in `reconcile()`.
const RECONCILE_TRANSIENT_RETRY_DELAY: Duration = Duration::from_millis(150);
/// Delay between animation-settle retries in `fresh_observation()`.
const OBSERVE_SETTLE_RETRY_DELAY: Duration = Duration::from_millis(250);
/// Maximum animation-settle retries in `fresh_observation()` after the initial pass.
const MAX_OBSERVE_SETTLE_RETRIES: usize = 2;

fn is_surface_unverified_error(err: &DesktopToolError) -> bool {
    super::super::runner::refusal_code(&err.to_string()) == "surface.unverified"
}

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

pub(super) fn handoff_error(code: &'static str, detail: &str) -> DesktopToolError {
    DesktopToolError::ToolFailed(format!("[{code}] {detail}"))
}

fn app_display_name(win: &WindowInfo) -> String {
    let trimmed = win.app_name.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        win.bundle_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Application")
            .to_string()
    }
}

fn decision_summary(surface: &WindowSurface, decision: UserDecision) -> String {
    if let Some(prompt) = surface.decision_prompt.as_ref() {
        let trimmed = prompt.summary.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    match decision {
        UserDecision::Notifications => "Notifications".into(),
        UserDecision::Location => "Location".into(),
        UserDecision::Sensitive => "Privacy / Authentication".into(),
        UserDecision::System => "macOS System Prompt".into(),
        UserDecision::Uncertain => "User Decision".into(),
    }
}

pub(super) fn decision_card(
    blocked: &WindowInfo,
    decision: UserDecision,
    still_open: bool,
) -> UserInputQuestion {
    let app_display = app_display_name(blocked);
    let surface = blocked.surface.as_ref();
    let prompt_summary = surface
        .map(|s| decision_summary(s, decision))
        .unwrap_or_else(|| "User Decision".into());
    let show_option = format!("{}{}", cypher_proto::CU_SHOW_APP_PREFIX, app_display);

    let prefix = if still_open {
        "Still waiting"
    } else {
        "Computer Use paused"
    };
    let id = format!("{}{}", cypher_proto::CU_RESUME_PREFIX, uuid::Uuid::new_v4());
    let mut q = app_approval_question(
        id,
        blocked.pid,
        &app_display,
        blocked.bundle_id.as_deref(),
        "Handle permission prompt in target app",
        "Computer Use",
        None,
    );
    q.header = prefix.into();
    let title = format!("{prefix}: {app_display} · {prompt_summary}");
    let why = if still_open {
        format!(
            "The prompt is still open in {app_display}. Click \"{show_option}\" to view and answer it directly — Cypher will resume automatically once it closes, or click Continue to recheck now. Stop ends this desktop task."
        )
    } else {
        format!(
            "Answer this prompt yourself in {app_display} (click \"{show_option}\" to bring it to the front). Cypher will detect when it closes and resume automatically without repeating the last click, or click Continue to recheck now. Stop ends this desktop task."
        )
    };
    let bundle_suffix = blocked
        .bundle_id
        .as_deref()
        .filter(|b| !b.is_empty())
        .map(|b| format!("\nApplication: {app_display} ({b})"))
        .unwrap_or_default();
    q.question = format!("{title}{bundle_suffix}\n{why}");
    q.options = vec![
        cypher_proto::CU_CONTINUE_OPTION.into(),
        show_option,
        cypher_proto::CU_STOP_OPTION.into(),
    ];
    if let Some(card) = q.permission.as_mut().and_then(|p| p.card.as_mut()) {
        let plain = |text: String| cypher_proto::CardSegment {
            text,
            code: false,
            label: false,
            mark: None,
        };
        let label = |text: &str| cypher_proto::CardSegment {
            text: text.into(),
            code: false,
            label: true,
            mark: None,
        };
        let code = |text: String| cypher_proto::CardSegment {
            text,
            code: true,
            label: false,
            mark: None,
        };
        card.category = "desktop-checkpoint".into();
        card.text.en.title = vec![plain(title)];
        card.text.en.heading = Some(
            if still_open {
                "Prompt still open in app"
            } else {
                "Your decision in the app"
            }
            .into(),
        );
        card.text.en.why = vec![plain(why)];
        card.text.en.relation.clear();
        card.text
            .en
            .relation
            .push(vec![label("Application: "), plain(app_display)]);
        if let Some(bid) = blocked.bundle_id.as_deref().filter(|b| !b.is_empty()) {
            card.text
                .en
                .relation
                .push(vec![label("Bundle ID: "), code(bid.to_string())]);
        }
        card.text
            .en
            .relation
            .push(vec![label("Prompt: "), plain(prompt_summary)]);
        card.text.en.more.clear();
        card.targets.clear();
        card.details.body = vec![plain(
            "Cypher polls in the background and auto-resumes as soon as the prompt closes. Continue does not grant access. Esc also stops.".into(),
        )];
    }
    q
}

struct PauseTargetGuard {
    inner: Arc<DesktopInner>,
    lock_id: u64,
    request_id: String,
}

impl PauseTargetGuard {
    fn arm(
        inner: Arc<DesktopInner>,
        lock_id: u64,
        request_id: String,
        target: ActivePauseTarget,
    ) -> Self {
        if let Some(active) = lock(&inner.lock_state)
            .as_mut()
            .filter(|s| s.lock_id == lock_id)
        {
            active.active_pause = Some(target);
        }
        Self {
            inner,
            lock_id,
            request_id,
        }
    }
}

impl Drop for PauseTargetGuard {
    fn drop(&mut self) {
        if let Some(active) = lock(&self.inner.lock_state)
            .as_mut()
            .filter(|s| s.lock_id == self.lock_id)
            && active
                .active_pause
                .as_ref()
                .is_some_and(|p| p.request_id == self.request_id)
        {
            active.active_pause = None;
        }
    }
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
        if let Some((run, code)) = stops.get(guard.chat_id()).cloned() {
            if run == active.run {
                return Err(handoff_error(
                    code,
                    checkpoint_stop_detail(code),
                ));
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

    fn record_decision_surface(
        &self,
        guard: &DesktopGuard,
        win: WindowInfo,
    ) -> Result<DesktopToolError, DesktopToolError> {
        self.inner.bind(guard, None, true)?;
        let mut slot = lock(&self.inner.lock_state);
        let s = slot
            .as_mut()
            .filter(|s| s.lock_id == guard.lock_id)
            .ok_or_else(unauthorized)?;
        s.decision = Some(win);
        Ok(handoff_error(
            "decision.required",
            "Target application displayed a permission or privacy prompt.",
        ))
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
            return Err(self.record_decision_surface(guard, win)?);
        }
        Ok(win)
    }

    /// Detect surface transitions (sheets/dialogs opening or closing, or permission prompts).
    /// Never promotes old input to a newly discovered surface.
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
        let selected = match self.probe_surface(guard, &root).await {
            Ok(win) => win,
            Err(first_err)
                if is_surface_unverified_error(&first_err) && !guard.is_cancelled() =>
            {
                tokio::select! {
                    biased;
                    _ = guard.async_cancel_token().cancelled() => {
                        let _ = self.inner.bind(guard, None, true);
                        return Err(handoff_error(
                            "system.interrupted",
                            "Desktop control was cancelled while verifying window surface.",
                        ));
                    }
                    _ = tokio::time::sleep(RECONCILE_TRANSIENT_RETRY_DELAY) => {}
                }
                guard.ensure_not_cancelled()?;
                let retry_root = match self.require_window(guard, root.window_id).await {
                    Ok(live_root)
                        if live_root.is_on_screen
                            && ApprovalKey::window(&live_root) == ApprovalKey::window(previous)
                            && guard.backend.process_epoch(live_root.pid) == Some(old.epoch) =>
                    {
                        live_root
                    }
                    _ => {
                        if let Some(tracker) = lock(&self.inner.active_subruns).get(guard.chat_id())
                        {
                            lock(tracker).note_target(&root);
                        }
                        let _ = self.inner.bind(guard, None, true);
                        return Err(first_err);
                    }
                };
                match self.probe_surface(guard, &retry_root).await {
                    Ok(win) => win,
                    Err(retry_err) => {
                        if let Some(tracker) = lock(&self.inner.active_subruns).get(guard.chat_id())
                        {
                            lock(tracker).note_target(&retry_root);
                        }
                        let _ = self.inner.bind(guard, None, true);
                        return Err(retry_err);
                    }
                }
            }
            Err(err) => {
                if let Some(tracker) = lock(&self.inner.active_subruns).get(guard.chat_id()) {
                    lock(tracker).note_target(&root);
                }
                let _ = self.inner.bind(guard, None, true);
                return Err(err);
            }
        };
        if let Some(tracker) = lock(&self.inner.active_subruns).get(guard.chat_id()) {
            lock(tracker).note_target(&selected);
        }
        if selected
            .surface
            .as_ref()
            .is_some_and(|s| s.decision.is_some())
        {
            return Err(self.record_decision_surface(guard, selected)?);
        }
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
        let orig_approval = ApprovalKey::window(win);
        let orig_surface = win.surface.clone();
        let orig_root_id = orig_surface.as_ref().map_or(win.window_id, |s| s.root_id);
        let orig_epoch = orig_surface.as_ref().map(|s| s.epoch);
        let orig_root_stamp = orig_surface.as_ref().map(|s| s.root_stamp);

        let is_same_authorized_root = |candidate: &WindowInfo| -> bool {
            if ApprovalKey::window(candidate) != orig_approval {
                return false;
            }
            match (orig_surface.as_ref(), candidate.surface.as_ref()) {
                (Some(_), Some(cand)) => {
                    cand.decision.is_none()
                        && cand.root_id == orig_root_id
                        && orig_epoch.is_none_or(|e| cand.epoch == e)
                        && orig_root_stamp.is_none_or(|rs| cand.root_stamp == rs)
                }
                (None, None) => candidate.window_id == orig_root_id,
                _ => false,
            }
        };

        let mut current = win.clone();

        for attempt in 0..=MAX_OBSERVE_SETTLE_RETRIES {
            guard.ensure_not_cancelled()?;
            self.inner.bind(guard, None, true)?;
            let obs = self.observe_window(guard, &current).await;
            guard.ensure_not_cancelled()?;

            let probed = match self.probe_surface(guard, &current).await {
                Ok(fresh) => Ok(fresh),
                Err(err) => {
                    // During a sheet/popover animation, `current`'s bounds may have moved
                    // between `observe_window` and `probe_surface`. Re-probe via the verified
                    // root window to pick up the updated live surface cleanly.
                    match self.require_window(guard, orig_root_id).await {
                        Ok(live_root)
                            if ApprovalKey::window(&live_root) == orig_approval
                                && orig_epoch.is_none_or(|e| {
                                    guard.backend.process_epoch(live_root.pid) == Some(e)
                                }) =>
                        {
                            self.probe_surface(guard, &live_root).await
                        }
                        _ => Err(err),
                    }
                }
            };

            let fresh = match probed {
                Ok(fresh) => fresh,
                Err(err) => {
                    if attempt < MAX_OBSERVE_SETTLE_RETRIES
                        && !guard.is_cancelled()
                        && self
                            .require_window(guard, orig_root_id)
                            .await
                            .is_ok_and(|live_root| {
                                live_root.is_on_screen
                                    && ApprovalKey::window(&live_root) == orig_approval
                                    && orig_epoch.is_none_or(|e| {
                                        guard.backend.process_epoch(live_root.pid) == Some(e)
                                    })
                            })
                    {
                        tokio::select! {
                            biased;
                            _ = guard.async_cancel_token().cancelled() => {
                                let _ = self.inner.bind(guard, None, true);
                                return Err(handoff_error(
                                    "system.interrupted",
                                    "Desktop control was cancelled while waiting for window surface to settle.",
                                ));
                            }
                            _ = tokio::time::sleep(OBSERVE_SETTLE_RETRY_DELAY) => {}
                        }
                        guard.ensure_not_cancelled()?;
                        if let Ok(live_root) = self.require_window(guard, orig_root_id).await
                            && ApprovalKey::window(&live_root) == orig_approval
                            && orig_epoch.is_none_or(|e| {
                                guard.backend.process_epoch(live_root.pid) == Some(e)
                            })
                            && let Ok(settled) = self.probe_surface(guard, &live_root).await
                        {
                            if settled.surface.as_ref().is_some_and(|s| s.decision.is_some()) {
                                return Err(self.record_decision_surface(guard, settled)?);
                            }
                            if is_same_authorized_root(&settled) {
                                current = settled;
                                continue;
                            }
                        }
                    }
                    self.inner.bind(guard, None, true)?;
                    return Err(err);
                }
            };

            // A permission or authentication prompt appeared during re-observation:
            // immediately hand off to the pause flow rather than throwing surface.unverified.
            if fresh.surface.as_ref().is_some_and(|s| s.decision.is_some()) {
                return Err(self.record_decision_surface(guard, fresh)?);
            }

            let has_obs = obs.generation.is_some() || obs.image.is_some();
            let resumed_focus_ok = status != "resumed_reobserve"
                || fresh
                    .surface
                    .as_ref()
                    .is_some_and(|s| s.focused_id == 0 || s.focused_id == current.window_id);

            if same_surface(&current, &fresh) && has_obs && resumed_focus_ok {
                // Keep the verified settled surface bound (with reset=false so the freshly
                // captured AX generation/ui_refs and screenshot from observe_window stay valid).
                self.inner.bind(guard, Some(&fresh), false)?;
                if let Some(tracker) = lock(&self.inner.active_subruns).get(guard.chat_id()) {
                    lock(tracker).note_target(&fresh);
                }
                let mut payload = serde_json::Map::new();
                payload.insert("window".into(), serde_json::json!(&fresh));
                payload.insert("status".into(), status.into());
                payload.insert("dispatch".into(), dispatch.into());
                payload.insert("completed".into(), false.into());
                payload.insert("goalVerified".into(), false.into());
                payload.insert("effectVerified".into(), false.into());
                payload.insert(
                    "guidance".into(),
                    if status == "resumed_reobserve" {
                        "Permission prompt handled. Check this fresh observation and continue the original goal without replaying old clicks."
                    } else {
                        "Window surface changed. Check this fresh observation and continue the original goal using current coordinates or fresh AX refs."
                    }
                    .into(),
                );
                let image = attach_window_observation(&mut payload, obs);
                return Ok(DesktopToolReply {
                    text: Value::Object(payload).to_string(),
                    images: image.into_iter().collect(),
                    is_error: false,
                });
            }

            // Still animating within the same verified root/epoch: wait for the transition to
            // settle, refresh the target surface, and retry observation (bounded).
            if attempt < MAX_OBSERVE_SETTLE_RETRIES && is_same_authorized_root(&fresh) {
                tokio::select! {
                    biased;
                    _ = guard.async_cancel_token().cancelled() => {
                        let _ = self.inner.bind(guard, None, true);
                        return Err(handoff_error(
                            "system.interrupted",
                            "Desktop control was cancelled while waiting for window animation to settle.",
                        ));
                    }
                    _ = tokio::time::sleep(OBSERVE_SETTLE_RETRY_DELAY) => {}
                }
                guard.ensure_not_cancelled()?;
                let next_target = match self.require_window(guard, orig_root_id).await {
                    Ok(live_root)
                        if ApprovalKey::window(&live_root) == orig_approval
                            && orig_epoch.is_none_or(|e| {
                                guard.backend.process_epoch(live_root.pid) == Some(e)
                            }) =>
                    {
                        match self.probe_surface(guard, &live_root).await {
                            Ok(settled) => settled,
                            Err(_) => fresh,
                        }
                    }
                    _ => fresh,
                };
                if next_target
                    .surface
                    .as_ref()
                    .is_some_and(|s| s.decision.is_some())
                {
                    return Err(self.record_decision_surface(guard, next_target)?);
                }
                if is_same_authorized_root(&next_target) {
                    current = next_target;
                    continue;
                }
            }

            break;
        }

        self.inner.bind(guard, None, true)?;
        Err(handoff_error(
            "surface.unverified",
            "Window surface kept changing while re-observing. Call desktop_windows(action=\"open_app\") or desktop_inspect_ui to re-bind once the animation settles, or try an alternate control (ax_press / hotkey).",
        ))
    }

    fn validate_checkpoint(
        &self,
        guard: &DesktopGuard,
        tool: &str,
        grant: Option<&str>,
        blocked: &WindowInfo,
    ) -> Result<(), DesktopToolError> {
        if guard.cancel_token().is_cancelled() {
            if is_physical_escape_reason(guard.cancel_token().reason().as_deref()) {
                return Err(handoff_error(
                    "decision.escape",
                    "Physical Esc pressed while paused on permission prompt.",
                ));
            }
            return Err(handoff_error(
                "decision.cancelled",
                "Desktop control was cancelled while paused on permission prompt.",
            ));
        }
        if guard.async_cancel_token().is_cancelled() {
            return Err(handoff_error(
                "decision.cancelled",
                "Desktop control was cancelled while paused on permission prompt.",
            ));
        }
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
            return Err(handoff_error(
                "decision.session-changed",
                "Desktop session state or permissions changed while paused on permission prompt.",
            ));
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
            decision: Some(initial_decision),
            ..
        } = *blocked.surface.as_ref().ok_or_else(unauthorized)?
        else {
            return Err(unauthorized());
        };
        // Latch this run while paused so an aborted/timed-out checkpoint cannot
        // silently re-arm inside the same turn; cleared on successful resume.
        let active_run = {
            let mut slot = lock(&self.inner.lock_state);
            let active = slot
                .as_mut()
                .filter(|s| s.lock_id == guard.lock_id)
                .ok_or_else(unauthorized)?;
            let run = active.run.clone();
            lock(&self.inner.turn_stops)
                .insert(guard.chat_id.clone(), (run.clone(), "decision.stopped"));
            active.system_target = None;
            active.awaiting_observation = None;
            if active.stream_active {
                let _ = active.backend.stop_capture_stream();
                active.stream_active = false;
            }
            run
        };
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
        let mut current_blocked = blocked;
        let mut current_decision = initial_decision;
        let mut still_open = false;

        let record_stop_code = |code: &'static str| {
            lock(&self.inner.turn_stops)
                .insert(guard.chat_id.clone(), (active_run.clone(), code));
        };

        'handoff: loop {
            if let Err(err) = self.validate_checkpoint(guard, tool, grant, &current_blocked) {
                let code = super::super::runner::refusal_code(&err.to_string());
                record_stop_code(code);
                return Err(err);
            }
            if Instant::now() >= until {
                record_stop_code("decision.timeout");
                return Err(handoff_error(
                    "decision.timeout",
                    "Timed out waiting for the user to handle the permission prompt in the target app.",
                ));
            }
            let app_display = app_display_name(&current_blocked);
            guard.update_hud_mode(
                cypher_desktop_control::HudMode::Waiting,
                format!("Waiting for you in {app_display}"),
                Some(app_display.clone()),
            );
            let q = decision_card(&current_blocked, current_decision, still_open);
            let id = q.id.clone();
            let pause_guard = PauseTargetGuard::arm(
                Arc::clone(&self.inner),
                guard.lock_id,
                id.clone(),
                ActivePauseTarget {
                    request_id: id.clone(),
                    pid: current_blocked.pid,
                    window_id: current_blocked.window_id,
                    root_id,
                    app_name: app_display.clone(),
                    bundle_id: current_blocked.bundle_id.clone(),
                },
            );
            let mut rx = match self.inner.dispatch_approval(guard.chat_id(), vec![q]) {
                Ok(rx) => rx,
                Err(_) => {
                    drop(pause_guard);
                    record_stop_code("decision.unavailable");
                    return Err(handoff_error(
                        "decision.unavailable",
                        "Unable to display the permission pause card to the local user.",
                    ));
                }
            };

            enum WaitEvent {
                Cancelled,
                Timeout,
                Answered(Vec<UserInputAnswer>),
                PollTick,
            }

            let mut poll = tokio::time::interval(HANDOFF_POLL_INTERVAL);
            poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
            // Consume the immediate t=0 tick so polling runs every ~500ms.
            poll.tick().await;

            let user_answers = loop {
                let ev = tokio::select! {
                    biased;
                    _ = guard.async_cancel_token().cancelled() => WaitEvent::Cancelled,
                    _ = finished.cancelled() => WaitEvent::Cancelled,
                    _ = tokio::time::sleep_until(until) => WaitEvent::Timeout,
                    res = &mut rx => WaitEvent::Answered(res.unwrap_or_default()),
                    _ = poll.tick() => WaitEvent::PollTick,
                };
                match ev {
                    WaitEvent::Cancelled => {
                        drop(rx);
                        drop(pause_guard);
                        let (code, detail) =
                            if is_physical_escape_reason(guard.cancel_token().reason().as_deref()) {
                                (
                                    "decision.escape",
                                    "Physical Esc pressed while paused on permission prompt.",
                                )
                            } else {
                                (
                                    "decision.cancelled",
                                    "Desktop control cancelled while paused on permission prompt.",
                                )
                            };
                        record_stop_code(code);
                        return Err(handoff_error(code, detail));
                    }
                    WaitEvent::Timeout => {
                        drop(rx);
                        drop(pause_guard);
                        record_stop_code("decision.timeout");
                        return Err(handoff_error(
                            "decision.timeout",
                            "Timed out waiting for the user to handle the permission prompt in the target app.",
                        ));
                    }
                    WaitEvent::Answered(answers) => {
                        drop(pause_guard);
                        break answers;
                    }
                    WaitEvent::PollTick => {
                        if let Err(err) =
                            self.validate_checkpoint(guard, tool, grant, &current_blocked)
                        {
                            drop(rx);
                            drop(pause_guard);
                            let code = super::super::runner::refusal_code(&err.to_string());
                            record_stop_code(code);
                            return Err(err);
                        }
                        let Ok(host) = self.require_window(guard, root_id).await else {
                            continue;
                        };
                        if ApprovalKey::window(&host) != ApprovalKey::window(&current_blocked) {
                            drop(rx);
                            drop(pause_guard);
                            record_stop_code("decision.target-changed");
                            return Err(handoff_error(
                                "decision.target-changed",
                                "Target application changed while paused on permission prompt.",
                            ));
                        }
                        let Ok(selected) = self.probe_surface(guard, &host).await else {
                            continue;
                        };
                        let Some(now) = selected.surface.as_ref() else {
                            continue;
                        };
                        if now.root_id != root_id || now.root_stamp != root_stamp {
                            drop(rx);
                            drop(pause_guard);
                            record_stop_code("decision.target-changed");
                            return Err(handoff_error(
                                "decision.target-changed",
                                "Target window changed while paused on permission prompt.",
                            ));
                        }
                        if now.decision.is_some() {
                            // Prompt is still open — keep card alive and keep polling.
                            current_blocked = selected;
                            continue;
                        }
                        if now.window_id != root_id
                            || now.kind != SurfaceKind::Window
                            || (now.focused_id != 0 && now.focused_id != root_id)
                        {
                            // Sheet/dialog still animating or settling; keep polling.
                            continue;
                        }
                        // Prompt disappeared! Drop `rx` immediately so SessionsEngine emits
                        // `InputResolved` and dismisses the pause card cleanly in the UI.
                        drop(rx);
                        drop(pause_guard);
                        let reply = match self
                            .fresh_observation(guard, &selected, "resumed_reobserve", dispatch)
                            .await
                        {
                            Ok(reply) => reply,
                            Err(err) => {
                                if let Some(next_blocked) = lock(&self.inner.lock_state)
                                    .as_mut()
                                    .filter(|s| s.lock_id == guard.lock_id)
                                    .and_then(|s| s.decision.take())
                                    && let Some(next_decision) =
                                        next_blocked.surface.as_ref().and_then(|s| s.decision)
                                {
                                    current_decision = next_decision;
                                    current_blocked = next_blocked;
                                    still_open = true;
                                    continue 'handoff;
                                }
                                record_stop_code(super::super::runner::refusal_code(
                                    &err.to_string(),
                                ));
                                return Err(err);
                            }
                        };
                        if let Err(err) =
                            self.validate_checkpoint(guard, tool, grant, &current_blocked)
                        {
                            record_stop_code(super::super::runner::refusal_code(&err.to_string()));
                            return Err(err);
                        }
                        lock(&self.inner.turn_stops).remove(guard.chat_id());
                        guard.update_hud(
                            format!("Controlling {app_display} (background)"),
                            Some(app_display.clone()),
                        );
                        return Ok(reply);
                    }
                }
            };

            if !matches!(
                user_answers.as_slice(),
                [answer] if answer.question_id == id && answer.labels == [cypher_proto::CU_CONTINUE_ACK]
            ) {
                record_stop_code("decision.stopped");
                return Err(handoff_error(
                    "decision.stopped",
                    "Desktop task stopped by user at permission prompt. No further input sent.",
                ));
            }

            const MAX_CONTINUE_SETTLE_RETRIES: usize = 3;
            const CONTINUE_SETTLE_DELAY: Duration = Duration::from_millis(250);

            let mut settle_attempt = 0usize;
            let selected = loop {
                if let Err(err) = self.validate_checkpoint(guard, tool, grant, &current_blocked) {
                    record_stop_code(super::super::runner::refusal_code(&err.to_string()));
                    return Err(err);
                }
                let can_retry = settle_attempt < MAX_CONTINUE_SETTLE_RETRIES
                    && !guard.is_cancelled()
                    && Instant::now() < until;

                let host = match self.require_window(guard, root_id).await {
                    Ok(host) => host,
                    Err(_) => {
                        if can_retry {
                            let sleep_for = CONTINUE_SETTLE_DELAY
                                .min(until.saturating_duration_since(Instant::now()));
                            tokio::select! {
                                biased;
                                _ = guard.async_cancel_token().cancelled() => {}
                                _ = finished.cancelled() => {}
                                _ = tokio::time::sleep(sleep_for) => {}
                            }
                            settle_attempt += 1;
                            continue;
                        }
                        record_stop_code("decision.target-changed");
                        return Err(handoff_error(
                            "decision.target-changed",
                            "Target window is no longer available after permission prompt.",
                        ));
                    }
                };
                if ApprovalKey::window(&host) != ApprovalKey::window(&current_blocked) {
                    record_stop_code("decision.target-changed");
                    return Err(handoff_error(
                        "decision.target-changed",
                        "Target application identity changed after permission prompt.",
                    ));
                }
                let selected = match self.probe_surface(guard, &host).await {
                    Ok(selected) => selected,
                    Err(_) => {
                        if can_retry {
                            let sleep_for = CONTINUE_SETTLE_DELAY
                                .min(until.saturating_duration_since(Instant::now()));
                            tokio::select! {
                                biased;
                                _ = guard.async_cancel_token().cancelled() => {}
                                _ = finished.cancelled() => {}
                                _ = tokio::time::sleep(sleep_for) => {}
                            }
                            settle_attempt += 1;
                            continue;
                        }
                        record_stop_code("decision.target-changed");
                        return Err(handoff_error(
                            "decision.target-changed",
                            "Target window surface is no longer available after permission prompt.",
                        ));
                    }
                };
                let Some(now) = selected.surface.as_ref() else {
                    if can_retry {
                        let sleep_for = CONTINUE_SETTLE_DELAY
                            .min(until.saturating_duration_since(Instant::now()));
                        tokio::select! {
                            biased;
                            _ = guard.async_cancel_token().cancelled() => {}
                            _ = finished.cancelled() => {}
                            _ = tokio::time::sleep(sleep_for) => {}
                        }
                        settle_attempt += 1;
                        continue;
                    }
                    record_stop_code("decision.target-changed");
                    return Err(handoff_error(
                        "decision.target-changed",
                        "Target window surface changed after permission prompt.",
                    ));
                };
                if now.root_id != root_id || now.root_stamp != root_stamp {
                    record_stop_code("decision.target-changed");
                    return Err(handoff_error(
                        "decision.target-changed",
                        "Target window identity changed after permission prompt.",
                    ));
                }
                if let Some(next_decision) = now.decision {
                    // Prompt is STILL present — keep waiting gently (never hard-terminate after 2 clicks!).
                    current_decision = next_decision;
                    current_blocked = selected;
                    still_open = true;
                    continue 'handoff;
                }
                if now.window_id != root_id
                    || now.kind != SurfaceKind::Window
                    || (now.focused_id != 0 && now.focused_id != root_id)
                {
                    if can_retry {
                        let sleep_for = CONTINUE_SETTLE_DELAY
                            .min(until.saturating_duration_since(Instant::now()));
                        tokio::select! {
                            biased;
                            _ = guard.async_cancel_token().cancelled() => {}
                            _ = finished.cancelled() => {}
                            _ = tokio::time::sleep(sleep_for) => {}
                        }
                        settle_attempt += 1;
                        continue;
                    }
                    record_stop_code("decision.focus-changed");
                    return Err(handoff_error(
                        "decision.focus-changed",
                        "A different window took focus while paused on the permission prompt.",
                    ));
                }
                break selected;
            };
            let reply = match self
                .fresh_observation(guard, &selected, "resumed_reobserve", dispatch)
                .await
            {
                Ok(reply) => reply,
                Err(err) => {
                    if let Some(next_blocked) = lock(&self.inner.lock_state)
                        .as_mut()
                        .filter(|s| s.lock_id == guard.lock_id)
                        .and_then(|s| s.decision.take())
                        && let Some(next_decision) =
                            next_blocked.surface.as_ref().and_then(|s| s.decision)
                    {
                        current_decision = next_decision;
                        current_blocked = next_blocked;
                        still_open = true;
                        continue;
                    }
                    record_stop_code(super::super::runner::refusal_code(&err.to_string()));
                    return Err(err);
                }
            };
            if let Err(err) = self.validate_checkpoint(guard, tool, grant, &current_blocked) {
                record_stop_code(super::super::runner::refusal_code(&err.to_string()));
                return Err(err);
            }
            lock(&self.inner.turn_stops).remove(guard.chat_id());
            guard.update_hud(
                format!("Controlling {app_display} (background)"),
                Some(app_display.clone()),
            );
            return Ok(reply);
        }
    }
}

pub(super) fn is_physical_escape_reason(reason: Option<&str>) -> bool {
    reason.is_some_and(|r| r.contains("physical Esc"))
}

pub(in crate::computer_use) fn checkpoint_stop_detail(code: &'static str) -> &'static str {
    match code {
        "decision.timeout" => {
            "Timed out waiting for the user to handle the permission prompt in the target app. No further input sent."
        }
        "decision.still-blocked" => {
            "Permission prompt is still open in the target app. Handle it there and start a new turn."
        }
        "decision.escape" => {
            "Physical Esc pressed while paused on the permission prompt. No further input sent."
        }
        "decision.cancelled" => {
            "Desktop control was cancelled while paused on the permission prompt. No further input sent."
        }
        "decision.target-changed" => {
            "Target window closed or changed while paused on the permission prompt. No further input sent."
        }
        "decision.focus-changed" => {
            "A different window took focus while paused on the permission prompt. No further input sent."
        }
        "decision.session-changed" => {
            "Session state or permissions changed while paused on the permission prompt. No further input sent."
        }
        "decision.unavailable" => {
            "Unable to present the permission pause card locally. No further input sent."
        }
        _ => {
            "Desktop task stopped by user at permission prompt. No further input sent."
        }
    }
}
