//! Engine-managed Mode B `desktop_run` fast sub-runner.
//!
//! When a chat configures a dedicated Computer Use model (`ChatConfig.computer_use`
//! with `enabled: true` and `model: Some(...)`), the main coding session receives
//! ONLY the concise `desktop_run(goal, app?, maxSteps?)` tool. Invoking it launches
//! an ephemeral desktop-only sub-run through the Engine's `HarnessRegistry` (supporting
//! cross-harness routing across Pi, Claude, Antigravity, and test/mock harnesses):
//! - Locked strictly to the 4 `desktop_*` tools (zero coding/file/bash/git/subagent/MCP
//!   tools, non-persisted session, zero `ChatRoom`/sidebar pollution);
//! - Sliding-window screenshot pruning (`DEFAULT_DESKTOP_IMAGE_WINDOW = 2`);
//! - Routes all `desktop_*` tool calls under the parent `chat_id` so they share the
//!   parent chat's desktop lock, HUD, active window/screenshot state, per-session app
//!   and display approvals, `StopDesktopControl`, and physical `Esc` cancellation;
//! - Links cancellation bidirectionally across physical `Esc`, `StopDesktopControl`,
//!   Settings disable, and parent turn interrupts;
//! - Returns a concise structured JSON summary, privacy-safe action log, and final
//!   local scratch screenshot path + inline image without syncing images to `ChatRoom`.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cypher_harness::{
    DEFAULT_DESKTOP_IMAGE_WINDOW, DesktopControlMode, DesktopGrant, DesktopSubRunnerEnv,
    HarnessError, RunControls, RunHostContext, RunProfile, SteerMessage,
};
use cypher_proto::{
    AgentEvent, ChatComputerUseConfig, DesktopToolImage, DesktopToolReply, DoneStatus, HarnessId,
    ReasoningLevel, RunRequest, SandboxLevel,
};
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken as AsyncCancellationToken;

use crate::util::{lock, new_id};

use super::controller::{DesktopController, DesktopInner, DesktopToolError};
use super::tools::DesktopRunArgs;

/// Default inactivity window before a parked warm `desktop_run` sub-runner process is torn down.
pub const DEFAULT_WARM_SUBRUN_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// Tight system prompt for the dedicated ephemeral `desktop_run` sub-runner.
pub(crate) const DESKTOP_SUBRUNNER_PROMPT: &str = "<desktop_subrunner>
You are Cypher's dedicated fast desktop-control actor executing a single delegated GUI task on macOS.
You have ONLY the 4 desktop tools (`desktop_windows`, `desktop_inspect_ui`, `desktop_screenshot`, `desktop_act`).
- If a target `app` is given, attach to it first with `desktop_windows` (`action: \"open_app\"`). `open_app` attaches in the background by default (`activate: false`) without stealing focus from the user, binds the app's window, and automatically returns the initial window screenshot and compact AX outline (unless `observe: false`), so jump straight to `desktop_act` on the next step without calling redundant `desktop_screenshot`, `desktop_inspect_ui`, or `focus`.
- All `desktop_act`, `desktop_screenshot`, and `desktop_inspect_ui` calls operate on the bound background window without moving the user's physical mouse or stealing foreground focus. Only call `desktop_windows` (`action: \"focus\"`), `activate: true`, or `desktop_act` (`focusMode: \"foreground\"`) when bringing a window to the front is explicitly needed.
- When calling `desktop_screenshot` for a specific window or region, pass `windowId` whenever known so you do not trigger an extra full-display approval prompt.
- Batch predictable sequential interactions into one `desktop_act` call (up to 8 actions). Do NOT append long `wait` actions at the end of a `desktop_act` batch for page loads or UI transitions — omit trailing `wait` and pass `maxSettleMs` (e.g., `2500`–`3500`) instead so Smart Settle returns early as soon as the screen stabilizes. Rely on `desktop_act`'s automatic Smart Settle post-action screenshot rather than calling redundant `desktop_screenshot` calls.
- Prefer semantic AX actions (`ax_press`, `ax_set_value`) when refs from `open_app`/`focus` or `desktop_inspect_ui` are known, prefer `ax_menu` (e.g., `path: [\"Format\", \"Bulleted List\"]`) for native macOS menu bar commands instead of clicking popovers or guessing shortcuts, or use image pixel coordinates from the latest screenshot.
- Stay strictly within the step budget (`maxSteps`). Never invent observations or actions you did not perform.
- Never suggest or attempt workarounds via `bash`, `osascript`, AppleScript, or UI scripting — use only the `desktop_*` tools, and if a desktop tool fails or cannot complete the task, report the failure honestly in your summary.
- If physical `Esc` or the user aborts desktop control, stop immediately and report that it was aborted.
- When the goal is complete (or cannot be completed), reply with a concise, factual summary of what you did and observed.
</desktop_subrunner>";

/// Cache key identifying a reusable warm `desktop_run` sub-runner for one parent chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WarmSubRunKey {
    pub parent_run: Option<String>,
    pub harness: HarnessId,
    pub model: String,
    pub reasoning: ReasoningLevel,
    pub sandbox: SandboxLevel,
    pub cwd: String,
}

/// Parked warm `desktop_run` sub-runner kept alive for up to 60s idle between calls so
/// consecutive `desktop_run` goals skip cold-starting the harness process and preserve
/// short-term desktop context. Never holds `active_subruns` or the active `DesktopLock`.
pub(crate) struct WarmSubRunner {
    grant: DesktopGrant,
    pub warm_id: u64,
    pub key: WarmSubRunKey,
    stream: Option<BoxStream<'static, Result<AgentEvent, HarnessError>>>,
    steer_tx: Option<mpsc::Sender<SteerMessage>>,
    sub_interrupt: Option<AsyncCancellationToken>,
    idle_task: Option<tokio::task::JoinHandle<()>>,
}

impl WarmSubRunner {
    fn new(
        grant: DesktopGrant,
        warm_id: u64,
        key: WarmSubRunKey,
        stream: BoxStream<'static, Result<AgentEvent, HarnessError>>,
        steer_tx: mpsc::Sender<SteerMessage>,
        sub_interrupt: AsyncCancellationToken,
        idle_task: Option<tokio::task::JoinHandle<()>>,
    ) -> Self {
        Self {
            grant,
            warm_id,
            key,
            stream: Some(stream),
            steer_tx: Some(steer_tx),
            sub_interrupt: Some(sub_interrupt),
            idle_task,
        }
    }

    fn into_parts(
        mut self,
    ) -> (
        BoxStream<'static, Result<AgentEvent, HarnessError>>,
        mpsc::Sender<SteerMessage>,
        AsyncCancellationToken,
    ) {
        if let Some(task) = self.idle_task.take() {
            task.abort();
        }
        let stream = self.stream.take().expect("warm stream present");
        let steer_tx = self.steer_tx.take().expect("warm steer_tx present");
        let sub_interrupt = self.sub_interrupt.take().expect("warm interrupt present");
        (stream, steer_tx, sub_interrupt)
    }
}

impl Drop for WarmSubRunner {
    fn drop(&mut self) {
        if let Some(task) = self.idle_task.take() {
            task.abort();
        }
        if let Some(token) = self.sub_interrupt.take() {
            token.cancel();
        }
        drop(self.steer_tx.take());
        drop(self.stream.take());
    }
}

/// Grace period given to a cancelled sub-runner stream to flush teardown before dropping.
const SUBRUN_CANCEL_GRACE: Duration = Duration::from_millis(500);

/// Latest local screenshot captured during an active `desktop_run` sub-run.
#[derive(Debug, Clone)]
pub(crate) struct CapturedScreenshot {
    pub path: String,
    pub data_base64: String,
    pub mime_type: String,
}

/// Shared mutable state for an active `desktop_run` sub-run on a parent chat.
pub(crate) struct SubRunTracker {
    pub grant: DesktopGrant,
    pub parent_run: Option<String>,
    pub lock_cancel: cypher_desktop_control::CancellationToken,
    pub parent_tool_call_id: Option<String>,
    pub max_steps: u32,
    pub steps_executed: u32,
    pub limit_reached: bool,
    pub overflow_attempts: u32,
    pub actions: Vec<String>,
    pub last_screenshot: Option<CapturedScreenshot>,
    pub abort_reason: Option<String>,
    pub force_stop: AsyncCancellationToken,
}

impl SubRunTracker {
    pub(crate) fn new(
        max_steps: u32,
        parent_tool_call_id: Option<String>,
        parent_run: Option<String>,
        lock_cancel: cypher_desktop_control::CancellationToken,
    ) -> Self {
        Self {
            parent_run,
            lock_cancel,
            grant: DesktopGrant::from_nonce(uuid::Uuid::new_v4().to_string()),
            parent_tool_call_id,
            max_steps,
            steps_executed: 0,
            limit_reached: false,
            overflow_attempts: 0,
            actions: Vec::new(),
            last_screenshot: None,
            abort_reason: None,
            force_stop: AsyncCancellationToken::new(),
        }
    }
}

/// Resolve the sub-runner's target `(harness, model, reasoning)` from the parent chat's
/// harness and `ChatComputerUseConfig`.
///
/// Defaults `harness` to `parent_harness` (still honoring `claude-bridge/` and
/// `antigravity/` provider prefixes) and `reasoning` to [`ReasoningLevel::Low`].
pub(crate) fn resolve_subrunner_target(
    parent_harness: HarnessId,
    cu: &ChatComputerUseConfig,
) -> Result<(HarnessId, String, ReasoningLevel), DesktopToolError> {
    let raw_model = cu.dedicated_model().ok_or_else(|| {
        DesktopToolError::ToolFailed(
            "desktop_run requires a dedicated Computer Use model configured for this chat.".into(),
        )
    })?;
    let reasoning = cu.reasoning.unwrap_or(ReasoningLevel::Low);

    let (harness, model) = match cu.harness {
        Some(HarnessId::ClaudeCode) => {
            let bare = cypher_proto::claude_subscription_model(raw_model).unwrap_or(raw_model);
            if bare.is_empty() {
                return Err(DesktopToolError::ToolFailed(
                    "dedicated Computer Use Claude model id cannot be empty.".into(),
                ));
            }
            (HarnessId::ClaudeCode, bare.to_string())
        }
        Some(HarnessId::Antigravity) => {
            let bare = raw_model.strip_prefix("antigravity/").unwrap_or(raw_model);
            if bare.is_empty() {
                return Err(DesktopToolError::ToolFailed(
                    "dedicated Computer Use Antigravity model id cannot be empty.".into(),
                ));
            }
            (HarnessId::Antigravity, bare.to_string())
        }
        Some(HarnessId::Pi) => match cypher_proto::claude_subscription_model(raw_model) {
            Some(cc) if !cc.is_empty() => (HarnessId::ClaudeCode, cc.to_string()),
            _ => (HarnessId::Pi, raw_model.to_string()),
        },
        Some(other) => (other, raw_model.to_string()),
        None => {
            if let Some(cc) = cypher_proto::claude_subscription_model(raw_model)
                && !cc.is_empty()
            {
                (HarnessId::ClaudeCode, cc.to_string())
            } else if let Some(agy) = raw_model.strip_prefix("antigravity/")
                && !agy.is_empty()
            {
                (HarnessId::Antigravity, agy.to_string())
            } else {
                (parent_harness, raw_model.to_string())
            }
        }
    };

    Ok((harness, model, reasoning))
}

/// Produce a privacy-safe compact summary of one desktop tool call for the
/// `desktop_run` action log (never includes typed text or AX values).
pub(crate) fn summarize_desktop_tool_action(tool: &str, args: &Value) -> String {
    match tool {
        "desktop_windows" => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("list");
            match action.to_ascii_lowercase().as_str() {
                "open_app" | "open" => {
                    let target = args
                        .get("appName")
                        .or_else(|| args.get("app_name"))
                        .or_else(|| args.get("app"))
                        .or_else(|| args.get("bundleId"))
                        .or_else(|| args.get("bundle_id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("app");
                    format!("desktop_windows(open_app: {target})")
                }
                "focus" => match args
                    .get("windowId")
                    .or_else(|| args.get("window_id"))
                    .and_then(Value::as_u64)
                {
                    Some(id) => format!("desktop_windows(focus #{id})"),
                    None => "desktop_windows(focus)".into(),
                },
                _ => "desktop_windows(list)".into(),
            }
        }
        "desktop_inspect_ui" => match args
            .get("windowId")
            .or_else(|| args.get("window_id"))
            .and_then(Value::as_u64)
        {
            Some(id) => format!("desktop_inspect_ui(#{id})"),
            None => "desktop_inspect_ui".into(),
        },
        "desktop_screenshot" => {
            let mut parts = Vec::new();
            if let Some(id) = args
                .get("windowId")
                .or_else(|| args.get("window_id"))
                .and_then(Value::as_u64)
            {
                parts.push(format!("window #{id}"));
            } else if let Some(id) = args
                .get("displayId")
                .or_else(|| args.get("display_id"))
                .and_then(Value::as_u64)
            {
                parts.push(format!("display #{id}"));
            } else {
                parts.push("display".into());
            }
            if args.get("region").is_some_and(Value::is_object) {
                parts.push("region".into());
            }
            format!("desktop_screenshot({})", parts.join(", "))
        }
        "desktop_act" => {
            let mut kinds = Vec::new();
            if let Some(list) = args.get("actions").and_then(Value::as_array) {
                for item in list {
                    if let Some(kind) = item.get("type").and_then(Value::as_str) {
                        kinds.push(kind.to_string());
                    }
                }
            } else if let Some(kind) = args
                .get("action")
                .and_then(|a| a.get("type"))
                .and_then(Value::as_str)
            {
                kinds.push(kind.to_string());
            }
            if kinds.is_empty() {
                "desktop_act".into()
            } else {
                format!("desktop_act({})", kinds.join(", "))
            }
        }
        other => other.to_string(),
    }
}

/// Format a concise, privacy-safe live progress line for the parent `desktop_run` chip
/// (strictly derived from [`summarize_desktop_tool_action`]; never includes typed text or AX values).
pub(crate) fn format_subrun_step_progress(
    step: u32,
    max_steps: u32,
    action_summary: &str,
) -> String {
    if let Some(rest) = action_summary
        .strip_prefix("desktop_windows(open_app: ")
        .and_then(|s| s.strip_suffix(')'))
    {
        return format!("Step {step}/{max_steps} · Opening {rest}");
    }
    if let Some(rest) = action_summary
        .strip_prefix("desktop_windows(focus ")
        .and_then(|s| s.strip_suffix(')'))
    {
        return format!("Step {step}/{max_steps} · Focusing {rest}");
    }
    if action_summary == "desktop_windows(focus)" {
        return format!("Step {step}/{max_steps} · Focusing window");
    }
    if action_summary == "desktop_windows(list)" {
        return format!("Step {step}/{max_steps} · Listing windows");
    }
    format!("Step {step}/{max_steps} · {action_summary}")
}

fn build_subrunner_task_prompt(parsed: &DesktopRunArgs) -> String {
    let mut lines = vec![format!("Goal: {}", parsed.goal)];
    if let Some(app) = &parsed.app {
        lines.push(format!(
            "Target app: {app} (attach to it in the background first with desktop_windows action=\"open_app\" without stealing focus; only call focus or activate=true if explicitly required)."
        ));
    }
    lines.push(format!(
        "Step budget: at most {} desktop tool calls.",
        parsed.max_steps
    ));
    lines.push("Finish with a concise factual summary of what you did and observed.".into());
    lines.join("\n")
}

fn harness_wire(id: HarnessId) -> String {
    serde_json::to_value(id)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{id:?}"))
}

fn reasoning_wire(level: ReasoningLevel) -> &'static str {
    match level {
        ReasoningLevel::Minimal => "minimal",
        ReasoningLevel::Low => "low",
        ReasoningLevel::Medium => "medium",
        ReasoningLevel::High => "high",
        ReasoningLevel::XHigh => "xhigh",
        ReasoningLevel::Max => "max",
        ReasoningLevel::Ultra => "ultra",
        ReasoningLevel::Ultracode => "ultracode",
        ReasoningLevel::Ultrathink => "ultrathink",
    }
}

struct SubRunCleanupGuard {
    inner: Arc<DesktopInner>,
    chat_id: String,
    tracker: Arc<Mutex<SubRunTracker>>,
    sub_interrupt: Option<AsyncCancellationToken>,
    bridge_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for SubRunCleanupGuard {
    fn drop(&mut self) {
        if let Some(token) = self.sub_interrupt.take() {
            token.cancel();
        }
        if let Some(task) = self.bridge_task.take() {
            task.abort();
        }
        let mut active = lock(&self.inner.active_subruns);
        if active
            .get(&self.chat_id)
            .is_some_and(|existing| Arc::ptr_eq(existing, &self.tracker))
        {
            active.remove(&self.chat_id);
        }
    }
}

impl DesktopController {
    /// Execute a delegated Mode B `desktop_run` sub-run for `parent_chat_id`.
    pub(super) async fn run_delegated(
        &self,
        parent_chat_id: &str,
        parsed: DesktopRunArgs,
        tool_call_id: Option<String>,
        grant: Option<&str>,
    ) -> Result<DesktopToolReply, DesktopToolError> {
        let call_start = Instant::now();
        let (sessions, workspace) = self.inner.runtime_links().ok_or_else(|| {
            DesktopToolError::ToolFailed(
                "desktop_run is unavailable: engine sessions runtime is not attached.".into(),
            )
        })?;

        let chat = workspace.chat(parent_chat_id).ok().flatten();
        let launch_cfg = workspace
            .launch_config(parent_chat_id)
            .or_else(|| chat.as_ref().and_then(|c| c.config.clone()));
        let cu = launch_cfg
            .as_ref()
            .and_then(|c| c.computer_use.as_ref())
            .ok_or_else(|| {
                DesktopToolError::ToolFailed(
                    "desktop_run requires a dedicated Computer Use model configured for this chat."
                        .into(),
                )
            })?;
        if !cu.enabled {
            return Err(DesktopToolError::ToolFailed(
                "Computer Use is disabled for this chat.".into(),
            ));
        }

        let parent_harness = if chat
            .as_ref()
            .is_some_and(cypher_proto::Chat::is_claude_native)
        {
            HarnessId::ClaudeCode
        } else {
            launch_cfg
                .as_ref()
                .map(|c| c.harness)
                .unwrap_or(HarnessId::Pi)
        };
        let (target_harness, target_model, target_reasoning) =
            resolve_subrunner_target(parent_harness, cu)?;

        let harness = sessions
            .harness_registry()
            .resolve(target_harness)
            .map_err(|err| {
                DesktopToolError::ToolFailed(format!(
                    "Dedicated Computer Use harness '{}' is unavailable: {err}",
                    harness_wire(target_harness)
                ))
            })?;

        // Acquire the shared desktop lock on `parent_chat_id` for the entire sub-run so:
        // - `in_flight_calls >= 1` prevents 60s idle expiry while the sub-runner thinks;
        // - HUD, physical Esc monitor, and SCStream attach immediately;
        // - re-entrant `desktop_*` calls from the sub-runner share this exact lock, approvals,
        //   coordinate space, AX refs, and scratch_dir;
        // - dropping `guard` on return leaves `scratch_dir` intact for the parent turn.
        let guard = self.acquire_guard(parent_chat_id)?;
        let parent_run = self.bind_principal(&guard, cypher_proto::DESKTOP_RUN_TOOL, grant)?;
        let hud_detail = parsed
            .app
            .clone()
            .unwrap_or_else(|| "delegated desktop task".to_string());
        guard.update_hud("Desktop run", Some(hud_detail));

        let tracker = Arc::new(Mutex::new(SubRunTracker::new(
            parsed.max_steps,
            tool_call_id.clone(),
            parent_run.clone(),
            guard.cancel_token().clone(),
        )));
        {
            let mut active = lock(&self.inner.active_subruns);
            if active.contains_key(parent_chat_id) {
                return Err(DesktopToolError::ToolFailed(
                    "A desktop_run task is already in progress for this session.".into(),
                ));
            }
            active.insert(parent_chat_id.to_string(), Arc::clone(&tracker));
        }
        let mut pending = super::controller::PendingCall(Some(&guard));
        if let Some(call_id) = tool_call_id.as_deref() {
            let initial = match parsed.app.as_deref() {
                Some(app) => format!("Starting · {app}"),
                None => "Starting desktop run".to_string(),
            };
            sessions.emit_tool_progress(parent_chat_id, call_id, initial);
        }

        let parent_interrupt = sessions.live_interrupt_token(parent_chat_id);
        let guard_cancel = guard.cancel_token().clone();
        let guard_async_cancel = guard.async_cancel_token().clone();
        let force_stop = lock(&tracker).force_stop.clone();

        let mut cleanup = SubRunCleanupGuard {
            inner: Arc::clone(&self.inner),
            chat_id: parent_chat_id.to_string(),
            tracker: Arc::clone(&tracker),
            sub_interrupt: None,
            bridge_task: None,
        };

        let sandbox = sessions
            .live_level(parent_chat_id)
            .or_else(|| launch_cfg.as_ref().map(|c| c.sandbox))
            .unwrap_or(SandboxLevel::WorkspaceWrite);
        let cwd = chat
            .as_ref()
            .and_then(|c| c.cwd.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| std::env::temp_dir().display().to_string());

        let desired_key = WarmSubRunKey {
            parent_run,
            harness: target_harness,
            model: target_model.clone(),
            reasoning: target_reasoning,
            sandbox,
            cwd: cwd.clone(),
        };
        let task_prompt = build_subrunner_task_prompt(&parsed);

        // Attempt to reuse a healthy parked warm sub-runner for this parent chat when its
        // target config matches; any mismatched or closed warm runner is cleanly dropped here.
        let mut warm_candidate = None;
        if let Some(mut warm) = lock(&self.inner.warm_subruns).remove(parent_chat_id) {
            if let Some(task) = warm.idle_task.take() {
                task.abort();
            }
            let healthy_key_and_channels = warm.key == desired_key
                && warm
                    .sub_interrupt
                    .as_ref()
                    .is_some_and(|t| !t.is_cancelled())
                && warm.steer_tx.as_ref().is_some_and(|tx| !tx.is_closed());
            if healthy_key_and_channels {
                let mut stream_healthy = true;
                if let Some(stream) = warm.stream.as_mut() {
                    while let Some(item) = stream.next().now_or_never() {
                        match item {
                            None | Some(Err(_)) | Some(Ok(AgentEvent::Error { .. })) => {
                                stream_healthy = false;
                                break;
                            }
                            Some(Ok(_)) => {}
                        }
                    }
                } else {
                    stream_healthy = false;
                }
                if stream_healthy {
                    lock(&tracker).grant = warm.grant.clone();
                }
                if stream_healthy
                    && warm.steer_tx.as_ref().is_some_and(|tx| {
                        tx.try_send(SteerMessage {
                            prompt: task_prompt.clone(),
                            message_id: None,
                            attachments: Vec::new(),
                        })
                        .is_ok()
                    })
                {
                    warm_candidate = Some(warm.into_parts());
                }
            }
        }

        let mut assistant_text = String::new();
        let mut done_status: Option<DoneStatus> = None;
        let mut done_result: Option<String> = None;
        let mut done_error: Option<String> = None;
        let mut stream_error: Option<String> = None;
        let mut reused_warm = false;

        for _attempt in 0..2 {
            assistant_text.clear();
            done_status = None;
            done_result = None;
            done_error = None;
            stream_error = None;

            let (mut stream, steer_tx, sub_interrupt, is_warm_reuse) =
                if let Some((stream, steer_tx, sub_interrupt)) = warm_candidate.take() {
                    (stream, steer_tx, sub_interrupt, true)
                } else {
                    let sub_interrupt = AsyncCancellationToken::new();
                    let request = RunRequest {
                        prompt: task_prompt.clone(),
                        harness: Some(target_harness),
                        model: Some(target_model.clone()),
                        reasoning: Some(target_reasoning),
                        model_options: Default::default(),
                        cwd: cwd.clone(),
                        sandbox,
                        auto_approve: false,
                        resume: None,
                        attachments: Vec::new(),
                        pending_attachments: Vec::new(),
                        worktree: None,
                    };

                    let (steer_tx, steer_rx) = mpsc::channel(4);
                    // Use a Weak reference so a parked warm sub-runner inside
                    // `DesktopInner::warm_subruns` never forms an Arc cycle with `DesktopInner`.
                    let approval_inner = Arc::downgrade(&self.inner);
                    let approval_chat = parent_chat_id.to_string();
                    let request_input = Box::new(move |questions| {
                        let Some(inner) = approval_inner.upgrade() else {
                            let (tx, rx) = tokio::sync::oneshot::channel();
                            let _ = tx.send(Vec::new());
                            return rx;
                        };
                        match inner.dispatch_approval(&approval_chat, questions) {
                            Ok(rx) => rx,
                            Err(err) => {
                                tracing::warn!(
                                    chat = %approval_chat,
                                    error = %err,
                                    "desktop_run sub-runner approval forwarding failed"
                                );
                                let (tx, rx) = tokio::sync::oneshot::channel();
                                let _ = tx.send(Vec::new());
                                rx
                            }
                        }
                    });

                    let sub_run_id = format!("desktop-run-{}", new_id());
                    let desktop_grant = DesktopGrant::from_nonce(uuid::Uuid::new_v4().to_string());
                    lock(&tracker).grant = desktop_grant.clone();
                    let controls = RunControls {
                        request_input,
                        steering: steer_rx,
                        interrupt: sub_interrupt.clone(),
                        host: RunHostContext {
                            chat_id: Some(parent_chat_id.to_string()),
                            profile: RunProfile::DesktopSubRunner(DesktopSubRunnerEnv {
                                sub_run_id,
                                system_prompt: DESKTOP_SUBRUNNER_PROMPT.to_string(),
                                image_window: DEFAULT_DESKTOP_IMAGE_WINDOW,
                            }),
                            task_id: None,
                            owner_words: None,
                            memory_prompt: None,
                            permission_seed: None,
                            message_id: None,
                            native_fork: None,
                            one_shot: false,
                            desktop_prompt: None,
                            desktop_mode: DesktopControlMode::SubRunner,
                            desktop_grant: Some(desktop_grant),
                        },
                        background_activity: Arc::new(AtomicBool::new(false)),
                    };

                    let stream = harness.run(request, controls).await.map_err(|err| {
                        DesktopToolError::ToolFailed(format!(
                            "Failed to launch dedicated Computer Use sub-runner ({} / {}): {err}",
                            harness_wire(target_harness),
                            target_model
                        ))
                    })?;
                    (stream, steer_tx, sub_interrupt, false)
                };

            reused_warm = is_warm_reuse;
            let bridge_task = {
                let tracker_for_bridge = Arc::clone(&tracker);
                let sub_interrupt_for_bridge = sub_interrupt.clone();
                let guard_cancel_for_bridge = guard_cancel.clone();
                let guard_async_for_bridge = guard_async_cancel.clone();
                let parent_interrupt_for_bridge = parent_interrupt.clone();
                let force_stop_for_bridge = force_stop.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        biased;
                        () = guard_async_for_bridge.cancelled() => {
                            let reason = guard_cancel_for_bridge
                                .reason()
                                .unwrap_or_else(|| "desktop control aborted".into());
                            let mut st = lock(&tracker_for_bridge);
                            if st.abort_reason.is_none() {
                                st.abort_reason = Some(reason);
                            }
                            sub_interrupt_for_bridge.cancel();
                        }
                        () = async {
                            if let Some(parent) = &parent_interrupt_for_bridge {
                                parent.cancelled().await;
                            } else {
                                std::future::pending::<()>().await;
                            }
                        } => {
                            {
                                let mut st = lock(&tracker_for_bridge);
                                if st.abort_reason.is_none() {
                                    st.abort_reason = Some("parent turn interrupted".into());
                                }
                            }
                            guard_cancel_for_bridge.cancel("parent turn interrupted");
                            guard_async_for_bridge.cancel();
                            sub_interrupt_for_bridge.cancel();
                        }
                        () = force_stop_for_bridge.cancelled() => {
                            sub_interrupt_for_bridge.cancel();
                        }
                    }
                })
            };
            cleanup.sub_interrupt = Some(sub_interrupt.clone());
            cleanup.bridge_task = Some(bridge_task);

            let mut received_any_event = false;
            loop {
                let next_item = tokio::select! {
                    biased;
                    () = sub_interrupt.cancelled() => {
                        // Allow a brief grace drain so cooperating harnesses emit Done/Interrupted.
                        let _ = tokio::time::timeout(SUBRUN_CANCEL_GRACE, async {
                            while let Some(ev) = stream.next().await {
                                if let Ok(AgentEvent::Done { status, result, error, .. }) = ev {
                                    done_status = Some(status);
                                    done_result = result;
                                    done_error = error;
                                    break;
                                }
                            }
                        }).await;
                        break;
                    }
                    item = stream.next() => item,
                };
                let Some(item) = next_item else {
                    break;
                };
                received_any_event = true;
                match item {
                    Ok(AgentEvent::TextDelta { text }) => assistant_text.push_str(&text),
                    Ok(AgentEvent::Error { message }) => {
                        stream_error = Some(message);
                    }
                    Ok(AgentEvent::Done {
                        status,
                        result,
                        error,
                        ..
                    }) => {
                        done_status = Some(status);
                        done_result = result;
                        done_error = error;
                        break;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        stream_error = Some(err.to_string());
                        break;
                    }
                }
            }

            // Always disconnect this turn's cancellation bridge before parking or tearing down.
            if let Some(task) = cleanup.bridge_task.take() {
                task.abort();
            }

            // If a reused warm runner closed cleanly right as we dispatched (e.g. non-parking
            // harness or race with process exit) before taking any step, transparently fall back
            // once to a fresh spawn.
            if is_warm_reuse
                && !received_any_event
                && done_status.is_none()
                && stream_error.is_none()
                && !sub_interrupt.is_cancelled()
                && !guard.is_cancelled()
                && lock(&tracker).steps_executed == 0
            {
                sub_interrupt.cancel();
                cleanup.sub_interrupt = None;
                drop(steer_tx);
                drop(stream);
                continue;
            }

            let can_park = harness.supports_steering()
                && done_status == Some(DoneStatus::Completed)
                && done_error.is_none()
                && !lock(&tracker).limit_reached
                && stream_error.is_none()
                && !sub_interrupt.is_cancelled()
                && !guard.is_cancelled()
                && lock(&tracker).abort_reason.is_none()
                && !steer_tx.is_closed()
                && self.inner.resolve_eligible_context().is_ok()
                && self
                    .inner
                    .ensure_session_computer_use_enabled(parent_chat_id)
                    .is_ok();

            if can_park {
                // Transfer ownership of the parked stream to `warm_subruns` without triggering
                // cancellation in `SubRunCleanupGuard::drop`.
                cleanup.sub_interrupt = None;
                let warm_id = {
                    let mut seq = lock(&self.inner.next_warm_subrun_id);
                    let id = *seq;
                    *seq = seq.saturating_add(1);
                    id
                };
                let ttl = lock(&self.inner.host).warm_subrun_idle_timeout;
                let idle_task = tokio::runtime::Handle::try_current().ok().map(|handle| {
                    let weak = Arc::downgrade(&self.inner);
                    let chat_owned = parent_chat_id.to_string();
                    handle.spawn(async move {
                        tokio::time::sleep(ttl).await;
                        let Some(inner) = weak.upgrade() else {
                            return;
                        };
                        let expired = {
                            let mut map = lock(&inner.warm_subruns);
                            if map.get(&chat_owned).is_some_and(|w| w.warm_id == warm_id) {
                                map.remove(&chat_owned)
                            } else {
                                None
                            }
                        };
                        drop(expired);
                    })
                });
                let warm = WarmSubRunner::new(
                    lock(&tracker).grant.clone(),
                    warm_id,
                    desired_key.clone(),
                    stream,
                    steer_tx,
                    sub_interrupt,
                    idle_task,
                );
                let displaced =
                    lock(&self.inner.warm_subruns).insert(parent_chat_id.to_string(), warm);
                drop(displaced);
                // Re-verify no stop/disable raced the insert.
                if guard.is_cancelled()
                    || self.inner.resolve_eligible_context().is_err()
                    || self
                        .inner
                        .ensure_session_computer_use_enabled(parent_chat_id)
                        .is_err()
                {
                    self.inner.evict_warm_subruns(Some(parent_chat_id));
                }
            } else {
                sub_interrupt.cancel();
                cleanup.sub_interrupt = None;
                drop(steer_tx);
                drop(stream);
            }
            break;
        }

        let (steps, limit_reached, actions, last_screenshot, tracker_abort_reason) = {
            let st = lock(&tracker);
            (
                st.steps_executed,
                st.limit_reached,
                st.actions.clone(),
                st.last_screenshot.clone(),
                st.abort_reason.clone(),
            )
        };
        drop(cleanup);

        let guard_reason = guard.cancel_token().reason();
        let aborted = guard.is_cancelled()
            || tracker_abort_reason.is_some()
            || (!limit_reached && matches!(done_status, Some(DoneStatus::Interrupted)));
        let abort_reason = if aborted {
            guard_reason
                .or(tracker_abort_reason)
                .or_else(|| Some("desktop control aborted".into()))
        } else {
            None
        };

        let failed_msg = (!aborted
            && !limit_reached
            && (done_status != Some(DoneStatus::Completed)
                || done_error.is_some()
                || stream_error.is_some()))
        .then(|| match done_status {
            None => "Desktop stream ended without a terminal result".to_string(),
            _ => "Desktop sub-runner failed".to_string(),
        });

        let raw_summary = done_result
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!assistant_text.trim().is_empty()).then_some(assistant_text));

        let summary = if let Some(reason) = &abort_reason {
            match raw_summary {
                Some(text) => format!("Desktop control aborted ({reason}). {text}"),
                None => format!("Desktop control aborted ({reason})."),
            }
        } else if let Some(err) = &failed_msg {
            match raw_summary {
                Some(text) => format!("Desktop sub-runner error: {err}. {text}"),
                None => format!("Desktop sub-runner error: {err}"),
            }
        } else if let Some(text) = raw_summary {
            text
        } else if limit_reached {
            format!(
                "Reached desktop_run step limit ({}/{}) while pursuing goal.",
                steps, parsed.max_steps
            )
        } else {
            format!("Completed desktop_run in {steps} step(s).")
        };

        let total_ms = call_start.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let mut payload = serde_json::Map::new();
        payload.insert("summary".into(), Value::String(summary));
        payload.insert(
            "completed".into(),
            Value::Bool(!aborted && !limit_reached && failed_msg.is_none()),
        );
        if let Some(app) = parsed.app {
            payload.insert("app".into(), Value::String(app));
        }
        payload.insert("steps".into(), serde_json::json!(steps));
        payload.insert("maxSteps".into(), serde_json::json!(parsed.max_steps));
        payload.insert("limitReached".into(), serde_json::json!(limit_reached));
        payload.insert("aborted".into(), serde_json::json!(aborted));
        if let Some(reason) = &abort_reason {
            payload.insert("abortReason".into(), Value::String(reason.clone()));
        }
        if let Some(err) = &failed_msg {
            payload.insert("error".into(), Value::String(err.clone()));
        }
        payload.insert(
            "harness".into(),
            Value::String(harness_wire(target_harness)),
        );
        payload.insert("model".into(), Value::String(target_model));
        payload.insert(
            "reasoning".into(),
            Value::String(reasoning_wire(target_reasoning).to_string()),
        );
        payload.insert("actions".into(), serde_json::json!(actions));
        // Keep finalScreenshotPath/screenshotPath in JSON so the Desktop UI chip still shows
        // its local scratch thumbnail, preview, and lightbox; attach inline vision bytes ONLY
        // when the parent model needs visual recovery context (limit reached, aborted, or error).
        let include_parent_image = limit_reached || aborted || failed_msg.is_some();
        let images = if let Some(shot) = last_screenshot {
            payload.insert(
                "finalScreenshotPath".into(),
                Value::String(shot.path.clone()),
            );
            payload.insert("screenshotPath".into(), Value::String(shot.path));
            if include_parent_image {
                vec![DesktopToolImage {
                    data: shot.data_base64,
                    mime_type: shot.mime_type,
                }]
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        payload.insert(
            "timing".into(),
            serde_json::json!({ "totalMs": total_ms, "warmReused": reused_warm }),
        );

        let is_error = aborted || failed_msg.is_some() || limit_reached;
        pending.0 = None;
        Ok(DesktopToolReply {
            text: Value::Object(payload).to_string(),
            images,
            is_error,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_subrunner_target_defaults_harness_and_low_reasoning() {
        let cu = ChatComputerUseConfig::dedicated(None, "openai-codex/gpt-6.1-terra", None);
        let (harness, model, reasoning) =
            resolve_subrunner_target(HarnessId::Pi, &cu).expect("resolves");
        assert_eq!(harness, HarnessId::Pi);
        assert_eq!(model, "openai-codex/gpt-6.1-terra");
        assert_eq!(reasoning, ReasoningLevel::Low);

        // Prefix-based cross-harness resolution when harness is omitted.
        let cc = ChatComputerUseConfig::dedicated(
            None,
            "claude-bridge/claude-haiku-5-5",
            Some(ReasoningLevel::Medium),
        );
        let (harness, model, reasoning) =
            resolve_subrunner_target(HarnessId::Pi, &cc).expect("claude-bridge resolves");
        assert_eq!(harness, HarnessId::ClaudeCode);
        assert_eq!(model, "claude-haiku-5-5");
        assert_eq!(reasoning, ReasoningLevel::Medium);

        let agy = ChatComputerUseConfig::dedicated(None, "antigravity/gemini-4-hydrogen", None);
        let (harness, model, reasoning) =
            resolve_subrunner_target(HarnessId::ClaudeCode, &agy).expect("agy resolves");
        assert_eq!(harness, HarnessId::Antigravity);
        assert_eq!(model, "gemini-4-hydrogen");
        assert_eq!(reasoning, ReasoningLevel::Low);

        // Explicit cross-harness target overrides parent harness.
        let cross = ChatComputerUseConfig::dedicated(
            Some(HarnessId::Pi),
            "openai-codex/gpt-6.1-terra",
            None,
        );
        let (harness, model, reasoning) =
            resolve_subrunner_target(HarnessId::Antigravity, &cross).expect("cross-harness");
        assert_eq!(harness, HarnessId::Pi);
        assert_eq!(model, "openai-codex/gpt-6.1-terra");
        assert_eq!(reasoning, ReasoningLevel::Low);
    }

    #[test]
    fn summarize_desktop_tool_action_never_leaks_typed_text_or_values() {
        let act = summarize_desktop_tool_action(
            "desktop_act",
            &serde_json::json!({
                "actions": [
                    { "type": "click", "x": 100, "y": 200 },
                    { "type": "type_text", "text": "sk-secret-password-123" },
                    { "type": "ax_set_value", "refId": "e4", "value": "hunter2" }
                ]
            }),
        );
        assert_eq!(act, "desktop_act(click, type_text, ax_set_value)");
        assert!(!act.contains("secret"));
        assert!(!act.contains("hunter2"));

        assert_eq!(
            summarize_desktop_tool_action(
                "desktop_windows",
                &serde_json::json!({ "action": "open_app", "appName": "Notes" })
            ),
            "desktop_windows(open_app: Notes)"
        );

        let menu = summarize_desktop_tool_action(
            "desktop_act",
            &serde_json::json!({
                "actions": [{ "type": "ax_menu", "path": ["File", "Open Recent", "SecretTaxReturn.pdf"] }]
            }),
        );
        assert_eq!(menu, "desktop_act(ax_menu)");
        assert!(!menu.contains("SecretTaxReturn"));

        assert_eq!(
            format_subrun_step_progress(2, 25, "desktop_windows(open_app: Safari)"),
            "Step 2/25 · Opening Safari"
        );
        assert_eq!(
            format_subrun_step_progress(4, 25, "desktop_act(click, type_text)"),
            "Step 4/25 · desktop_act(click, type_text)"
        );
    }

    #[test]
    fn subrunner_prompt_enforces_no_trailing_wait_observe_and_ax_menu() {
        assert!(DESKTOP_SUBRUNNER_PROMPT.contains("Do NOT append long `wait`"));
        assert!(DESKTOP_SUBRUNNER_PROMPT.contains("maxSettleMs"));
        assert!(DESKTOP_SUBRUNNER_PROMPT.contains("observe: false"));
        assert!(DESKTOP_SUBRUNNER_PROMPT.contains("ax_menu"));
        assert!(DESKTOP_SUBRUNNER_PROMPT.contains("osascript"));
    }
}
