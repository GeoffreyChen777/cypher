//! SessionsEngine — per-chat agent runs: dispatch, steering, interrupts, input bridging,
//! journal + broadcast fan-out, and 120ms coalesced doc streaming.
//!
//! Ported from zeron's session runner:
//! - every `AgentEvent` is (a) appended to the on-disk run journal, (b) broadcast to
//!   in-process subscribers, (c) folded via `fold_event_into_parts` and diffed into the
//!   chat's `SessionDoc` through `SegmentWriter` on a coalesced `STREAM_COMMIT_MS` timer;
//! - the user message entry is pushed to the doc immediately on dispatch (id = the
//!   command's client-minted message id, so optimistic echoes never flicker);
//! - a `Steered` event splits the assistant entry at the exact boundary;
//! - recovery (interrupt or a stale journal at boot) stamps the streaming entry `aborted`.
//!
//! Scope notes: sessions are keyed by chat id (one live run per chat). Zeron's pulse
//! loop is ported as the 15s liveness heartbeat in `drive_run`; its stall watchdog is
//! deliberately NOT ported (rejected in review — agents may legitimately wait on
//! something for far longer than any timeout, and a live child IS the working signal).
//! Every dying path must instead carry its own visible error (child crash with stderr,
//! spawn failure, stream error, engine-restart recovery).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::Utc;
use futures::StreamExt;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use cypher_doc::{
    DocError, MessageComment, MessagePart, MessageRole, MessageStatus, STREAM_COMMIT_MS,
    SegmentWriter, SessionDoc, fold_event_into_parts, sanitize_tool_call,
};
use cypher_harness::{
    CancellationToken, ChildRunEnv, Harness, RunControls, RunHostContext, RunProfile, SteerMessage,
};
use cypher_proto::{
    AgentEvent, AnsweredModel, ChatConfig, ContextUsage, DoneStatus, HarnessId, ReasoningLevel,
    RunRequest, SandboxLevel, Session, SessionAsk, SessionStatus, SubagentRun, SubagentRunStatus,
    Throughput, UserInputAnswer, UserInputQuestion,
};

use crate::EngineError;
use crate::bots::profile::UnattendedStop;
use crate::host::doc_host::{ChatDocHandle, ChatOrigin, DocHost};
use crate::registry::HarnessRegistry;
use crate::session::journal::RunJournal;
use crate::session::memory_pool::{
    BackgroundActivityHook, DEFAULT_IDLE_BACKGROUND, IdleLimits, MemoryPressureWatcher,
    PressureDebouncer, classify_chat, is_background_chat, max_parked_sessions_from_env,
};
use crate::util::{new_id, now_ms};

use crate::util::lock;

mod commands;
mod goal;
mod live_level;
pub(crate) mod questions;
mod recovery;
mod run_task;
mod steer;
mod task_id;

pub use recovery::{DeadRunSettled, Stopped};
use run_task::*;
use steer::RoutedSteer;
pub use steer::SteerOutcome;

/// One journaled event: the durable seq plus the event, as broadcast to subscribers.
#[derive(Debug, Clone)]
pub struct JournaledEvent {
    pub seq: u64,
    pub event: AgentEvent,
}

type PendingInputs = Arc<Mutex<HashMap<String, oneshot::Sender<Vec<UserInputAnswer>>>>>;

/// What changed, for [`SessionsEngine::recycle_idle_sessions`]: which
/// runtimes' parked runs must restart to read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recycle {
    /// Pi's packages (Settings → Packages): only Pi loads them, so only Pi
    /// runs restart (owner decision 2026-12-12).
    PiPackages,
    /// Something every runtime reads when it starts: the Runtime itself, the
    /// appended system prompt, the MCP servers.
    AllRuntimes,
}

impl Recycle {
    /// Whether a run on `harness` must restart for this change.
    pub fn ends(self, harness: HarnessId) -> bool {
        match self {
            Recycle::PiPackages => harness == HarnessId::Pi,
            Recycle::AllRuntimes => true,
        }
    }
}

/// The settings a run's harness process was launched with: the model, and
/// the permission level (Pi's permission extension reads it from the
/// process environment). A parked (persistent) process keeps them for its
/// whole life, so a turn asking for different ones must not be routed into
/// it — see [`SessionsEngine::retire_stale_run`].
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchConfig {
    pub harness: HarnessId,
    pub model: Option<String>,
    pub reasoning: Option<ReasoningLevel>,
    pub model_options: serde_json::Map<String, serde_json::Value>,
    pub sandbox: SandboxLevel,
}

impl LaunchConfig {
    pub fn of_request(harness: HarnessId, request: &RunRequest) -> Self {
        Self {
            harness,
            model: request.model.clone(),
            reasoning: request.reasoning,
            model_options: request.model_options.clone(),
            sandbox: request.sandbox,
        }
    }

    pub fn of_chat(config: &ChatConfig) -> Self {
        Self {
            harness: config.harness,
            model: config.model.clone(),
            reasoning: config.reasoning,
            model_options: config.model_options.clone(),
            sandbox: config.sandbox,
        }
    }

    /// Stamp these settings onto a request built from an older config.
    pub fn apply_to(&self, request: &mut RunRequest) {
        request.harness = Some(self.harness);
        request.model = self.model.clone();
        request.reasoning = self.reasoning;
        request.model_options = self.model_options.clone();
        request.sandbox = self.sandbox;
    }
}

/// Resolved Computer Use desktop tool wiring mode and dedicated sub-runner
/// configuration for a chat. Stored on [`RunHandle`] so a parked session is
/// retired whenever eligibility, direct vs delegated mode, or dedicated
/// `(harness, model, reasoning)` changes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct DesktopRunConfig {
    pub mode: cypher_harness::DesktopControlMode,
    /// Normalized dedicated sub-runner configuration when `mode == DelegatedRun`.
    pub dedicated: Option<cypher_proto::ChatComputerUseConfig>,
}

impl DesktopRunConfig {
    pub fn off() -> Self {
        Self {
            mode: cypher_harness::DesktopControlMode::Off,
            dedicated: None,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.mode != cypher_harness::DesktopControlMode::Off
    }
}

fn resolve_chat_desktop_config(
    computer_use: Option<cypher_proto::ChatComputerUseConfig>,
    host_default_model: Option<cypher_proto::ComputerUseModelChoice>,
) -> DesktopRunConfig {
    match computer_use {
        Some(cfg) if !cfg.enabled => DesktopRunConfig::off(),
        Some(cfg) if cfg.is_dedicated_model() => {
            let model = cfg.dedicated_model().map(str::to_string);
            DesktopRunConfig {
                mode: cypher_harness::DesktopControlMode::DelegatedRun,
                dedicated: Some(cypher_proto::ChatComputerUseConfig {
                    enabled: true,
                    harness: cfg.harness,
                    model,
                    reasoning: cfg.reasoning,
                    background_only: None,
                    show_cursor: None,
                }),
            }
        }
        // Explicit per-session "Follow chat" (`enabled: true, model: None`) overrides
        // any host-default dedicated model.
        Some(_) => DesktopRunConfig {
            mode: cypher_harness::DesktopControlMode::Direct,
            dedicated: None,
        },
        // Absent (`None`): inherit the host-local default from Settings → Computer Use.
        None => match host_default_model.and_then(|m| m.normalized()) {
            Some(choice) => DesktopRunConfig {
                mode: cypher_harness::DesktopControlMode::DelegatedRun,
                dedicated: Some(choice.to_chat_config()),
            },
            None => DesktopRunConfig {
                mode: cypher_harness::DesktopControlMode::Direct,
                dedicated: None,
            },
        },
    }
}

/// A harness-native session id plus the cwd it was created under. Harness
/// session stores are cwd-scoped (keyed by project directory), so resume is
/// only injected for runs launched from the same cwd.
#[derive(Debug, Clone)]
struct HarnessSessionRef {
    session_id: String,
    cwd: String,
}

struct RunHandle {
    run_id: String,
    steerable: bool,
    steer_tx: mpsc::Sender<SteerMessage>,
    /// Harness-level cancellation (protocol interrupt + child teardown).
    interrupt_token: CancellationToken,
    /// Engine-level cancel: arms the run task's grace deadline so a harness that
    /// ignores its token can never strand the run.
    cancel: watch::Sender<bool>,
    engine_tx: mpsc::UnboundedSender<AgentEvent>,
    pending_inputs: PendingInputs,
    /// Steers accepted into the mailbox but not yet confirmed by a `Steered`
    /// event — the at-least-once ledger. A run can die with accepted steers
    /// still in its mailbox (idle reaper vs. a routed send; a mid-turn error
    /// discarding queued boundary steers): the run task drains this at exit
    /// and re-dispatches each entry as a fresh turn, so an accepted message
    /// can never silently evaporate from a transcript that shows it as sent.
    routed_steers: Arc<Mutex<std::collections::VecDeque<RoutedSteer>>>,
    /// What the harness process was launched with (routed turns reuse it).
    launch: LaunchConfig,
    /// Resolved Computer Use desktop mode and dedicated sub-runner target
    /// launched with this harness process. A parked process must not serve a
    /// turn whose desktop eligibility, mode, or dedicated model changed.
    desktop_config: DesktopRunConfig,
    /// Whether this run was launched by a remote-origin command (remote turns
    /// never carry local Computer Use authority).
    remote_origin: bool,
    desktop_grant: Option<cypher_harness::DesktopGrant>,
    /// When this run entered `park()` cleanly; `None` while working or
    /// tearing down. Synchronized under [`Inner::runs`].
    parked_since: Option<std::time::Instant>,
    /// Monotonic sequence assigned when entering `park()`, for deterministic
    /// LRU tie-breaking when two sessions park within the same instant.
    parked_seq: u64,
    /// True while parked provisionally by the turn-quiesce watchdog with a
    /// prompt-owned turn's `Done` still outstanding (exempt from LRU and
    /// memory-pressure eviction).
    provisional: bool,
    /// True once clean eviction (LRU, memory pressure, idle reaper, recycle,
    /// or stale-settings retirement) has committed to tearing down this run.
    /// Synchronized under [`Inner::runs`] so concurrent steers/dispatches
    /// never race a cancelling child.
    evicting: bool,
    /// Shared run-level atomic toggled by the harness/driver (or tests) while
    /// this run holds un-persisted or in-flight background activity (e.g. an
    /// in-memory background outbox).
    background_activity: Arc<AtomicBool>,
}

struct Inner {
    device_id: String,
    journal: Arc<RunJournal>,
    registry: Arc<HarnessRegistry>,
    /// Set-once (first wins), cleared on runtime retirement: sessions and
    /// doc-host reference each other through Arcs, so this back-edge must be
    /// severable for a replaced engine graph to drop.
    doc_host: Mutex<Option<DocHost>>,
    /// chat_id → live run.
    runs: Mutex<HashMap<String, RunHandle>>,
    /// chat_id → broadcast hub (retained across runs so subscribers survive turns).
    hubs: Mutex<HashMap<String, broadcast::Sender<JournaledEvent>>>,
    statuses: Mutex<HashMap<String, Session>>,
    sessions_tx: watch::Sender<Vec<Session>>,
    /// Held across each publication. Writers change `statuses` and publish
    /// after releasing it, so two publications can run in either order; each
    /// reads the current row under this lock, so the last one to run carries
    /// the latest state instead of its writer's older copy.
    publish_order: Mutex<()>,
    /// Host-LOCAL messaging channel identity for child chats, keyed by child
    /// chat id. The channel root is an absolute host-local path
    /// (`/tmp/pi-subagents-messages/<session>`); it is NEVER persisted or
    /// synced (stale after a reboot, outside the workspace sync boundary). An
    /// entry lives only long enough for the initial queued run — registered
    /// by `StartSubagent` and CONSUMED at first dispatch. Bounded: capped at
    /// [`MAX_LOCAL_CHILD_CHANNELS`], and removed on child-chat delete/rollback.
    child_channels: Mutex<HashMap<String, LocalChildChannel>>,
    /// Channels already consumed, kept so a context recovery that retries a
    /// child's initial task can hand the retry the same channel. Same bound
    /// and lifetime as [`Self::child_channels`].
    spent_child_channels: Mutex<HashMap<String, LocalChildChannel>>,
    /// Subagent questions open in a root chat, by the copy's request id
    /// (see [`Inner::forward_input`]). Host memory only: a copy outlives
    /// neither the engine nor the child's question.
    forwarded: Mutex<HashMap<String, ForwardedFrom>>,
    /// Root chats showing as awaiting input for a forwarded question, with
    /// the status their own run last set (see [`Inner::set_status`]).
    held_statuses: Mutex<HashMap<String, SessionStatus>>,
    /// The run whose status each chat's row shows, set by the dispatch that
    /// starts it. A run that ends writes its final status only while it
    /// still owns the row, decided under the `statuses` lock (always taken
    /// before this one), so a run dispatched between the old run's removal
    /// and its final write is never shown Idle (F2-6,
    /// docs/development/flaky-tests.md).
    status_owners: Mutex<HashMap<String, String>>,
    /// Test seam: called by a run's end-of-run bookkeeping at each
    /// [`FinishPoint`], so a test can hold it between steps.
    finish_hook: Mutex<Option<FinishHook>>,
    /// This device's session rows of encrypted chats boot recovery could not
    /// read (no key yet): their orphaned subagent runs are settled once the
    /// key opens ([`SessionsEngine::recover_orphaned_subagents_held`]).
    orphans_unread: Mutex<HashSet<String>>,
    /// Questions open in each chat, oldest first: its own run's input
    /// requests and the subagent questions mirrored into it. The newest is
    /// the row's [`Session::asking`] (docs/design/plan-asks.md). Host
    /// memory; boot recovery rebuilds it from the docs
    /// ([`SessionsEngine::recover_open_questions`]).
    open_asks: Mutex<HashMap<String, Vec<SessionAsk>>>,
    /// Each chat whose goal waits on the owner: its ask
    /// ([`SessionAsk::for_goal`]), the row's `asking` while no question is
    /// open (docs/design/commands.md §14.5). Derived from the doc's goal on
    /// every goal write and at boot ([`SessionsEngine::sync_goal_ask`]).
    goal_asks: Mutex<HashMap<String, SessionAsk>>,
    /// chat_id → journal seq of the newest terminal `Done` published —
    /// context recovery keys its verdict on a round by it.
    done_seqs: Mutex<HashMap<String, u64>>,
    /// Last dispatched request per chat — the steer→new-turn fallback re-derives its
    /// run config from this (the chat row is the fallback after a restart).
    last_requests: Mutex<HashMap<String, RunRequest>>,
    /// Harness-native session ids per chat (resume continuity across turns) —
    /// the live-process cache over the durable copy on the workspace chat row
    /// (zeron kept the same pair on `chats.harness_session_id`). An empty
    /// session id is the "do not resume" tombstone after a rejected resume.
    harness_sessions: Mutex<HashMap<String, HarnessSessionRef>>,
    /// Auto-titler for untitled chats (wired at engine assembly; absent in bare tests).
    titles: OnceLock<crate::session::titles::TitleGenerator>,
    /// Fired when a user prompt starts a turn (fresh dispatch or accepted
    /// steer) and when a working round settles — the diff sync snapshots the
    /// checkout tree for the Changes pane's "Latest turn" scope and records
    /// each round's changed files. Absent in bare tests.
    turn_listener: OnceLock<TurnListener>,
    /// Memory (docs/design/memory.md): each run's memory section and a
    /// consolidation pass's profile. Absent in bare tests.
    memory: OnceLock<crate::memory::Memory>,
    /// Hear every unattended run the engine stopped for asking for input:
    /// the bot scheduler settles the routine or task run as failed.
    unattended_listeners: Mutex<Vec<UnattendedListener>>,
    /// Release a chat's active Computer Use desktop lock when its turn completes,
    /// errors, or is interrupted (wired by [`crate::DesktopController::attach_runtime`]).
    desktop_release: Mutex<Option<DesktopReleaseHook>>,
    /// Report whether local Computer Use desktop control is active on this host
    /// (`DesktopController::is_active()`; wired by `DesktopController::attach_runtime`).
    desktop_active: Mutex<Option<DesktopActiveHook>>,
    /// Report the host-local default dedicated Computer Use execution model from
    /// `Settings → Computer Use` (`None` = Follow chat model).
    desktop_default_model: Mutex<Option<DesktopDefaultModelHook>>,
    /// Notify [`crate::DesktopController`] when a chat's Computer Use configuration
    /// changes so any parked warm `desktop_run` sub-runner is evicted immediately.
    desktop_config_changed: Mutex<Option<DesktopConfigChangedHook>>,
    /// Last `DesktopControlMode` observed on a dispatched turn per chat so switching
    /// between `Direct`, `DelegatedRun`, and `Off` mid-conversation injects a one-shot
    /// `<system-reminder>` on the next user prompt.
    last_desktop_mode: Mutex<HashMap<String, cypher_harness::DesktopControlMode>>,
    /// Temporary Side Chat ids: in-memory status + harness-session
    /// continuity ONLY. Everything that would make a chat observable or durable
    /// — the public `sessions_tx` watch, workspace session rows, the run
    /// journal, the auto-titler, turn-start snapshots, and persistent
    /// harness-session row writes — is suppressed for these ids. Registered by
    /// the side-chat manager on start, removed on promote (statuses then flow
    /// through the public paths) or dispose.
    ephemeral: Mutex<HashSet<String>>,
    /// Private status watch per ephemeral chat — the Side Chat panel's only
    /// status channel while temporary (public WatchSessions never sees these).
    /// The Sender is retained here so late subscribers still see the last
    /// transition; entries are removed on promote/dispose.
    ephemeral_tx: Mutex<HashMap<String, watch::Sender<Option<Session>>>>,
    /// Bumped by every [`SessionsEngine::recycle_idle_sessions`]. A live turn
    /// that started on an older epoch ([`Inner::recycle_epoch`]) does not
    /// park: the next send respawns against the new config.
    plugin_epoch: AtomicU64,
    /// Bumped by a [`Recycle::PiPackages`] recycle only: it ends Pi turns'
    /// parking, not the other runtimes'.
    pi_package_epoch: AtomicU64,
    /// Fixed watchdog windows; unset reads [`QuiesceWindows::from_env`] per run.
    quiesce: OnceLock<QuiesceWindows>,
    /// The native Claude runtime's per-chat fork/handoff state (§8, §9).
    native: OnceLock<Arc<crate::session::native::NativeStore>>,
    /// How long a finished native Claude CHILD chat stays parked before its
    /// driver closes when explicitly overridden by tests via
    /// [`SessionsEngine::set_native_child_idle`].
    native_child_idle: OnceLock<std::time::Duration>,
    /// Most recently interacted / focused user-facing chat id. Notifies
    /// parked runs so focus transitions re-evaluate their idle deadline.
    focused_tx: watch::Sender<Option<String>>,
    /// Test seam: fixed tiered idle limits; unset reads [`IdleLimits::from_env`].
    idle_limits: Mutex<Option<IdleLimits>>,
    /// Test seam: fixed warm-pool parked-session cap; unset reads
    /// [`max_parked_sessions_from_env`].
    max_parked_sessions: Mutex<Option<usize>>,
    /// Monotonic counter for [`RunHandle::parked_seq`].
    next_park_seq: AtomicU64,
    /// Optional engine-level hook returning `true` when a chat has background
    /// activity that exempts it from eviction.
    background_activity_hook: Mutex<Option<BackgroundActivityHook>>,
    /// OS memory-pressure watcher; stopped cleanly on shutdown and `Drop`.
    pressure_watcher: Mutex<Option<MemoryPressureWatcher>>,
    /// Debouncer for OS-driven memory-pressure eviction triggers.
    pressure_debouncer: Mutex<PressureDebouncer>,
    /// Host memory of the chats' goals (docs/design/commands.md §3).
    goals: goal::GoalRuntime,
    /// A workspace chat in topics (docs/design/workspace-segments.md): the
    /// bot service's side, wired at assembly. Absent in bare tests.
    topics: OnceLock<Arc<dyn TopicsHook>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(watcher) = lock(&self.pressure_watcher).take() {
            watcher.stop();
        }
    }
}

/// What the sessions engine asks the workspace topics host
/// (docs/design/workspace-segments.md): its side of `/topic`, the state
/// digest of a workspace chat's runs, a close pass's profile, and the chat
/// grants a new topic starts with.
pub trait TopicsHook: Send + Sync {
    /// `/topic [first message]` in `chat_id`: the reply, its level, and
    /// whether a new topic was asked for. Nothing is registered yet: the
    /// caller writes the owner's message and the reply into the chat, then
    /// calls [`Self::topic_requested`], so the topic that closes holds both.
    fn topic_command(
        &self,
        chat_id: &str,
        running: bool,
    ) -> (String, cypher_proto::NoticeLevel, bool);
    /// Register the new topic `topic_command` agreed to, and wake the host.
    fn topic_requested(&self, chat_id: &str, args: &str, message_id: Option<&str>);
    /// The per-turn block ahead of a Run's prompt in `chat_id` (the message
    /// `message_id`), when it changed since the last one or carries Turn 1
    /// local relevance recall for `user_prompt`.
    fn turn_block(
        &self,
        chat_id: &str,
        message_id: Option<&str>,
        user_prompt: Option<&str>,
    ) -> Option<String>;
    /// The frozen block of the system prompt of `chat_id`'s runs.
    fn frozen_block(&self, chat_id: &str) -> Option<String>;
    /// A topic's close pass: its run env.
    fn pass_env(&self, chat: &cypher_proto::Chat) -> Option<cypher_harness::BotRunEnv>;
    /// The chat grants a new topic's runs are seeded with (JSON).
    fn permission_seed(&self, chat_id: &str) -> Option<String>;
}

/// Default idle grace for child chats (generalized across all runtimes via
/// [`DEFAULT_IDLE_BACKGROUND`], 20s). Kept for legacy references alongside
/// [`SessionsEngine::set_native_child_idle`].
#[allow(dead_code)]
pub(crate) const NATIVE_CHILD_IDLE: std::time::Duration = DEFAULT_IDLE_BACKGROUND;

/// Who may write a chat's status row (see [`Inner::status_owners`]).
#[derive(Clone, Copy)]
enum StatusOwner<'a> {
    /// Any writer (every status change inside a run, and outside runs).
    Any,
    /// A dispatch starting this run: it owns the row from now on.
    Claim(&'a str),
    /// A run's final status: written only while this run owns the row.
    IfOwner(&'a str),
}

/// Steps of a run's end-of-run bookkeeping a test hook can hold.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinishPoint {
    /// The run's handle is gone; its final status is not yet written.
    Removed,
    /// The bookkeeping is over.
    Done,
}

#[doc(hidden)]
pub type FinishHook = Arc<dyn Fn(&str, FinishPoint) + Send + Sync>;

/// The turn-quiesce watchdog's silence windows (see the run task).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuiesceWindows {
    /// Silence after completed output that parks a turn; `None` disables the
    /// watchdog. Default 5min: long silent thinking with no reasoning events
    /// must not drop the spinner. A harness that can tell "still working"
    /// from "lost" says so itself: the pi harness probes a silent pi and
    /// heartbeats while it streams, so this is the backstop for a wedged
    /// harness, not the judge of a slow provider.
    pub turn: Option<std::time::Duration>,
    /// The shorter window for a SELF-CONTINUED turn. A turn the agent starts
    /// on its own (background-task wake) has no prompt outstanding, so a
    /// harness that does not close it itself never sends its Done; for those
    /// the watchdog is the only settle path, and the normal window read as
    /// minutes of stuck-Working after every background notification (the pi
    /// harness closes its own self-started runs with a Done). The in-flight
    /// fold gate still protects running tools; reasoning heartbeats push the
    /// window during real thinking. `None` falls back to `turn`. Default 20s.
    pub self_turn: Option<std::time::Duration>,
}

impl QuiesceWindows {
    /// `CYPHER_TURN_QUIESCE_MS` and `CYPHER_SELF_TURN_QUIESCE_MS` override the
    /// defaults; 0 disables (an explicit `CYPHER_TURN_QUIESCE_MS=0` disables
    /// the watchdog entirely).
    pub fn from_env() -> Self {
        let window = |name: &str, default: std::time::Duration| match cypher_env::var(name)
            .and_then(|v| v.parse::<u64>().ok())
        {
            Some(0) => None,
            Some(ms) => Some(std::time::Duration::from_millis(ms)),
            None => Some(default),
        };
        Self {
            turn: window("TURN_QUIESCE_MS", std::time::Duration::from_secs(300)),
            self_turn: window("SELF_TURN_QUIESCE_MS", std::time::Duration::from_secs(20)),
        }
    }
}

/// A turn is running (or waiting on the user mid-turn).
fn is_active(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Working | SessionStatus::AwaitingInput
    )
}

/// How many child chats up [`Inner::forward_input`] looks for the root.
const MAX_FORWARD_DEPTH: usize = 8;

/// What a question's permission prompt asks to do, when it is one.
pub(crate) fn ask_permission(
    questions: &[UserInputQuestion],
) -> Option<cypher_proto::PermissionPromptKind> {
    questions
        .iter()
        .find_map(|q| q.permission.as_ref().map(|p| p.kind))
}

/// The tone of the permission prompt among `questions` (the card header's
/// rule, [`cypher_proto::PermissionPrompt::tone`]): what Needs you draws for
/// the session's ask. `None` for a question.
pub(crate) fn ask_tone(questions: &[UserInputQuestion]) -> Option<cypher_proto::PermissionTone> {
    questions.iter().find_map(|q| {
        q.permission
            .as_ref()
            .map(cypher_proto::PermissionPrompt::tone)
    })
}

/// A child chat's question mirrored into its root chat by
/// [`Inner::forward_input`]. Retired when the child's own question settles —
/// answered (here or in the child chat), withdrawn, or dropped with its run.
struct ForwardedInput {
    inner: std::sync::Weak<Inner>,
    mirror_id: String,
}

impl ForwardedInput {
    fn retire(self, answers: Option<&[UserInputAnswer]>) {
        if let Some(inner) = self.inner.upgrade() {
            inner.retire_forward(&self.mirror_id, answers);
        }
    }
}

/// Where a mirrored question came from (see [`Inner::forwarded`]).
#[derive(Debug, Clone)]
struct ForwardedFrom {
    root: String,
    child: String,
    request_id: String,
}

/// Host-local messaging channel for one child chat's INITIAL run (see
/// [`Inner::child_channels`]). Not serialized, never synced.
#[derive(Debug, Clone)]
pub struct LocalChildChannel {
    pub channel_root: String,
    pub child_index: u32,
    /// The run's messaging address when it differs from the agent name (the
    /// extension mints `planner#1a2b3c4d` for a second concurrent planner).
    /// The channel directory and every routed message key on it, while the
    /// synced row keeps the agent name the Inspector shows.
    pub address: Option<String>,
}

/// Cap on live local child-channel entries (bounded memory; a hostile flood
/// of child starts can never grow the map unboundedly).
const MAX_LOCAL_CHILD_CHANNELS: usize = 256;

/// What a [`TurnListener`] hears about a chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEvent<'a> {
    /// A user prompt starts a turn in `cwd`. `opens_round`: the chat was not
    /// already working, so this turn starts a new round — a steer into a
    /// working round extends it instead.
    Start { cwd: &'a str, opens_round: bool },
    /// The chat's working round settled (Idle or Errored).
    End,
}

/// Turn hook: called with the chat id and what happened.
pub type TurnListener = Arc<dyn Fn(&str, TurnEvent<'_>) + Send + Sync>;

/// Unattended-stop hook: called once per run the engine stopped.
pub type UnattendedListener = Arc<dyn Fn(&UnattendedStop) + Send + Sync>;

/// Computer Use lock release hook fired on turn completion, error, or interrupt.
pub(crate) type DesktopReleaseHook =
    Arc<dyn Fn(&str, crate::computer_use::ReleaseReason) + Send + Sync>;

/// Computer Use active-eligibility hook queried when building `RunHostContext`.
pub(crate) type DesktopActiveHook = Arc<dyn Fn() -> bool + Send + Sync>;

/// Computer Use host-default execution model hook queried when resolving per-chat desktop config.
pub(crate) type DesktopDefaultModelHook =
    Arc<dyn Fn() -> Option<cypher_proto::ComputerUseModelChoice> + Send + Sync>;

/// Computer Use config-change hook fired when a chat's desktop config changes.
pub(crate) type DesktopConfigChangedHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Build a concise one-shot `<system-reminder>` explaining the active tool set when an
/// existing chat switches Computer Use mode between `Direct`, `DelegatedRun`, and `Off`.
pub(crate) fn desktop_mode_switch_reminder(
    from: cypher_harness::DesktopControlMode,
    to: cypher_harness::DesktopControlMode,
) -> Option<&'static str> {
    use cypher_harness::DesktopControlMode as M;
    if from == to {
        return None;
    }
    match (from, to) {
        (M::Direct, M::DelegatedRun) => Some(
            "<system-reminder>\nComputer Use mode changed to delegated mode: direct desktop_windows/desktop_inspect_ui/desktop_screenshot/desktop_act tools are no longer available in this session. Use desktop_run(...) for all desktop GUI interactions.\n</system-reminder>",
        ),
        (M::Off, M::DelegatedRun) => Some(
            "<system-reminder>\nComputer Use is now enabled in delegated mode for this session: use desktop_run(...) for local macOS desktop GUI interactions.\n</system-reminder>",
        ),
        (M::DelegatedRun, M::Direct) => Some(
            "<system-reminder>\nComputer Use mode changed to direct mode: desktop_run is no longer available in this session. Use desktop_windows, desktop_inspect_ui, desktop_screenshot, and desktop_act directly for desktop GUI interactions.\n</system-reminder>",
        ),
        (M::Off, M::Direct) => Some(
            "<system-reminder>\nComputer Use is now enabled in direct mode for this session: use desktop_windows, desktop_inspect_ui, desktop_screenshot, and desktop_act for local macOS desktop GUI interactions.\n</system-reminder>",
        ),
        (M::Direct | M::DelegatedRun, M::Off) => Some(
            "<system-reminder>\nComputer Use is now turned off for this session: desktop GUI tools (desktop_run, desktop_windows, desktop_inspect_ui, desktop_screenshot, desktop_act) are no longer available.\n</system-reminder>",
        ),
        _ => None,
    }
}

/// The input bridge a run asks its questions through.
type InputBridge =
    Box<dyn Fn(Vec<UserInputQuestion>) -> oneshot::Receiver<Vec<UserInputAnswer>> + Send + Sync>;

#[derive(Clone)]
pub struct SessionsEngine {
    inner: Arc<Inner>,
}

impl SessionsEngine {
    /// Whether this host can run Pi (its Runtime is installed): where a
    /// peer's question to an Antigravity workspace goes instead
    /// (docs/design/antigravity.md §Q8).
    pub(crate) fn pi_available(&self) -> bool {
        self.inner.registry.installed(HarnessId::Pi)
    }

    /// Show a status-strip notice on `chat_id`'s live session row, when one
    /// exists.
    pub fn set_notice(&self, chat_id: &str, level: cypher_proto::NoticeLevel, text: &str) {
        self.inner.set_notice(chat_id, level, text);
    }

    pub fn new(
        device_id: String,
        journal: Arc<RunJournal>,
        registry: Arc<HarnessRegistry>,
    ) -> Self {
        let (sessions_tx, _) = watch::channel(Vec::new());
        let (focused_tx, _) = watch::channel(None);
        let inner = Arc::new(Inner {
            device_id,
            journal,
            registry,
            doc_host: Mutex::new(None),
            runs: Mutex::new(HashMap::new()),
            hubs: Mutex::new(HashMap::new()),
            statuses: Mutex::new(HashMap::new()),
            sessions_tx,
            publish_order: Mutex::new(()),
            child_channels: Mutex::new(HashMap::new()),
            spent_child_channels: Mutex::new(HashMap::new()),
            forwarded: Mutex::new(HashMap::new()),
            held_statuses: Mutex::new(HashMap::new()),
            status_owners: Mutex::new(HashMap::new()),
            finish_hook: Mutex::new(None),
            orphans_unread: Mutex::new(HashSet::new()),
            open_asks: Mutex::new(HashMap::new()),
            goal_asks: Mutex::new(HashMap::new()),
            done_seqs: Mutex::new(HashMap::new()),
            last_requests: Mutex::new(HashMap::new()),
            harness_sessions: Mutex::new(HashMap::new()),
            titles: OnceLock::new(),
            turn_listener: OnceLock::new(),
            memory: OnceLock::new(),
            unattended_listeners: Mutex::new(Vec::new()),
            desktop_release: Mutex::new(None),
            desktop_active: Mutex::new(None),
            desktop_default_model: Mutex::new(None),
            desktop_config_changed: Mutex::new(None),
            last_desktop_mode: Mutex::new(HashMap::new()),
            ephemeral: Mutex::new(HashSet::new()),
            ephemeral_tx: Mutex::new(HashMap::new()),
            plugin_epoch: AtomicU64::new(0),
            pi_package_epoch: AtomicU64::new(0),
            quiesce: OnceLock::new(),
            native: OnceLock::new(),
            native_child_idle: OnceLock::new(),
            focused_tx,
            idle_limits: Mutex::new(None),
            max_parked_sessions: Mutex::new(None),
            next_park_seq: AtomicU64::new(1),
            background_activity_hook: Mutex::new(None),
            pressure_watcher: Mutex::new(None),
            pressure_debouncer: Mutex::new(PressureDebouncer::default()),
            goals: goal::GoalRuntime::default(),
            topics: OnceLock::new(),
        });
        let weak = Arc::downgrade(&inner);
        let watcher = MemoryPressureWatcher::start(Arc::new(move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            inner.on_os_memory_pressure();
        }));
        *lock(&inner.pressure_watcher) = Some(watcher);
        Self { inner }
    }

    /// Wire the doc host (called once at engine assembly; the two services are mutually
    /// referential by design — sessions stream into docs, docs execute commands here).
    pub fn set_doc_host(&self, host: DocHost) {
        // First set wins (the OnceLock contract this slot replaced).
        let mut slot = lock(&self.inner.doc_host);
        if slot.is_none() {
            *slot = Some(host);
        }
    }

    /// Sever the doc-host back-edge (runtime retirement; the doc host's
    /// `shutdown_workers` clears its own sessions edge). Every access site
    /// already treats a missing doc host as "not wired".
    pub fn clear_doc_host(&self) {
        lock(&self.inner.doc_host).take();
    }

    /// Wire the chat auto-titler (called once at engine assembly). After each
    /// completed exchange the run task fires it for still-untitled chats.
    pub fn set_titles(&self, titles: crate::session::titles::TitleGenerator) {
        let _ = self.inner.titles.set(titles);
    }

    /// The chat auto-titler, once wired (tests wait on its settled calls).
    pub fn titles(&self) -> Option<&crate::session::titles::TitleGenerator> {
        self.inner.titles.get()
    }

    /// Test seam: `hook(chat_id, point)` runs inside a run's end-of-run
    /// bookkeeping (synchronously, on the run task's thread) at each
    /// [`FinishPoint`].
    #[doc(hidden)]
    pub fn set_finish_hook(&self, hook: FinishHook) {
        *lock(&self.inner.finish_hook) = Some(hook);
    }

    /// Test seam: fix the watchdog windows instead of reading the env per run.
    pub fn set_quiesce_windows(&self, windows: QuiesceWindows) {
        let _ = self.inner.quiesce.set(windows);
    }

    /// Wire the native runtime's state store (called once at assembly).
    pub fn set_native_store(&self, store: Arc<crate::session::native::NativeStore>) {
        let _ = self.inner.native.set(store);
    }

    pub fn native_store(&self) -> Option<Arc<crate::session::native::NativeStore>> {
        self.inner.native.get().cloned()
    }

    /// A native Claude run's start (§9, §8 host change): the chat's
    /// pending fork makes this run resume the parent's session with
    /// `forkSession` (dropped once the fork has a session of its own); a
    /// session recorded under another cwd is copied to this cwd's key and
    /// resumed, or, when its transcript is not on this host, the chat hands
    /// off from its doc instead.
    fn prepare_native_run(
        &self,
        chat_id: &str,
        harness_id: HarnessId,
        request: &mut RunRequest,
    ) -> Option<cypher_harness::NativeFork> {
        use crate::session::native::{PendingHandoff, RUNTIME_CLAUDE};
        // Antigravity: a pending fork resumes the parent with agy's
        // `session/fork` (whole session or truncated at `resume_session_at`
        // via agy 1.5.28+ `messageId`; design §3).
        if harness_id != HarnessId::ClaudeCode && harness_id != HarnessId::Antigravity {
            return None;
        }
        let store = self.inner.native.get()?.clone();
        let known = self.inner.known_harness_session(chat_id);
        if let Some(fork) = store.load(chat_id).pending_fork {
            let own = known
                .as_ref()
                .map(|(id, _)| id.as_str())
                .filter(|id| !id.is_empty());
            if own.is_none_or(|own| own == fork.parent_session) {
                request.resume = Some(fork.parent_session);
                return Some(cypher_harness::NativeFork {
                    resume_session_at: fork.resume_session_at,
                });
            }
            store.update(chat_id, |state| state.pending_fork = None);
        }
        if harness_id == HarnessId::Antigravity {
            return None;
        }
        let (session_id, session_cwd) = known?;
        if session_id.is_empty() || session_cwd.is_empty() || session_cwd == request.cwd {
            return None;
        }
        let root = store.cc_root()?;
        match cypher_harness::claude::transcript::copy_session(
            &root,
            &session_id,
            &session_cwd,
            &request.cwd,
        ) {
            Ok(_) => {
                tracing::info!(chat = %chat_id, from = %session_cwd, to = %request.cwd, "native Claude session copied to the new cwd");
                self.rebind_harness_session(chat_id, Some(&session_id), &request.cwd);
                request.resume = Some(session_id);
            }
            Err(err) => {
                tracing::info!(chat = %chat_id, error = %err, "native Claude session not on this host; handing off from the doc");
                self.rebind_harness_session(chat_id, None, &request.cwd);
                store.update(chat_id, |state| {
                    state.pending_handoff = Some(PendingHandoff {
                        to: RUNTIME_CLAUDE.into(),
                        from: None,
                        since: 0,
                    })
                });
            }
        }
        None
    }

    /// The pending handoff to `harness_id`'s runtime, if any: the brief of
    /// the doc entries that runtime has not seen, and the chat's notice.
    /// `exclude_entry_id` omits an in-flight user entry already written to the
    /// doc by an earlier attempt (e.g. an Antigravity `forkFallback` retry).
    async fn take_handoff(
        &self,
        chat_id: &str,
        harness_id: HarnessId,
        cwd: &str,
        exclude_entry_id: Option<&str>,
    ) -> Option<(String, String)> {
        use crate::session::native::{RUNTIME_CLAUDE, RUNTIME_PI};
        let store = self.inner.native.get()?.clone();
        let to = crate::session::native::runtime_key(harness_id);
        let pending = store.load(chat_id).pending_handoff.filter(|h| h.to == to)?;
        // States written before Antigravity name no source: the other of
        // Pi and Claude.
        let from_key = pending.from.clone().unwrap_or_else(|| {
            if to == RUNTIME_PI {
                RUNTIME_CLAUDE.to_owned()
            } else {
                RUNTIME_PI.to_owned()
            }
        });
        let from = from_key.as_str();
        let mut entries = self
            .doc_handle(chat_id)
            .ok()
            .and_then(|handle| handle.doc().read_entries().ok())
            .map(cypher_doc::join_continuation_entries)
            .unwrap_or_default();
        if let Some(exclude) = exclude_entry_id
            && entries.last().is_some_and(|entry| entry.id == exclude)
        {
            entries.pop();
        }
        let since = pending.since.min(entries.len());
        let summarizer = store.summarizer();
        let brief = crate::session::native::build_brief(
            &entries[since..],
            crate::session::native::BRIEF_BUDGET,
            from,
            summarizer.as_deref(),
            cwd,
        )
        .await;
        store.update(chat_id, |state| state.pending_handoff = None);
        let brief = brief?;
        let notice = crate::session::native::handoff_notice(to, brief.summarized);
        tracing::info!(chat = %chat_id, to, summarized = brief.summarized, chars = brief.text.len(), "handing the chat off");
        Some((brief.text, notice))
    }

    /// Test seam: a native Claude child's idle grace ([`NATIVE_CHILD_IDLE`]).
    pub fn set_native_child_idle(&self, idle: std::time::Duration) {
        let _ = self.inner.native_child_idle.set(idle);
        self.inner.notify_idle_policy_changed();
    }

    /// Test seam: override tiered idle limits instead of reading
    /// `CYPHER_IDLE_*_SECS` from the environment. Wakes parked runs so they
    /// re-evaluate their deadline immediately.
    pub fn set_idle_limits(&self, limits: IdleLimits) {
        *lock(&self.inner.idle_limits) = Some(limits);
        self.inner.notify_idle_policy_changed();
    }

    /// Current idle grace duration for `chat_id` running on `harness`.
    pub fn idle_limit_for(&self, chat_id: &str, harness: HarnessId) -> std::time::Duration {
        self.inner.idle_limit(chat_id, harness)
    }

    /// Test seam: override the global parked-session warm-pool LRU cap
    /// (including `0` to immediately reap on park) instead of reading
    /// `CYPHER_MAX_PARKED_SESSIONS` / physical RAM.
    pub fn set_max_parked_sessions(&self, cap: usize) {
        *lock(&self.inner.max_parked_sessions) = Some(cap);
    }

    /// Effective parked-session warm-pool cap.
    pub fn max_parked_sessions(&self) -> usize {
        self.inner.max_parked_sessions()
    }

    /// Record `chat_id` as the active / focused user-facing chat.
    /// Background/bot/child/pass chats are ignored so they can never steal
    /// focus from the user's active chat. Notifies parked runs on change so
    /// their idle timers reflect the focus transition immediately.
    pub fn note_focused_chat(&self, chat_id: &str) {
        self.inner.note_focused_chat(chat_id);
    }

    /// Clear the currently focused chat (every user-facing chat uses the
    /// unfocused tier until focused again).
    pub fn clear_focused_chat(&self) {
        self.inner.clear_focused_chat();
    }

    /// The currently tracked focused user-facing chat id, if any.
    pub fn focused_chat(&self) -> Option<String> {
        self.inner.focused_tx.borrow().clone()
    }

    /// Whether `chat_id` currently has a warm run parked in the idle pool.
    pub fn is_parked(&self, chat_id: &str) -> bool {
        lock(&self.inner.runs)
            .get(chat_id)
            .is_some_and(|h| h.parked_since.is_some())
    }

    /// Whether `chat_id` currently has active background work that makes
    /// evicting its parked run unsafe:
    /// 1. Run-level background activity flag (`RunControls::background_activity`,
    ///    e.g., pending in-memory driver background outbox).
    /// 2. Harness-level background activity (`Harness::has_background_activity`,
    ///    e.g., live detached `cmd &` shell process groups in `pids.jsonl`).
    /// 3. Live in-flight subagents whose parent/ancestor is `chat_id` (either
    ///    projected `SubagentRunStatus::Running` on `chat_id`'s status row, or
    ///    an active/unparked child run in `runs`).
    /// 4. Optional engine-level hook (`Self::set_background_activity_hook`).
    pub fn has_background_activity(&self, chat_id: &str) -> bool {
        self.inner.has_background_activity(chat_id)
    }

    /// Set or clear the live run's `background_activity` atomic flag for
    /// `chat_id` (the same atomic exposed to harnesses on
    /// `RunControls::background_activity`). Returns `false` if no live run
    /// exists for `chat_id`.
    pub fn set_run_background_activity(&self, chat_id: &str, active: bool) -> bool {
        let Some(flag) = lock(&self.inner.runs)
            .get(chat_id)
            .map(|h| h.background_activity.clone())
        else {
            return false;
        };
        flag.store(active, Ordering::Release);
        true
    }

    /// Register (or clear) an optional engine-level background activity hook
    /// consulted by [`Self::has_background_activity`].
    pub fn set_background_activity_hook(&self, hook: Option<BackgroundActivityHook>) {
        *lock(&self.inner.background_activity_hook) = hook;
    }

    /// Immediately clean-reap all eligible parked sessions in response to
    /// memory pressure (sparing active, awaiting-input, provisionally
    /// quiesced, and background-active runs). Logs the reclaimed count and
    /// returns how many parked runs were evicted.
    pub fn evict_parked_for_memory_pressure(&self) -> usize {
        self.inner.evict_parked_for_memory_pressure()
    }

    /// Wire the memory service (called once at engine assembly).
    pub fn set_memory(&self, memory: crate::memory::Memory) {
        let _ = self.inner.memory.set(memory);
    }

    /// Wire the topics host (called once at engine assembly).
    pub fn set_topics(&self, hook: Arc<dyn TopicsHook>) {
        let _ = self.inner.topics.set(hook);
    }

    pub(super) fn topics(&self) -> Option<&Arc<dyn TopicsHook>> {
        self.inner.topics.get()
    }

    /// Wire the turn listener (called once at engine assembly).
    pub fn set_turn_listener(&self, listener: TurnListener) {
        let _ = self.inner.turn_listener.set(listener);
    }

    /// Add an unattended-stop listener (engine assembly; tests add more).
    pub fn add_unattended_listener(&self, listener: UnattendedListener) {
        lock(&self.inner.unattended_listeners).push(listener);
    }

    /// Wire the Computer Use lock-release hook (called by `DesktopController::attach_runtime`).
    pub(crate) fn set_desktop_release_hook(&self, hook: DesktopReleaseHook) {
        *lock(&self.inner.desktop_release) = Some(hook);
    }

    /// Clear the Computer Use lock-release hook on shutdown.
    pub(crate) fn clear_desktop_release_hook(&self) {
        *lock(&self.inner.desktop_release) = None;
    }

    /// Wire the Computer Use active-eligibility hook (called by `DesktopController::attach_runtime`).
    pub(crate) fn set_desktop_active_hook(&self, hook: DesktopActiveHook) {
        *lock(&self.inner.desktop_active) = Some(hook);
    }

    /// Clear the Computer Use active-eligibility hook on shutdown.
    pub(crate) fn clear_desktop_active_hook(&self) {
        *lock(&self.inner.desktop_active) = None;
    }

    /// Wire the Computer Use host-default model hook (called by `DesktopController::attach_runtime`).
    pub(crate) fn set_desktop_default_model_hook(&self, hook: DesktopDefaultModelHook) {
        *lock(&self.inner.desktop_default_model) = Some(hook);
    }

    /// Clear the Computer Use host-default model hook on shutdown.
    pub(crate) fn clear_desktop_default_model_hook(&self) {
        *lock(&self.inner.desktop_default_model) = None;
    }

    /// Wire the Computer Use config-change hook (called by `DesktopController::attach_runtime`).
    pub(crate) fn set_desktop_config_changed_hook(&self, hook: DesktopConfigChangedHook) {
        *lock(&self.inner.desktop_config_changed) = Some(hook);
    }

    /// Clear the Computer Use config-change hook on shutdown.
    pub(crate) fn clear_desktop_config_changed_hook(&self) {
        *lock(&self.inner.desktop_config_changed) = None;
    }

    /// Resolved Computer Use wiring mode and dedicated sub-runner config for
    /// `chat_id` and `remote_origin` (used to inject tools and retire parked
    /// runs whenever eligibility, mode, or dedicated model settings change).
    /// Pure read-only check so it never consumes one-shot child channel state.
    pub(crate) fn desktop_run_config(
        &self,
        chat_id: &str,
        remote_origin: bool,
    ) -> DesktopRunConfig {
        self.inner
            .resolve_desktop_run_config(chat_id, remote_origin)
    }

    /// Only the currently running, local root process can confer desktop authority.
    /// A remote-origin launch has `Off` even for a chat hosted on this device.
    pub(crate) fn desktop_principal(
        &self,
        chat_id: &str,
    ) -> Option<(
        String,
        cypher_harness::DesktopControlMode,
        cypher_harness::DesktopGrant,
    )> {
        let current = self.desktop_run_config(chat_id, false);
        let runs = lock(&self.inner.runs);
        let h = runs.get(chat_id)?;
        if !current.is_enabled()
            || h.desktop_config != current
            || h.parked_since.is_some()
            || h.evicting
            || h.interrupt_token.is_cancelled()
            || *h.cancel.borrow()
        {
            return None;
        }
        Some((h.run_id.clone(), current.mode, h.desktop_grant.clone()?))
    }

    /// Whether a turn for `chat_id` with `remote_origin` should receive Computer Use
    /// desktop tools (Mode A `Direct` or Mode B `DelegatedRun`).
    #[allow(dead_code)]
    pub(crate) fn wants_desktop_control(&self, chat_id: &str, remote_origin: bool) -> bool {
        self.desktop_run_config(chat_id, remote_origin).is_enabled()
    }

    /// Engine harness registry, used by `desktop_run` for cross-harness sub-runs.
    pub(crate) fn harness_registry(&self) -> Arc<HarnessRegistry> {
        Arc::clone(&self.inner.registry)
    }

    /// Live run cancellation token for `chat_id`, when a turn is active or parked.
    pub(crate) fn live_interrupt_token(&self, chat_id: &str) -> Option<CancellationToken> {
        lock(&self.inner.runs)
            .get(chat_id)
            .map(|h| h.interrupt_token.clone())
    }

    /// Emit an interactive `InputRequested` prompt on `chat_id`'s live run and await
    /// the owner's `RespondInput` answer (reusing the exact same `pending_inputs` /
    /// `InputRequested` / `InputResolved` / `forward_input` lifecycle as harness prompts).
    ///
    /// Unattended runs immediately deny; dropping the returned receiver automatically
    /// withdraws the pending prompt and emits `InputResolved`.
    pub fn request_input(
        &self,
        chat_id: &str,
        questions: Vec<UserInputQuestion>,
    ) -> Result<oneshot::Receiver<Vec<UserInputAnswer>>, EngineError> {
        if self.inner.is_unattended(chat_id) {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Vec::new());
            return Ok(rx);
        }
        let target = lock(&self.inner.runs)
            .get(chat_id)
            .map(|h| (h.pending_inputs.clone(), h.engine_tx.clone()));
        let Some((pending, engine_tx)) = target else {
            return Err(EngineError::Other(format!(
                "Cannot request approval for chat {chat_id}: no active run"
            )));
        };
        let (tx, rx) = oneshot::channel();
        let (mut answer_tx, answer_rx) = oneshot::channel();
        // A CU handoff belongs to this live resolver only. Reserve the ID at
        // the request level so malformed answers cannot reach normal fallback.
        let request_id = match questions.as_slice() {
            [q] if q.id.starts_with(cypher_proto::CU_RESUME_PREFIX) => q.id.clone(),
            _ => new_id(),
        };
        lock(&pending).insert(request_id.clone(), tx);
        let _ = engine_tx.send(AgentEvent::InputRequested {
            request_id: request_id.clone(),
            questions: questions.clone(),
        });
        let mut forward = self.inner.forward_input(chat_id, &request_id, questions);
        tokio::spawn(async move {
            tokio::select! {
                answers = rx => {
                    if let Ok(answers) = answers {
                        if let Some(forward) = forward.take() {
                            forward.retire(Some(&answers));
                        }
                        let _ = answer_tx.send(answers);
                    }
                }
                () = answer_tx.closed() => {
                    if lock(&pending).remove(&request_id).is_some() {
                        let _ = engine_tx.send(AgentEvent::InputResolved {
                            request_id,
                            answers: None,
                        });
                    }
                }
            }
            if let Some(forward) = forward {
                forward.retire(None);
            }
        });
        Ok(answer_rx)
    }

    /// Emit a transient `AgentEvent::ToolProgress` update for an unresolved tool call
    /// on `chat_id`'s live run (e.g., live sub-steps during `desktop_run`).
    pub fn emit_tool_progress(&self, chat_id: &str, tool_call_id: &str, output: String) -> bool {
        let trimmed = output.trim();
        if tool_call_id.trim().is_empty() || trimmed.is_empty() {
            return false;
        }
        let engine_tx = lock(&self.inner.runs)
            .get(chat_id)
            .map(|h| h.engine_tx.clone());
        let Some(tx) = engine_tx else {
            return false;
        };
        tx.send(AgentEvent::ToolProgress {
            id: tool_call_id.to_string(),
            output: trimmed.to_string(),
        })
        .is_ok()
    }

    // ── temporary Side Chat support ─────────────────────────────

    /// Mark `chat_id` as a temporary Side Chat: its status/harness-session
    /// continuity stays in memory while every workspace/journal/observability
    /// write is suppressed (see [`Inner::ephemeral`]). Called by the side-chat
    /// manager on start. Idempotent.
    pub fn register_ephemeral(&self, chat_id: &str) {
        lock(&self.inner.ephemeral).insert(chat_id.to_string());
        // Eagerly create the PRIVATE status sender: a publish that races
        // ahead of the panel's subscribe must never be lost. A very fast
        // first send can mark Working→Idle before `WatchSideChatStatus`
        // lands, and the watch sender retains the current value for the
        // late subscriber.
        lock(&self.inner.ephemeral_tx)
            .entry(chat_id.to_string())
            .or_insert_with(|| watch::channel(None).0);
    }

    /// Remove `chat_id` from the ephemeral set (promotion: statuses now flow
    /// through the public watch + workspace rows) and drop its private status
    /// channel. The in-memory `statuses` entry survives, so the promoted chat
    /// keeps its live status on the next public publish. Idempotent.
    pub fn unregister_ephemeral(&self, chat_id: &str) {
        lock(&self.inner.ephemeral).remove(chat_id);
        lock(&self.inner.ephemeral_tx).remove(chat_id);
    }

    /// The Side Chat panel's PRIVATE status watch: `None` until the first
    /// transition (or after dispose), then the chat's live [`Session`]. Never
    /// appears in the public `watch_sessions` stream while ephemeral.
    pub fn watch_ephemeral(&self, chat_id: &str) -> watch::Receiver<Option<Session>> {
        let mut map = lock(&self.inner.ephemeral_tx);
        map.entry(chat_id.to_string())
            .or_insert_with(|| watch::channel(None).0)
            .subscribe()
    }

    /// Dispose path: drop the in-memory status entry entirely. A temporary
    /// Side Chat must leave no trace — after `unregister_ephemeral` its id is
    /// no longer filtered from public publishes, so without this the stale
    /// status would resurface in `WatchSessions` on the next transition of
    /// any chat. (Promotion does NOT call this: the promoted chat keeps its
    /// live status.)
    pub fn drop_status(&self, chat_id: &str) {
        lock(&self.inner.statuses).remove(chat_id);
    }

    /// Watcher-count helper for the stale reaper: how many live status-watch
    /// receivers this ephemeral chat has. A Side Chat panel holds one while
    /// open; the count drops to zero once the tab closes (or the watch RPC
    /// was lost).
    pub fn ephemeral_watcher_count(&self, chat_id: &str) -> usize {
        lock(&self.inner.ephemeral_tx)
            .get(chat_id)
            .map_or(0, |tx| tx.receiver_count())
    }

    /// Promotion hook: remove the chat from the ephemeral
    /// set (statuses now flow through the public paths) and publish its
    /// CURRENT status to the public `WatchSessions` watch + the workspace
    /// session row immediately — the panel switches to the normal surface at
    /// promotion, and a stale private-only status must never linger
    /// unpublished. Deliberately NOT called on dispose (dispose drops the
    /// status entirely via [`Self::drop_status`]).
    pub fn promote_ephemeral(&self, chat_id: &str) {
        self.unregister_ephemeral(chat_id);
        let session = lock(&self.inner.statuses).get(chat_id).cloned();
        if let Some(session) = session {
            self.inner.publish_session(chat_id, &session);
        }
    }

    /// Promotion backfill: stamp the (now normal) chat row with the harness
    /// session recorded in memory while the chat was temporary. No-op when
    /// none was recorded. Idempotent.
    pub fn persist_harness_session(&self, chat_id: &str) {
        let known = lock(&self.inner.harness_sessions).get(chat_id).cloned();
        if let Some(known) = known
            && !known.session_id.is_empty()
            && let Some(ws) = self.inner.workspace()
        {
            ws.set_chat_harness_session(chat_id, &known.session_id, &known.cwd);
        }
    }

    /// Session Rewind: re-point a chat at a DIFFERENT harness session — the
    /// truncated one the rewind materialized — or tombstone it (`None`) when
    /// the rewind left an empty context and pi has nothing persisted yet.
    ///
    /// Both the live-process cache AND the durable chat row are written:
    /// [`Inner::resume_for`] reads the cache first and the journal only when
    /// both are absent, so a stale entry in either would resume the
    /// PRE-rewind session and resurrect the removed turns.
    pub fn rebind_harness_session(&self, chat_id: &str, session_id: Option<&str>, cwd: &str) {
        // The empty string is the established "do not resume" tombstone on
        // both the map and the row.
        let session_id = session_id.unwrap_or_default();
        lock(&self.inner.harness_sessions).insert(
            chat_id.to_string(),
            HarnessSessionRef {
                session_id: session_id.to_string(),
                cwd: cwd.to_string(),
            },
        );
        if self.inner.is_ephemeral(chat_id) {
            return; // temporary Side Chat: the row is stamped at promotion
        }
        if let Some(ws) = self.inner.workspace() {
            ws.set_chat_harness_session(chat_id, session_id, cwd);
        }
    }

    /// The harness session the chat's next run in `cwd` would resume — what
    /// a session migration carries along. `None` when the next run would
    /// start fresh anyway.
    pub fn resumable_session(&self, chat_id: &str, cwd: &str) -> Option<String> {
        self.inner.resume_for(chat_id, cwd)
    }

    /// Session migration, destination side: the chat resumes `session_id`
    /// (empty = the "do not resume" tombstone) in `cwd` from now on. Memory
    /// only — the migration writes the row itself, in the same write that
    /// makes this device the host.
    pub fn adopt_harness_session(&self, chat_id: &str, session_id: &str, cwd: &str) {
        lock(&self.inner.harness_sessions).insert(
            chat_id.to_string(),
            HarnessSessionRef {
                session_id: session_id.to_string(),
                cwd: cwd.to_string(),
            },
        );
        lock(&self.inner.last_requests).remove(chat_id);
    }

    /// Session migration, source side: the chat moved away. Drop what this
    /// process remembered about running it, so a later move back starts
    /// from the row rather than a session file that is gone.
    pub fn forget_moved_chat(&self, chat_id: &str) {
        lock(&self.inner.harness_sessions).remove(chat_id);
        lock(&self.inner.last_requests).remove(chat_id);
    }

    fn note_turn_start(&self, chat_id: &str, cwd: &str) {
        if self.inner.is_ephemeral(chat_id) {
            return; // temporary Side Chat: no checkout snapshot for the diff pane
        }
        if let Some(listener) = self.inner.turn_listener.get() {
            let opens_round = !self.inner.run_status(chat_id).is_some_and(is_active);
            listener(chat_id, TurnEvent::Start { cwd, opens_round });
        }
    }

    fn doc_handle(&self, chat_id: &str) -> Result<Arc<ChatDocHandle>, EngineError> {
        let host = self
            .inner
            .doc_host()
            .ok_or_else(|| EngineError::Other("doc host not wired into sessions engine".into()))?;
        host.open(chat_id)
    }

    /// Status watch: the full session list, re-sent on every transition.
    pub fn watch_sessions(&self) -> watch::Receiver<Vec<Session>> {
        self.inner.sessions_tx.subscribe()
    }

    pub fn session_status(&self, chat_id: &str) -> Option<Session> {
        lock(&self.inner.statuses).get(chat_id).cloned()
    }

    /// Live subagent projection (pi `cypher.subagents.v1`): mirror the latest
    /// snapshot onto the chat's session row — `subagents` + `updated_at` ONLY.
    /// Deliberately no status transition and no `started_at` change: a
    /// background subagent finishing must not flip a parked session Working
    /// nor reset the elapsed timer. The `updated_at` bump keeps the row
    /// inside the UI's 45s staleness window while only a subagent is active.
    pub fn set_subagents(&self, chat_id: &str, runs: Vec<SubagentRun>) {
        self.inner.set_subagents(chat_id, runs);
    }

    /// Register a child chat's host-local messaging channel (initial run
    /// only). Never persisted/synced — see [`Inner::child_channels`].
    pub fn register_child_channel(
        &self,
        chat_id: &str,
        channel_root: &str,
        child_index: u32,
        address: Option<&str>,
    ) {
        let mut map = lock(&self.inner.child_channels);
        if map.len() >= MAX_LOCAL_CHILD_CHANNELS {
            // Bounded cap: evict an arbitrary stale entry (the channel is
            // short-lived and consumed at first dispatch; the eviction is a
            // memory bound, not an LRU guarantee).
            if let Some(oldest) = map.keys().next().cloned() {
                map.remove(&oldest);
            }
        }
        map.insert(
            chat_id.to_string(),
            LocalChildChannel {
                channel_root: channel_root.to_string(),
                child_index,
                address: address.map(str::to_owned),
            },
        );
    }

    /// Drop a child chat's local channel (delete/rollback teardown), returning it.
    pub fn remove_child_channel(&self, chat_id: &str) -> Option<LocalChildChannel> {
        lock(&self.inner.spent_child_channels).remove(chat_id);
        lock(&self.inner.child_channels).remove(chat_id)
    }

    /// Hand a child chat's next dispatch the channel its initial run already
    /// consumed: a context recovery retrying the initial task still answers
    /// the same parent call. False when the channel is unknown here.
    pub fn restore_child_channel(&self, chat_id: &str) -> bool {
        let Some(channel) = lock(&self.inner.spent_child_channels).get(chat_id).cloned() else {
            return false;
        };
        lock(&self.inner.child_channels).insert(chat_id.to_string(), channel);
        true
    }

    /// Journal seq of the newest terminal `Done` this process published for
    /// the chat.
    pub fn last_done_seq(&self, chat_id: &str) -> Option<u64> {
        lock(&self.inner.done_seqs).get(chat_id).copied()
    }

    /// The chat's Pi session file, when its harness session is one. Pi names
    /// a session by its file's absolute path; other harnesses' ids are not
    /// paths, so anything but an absolute `.jsonl` path is no Pi session.
    /// Blocking: may scan the chat's journal.
    pub fn pi_session_file(&self, chat_id: &str) -> Option<std::path::PathBuf> {
        let (session_id, _) = self.inner.known_harness_session(chat_id)?;
        let path = std::path::PathBuf::from(session_id);
        (path.is_absolute() && path.extension().is_some_and(|ext| ext == "jsonl")).then_some(path)
    }

    /// A native Claude chat's policy sidecar (`<id>.cypher.jsonl` next to
    /// its CC transcript, §10), where its Fast mode state and its `/`
    /// switches live (§7.1, commands.md §11.1); before its first session,
    /// the chat's staged sidecar, where the driver keeps a switch set before
    /// any prompt. `None` for any other chat. Blocking.
    pub fn claude_sidecar_file(&self, chat_id: &str) -> Option<std::path::PathBuf> {
        let chat = self.inner.workspace()?.chat(chat_id).ok().flatten()?;
        if !chat.is_claude_native() {
            return None;
        }
        let chat_cwd = || {
            chat.cwd
                .as_deref()
                .map(crate::git::repos::expand_home)
                .unwrap_or_default()
        };
        let root = self.native_store()?.cc_root()?;
        match self
            .inner
            .known_harness_session(chat_id)
            .filter(|(session_id, _)| !session_id.is_empty())
        {
            Some((session_id, cwd)) => {
                let cwd = if cwd.is_empty() { chat_cwd() } else { cwd };
                Some(cypher_harness::claude::transcript::sidecar_file(
                    &root,
                    &cwd,
                    &session_id,
                ))
            }
            None => {
                cypher_harness::claude::transcript::staged_sidecar_file(&root, &chat_cwd(), chat_id)
            }
        }
    }

    /// Whether `chat_id` is a native Claude chat.
    pub fn is_claude_native(&self, chat_id: &str) -> bool {
        self.inner
            .workspace()
            .and_then(|ws| ws.chat(chat_id).ok().flatten())
            .is_some_and(|chat| chat.is_claude_native())
    }

    /// Whether `chat_id` runs on Antigravity.
    pub fn is_antigravity(&self, chat_id: &str) -> bool {
        self.inner
            .workspace()
            .and_then(|ws| ws.chat(chat_id).ok().flatten())
            .is_some_and(|chat| {
                chat.config.as_ref().map(|c| c.harness)
                    == Some(cypher_proto::HarnessId::Antigravity)
            })
    }

    /// An Antigravity chat's sidecar JSONL (`agy-runtime/<chat>/sidecar.jsonl`),
    /// where its `/` modes (`/orchestrate`, `/explain`, `/scripts`), `codemode`
    /// store and background subagent outbox live. `None` when not an Antigravity
    /// chat or when the Antigravity harness is not registered.
    pub fn agy_sidecar_file(&self, chat_id: &str) -> Option<std::path::PathBuf> {
        if !self.is_antigravity(chat_id) {
            return None;
        }
        self.inner
            .registry
            .agy()
            .map(|harness| harness.sidecar_file(chat_id))
    }

    /// Any run currently working or blocked on input — the auto-updater's
    /// "don't restart from under a session" gate.
    pub fn any_active(&self) -> bool {
        lock(&self.inner.statuses).values().any(|s| {
            matches!(
                s.status,
                cypher_proto::SessionStatus::Working | cypher_proto::SessionStatus::AwaitingInput
            )
        })
    }

    /// The last request dispatched for a chat (steer→new-turn fallback).
    pub fn last_request(&self, chat_id: &str) -> Option<RunRequest> {
        lock(&self.inner.last_requests).get(chat_id).cloned()
    }

    /// Subscribe to a chat's live event stream: returns the journal replay after
    /// `after_seq` plus a live receiver. Subscribe-then-replay ordering means overlap
    /// (dedupe by seq) rather than gaps.
    pub fn subscribe(
        &self,
        chat_id: &str,
        after_seq: u64,
    ) -> Result<(Vec<JournaledEvent>, broadcast::Receiver<JournaledEvent>), EngineError> {
        let rx = {
            let mut hubs = lock(&self.inner.hubs);
            hubs.entry(chat_id.to_string())
                .or_insert_with(|| broadcast::channel(1024).0)
                .subscribe()
        };
        let replay = self
            .inner
            .journal
            .replay(chat_id, after_seq)?
            .into_iter()
            .map(|(seq, event)| JournaledEvent { seq, event })
            .collect();
        Ok((replay, rx))
    }

    /// Start (or route) a run for `chat_id`.
    ///
    /// - The user message entry is written to the doc immediately (id = `message_id`).
    /// - A live steerable run receives the prompt as its next turn via the mailbox
    ///   (zeron's persistent-session routing); otherwise any live run is interrupted
    ///   first — never two runtimes driving one chat.
    pub async fn dispatch(
        &self,
        chat_id: &str,
        harness_id: HarnessId,
        request: RunRequest,
        message_id: Option<String>,
    ) -> Result<String, EngineError> {
        self.dispatch_augmented(chat_id, harness_id, request, None, message_id)
            .await
    }

    /// [`Self::dispatch`] with an EFFECTIVE harness prompt override (the
    /// Comment feature): the doc user entry keeps `request.prompt` (visible
    /// truth) while the agent receives `agent_prompt` when present.
    pub async fn dispatch_augmented(
        &self,
        chat_id: &str,
        harness_id: HarnessId,
        request: RunRequest,
        agent_prompt: Option<String>,
        message_id: Option<String>,
    ) -> Result<String, EngineError> {
        self.dispatch_for_origin(
            chat_id,
            harness_id,
            request,
            agent_prompt,
            message_id,
            crate::rpc::is_relayed(),
        )
        .await
    }

    /// [`Self::dispatch_augmented`] carrying whether this turn originated from
    /// a remote device (or automated non-interactive author) so Computer Use
    /// desktop tools are strictly withheld for remote/non-interactive runs.
    pub(crate) async fn dispatch_for_origin(
        &self,
        chat_id: &str,
        harness_id: HarnessId,
        request: RunRequest,
        agent_prompt: Option<String>,
        message_id: Option<String>,
        remote_origin: bool,
    ) -> Result<String, EngineError> {
        self.dispatch_with(
            chat_id,
            harness_id,
            request,
            agent_prompt,
            message_id,
            false,
            remote_origin,
        )
        .await
    }

    /// [`Self::dispatch`] with the startup-crash retry marker: the retry
    /// re-dispatches with `startup_retry = true`, which makes that attempt
    /// final (its own startup death surfaces instead of retrying again).
    /// Boxed future: `drive_run` re-enters this for that retry, and the
    /// erasure breaks the opaque-type cycle the recursion would otherwise form.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_with<'a>(
        &'a self,
        chat_id: &'a str,
        harness_id: HarnessId,
        request: RunRequest,
        agent_prompt: Option<String>,
        message_id: Option<String>,
        startup_retry: bool,
        remote_origin: bool,
    ) -> futures::future::BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(self.dispatch_inner(
            chat_id,
            harness_id,
            request,
            agent_prompt,
            message_id,
            startup_retry,
            remote_origin,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch_inner(
        &self,
        chat_id: &str,
        harness_id: HarnessId,
        mut request: RunRequest,
        agent_prompt: Option<String>,
        mut message_id: Option<String>,
        startup_retry: bool,
        remote_origin: bool,
    ) -> Result<String, EngineError> {
        // A custom command (docs/design/commands.md §5.2): the user entry
        // keeps `/name args`, the runtime gets the expanded template as
        // plain text, like any message.
        let custom = self.custom_expansion(chat_id, &request.prompt);
        let is_command = custom.is_none() && request.prompt.trim_start().starts_with('/');
        // A table command the engine answers itself (docs/design/commands.md
        // §2.6): class 1 engine-run and class 3 rows never start a turn. A
        // workspace thread's refusal comes first, as for any command, and is
        // the engine's answer like any other: the transcript shows the
        // command and why it didn't run (a rejected send would read as a
        // failed message to retry, or as nothing at all over RPC).
        if custom.is_none()
            && let Some(route) = self.engine_route(harness_id, &request.prompt)
        {
            let refused = self
                .inner
                .workspace()
                .and_then(|ws| ws.chat(chat_id).ok().flatten())
                .and_then(|chat| {
                    crate::bots::refuse_widening_command(&chat, &request.prompt).err()
                });
            let route = match refused {
                Some(why) => crate::commands::Route::Unavailable(why.to_string()),
                None => route,
            };
            return self.answer_command(
                chat_id,
                &request.prompt,
                agent_prompt.as_deref(),
                message_id,
                route,
            );
        }
        // Read before stripping: the transcript shows the quote the user saw.
        let comments = MessageComment::from_agent_prompt(agent_prompt.as_deref().unwrap_or(""));
        let mut agent_prompt = agent_prompt_for(harness_id, agent_prompt);
        if let Some(expanded) = custom {
            agent_prompt = Some(crate::commands::custom::with_expansion(
                agent_prompt,
                &request.prompt,
                expanded,
            ));
        }
        // A workspace chat's turn learns what is live (plans, Needs you,
        // what ended, decisions changed: the topics digest's per-turn
        // block, docs/design/workspace-segments.md §5), when it changed;
        // without the topics host, where its plans stand.
        if !is_command {
            let block = match self.inner.topics.get() {
                Some(topics) => {
                    topics.turn_block(chat_id, message_id.as_deref(), Some(&request.prompt))
                }
                None => self.inner.workspace().and_then(|ws| {
                    let chat = ws.chat(chat_id).ok().flatten()?;
                    crate::bots::turn_note(&ws, &chat)
                }),
            };
            if let Some(note) = block {
                let base = agent_prompt.as_deref().unwrap_or(&request.prompt);
                agent_prompt = Some(crate::bots::with_turn_note(&note, base));
            }
        }
        // Project-less chats store cwd `~` (the creating device can't know the
        // host's home); expand it here, on the host, where the run spawns.
        request.cwd = crate::git::repos::expand_home(&request.cwd);
        // A quick chat's scratch folder lives under the host's temp dir,
        // which a reboot may have emptied: recreate it so the run spawns.
        crate::session::scratch::ensure_for_run(chat_id, &request.cwd);
        // The native Claude runtime (§8, §9): a pending fork resumes its
        // parent's session as a fork; a session under another cwd key is
        // copied there (host change); a pending handoff prefixes the brief.
        let native_fork = self.prepare_native_run(chat_id, harness_id, &mut request);
        let mut handoff_notice = None;
        if !is_command
            && let Some((brief, notice)) = self
                .take_handoff(chat_id, harness_id, &request.cwd, message_id.as_deref())
                .await
        {
            let base = agent_prompt
                .as_deref()
                .unwrap_or(&request.prompt)
                .to_owned();
            agent_prompt = Some(crate::session::native::with_brief(&brief, &base));
            handoff_notice = Some(notice);
        }
        // A bot's folder lives under the profile store; recreate it the same
        // way. A bot also refuses the Runtime commands that would widen its
        // tools (`/scripts` turns codemode back on under `--tools`).
        if let Some(chat) = self
            .inner
            .workspace()
            .and_then(|ws| ws.chat(chat_id).ok().flatten())
        {
            crate::bots::refuse_widening_command(&chat, &request.prompt)?;
            crate::bots::ensure_folder_for_run(&chat, &request.cwd);
        }
        // Visible prompt = the doc/user entry truth; the harness gets the
        // augmented effective prompt when `agent_prompt` is present.
        let visible_prompt = request.prompt.clone();
        // Every dispatched prompt is a turn — routed steer or fresh run alike.
        self.note_turn_start(chat_id, &request.cwd);
        // The chat's permission level is its launch config's (the row's, or
        // under "Only paired devices" its signed record's), whatever request
        // this turn was rebuilt from (a remembered one predates a change).
        // A bot thread's level is the engine's, never the row's: any owner
        // device may write the row (docs/design/agent-bots.md §4.4).
        if let Some(level) = self.run_level(chat_id) {
            request.sandbox = level;
        }
        let want_desktop = self.desktop_run_config(chat_id, remote_origin);
        // A parked process launched with other model settings, another level, or
        // different Computer Use eligibility/mode/dedicated model must not take
        // this turn: end it here so the turn below spawns with the new ones.
        self.retire_stale_run_with_desktop(
            chat_id,
            &LaunchConfig::of_request(harness_id, &request),
            Some(&want_desktop),
        )
        .await?;
        let effective_desktop_mode = lock(&self.inner.runs)
            .get(chat_id)
            .map(|h| h.desktop_config.mode)
            .unwrap_or(want_desktop.mode);
        if !is_command
            && let Some(reminder) = self
                .inner
                .take_desktop_mode_switch_reminder(chat_id, effective_desktop_mode)
        {
            let base = agent_prompt
                .as_deref()
                .unwrap_or(&request.prompt)
                .to_owned();
            agent_prompt = Some(format!("{reminder}\n\n{base}"));
        }
        let effective = agent_prompt
            .clone()
            .unwrap_or_else(|| visible_prompt.clone());
        let routed = {
            let mut runs = lock(&self.inner.runs);
            runs.get_mut(chat_id).map(|h| {
                let run_id = h.run_id.clone();
                let steerable = h.steerable;
                let evicting = h.evicting;
                let ledger = h.routed_steers.clone();
                let user_id = message_id.clone().unwrap_or_else(new_id);
                // The ledger entry, mailbox send, and un-park transition are
                // atomic under `runs` -> `routed_steers`: eviction checks both
                // `parked_since` and `routed_steers` under `runs`, so an
                // accepted steer can never race a clean eviction (and once
                // eviction sets `evicting`, we never write into the dying
                // mailbox). A failed send rolls the exact entry back while
                // still holding the lock, then falls through to a fresh run.
                let sent = if steerable && !evicting {
                    let mut l = lock(&ledger);
                    l.push_back(RoutedSteer {
                        prompt: request.prompt.clone(),
                        agent_prompt: agent_prompt.clone(),
                        attachments: request.attachments.clone(),
                        message_id: user_id.clone(),
                    });
                    let message = SteerMessage {
                        prompt: effective.clone(),
                        message_id: message_id.clone(),
                        attachments: request.attachments.clone(),
                    };
                    let ok = h.steer_tx.try_send(message).is_ok();
                    if ok {
                        h.parked_since = None;
                        h.provisional = false;
                    } else {
                        // Mailbox closed (runtime mid-teardown / non-steering
                        // harness): drop the exact entry we just added.
                        l.retain(|s| s.message_id != user_id);
                    }
                    ok
                } else {
                    false
                };
                let was_idle = self.inner.is_idle_status(chat_id);
                (run_id, steerable, evicting, was_idle, user_id, ledger, sent)
            })
        };
        if let Some((run_id, steerable, evicting, was_idle, user_id, ledger, sent)) = routed {
            if sent {
                let handle = self.doc_handle(chat_id)?;
                handle.write_user_prompt(&user_id, &visible_prompt, &comments, now_ms())?;
                if self.is_live(chat_id, &run_id) {
                    // Working BEFORE the lastMessageAt bump: both ride the
                    // workspace doc from this one peer, so causal order makes it
                    // impossible for an observer to hold [new message, old status]
                    // — that gap read as unseen-with-no-live-run = a phantom
                    // "completed" flash on every remote send.
                    self.set_status(chat_id, SessionStatus::Working, false);
                    self.inner.note_message(chat_id, &visible_prompt);
                    if !self.inner.is_ephemeral(chat_id)
                        && let Some(titles) = self.inner.titles.get()
                    {
                        titles.maybe_generate_for_message(
                            chat_id,
                            harness_id,
                            request.model.as_deref(),
                            &visible_prompt,
                            &request.cwd,
                            Some(&user_id),
                        );
                    }
                    return Ok(run_id);
                }
                // The run died around the send. If its exit drain already
                // claimed the entry, that re-dispatch owns the message —
                // otherwise reclaim it and fall through to a fresh run.
                let reclaimed = {
                    let mut ledger = lock(&ledger);
                    let before = ledger.len();
                    ledger.retain(|s| s.message_id != user_id);
                    ledger.len() != before
                };
                if !reclaimed {
                    self.inner.note_message(chat_id, &visible_prompt);
                    return Ok(run_id);
                }
                // Keep the already-written doc entry's id for the fresh run
                // below (write_user_message dedupes by id).
                message_id = Some(user_id);
            }
            if evicting || (steerable && was_idle) {
                // Clean eviction / dying parked run: wait for its clean exit
                // WITHOUT flipping `cancel_tx` (which would stamp Interrupted).
                for _ in 0..500 {
                    if !self.is_live(chat_id, &run_id) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                if self.is_live(chat_id, &run_id) {
                    tracing::warn!(chat = %chat_id, "evicting parked run did not exit in time; interrupting");
                    self.interrupt(chat_id).await?;
                }
            } else {
                // Mailbox closed (runtime mid-teardown / non-steering harness)
                // or active run replaced: interrupt it.
                self.interrupt(chat_id).await?;
            }
        }

        // `claude-code` is the native Claude runtime only for chats marked
        // so (D1), and for a temporary Side Chat (no row; routed by its pick,
        // §15.14); a legacy chat stays retired, as before.
        if harness_id == HarnessId::ClaudeCode
            && !lock(&self.inner.ephemeral).contains(chat_id)
            && !self
                .inner
                .workspace()
                .and_then(|ws| ws.chat(chat_id).ok().flatten())
                .is_some_and(|chat| chat.is_claude_native())
        {
            return Err(crate::registry::legacy_claude_error().into());
        }
        let harness = self.inner.registry.resolve(harness_id)?;
        let handle = self.doc_handle(chat_id)?;
        // A fresh run, so no run is live here: a streaming entry still in the
        // doc belongs to a run that was lost without settling it. Settle it
        // before this run's entries follow it (its questions stay as they are:
        // open ones are still answered as a next turn).
        if !self.has_run(chat_id)
            && let Err(err) = handle.mark_abandoned_streams("Run ended before it finished")
        {
            tracing::warn!(chat = %chat_id, error = %err, "lost run settle failed");
        }
        let user_id = message_id.unwrap_or_else(new_id);
        handle.write_user_prompt(&user_id, &visible_prompt, &comments, now_ms())?;

        // Engine-owned resume (every dispatch reads the chat's stored harness
        // session): callers always send `resume: None`;
        // the engine threads the chat's prior harness session back in so a new
        // process (app restart) continues the same harness conversation. The
        // startup-crash retry injects too — a stale id is the harness's
        // problem now (`session/load` falls back to `session/new` internally),
        // and starting the retry fresh silently dropped a good conversation.
        let mut resume_injected = false;
        if request.resume.is_none() {
            request.resume = self.inner.resume_for(chat_id, &request.cwd);
            resume_injected = request.resume.is_some();
        }
        lock(&self.inner.last_requests).insert(chat_id.to_string(), request.clone());

        let run_id = new_id();
        let (steer_tx, steer_rx) = mpsc::channel::<SteerMessage>(32);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (engine_tx, engine_rx) = mpsc::unbounded_channel::<AgentEvent>();
        let pending_inputs: PendingInputs = Arc::new(Mutex::new(HashMap::new()));

        let interrupt_token = CancellationToken::new();
        // Input bridge: the harness asks questions; we mint the request id, park the
        // resolver for `respond_input`, and surface the event through the run pipeline.
        // Nobody answers an unattended run, so its bridge denies instead.
        let request_input: InputBridge = if self.inner.is_unattended(chat_id) {
            unattended_input(
                &self.inner,
                chat_id,
                engine_tx.clone(),
                interrupt_token.clone(),
            )
        } else {
            let pending = pending_inputs.clone();
            let engine_tx = engine_tx.clone();
            let inner = Arc::downgrade(&self.inner);
            let asking_chat = chat_id.to_string();
            Box::new(move |questions: Vec<UserInputQuestion>| {
                let (tx, rx) = oneshot::channel();
                let (mut answer_tx, answer_rx) = oneshot::channel();
                let request_id = new_id();
                lock(&pending).insert(request_id.clone(), tx);
                let _ = engine_tx.send(AgentEvent::InputRequested {
                    request_id: request_id.clone(),
                    questions: questions.clone(),
                });
                // A subagent's child chat is hidden: ask in the chat the
                // user is watching too. Whichever copy is answered first
                // wins; the mirror retires when this question settles.
                let forward = inner
                    .upgrade()
                    .and_then(|inner| inner.forward_input(&asking_chat, &request_id, questions));
                // Withdrawal watch: the harness drops its receiver when the
                // dialog it bridges is gone (Pi resolves a timed-out dialog on
                // its own, silently). Retire the question then, or it stays
                // open and a late answer is "applied" into a dialog that no
                // longer exists — the model never sees it.
                let pending = pending.clone();
                let engine_tx = engine_tx.clone();
                let mut forward = forward;
                tokio::spawn(async move {
                    tokio::select! {
                        answers = rx => {
                            if let Ok(answers) = answers {
                                if let Some(forward) = forward.take() {
                                    forward.retire(Some(&answers));
                                }
                                let _ = answer_tx.send(answers);
                            }
                        }
                        () = answer_tx.closed() => {
                            if lock(&pending).remove(&request_id).is_some() {
                                let _ = engine_tx.send(AgentEvent::InputResolved {
                                    request_id,
                                    answers: None,
                                });
                            }
                        }
                    }
                    if let Some(forward) = forward {
                        forward.retire(None);
                    }
                });
                answer_rx
            })
        };
        let background_activity = Arc::new(AtomicBool::new(false));
        let (base_host, desktop_config) =
            self.inner.host_context_and_desktop(chat_id, remote_origin);
        let desktop_grant = desktop_config
            .is_enabled()
            .then(|| cypher_harness::DesktopGrant::from_nonce(uuid::Uuid::new_v4().to_string()));
        let host = RunHostContext {
            desktop_grant: desktop_grant.clone(),
            // The first user message's entry id: the Claude runtime
            // sends it as the CC transcript uuid (runtimes.md §9).
            message_id: Some(user_id.clone()),
            native_fork,
            ..base_host
        };
        let controls = RunControls {
            request_input,
            steering: steer_rx,
            interrupt: interrupt_token.clone(),
            host,
            background_activity: background_activity.clone(),
        };

        lock(&self.inner.runs).insert(
            chat_id.to_string(),
            RunHandle {
                run_id: run_id.clone(),
                steerable: harness.supports_steering(),
                steer_tx,
                interrupt_token,
                cancel: cancel_tx,
                engine_tx,
                pending_inputs,
                routed_steers: Arc::new(Mutex::new(std::collections::VecDeque::new())),
                launch: LaunchConfig::of_request(harness_id, &request),
                desktop_config,
                remote_origin,
                desktop_grant,
                parked_since: None,
                parked_seq: 0,
                provisional: false,
                evicting: false,
                background_activity,
            },
        );
        // This run owns the row from here: an older run still finishing
        // must not overwrite its Working.
        self.inner.claim_status(chat_id, &run_id);
        if let Some(notice) = handoff_notice {
            self.inner
                .set_notice(chat_id, cypher_proto::NoticeLevel::Info, &notice);
        }
        // AFTER Working (same causal-order guarantee as the steer path): the
        // lastMessageAt bump must never be observable ahead of the live run.
        self.inner.note_message(chat_id, &visible_prompt);

        // Name the chat NOW, off the first prompt — not after the first
        // exchange completes ("called New session for a long time for no
        // reason"; the titler only needs the prompt and skips titled chats;
        // the Done-time call below stays as the retry for a failed
        // generation).
        if !self.inner.is_ephemeral(chat_id)
            && let Some(titles) = self.inner.titles.get()
        {
            titles.maybe_generate_for_message(
                chat_id,
                harness_id,
                request.model.as_deref(),
                &visible_prompt,
                &request.cwd,
                Some(&user_id),
            );
        }

        tokio::spawn(drive_run(
            self.inner.clone(),
            chat_id.to_string(),
            run_id.clone(),
            harness,
            request,
            handle.doc_arc(),
            controls,
            engine_rx,
            cancel_rx,
            RunResumeState {
                user_message_id: user_id,
                resume_injected,
                startup_retry,
                agent_prompt,
                remote_origin,
            },
        ));
        Ok(run_id)
    }

    /// Interrupt the live run, if any. The run settles with a synthetic
    /// `Done{interrupted}` and its streaming entry stamped `aborted`; this waits
    /// (bounded) for that settlement so callers observe a consistent doc.
    pub async fn interrupt(&self, chat_id: &str) -> Result<bool, EngineError> {
        // Release any active Computer Use desktop lock immediately so in-flight
        // actions / approvals abort without blocking interrupt teardown.
        self.inner
            .release_desktop_lock(chat_id, crate::computer_use::ReleaseReason::TurnInterrupted);
        let target = lock(&self.inner.runs).get(chat_id).map(|h| {
            (
                h.run_id.clone(),
                h.interrupt_token.clone(),
                h.cancel.clone(),
                h.pending_inputs.clone(),
            )
        });
        let Some((run_id, token, cancel, pending)) = target else {
            return Ok(false);
        };
        // Signal the engine-side cancel watch FIRST — before unparking pending
        // questions or cancelling the harness token — so any stream EOF/error
        // caused by teardown is strictly ordered after `cancel == true` and
        // cannot race ahead of the run task's interrupt bookkeeping.
        let _ = cancel.send(true);
        // Unpark any blocked question NEXT (mirrors zeron: harness teardown can await a
        // parked question callback — a run stuck on a question would deadlock the stop).
        let parked: Vec<_> = lock(&pending).drain().map(|(_, tx)| tx).collect();
        for tx in parked {
            let _ = tx.send(Vec::new());
        }
        // Harness-level interrupt (protocol + child teardown).
        token.cancel();
        // Bounded settle wait (the run task appends Done + stamps `aborted`).
        for _ in 0..500 {
            if !self.is_live(chat_id, &run_id) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        Ok(true)
    }

    /// Non-blocking cancel/quiesce trigger for archiving a topic: immediately
    /// releases any active desktop lock, signals cancellation/interrupt and
    /// unparks pending questions for a live or parked run on `chat_id`, and
    /// returns its `run_id` so the caller can await teardown off the RPC hot
    /// path via [`Self::wait_until_quiesced`].
    pub fn begin_stop_and_quiesce(&self, chat_id: &str) -> Option<String> {
        let active = self.session_status(chat_id).is_some_and(|s| {
            matches!(
                s.status,
                SessionStatus::Working | SessionStatus::AwaitingInput
            )
        });
        if active {
            self.inner
                .release_desktop_lock(chat_id, crate::computer_use::ReleaseReason::TurnInterrupted);
        }
        let target = lock(&self.inner.runs).get(chat_id).map(|h| {
            (
                h.run_id.clone(),
                h.interrupt_token.clone(),
                h.cancel.clone(),
                h.pending_inputs.clone(),
            )
        });
        let (run_id, token, cancel, pending) = target?;
        if active {
            // Preserve `interrupt`'s strict ordering: engine cancel watch first,
            // then unpark pending questions, then harness-level cancel token.
            let _ = cancel.send(true);
            let parked: Vec<_> = lock(&pending).drain().map(|(_, tx)| tx).collect();
            for tx in parked {
                let _ = tx.send(Vec::new());
            }
            token.cancel();
        } else {
            // Parked idle run: preserve `quiesce_idle_for_fork`'s clean teardown
            // order so the parked run exits as Idle without stamping `aborted`.
            token.cancel();
            let _ = cancel.send(true);
            let parked: Vec<_> = lock(&pending).drain().map(|(_, tx)| tx).collect();
            for tx in parked {
                let _ = tx.send(Vec::new());
            }
        }
        Some(run_id)
    }

    /// Bounded wait for a run previously signalled by
    /// [`Self::begin_stop_and_quiesce`] (or any currently attached run on
    /// `chat_id`) to finish tearing down.
    pub async fn wait_until_quiesced(&self, chat_id: &str, run_id: Option<&str>) {
        let target_run_id = match run_id {
            Some(id) => Some(id.to_string()),
            None => lock(&self.inner.runs)
                .get(chat_id)
                .map(|h| h.run_id.clone()),
        };
        let Some(run_id) = target_run_id else {
            return;
        };
        for _ in 0..500 {
            if !self.is_live(chat_id, &run_id) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        tracing::debug!(
            chat = %chat_id,
            run = %run_id,
            "archiving topic: run did not quiesce in time"
        );
    }

    /// Resolve a pending `request_input` question set. Returns `false` when no such
    /// request is pending (unknown id, or the run already settled).
    pub fn respond_input(
        &self,
        chat_id: &str,
        request_id: &str,
        answers: Vec<UserInputAnswer>,
    ) -> Result<bool, EngineError> {
        if request_id.starts_with(cypher_proto::CU_RESUME_PREFIX) {
            return Ok(false);
        }
        if self
            .inner
            .respond_forwarded(chat_id, request_id, answers.clone())
        {
            return Ok(true);
        }
        Ok(self.inner.respond_input(chat_id, request_id, answers))
    }

    /// Only the local, human command path may consume a live CU checkpoint.
    pub(crate) fn respond_desktop_checkpoint(
        &self,
        chat_id: &str,
        request_id: &str,
        answers: &[UserInputAnswer],
    ) -> bool {
        request_id.starts_with(cypher_proto::CU_RESUME_PREFIX)
            && matches!(answers, [a] if a.question_id == request_id &&
                matches!(a.labels.as_slice(), [choice] if matches!(choice.as_str(),
                    cypher_proto::CU_CONTINUE_ACK | cypher_proto::CU_STOP_OPTION)))
            && self.desktop_principal(chat_id).is_some()
            && self
                .inner
                .respond_input(chat_id, request_id, answers.to_vec())
    }

    /// Session Fork quiesce: cancel a PARKED (Idle) attached run so the fork
    /// helper can operate on the source session with no warm child in the
    /// way — following the idle reaper's CLEAN path (harness-level
    /// cancellation, the run settles as Idle — never an aborted stamp, the
    /// transcript is untouched) and waiting boundedly for the run to be
    /// removed. Working/AwaitingInput runs must be rejected by the caller
    /// BEFORE this is called; this method only acts on an Idle parked run
    /// and is a no-op when no run is attached.
    pub async fn quiesce_idle_for_fork(&self, chat_id: &str) -> Result<(), EngineError> {
        let target = lock(&self.inner.runs).get(chat_id).map(|h| {
            (
                h.run_id.clone(),
                h.interrupt_token.clone(),
                h.cancel.clone(),
            )
        });
        let Some((run_id, token, cancel)) = target else {
            return Ok(()); // nothing attached — nothing to quiesce
        };
        // The idle reaper's exact teardown: cancel the harness-level token;
        // the run task's parked loop breaks with SessionStatus::Idle (clean
        // end, no aborted stamp) and removes the run in its exit path.
        token.cancel();
        let _ = cancel.send(true);
        for _ in 0..500 {
            if !self.is_live(chat_id, &run_id) {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        Err(EngineError::Other(format!(
            "source run did not quiesce in time: {chat_id}"
        )))
    }

    /// Something runs read at start changed (`what`): drop the parked
    /// children it affects so their next send respawns against the new
    /// settings, and mark live turns so they do not park when they finish.
    /// Other runtimes' parked runs stay (a Pi package change leaves Claude
    /// and Antigravity alone). Clean end — no aborted stamp on the transcript.
    pub async fn recycle_idle_sessions(&self, what: Recycle) {
        match what {
            Recycle::PiPackages => self.inner.pi_package_epoch.fetch_add(1, Ordering::SeqCst),
            Recycle::AllRuntimes => self.inner.plugin_epoch.fetch_add(1, Ordering::SeqCst),
        };
        let idle: Vec<(String, CancellationToken, String)> = {
            let mut runs = lock(&self.inner.runs);
            let mut out = Vec::new();
            for (id, handle) in runs.iter_mut() {
                if what.ends(handle.launch.harness)
                    && self.inner.run_status(id) == Some(SessionStatus::Idle)
                {
                    handle.evicting = true;
                    handle.parked_since = None;
                    out.push((
                        id.clone(),
                        handle.interrupt_token.clone(),
                        handle.run_id.clone(),
                    ));
                }
            }
            out
        };
        for (chat_id, token, run_id) in idle {
            // Idle-reaper path: cancel the harness child only. Do not flip the
            // engine cancel watch — that would stamp the parked turn aborted.
            token.cancel();
            for _ in 0..500 {
                if !self.is_live(&chat_id, &run_id) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
    }

    /// Graceful shutdown: stop the OS memory-pressure watcher and interrupt
    /// every live run so streaming entries settle.
    pub async fn shutdown(&self) {
        if let Some(watcher) = lock(&self.inner.pressure_watcher).take() {
            watcher.stop();
        }
        // The turns this interrupts are not the goals' stops: an active goal
        // continues after the restart (§3.7).
        self.goal_shutting_down();
        let chats: Vec<String> = lock(&self.inner.runs).keys().cloned().collect();
        for chat_id in chats {
            if let Err(err) = self.interrupt(&chat_id).await {
                tracing::warn!(chat = %chat_id, error = %err, "shutdown interrupt failed");
            }
        }
    }

    fn is_live(&self, chat_id: &str, run_id: &str) -> bool {
        lock(&self.inner.runs)
            .get(chat_id)
            .is_some_and(|h| h.run_id == run_id)
    }

    /// Does any run, live or parked, still hold the chat's harness session?
    pub fn has_run(&self, chat_id: &str) -> bool {
        lock(&self.inner.runs).contains_key(chat_id)
    }

    fn set_status(&self, chat_id: &str, status: SessionStatus, fresh_start: bool) {
        self.inner.set_status(chat_id, status, fresh_start);
    }

    /// A question open in `chat_id`'s doc was closed outside its run (the
    /// dead-run answer fallback, an orphaned mirror): its row stops asking.
    pub fn input_closed(&self, chat_id: &str, request_id: &str) {
        self.inner.close_ask(chat_id, request_id);
        self.inner.sync_asking(chat_id);
    }

    /// Context recovery's progress on the chat's session row: `Some` while a
    /// recovery is under way (the transcript's recovery spinner), `None` once
    /// the prompt is sent again or the recovery gives up. A chat without a
    /// row has no settled round to recover, so nothing is written for it.
    pub fn set_recovery(&self, chat_id: &str, recovery: Option<cypher_proto::RecoveryProgress>) {
        self.inner.set_recovery(chat_id, recovery);
    }

    /// Session Fork (v1): is `chat_id` a temporary Side Chat (host-memory
    /// only, no durable workspace row)? Forks of a temporary chat are refused
    /// — the source must be a durable root chat whose transcript and Pi
    /// session live on disk.
    pub fn is_ephemeral(&self, chat_id: &str) -> bool {
        self.inner.is_ephemeral(chat_id)
    }

    /// The owner's own words in a chat as of now, as `CYPHER_OWNER_WORDS`
    /// carries them (the `OwnerWords` call of a run's permission extension).
    pub fn owner_words(&self, chat_id: &str) -> Option<String> {
        self.inner.owner_words(chat_id)
    }
}

/// How a chat began, for the owner's words (`CYPHER_OWNER_WORDS`): an agent
/// started it when it is a subagent, a workspace thread other than the
/// owner's own chat (an orchestration, a routine, a peer's question), or a
/// session a plan started. A plan's sessions and its background thread
/// carry the owner's instruction from the plan's record.
fn chat_origin(
    ws: &crate::host::workspace_host::WorkspaceHost,
    chat: &cypher_proto::Chat,
) -> ChatOrigin {
    let records = ws.read_bot_records();
    let work = records
        .started_by(&chat.id)
        .map(|(work, _)| work)
        .or_else(|| {
            records
                .work
                .iter()
                .find(|work| work.thread_chat_id.as_deref() == Some(chat.id.as_str()))
        });
    ChatOrigin {
        agent_started: chat.child.is_some()
            || chat
                .bot
                .as_ref()
                .is_some_and(|marker| !marker.is_owner_chat())
            || work.is_some(),
        instruction: work.map(|work| work.instruction.clone()),
        card: work.and_then(crate::host::doc_host::plan_card),
    }
}

/// The input bridge of an unattended run (docs/design/agent-bots.md §8).
/// Nobody can answer, so every question and approval is denied on the spot
/// (an empty answer list reads as cancelled to ask_user and as "no approval
/// was given" to the permission extension) and none surfaces as a pending
/// card. The first one a working turn asks stops the run as failed, with the
/// reason in the transcript, and tells the unattended-stop listener. A parked
/// session's post-turn noise is only denied, as the parked gate does for
/// attended runs.
fn unattended_input(
    inner: &Arc<Inner>,
    chat_id: &str,
    engine_tx: mpsc::UnboundedSender<AgentEvent>,
    interrupt: CancellationToken,
) -> InputBridge {
    let inner = Arc::downgrade(inner);
    let chat_id = chat_id.to_string();
    let stopped = AtomicBool::new(false);
    Box::new(move |questions: Vec<UserInputQuestion>| {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(Vec::new());
        let Some(inner) = inner.upgrade() else {
            return rx;
        };
        let working = lock(&inner.statuses)
            .get(&chat_id)
            .is_some_and(|s| s.status == SessionStatus::Working);
        if !working || stopped.swap(true, Ordering::SeqCst) {
            return rx;
        }
        let reason = crate::bots::profile::unattended_stop_reason(&questions);
        tracing::warn!(chat = %chat_id, %reason, "unattended run asked for input; stopping it");
        // The error part first: the run then has output, so its errored
        // Done is never mistaken for a child that failed to start.
        let _ = engine_tx.send(AgentEvent::Error {
            message: reason.clone(),
        });
        let _ = engine_tx.send(AgentEvent::Done {
            status: DoneStatus::Errored,
            result: None,
            error: None,
            session_id: None,
        });
        interrupt.cancel();
        let stop = UnattendedStop {
            chat_id: chat_id.clone(),
            reason,
        };
        let listeners = lock(&inner.unattended_listeners).clone();
        for listener in listeners {
            listener(&stop);
        }
        rx
    })
}

impl Inner {
    /// Release any Computer Use desktop control lock held by `chat_id` (no-op if none).
    pub(super) fn release_desktop_lock(
        &self,
        chat_id: &str,
        reason: crate::computer_use::ReleaseReason,
    ) {
        let hook = lock(&self.desktop_release).clone();
        if let Some(hook) = hook {
            hook(chat_id, reason);
        }
    }

    /// True ONLY when this host Engine has local desktop control active
    /// (`DesktopController::is_active()`).
    fn is_desktop_active(&self) -> bool {
        let hook = lock(&self.desktop_active).clone();
        hook.is_some_and(|check| check())
    }

    /// Host-local default dedicated execution model configured in `Settings → Computer Use`
    /// (`None` = Follow chat model).
    fn desktop_default_model(&self) -> Option<cypher_proto::ComputerUseModelChoice> {
        let hook = lock(&self.desktop_default_model).clone()?;
        hook()
    }

    /// Notify [`crate::DesktopController`] that `chat_id`'s desktop configuration changed
    /// so any parked warm sub-runner is evicted immediately.
    pub(super) fn notify_desktop_config_changed(&self, chat_id: &str) {
        let hook = lock(&self.desktop_config_changed).clone();
        if let Some(hook) = hook {
            hook(chat_id);
        }
    }

    /// Record `mode` as the last known desktop mode for `chat_id` if none is recorded yet.
    pub(super) fn ensure_last_desktop_mode(
        &self,
        chat_id: &str,
        mode: cypher_harness::DesktopControlMode,
    ) {
        lock(&self.last_desktop_mode)
            .entry(chat_id.to_string())
            .or_insert(mode);
    }

    /// Update `chat_id`'s last observed `DesktopControlMode` and return a one-shot
    /// `<system-reminder>` when the mode changed from a previously observed turn.
    fn take_desktop_mode_switch_reminder(
        &self,
        chat_id: &str,
        next_mode: cypher_harness::DesktopControlMode,
    ) -> Option<&'static str> {
        let mut modes = lock(&self.last_desktop_mode);
        let prev = modes.insert(chat_id.to_string(), next_mode)?;
        desktop_mode_switch_reminder(prev, next_mode)
    }

    /// The recycle epoch a run on `harness` watches: every recycle, plus the
    /// Pi-package ones for a Pi run. A turn parks only while it is unchanged.
    fn recycle_epoch(&self, harness: HarnessId) -> u64 {
        let all = self.plugin_epoch.load(Ordering::SeqCst);
        if Recycle::PiPackages.ends(harness) {
            all + self.pi_package_epoch.load(Ordering::SeqCst)
        } else {
            all
        }
    }

    /// Whether nobody watches this chat's runs
    /// ([`crate::bots::profile::is_unattended`]).
    fn is_unattended(&self, chat_id: &str) -> bool {
        self.workspace().is_some_and(|ws| {
            ws.chat(chat_id).ok().flatten().is_some_and(|chat| {
                // A consolidation pass runs where nobody watches, too.
                chat.is_memory_pass() || crate::bots::profile::is_unattended(&ws, &chat)
            })
        })
    }

    /// Whether `chat_id` is a memory consolidation pass or topic summary close
    /// pass (even if only tagged via the runtime hook).
    fn is_pass(&self, chat_id: &str, chat: Option<&cypher_proto::Chat>) -> bool {
        if chat.is_some_and(|c| c.is_memory_pass()) {
            return true;
        }
        if let Some(chat) = chat
            && self
                .topics
                .get()
                .is_some_and(|t| t.pass_env(chat).is_some())
        {
            return true;
        }
        self.memory
            .get()
            .is_some_and(|m| m.run_env(chat_id).is_some())
    }

    /// Whether `chat_id` belongs to the background/ephemeral tier (and must
    /// never steal user focus).
    fn is_background_chat(&self, chat_id: &str) -> bool {
        let chat = self
            .workspace()
            .and_then(|ws| ws.chat(chat_id).ok().flatten());
        let is_pass = self.is_pass(chat_id, chat.as_ref());
        is_pass || chat.as_ref().is_some_and(|c| is_background_chat(c, false))
    }

    fn note_focused_chat(&self, chat_id: &str) {
        if chat_id.is_empty() || self.is_background_chat(chat_id) {
            return;
        }
        if self.focused_tx.borrow().as_deref() == Some(chat_id) {
            return;
        }
        self.focused_tx.send_replace(Some(chat_id.to_string()));
    }

    fn clear_focused_chat(&self) {
        if self.focused_tx.borrow().is_none() {
            return;
        }
        self.focused_tx.send_replace(None);
    }

    fn notify_idle_policy_changed(&self) {
        self.focused_tx.send_modify(|_| {});
    }

    pub(super) fn subscribe_focus(&self) -> watch::Receiver<Option<String>> {
        self.focused_tx.subscribe()
    }

    fn idle_limits(&self) -> IdleLimits {
        lock(&self.idle_limits).unwrap_or_else(IdleLimits::from_env)
    }

    fn max_parked_sessions(&self) -> usize {
        lock(&self.max_parked_sessions).unwrap_or_else(max_parked_sessions_from_env)
    }

    /// Tiered idle grace for a run of `chat_id` on `harness`:
    /// - Background / ephemeral (20s default): `BotThread::Routine`,
    ///   `RoutineSession`, `Work`, `Peer`, `Segment`, `Unknown`, memory & topic
    ///   summary passes, and ALL runtime subagent child chats (Pi, Antigravity,
    ///   Native Claude; explicit `set_native_child_idle` still overrides native
    ///   Claude children for existing tests).
    /// - Focused chat (12m default).
    /// - Unfocused ordinary chats & non-focused open workspace topics (3m default).
    pub(crate) fn idle_limit(&self, chat_id: &str, harness: HarnessId) -> std::time::Duration {
        let chat = self
            .workspace()
            .and_then(|ws| ws.chat(chat_id).ok().flatten());
        if harness == HarnessId::ClaudeCode
            && chat
                .as_ref()
                .is_some_and(|c| c.is_child() && c.is_claude_native())
            && let Some(&override_idle) = self.native_child_idle.get()
        {
            return override_idle;
        }
        let is_pass = self.is_pass(chat_id, chat.as_ref());
        let is_focused = self.focused_tx.borrow().as_deref() == Some(chat_id);
        let tier = classify_chat(chat.as_ref(), is_pass, is_focused);
        self.idle_limits().for_tier(tier)
    }

    /// True iff `chat_id`'s run AND displayed status are both `Idle` (neither
    /// `Working`, nor `AwaitingInput`, nor holding a forwarded subagent ask).
    /// Lock order: `held_statuses` -> `statuses` (strictly below `runs`).
    pub(super) fn is_idle_status(&self, chat_id: &str) -> bool {
        let held = lock(&self.held_statuses);
        if held.contains_key(chat_id) {
            return false;
        }
        lock(&self.statuses)
            .get(chat_id)
            .is_some_and(|s| s.status == SessionStatus::Idle)
    }

    /// Whether `chat_id` has live background activity that exempts its parked
    /// run from eviction (never holds `runs` across workspace/harness/hook calls).
    pub(super) fn has_background_activity(&self, chat_id: &str) -> bool {
        let (run_flag, run_harness, active_others) = {
            let runs = lock(&self.runs);
            let run_flag = runs.get(chat_id).map(|h| h.background_activity.clone());
            let run_harness = runs.get(chat_id).map(|h| h.launch.harness);
            let active_others: Vec<String> = runs
                .iter()
                .filter(|(id, h)| {
                    id.as_str() != chat_id && (h.parked_since.is_none() || h.provisional)
                })
                .map(|(id, _)| id.clone())
                .collect();
            (run_flag, run_harness, active_others)
        };
        if run_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
            return true;
        }
        if lock(&self.statuses).get(chat_id).is_some_and(|s| {
            s.subagents
                .iter()
                .any(|run| run.status == SubagentRunStatus::Running)
        }) {
            return true;
        }
        if !active_others.is_empty()
            && let Some(ws) = self.workspace()
        {
            for other_id in &active_others {
                let mut cursor = other_id.clone();
                for _ in 0..MAX_FORWARD_DEPTH {
                    let Some(parent) = ws
                        .chat(&cursor)
                        .ok()
                        .flatten()
                        .and_then(|c| c.parent_chat_id().map(str::to_owned))
                    else {
                        break;
                    };
                    if parent == chat_id {
                        return true;
                    }
                    cursor = parent;
                }
            }
        }
        if let Some(harness_id) = run_harness {
            if self
                .registry
                .resolved(harness_id)
                .is_some_and(|h| h.has_background_activity(chat_id))
            {
                return true;
            }
        } else if self
            .registry
            .ready_harnesses()
            .into_iter()
            .any(|h| h.has_background_activity(chat_id))
        {
            return true;
        }
        let hook = lock(&self.background_activity_hook).clone();
        hook.is_some_and(|hook| hook(chat_id))
    }

    /// Record that `run_id` entered `park()`. For non-provisional parks,
    /// enforces the global warm-pool LRU cap and returns `true` if `run_id`
    /// itself was immediately evicted (e.g., `CYPHER_MAX_PARKED_SESSIONS=0`).
    pub(super) fn mark_parked(&self, chat_id: &str, run_id: &str, provisional: bool) -> bool {
        let already_evicting = {
            let mut runs = lock(&self.runs);
            let Some(h) = runs.get_mut(chat_id).filter(|h| h.run_id == run_id) else {
                return false;
            };
            if h.evicting {
                true
            } else if !provisional && !lock(&h.routed_steers).is_empty() {
                // A steer is already waiting in the mailbox for this run.
                h.parked_since = None;
                h.provisional = false;
                return false;
            } else {
                h.parked_since = Some(std::time::Instant::now());
                h.parked_seq = self.next_park_seq.fetch_add(1, Ordering::Relaxed);
                h.provisional = provisional;
                false
            }
        };
        if already_evicting {
            return true;
        }
        if provisional {
            return false;
        }
        let cap = self.max_parked_sessions();
        let evicted = self.evict_parked_runs(Some(cap), "warm_pool_lru");
        evicted
            .iter()
            .any(|(ev_chat, ev_run)| ev_chat == chat_id && ev_run == run_id)
    }

    /// Clear parked metadata when `run_id` resumes from park.
    pub(super) fn clear_parked(&self, chat_id: &str, run_id: &str) {
        let mut runs = lock(&self.runs);
        if let Some(h) = runs.get_mut(chat_id).filter(|h| h.run_id == run_id) {
            h.parked_since = None;
            h.provisional = false;
        }
    }

    /// Atomically commit idle-timer reaping for `run_id` under `runs`.
    /// Returns `None` if a concurrent steer or status transition already
    /// resumed the run.
    pub(super) fn try_begin_idle_reap(
        &self,
        chat_id: &str,
        run_id: &str,
    ) -> Option<CancellationToken> {
        let mut runs = lock(&self.runs);
        let h = runs.get_mut(chat_id).filter(|h| h.run_id == run_id)?;
        if h.evicting {
            return Some(h.interrupt_token.clone());
        }
        if h.parked_since.is_none()
            || !lock(&h.routed_steers).is_empty()
            || !self.is_idle_status(chat_id)
        {
            return None;
        }
        h.evicting = true;
        h.parked_since = None;
        Some(h.interrupt_token.clone())
    }

    /// Cleanly evict eligible parked runs.
    /// - `limit = Some(cap)`: keep at most `cap` eligible parked runs, evicting
    ///   the oldest (`parked_since` ascending, tie-broken by `parked_seq` then
    ///   `chat_id`).
    /// - `limit = None`: evict ALL eligible parked runs (OS memory pressure).
    ///
    /// Evicts via `interrupt_token.cancel()` ONLY — NEVER flips `cancel_tx`.
    fn evict_parked_runs(
        &self,
        limit: Option<usize>,
        reason: &'static str,
    ) -> Vec<(String, String)> {
        let mut candidates: Vec<(std::time::Instant, u64, String, String)> = {
            let runs = lock(&self.runs);
            runs.iter()
                .filter_map(|(chat_id, h)| {
                    let parked_since = h.parked_since?;
                    if h.provisional
                        || h.evicting
                        || h.background_activity.load(Ordering::Acquire)
                        || !lock(&h.routed_steers).is_empty()
                    {
                        return None;
                    }
                    Some((
                        parked_since,
                        h.parked_seq,
                        chat_id.clone(),
                        h.run_id.clone(),
                    ))
                })
                .collect()
        };
        if candidates.is_empty() {
            return Vec::new();
        }
        candidates.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));

        let mut eligible: Vec<(String, String)> = Vec::with_capacity(candidates.len());
        for (_, _, chat_id, run_id) in candidates {
            if !self.is_idle_status(&chat_id) || self.has_background_activity(&chat_id) {
                continue;
            }
            eligible.push((chat_id, run_id));
        }

        if let Some(cap) = limit {
            let to_evict = eligible.len().saturating_sub(cap);
            if to_evict == 0 {
                return Vec::new();
            }
            eligible.truncate(to_evict);
        }

        let mut evicted = Vec::with_capacity(eligible.len());
        for (chat_id, run_id) in eligible {
            let token = {
                let mut runs = lock(&self.runs);
                let Some(h) = runs.get_mut(&chat_id).filter(|h| h.run_id == run_id) else {
                    continue;
                };
                if h.parked_since.is_none()
                    || h.provisional
                    || h.evicting
                    || h.background_activity.load(Ordering::Acquire)
                    || !lock(&h.routed_steers).is_empty()
                    || !self.is_idle_status(&chat_id)
                {
                    continue;
                }
                h.evicting = true;
                h.parked_since = None;
                h.interrupt_token.clone()
            };
            tracing::info!(chat = %chat_id, reason, "evicting parked persistent session");
            // Clean-reap path: cancel harness token ONLY; never flip `cancel_tx`.
            token.cancel();
            evicted.push((chat_id, run_id));
        }
        evicted
    }

    fn on_os_memory_pressure(&self) {
        let should_run = lock(&self.pressure_debouncer).should_trigger(std::time::Instant::now());
        if !should_run {
            tracing::debug!("memory pressure trigger debounced");
            return;
        }
        self.evict_parked_for_memory_pressure();
    }

    fn evict_parked_for_memory_pressure(&self) -> usize {
        let evicted = self.evict_parked_runs(None, "memory_pressure");
        let reclaimed = evicted.len();
        tracing::info!(reclaimed, "memory pressure: evicted parked sessions");
        reclaimed
    }

    fn quiesce_windows(&self) -> QuiesceWindows {
        self.quiesce
            .get()
            .copied()
            .unwrap_or_else(QuiesceWindows::from_env)
    }

    /// Journal + broadcast one event (the two unconditional legs of the pipeline).
    /// For temporary Side Chats the journal is skipped (host-memory only — no
    /// durable run journal until promotion); the hub broadcast (the private
    /// subscribe/watch path) still runs.
    fn publish(&self, chat_id: &str, event: &AgentEvent) -> u64 {
        if self.is_ephemeral(chat_id) {
            if let Some(hub) = lock(&self.hubs).get(chat_id) {
                let _ = hub.send(JournaledEvent {
                    seq: 0,
                    event: event.clone(),
                });
            }
            return 0;
        }
        let seq = match self.journal.append(chat_id, event) {
            Ok(seq) => seq,
            Err(err) => {
                tracing::error!(chat = %chat_id, error = %err, "journal append failed");
                0
            }
        };
        if seq != 0 && matches!(event, AgentEvent::Done { .. }) {
            lock(&self.done_seqs).insert(chat_id.to_string(), seq);
        }
        if let Some(hub) = lock(&self.hubs).get(chat_id) {
            let _ = hub.send(JournaledEvent {
                seq,
                event: event.clone(),
            });
        }
        seq
    }

    /// True when `chat_id` is a temporary Side Chat (see [`Inner::ephemeral`]).
    fn is_ephemeral(&self, chat_id: &str) -> bool {
        lock(&self.ephemeral).contains(chat_id)
    }

    /// Publish a session status: ephemeral chats update ONLY their private
    /// watch (the Side Chat panel); normal chats update the public sessions
    /// watch AND the workspace session row (remote sidebars). Both get the
    /// chat's row as it is now (see [`Inner::publish_order`]); `session`, the
    /// change being published, goes to the notification hook.
    fn publish_session(&self, chat_id: &str, session: &Session) {
        {
            let _order = lock(&self.publish_order);
            let Some(current) = self.publish_current(chat_id) else {
                return;
            };
            if let Some(ws) = self.workspace() {
                ws.record_session(&current);
            }
        }
        if let Some(ws) = self.workspace() {
            ws.notify_session_event(session);
        }
    }

    /// The engine-local half of [`Self::publish_session`]: refresh the
    /// ephemeral watch or the public `WatchSessions` list, without touching
    /// the workspace registry.
    fn publish_local(&self, chat_id: &str) {
        let _order = lock(&self.publish_order);
        self.publish_current(chat_id);
    }

    /// Under [`Inner::publish_order`]: send `chat_id`'s current row to the
    /// ephemeral watch or the public `WatchSessions` list. Returns the row
    /// when the chat is public (a registry mirror applies) and still has one.
    fn publish_current(&self, chat_id: &str) -> Option<Session> {
        if self.is_ephemeral(chat_id) {
            let current = lock(&self.statuses).get(chat_id).cloned();
            if let (Some(current), Some(tx)) = (current, lock(&self.ephemeral_tx).get(chat_id)) {
                let _ = tx.send_replace(Some(current));
            }
            return None;
        }
        let ephemeral = lock(&self.ephemeral);
        let (current, mut list) = {
            let statuses = lock(&self.statuses);
            let list: Vec<Session> = statuses
                .values()
                .filter(|s| !ephemeral.contains(&s.chat_id))
                .cloned()
                .collect();
            (statuses.get(chat_id).cloned(), list)
        };
        list.sort_by(|a, b| a.chat_id.cmp(&b.chat_id));
        drop(ephemeral);
        // send_replace: keep the current value fresh even with no receivers,
        // so late WatchSessions subscribers see the last transition.
        self.sessions_tx.send_replace(list);
        current
    }

    /// Bump the session's freshness on stream activity WITHOUT a status
    /// transition. Long silent-LOOKING stretches (thinking heartbeats, a big
    /// tool input being generated) still carry events — the UI's 45s
    /// staleness gate must not flip "Working" off mid-run. Throttled: a
    /// workspace-doc mirror per delta would be far too chatty.
    fn touch_session(&self, chat_id: &str) {
        // Freshness only: the row's fields are unchanged, so every touch is a
        // durable registry write (≈5 DO rows, broadcast to every device) that
        // says nothing but "still alive". `SESSION_STALE_MS` (45s) is the
        // deadline it feeds, so the cadence only has to stay comfortably
        // inside that window — at 20s a touch can be lost entirely and the
        // next one still lands 5s before the session would read as dead.
        const TOUCH_THROTTLE_MS: i64 = 20_000;
        let now = Utc::now();
        // The statuses guard is RELEASED before publish (publish re-locks
        // it to build the public list — a std Mutex is not reentrant).
        let session = {
            let mut statuses = lock(&self.statuses);
            let Some(entry) = statuses.get_mut(chat_id) else {
                return;
            };
            let age = now
                .signed_duration_since(entry.updated_at)
                .num_milliseconds();
            if age < TOUCH_THROTTLE_MS {
                return;
            }
            entry.updated_at = now;
            entry.clone()
        };
        self.publish_session(chat_id, &session);
    }

    /// The gauge this device last wrote to the chat's durable session row.
    /// Seeds a row the live map doesn't have yet (the first transition after
    /// an engine restart), so that transition's registry write doesn't drop
    /// the ring locally before the next reading lands.
    fn durable_context_usage(&self, chat_id: &str) -> Option<ContextUsage> {
        let ws = self.workspace()?;
        let rows = ws.watch_session_rows();
        let rows = rows.borrow();
        rows.iter()
            .find(|s| s.chat_id == chat_id && s.device_id == self.device_id)
            .and_then(|s| s.context_usage)
    }

    /// Context-window gauge (pi session stats): update
    /// the chat's session row's `context_usage` ONLY. Unlike subagent status
    /// it is not a liveness signal, so `updated_at` stays put — a gauge
    /// landing after a turn settled must not make a parked row read fresh.
    /// An unchanged reading publishes nothing (a harness may stream one per
    /// message delta).
    ///
    /// Every reading reaches this engine's own watchers at once. The synced
    /// registry row (other devices' rings) is written sparingly: while the
    /// turn is Working the reading rides the row's next write — the 20s
    /// freshness touch or the settle transition — and only a reading that
    /// lands on a settled row (Pi's post-settle and post-compaction reads)
    /// costs a write of its own.
    fn set_context_usage(&self, chat_id: &str, usage: ContextUsage) {
        let seed = self.durable_context_usage(chat_id);
        let session = {
            let mut statuses = lock(&self.statuses);
            let entry = statuses
                .entry(chat_id.to_string())
                .or_insert_with(|| Session {
                    chat_id: chat_id.to_string(),
                    device_id: self.device_id.clone(),
                    status: SessionStatus::Idle,
                    started_at: None,
                    updated_at: Utc::now(),
                    subagents: Vec::new(),
                    context_usage: seed,
                    throughput: None,
                    recovery: None,
                    progress: None,
                    notice: None,
                    asking: None,
                });
            if entry.context_usage == Some(usage) {
                return;
            }
            entry.context_usage = Some(usage);
            entry.clone()
        };
        if session.status == SessionStatus::Working {
            self.publish_local(chat_id);
        } else {
            self.publish_session(chat_id, &session);
        }
    }

    /// Live throughput (pi `cypher.throughput.v1`): the working trailer's
    /// tok/s. Like the context gauge's in-turn readings, each one reaches
    /// only this engine's watchers — a reading every half second of streaming
    /// is not worth a synced write. Other devices get the latest one when the
    /// row is next written anyway (the 20s freshness touch, a subagent
    /// snapshot, a transition), and the settle write clears it. No
    /// `updated_at` bump: it is not a liveness signal, and a missing row is
    /// never created for it.
    /// See [`SessionsEngine::set_recovery`]. Each change is a registry write
    /// — a recovery makes a handful — so other devices show it too.
    fn set_recovery(&self, chat_id: &str, recovery: Option<cypher_proto::RecoveryProgress>) {
        let session = {
            let mut statuses = lock(&self.statuses);
            let Some(entry) = statuses.get_mut(chat_id) else {
                return;
            };
            if entry.recovery == recovery {
                return;
            }
            entry.recovery = recovery;
            entry.updated_at = Utc::now();
            entry.clone()
        };
        self.publish_session(chat_id, &session);
    }

    /// A long turn's narrated progress (see [`crate::session::progress`]).
    /// Applied only while `turn` — the `started_at` the narration was asked
    /// for — is still the chat's running turn: a reading that lands after
    /// its turn settled or a new one began is dropped. Each reading is a
    /// registry write (one per half minute at most) so other devices' bars
    /// follow; `updated_at` stays put, it is not a liveness signal.
    fn set_progress(
        &self,
        chat_id: &str,
        turn: chrono::DateTime<Utc>,
        progress: cypher_proto::RunProgress,
    ) {
        let session = {
            let mut statuses = lock(&self.statuses);
            let Some(entry) = statuses.get_mut(chat_id) else {
                return;
            };
            if entry.status != SessionStatus::Working || entry.started_at != Some(turn) {
                return;
            }
            entry.progress = Some(crate::session::progress::with_stages(
                entry.progress.as_ref(),
                progress,
            ));
            entry.clone()
        };
        self.publish_session(chat_id, &session);
    }

    /// A run refused before its first turn began hands the steers it took in
    /// back to the owner (agy round 5, owner 2026-12-12; runtimes.md §16.1):
    /// they are not re-dispatched, so their text rides the chat's session
    /// notice ([`cypher_proto::returned_steers_notice`]) and every client puts
    /// it into that chat's composer once. Replaces the refusal's own notice on
    /// the row (its error card stays in the transcript).
    fn return_steers(&self, chat_id: &str, steers: &[String]) {
        let Some(notice) = cypher_proto::returned_steers_notice(steers, Utc::now()) else {
            return;
        };
        let session = {
            let mut statuses = lock(&self.statuses);
            let Some(entry) = statuses.get_mut(chat_id) else {
                return;
            };
            entry.notice = Some(notice);
            entry.clone()
        };
        self.publish_session(chat_id, &session);
    }

    /// An extension notice ([`AgentEvent::Notice`]): the chat's latest one
    /// replaces the one before on its session row, the same notice again
    /// is dropped (a bridge re-stating its warning must not refresh the
    /// row or restart the clients' countdown). A registry write, so every
    /// device's status strip shows it; notices are rare (the Claude
    /// bridge's warning fires once per 5% step). No row, no notice: a
    /// running chat always has one.
    fn set_notice(&self, chat_id: &str, level: cypher_proto::NoticeLevel, text: &str) {
        let session = {
            let mut statuses = lock(&self.statuses);
            let Some(entry) = statuses.get_mut(chat_id) else {
                return;
            };
            if entry
                .notice
                .as_ref()
                .is_some_and(|n| n.level == level && n.text == text)
            {
                return;
            }
            entry.notice = Some(cypher_proto::SessionNotice {
                draft: None,
                level,
                text: text.to_owned(),
                at: Utc::now(),
            });
            entry.clone()
        };
        self.publish_session(chat_id, &session);
    }

    fn set_throughput(&self, chat_id: &str, throughput: Option<Throughput>) {
        {
            let mut statuses = lock(&self.statuses);
            let Some(entry) = statuses.get_mut(chat_id) else {
                return;
            };
            if entry.throughput.is_none() && throughput.is_none() {
                return;
            }
            entry.throughput = throughput;
        }
        self.publish_local(chat_id);
    }

    /// Live subagent projection (pi `cypher.subagents.v1`): update the chat's
    /// session row's `subagents` + `updated_at` ONLY — no status transition,
    /// no `started_at` change, and a missing row is created Idle (a subagent
    /// can be the chat's only activity). The `updated_at` bump doubles as the
    /// staleness heartbeat so a run whose ONLY activity is subagent status
    /// never reads stale.
    fn set_subagents(&self, chat_id: &str, runs: Vec<SubagentRun>) {
        let now = Utc::now();
        let seed = self.durable_context_usage(chat_id);
        // Statuses guard released before publish (publish re-locks it).
        let session = {
            let mut statuses = lock(&self.statuses);
            let entry = statuses
                .entry(chat_id.to_string())
                .or_insert_with(|| Session {
                    chat_id: chat_id.to_string(),
                    device_id: self.device_id.clone(),
                    status: SessionStatus::Idle,
                    started_at: None,
                    updated_at: now,
                    subagents: Vec::new(),
                    context_usage: seed,
                    throughput: None,
                    recovery: None,
                    progress: None,
                    notice: None,
                    asking: None,
                });
            entry.subagents = runs;
            entry.updated_at = now;
            entry.clone()
        };
        self.publish_session(chat_id, &session);
    }

    /// Set the status a chat's run is in. A root chat with a subagent's
    /// question open (see [`Inner::forward_input`]) keeps SHOWING awaiting
    /// input meanwhile: its own run's status is held underneath, still
    /// driving the turn timer and the end-of-turn hook, and comes back when
    /// the last question closes.
    fn set_status(&self, chat_id: &str, status: SessionStatus, fresh_start: bool) {
        self.set_status_as(chat_id, status, fresh_start, StatusOwner::Any);
    }

    /// A newly dispatched run's Working: it owns the row from now on.
    fn claim_status(&self, chat_id: &str, run_id: &str) {
        self.set_status_as(
            chat_id,
            SessionStatus::Working,
            true,
            StatusOwner::Claim(run_id),
        );
    }

    /// A run's final status, written only while that run still owns the
    /// row; returns whether it was written.
    pub(super) fn settle_status(&self, chat_id: &str, run_id: &str, status: SessionStatus) -> bool {
        self.set_status_as(chat_id, status, false, StatusOwner::IfOwner(run_id))
    }

    fn set_status_as(
        &self,
        chat_id: &str,
        status: SessionStatus,
        fresh_start: bool,
        owner: StatusOwner<'_>,
    ) -> bool {
        let held = {
            let mut held = lock(&self.held_statuses);
            // Lock order held → statuses → status_owners, as everywhere.
            if let StatusOwner::IfOwner(run_id) = owner
                && !self.owns_status(chat_id, run_id)
            {
                return false;
            }
            held.get_mut(chat_id)
                .map(|run| std::mem::replace(run, status))
        };
        match held {
            None => self.write_status_as(chat_id, status, status, None, fresh_start, owner),
            Some(before) => self.write_status_as(
                chat_id,
                SessionStatus::AwaitingInput,
                status,
                Some(is_active(before)),
                fresh_start,
                owner,
            ),
        }
    }

    /// No other run has claimed `chat_id`'s row.
    fn owns_status(&self, chat_id: &str, run_id: &str) -> bool {
        let _statuses = lock(&self.statuses);
        lock(&self.status_owners)
            .get(chat_id)
            .is_none_or(|owner| owner == run_id)
    }

    /// The status the chat's own run is in, under any awaiting-input hold.
    fn run_status(&self, chat_id: &str) -> Option<SessionStatus> {
        if let Some(run) = lock(&self.held_statuses).get(chat_id) {
            return Some(*run);
        }
        lock(&self.statuses).get(chat_id).map(|s| s.status)
    }

    /// Start showing `chat_id` as awaiting input for a forwarded question.
    fn hold_awaiting_input(&self, chat_id: &str) {
        let run = {
            let mut held = lock(&self.held_statuses);
            if held.contains_key(chat_id) {
                drop(held);
                // Another question while held: the row names the newest.
                self.sync_asking(chat_id);
                return;
            }
            let run = lock(&self.statuses)
                .get(chat_id)
                .map_or(SessionStatus::Idle, |s| s.status);
            held.insert(chat_id.to_string(), run);
            run
        };
        self.write_status(
            chat_id,
            SessionStatus::AwaitingInput,
            run,
            Some(is_active(run)),
            false,
        );
    }

    /// Show `chat_id`'s own run status again.
    fn release_awaiting_input(&self, chat_id: &str) {
        let Some(run) = lock(&self.held_statuses).remove(chat_id) else {
            return;
        };
        self.write_status(chat_id, run, run, Some(is_active(run)), false);
    }

    /// The newest question open in `chat_id` (its row's `asking`), else
    /// its blocked goal: a question can be answered right away, the goal
    /// waits behind it.
    fn newest_ask(&self, chat_id: &str) -> Option<SessionAsk> {
        lock(&self.open_asks)
            .get(chat_id)
            .and_then(|asks| asks.last().cloned())
            .or_else(|| lock(&self.goal_asks).get(chat_id).cloned())
    }

    /// Record what `chat_id`'s goal asks of the owner (`None`: nothing) and
    /// write the row when that changed. A goal blocked under the same id
    /// keeps its ask, so an edit's rewrite is no new question.
    pub(crate) fn set_goal_ask(&self, chat_id: &str, ask: Option<SessionAsk>) {
        let changed = {
            let mut asks = lock(&self.goal_asks);
            match ask {
                Some(ask) => {
                    if asks.get(chat_id) == Some(&ask) {
                        false
                    } else {
                        asks.insert(chat_id.to_string(), ask);
                        true
                    }
                }
                None => asks.remove(chat_id).is_some(),
            }
        };
        if changed {
            self.sync_asking(chat_id);
        }
    }

    /// Note a question open in `chat_id` (idempotent by request id). The
    /// row picks it up on its next write: the caller's status write, or
    /// [`Self::sync_asking`].
    fn open_ask(&self, chat_id: &str, ask: SessionAsk) {
        let mut open = lock(&self.open_asks);
        let asks = open.entry(chat_id.to_string()).or_default();
        if !asks.iter().any(|a| a.request_id == ask.request_id) {
            asks.push(ask);
        }
    }

    /// The question `request_id` in `chat_id` is answered or withdrawn.
    fn close_ask(&self, chat_id: &str, request_id: &str) {
        let mut open = lock(&self.open_asks);
        if let Some(asks) = open.get_mut(chat_id) {
            asks.retain(|a| a.request_id != request_id);
            if asks.is_empty() {
                open.remove(chat_id);
            }
        }
    }

    /// The chat's own run is over: its own questions died with it (the
    /// run's settle resolves their parts). Mirrored subagent questions stay.
    fn close_own_asks(&self, chat_id: &str) {
        let mut open = lock(&self.open_asks);
        if let Some(asks) = open.get_mut(chat_id) {
            asks.retain(|a| a.from_chat_id.is_some());
            if asks.is_empty() {
                open.remove(chat_id);
            }
        }
    }

    /// Write the row's `asking` when it differs from the open questions,
    /// without a status change: a second question while the row already
    /// awaits input, or one closing under another. A real change, so the
    /// row is written (and `updated_at` moves) like a transition. A chat
    /// without a row gets one only when a question is open.
    fn sync_asking(&self, chat_id: &str) {
        let asking = self.newest_ask(chat_id);
        let seed = self.durable_context_usage(chat_id);
        let session = {
            let mut statuses = lock(&self.statuses);
            if !statuses.contains_key(chat_id) && asking.is_none() {
                return;
            }
            let entry = statuses
                .entry(chat_id.to_string())
                .or_insert_with(|| Session {
                    chat_id: chat_id.to_string(),
                    device_id: self.device_id.clone(),
                    status: SessionStatus::Idle,
                    started_at: None,
                    updated_at: Utc::now(),
                    subagents: Vec::new(),
                    context_usage: seed,
                    throughput: None,
                    recovery: None,
                    progress: None,
                    notice: None,
                    asking: None,
                });
            if entry.asking == asking {
                return;
            }
            entry.asking = asking;
            entry.updated_at = Utc::now();
            entry.clone()
        };
        self.publish_session(chat_id, &session);
    }

    /// Write and publish a status row. `shown` is what the row says; `run`
    /// (the chat's own run status) decides the turn timer and whether a turn
    /// just settled, against `run_was_active` when the row does not show it.
    fn write_status(
        &self,
        chat_id: &str,
        shown: SessionStatus,
        run: SessionStatus,
        run_was_active: Option<bool>,
        fresh_start: bool,
    ) {
        self.write_status_as(
            chat_id,
            shown,
            run,
            run_was_active,
            fresh_start,
            StatusOwner::Any,
        );
    }

    /// [`Self::write_status`] with a run-ownership rule (see
    /// [`Inner::status_owners`]); false when the rule kept it from writing.
    fn write_status_as(
        &self,
        chat_id: &str,
        shown: SessionStatus,
        run: SessionStatus,
        run_was_active: Option<bool>,
        fresh_start: bool,
        owner: StatusOwner<'_>,
    ) -> bool {
        let status = shown;
        let now = Utc::now();
        let seed = self.durable_context_usage(chat_id);
        let asking = self.newest_ask(chat_id);
        let (session, entered_attention, settled) = {
            let mut statuses = lock(&self.statuses);
            // The ownership check and the write are one step under the
            // statuses lock: a dispatch's claim lands wholly before or after.
            match owner {
                StatusOwner::Any => {}
                StatusOwner::Claim(run_id) => {
                    lock(&self.status_owners).insert(chat_id.to_string(), run_id.to_string());
                }
                StatusOwner::IfOwner(run_id) => {
                    let mut owners = lock(&self.status_owners);
                    if owners.get(chat_id).is_some_and(|o| o != run_id) {
                        return false;
                    }
                    owners.remove(chat_id);
                }
            }
            // A run that starts waiting on the user or fails is new activity
            // even when no message text lands (a question, a crash): the
            // badge on every device keys off `lastMessageAt` vs the synced
            // seen marker. A first-ever row is a restore, never a transition.
            let entered_attention = matches!(
                status,
                SessionStatus::AwaitingInput | SessionStatus::Errored
            ) && statuses.get(chat_id).is_some_and(|s| s.status != status);
            let entry = statuses
                .entry(chat_id.to_string())
                .or_insert_with(|| Session {
                    chat_id: chat_id.to_string(),
                    device_id: self.device_id.clone(),
                    status,
                    started_at: None,
                    updated_at: now,
                    subagents: Vec::new(),
                    context_usage: seed,
                    throughput: None,
                    recovery: None,
                    progress: None,
                    notice: None,
                    asking: None,
                });
            // `started_at` is the elapsed-timer base and must only ever mean
            // "this turn". Entering Working from a settled state always
            // restamps (a steer into a parked session is a NEW turn — reusing
            // the old base showed the previous turn's 30min on send), and a
            // settled session drops its base entirely so no later reader can
            // resurrect a stale elapsed.
            let was_active = run_was_active.unwrap_or_else(|| is_active(entry.status));
            entry.status = status;
            entry.updated_at = now;
            entry.asking = asking;
            // Throughput belongs to one turn, like `started_at`: a settled
            // session must not keep the last tok/s, nor a new turn open with
            // the previous one's token count.
            match run {
                SessionStatus::Working if fresh_start || !was_active => {
                    entry.started_at = Some(now);
                    entry.throughput = None;
                    entry.progress = None;
                    // A notice outlives its turn while it shows; a turn
                    // starting after it expired drops it from the row.
                    if entry.notice.as_ref().is_some_and(|n| !n.is_live(now)) {
                        entry.notice = None;
                    }
                }
                SessionStatus::Working | SessionStatus::AwaitingInput => {}
                SessionStatus::Idle | SessionStatus::Errored => {
                    entry.started_at = None;
                    entry.throughput = None;
                    entry.progress = None;
                }
            }
            let settled = was_active && matches!(run, SessionStatus::Idle | SessionStatus::Errored);
            (entry.clone(), entered_attention, settled)
        };
        // Statuses guard released before publish (publish re-locks it).
        self.publish_session(chat_id, &session);
        // AFTER the status (the send path's causal order): an observer never
        // holds [new activity, old Working] as a phantom completion.
        if entered_attention
            && !self.is_ephemeral(chat_id)
            && let Some(ws) = self.workspace()
        {
            ws.touch_chat_activity(chat_id);
        }
        // AFTER the run finalized its answer (the run task settles the
        // segment before the status): the round's last entry is in the doc.
        if settled
            && !self.is_ephemeral(chat_id)
            && let Some(listener) = self.turn_listener.get()
        {
            listener(chat_id, TurnEvent::End);
        }
        true
    }

    /// The doc host, once wired. `None` before assembly or after retirement.
    fn doc_host(&self) -> Option<DocHost> {
        lock(&self.doc_host).clone()
    }

    fn workspace(&self) -> Option<crate::host::workspace_host::WorkspaceHost> {
        self.doc_host().and_then(|host| host.workspace().cloned())
    }

    /// Pure read-only eligibility and mode resolution for Computer Use desktop
    /// tools on `chat_id` (mirrors [`Self::host_context_and_desktop`] without
    /// consuming one-shot state such as [`Self::child_channels`]).
    fn resolve_desktop_run_config(&self, chat_id: &str, remote_origin: bool) -> DesktopRunConfig {
        if !self.is_desktop_active()
            || remote_origin
            || self.is_ephemeral(chat_id)
            || self.is_unattended(chat_id)
        {
            return DesktopRunConfig::off();
        }
        let Some(ws) = self.workspace() else {
            return DesktopRunConfig::off();
        };
        let Ok(Some(chat)) = ws.chat(chat_id) else {
            return DesktopRunConfig::off();
        };
        if chat.device_id != self.device_id
            || chat.bot.is_some()
            || chat.child.is_some()
            || chat.memory.is_some()
            || chat.started_by.is_some()
        {
            return DesktopRunConfig::off();
        }
        if self.topics.get().and_then(|t| t.pass_env(&chat)).is_some()
            || self.memory.get().and_then(|m| m.run_env(chat_id)).is_some()
            || crate::bots::profile::bot_env(&ws, &chat).is_some()
        {
            return DesktopRunConfig::off();
        }
        let effective_config = ws.launch_config(chat_id).or(chat.config);
        resolve_chat_desktop_config(
            effective_config.and_then(|c| c.computer_use),
            self.desktop_default_model(),
        )
    }

    /// Host-side run context for one chat together with its resolved Computer Use
    /// desktop configuration. A bot thread runs in its origin's bot profile
    /// ([`crate::bots::profile::bot_env`]); a Cypher-hosted child subagent
    /// chat runs in the persisted child env (system prompt/tools/model/
    /// thinking) with the host-LOCAL messaging channel for the INITIAL run.
    /// A NON-serialized internal seam: the profile comes from the chat row,
    /// never from `RunRequest` (no arbitrary persisted env maps on the wire),
    /// and the channel (an absolute host path) is engine-local — consumed
    /// here so later child turns keep the profile but have no channel
    /// (messaging tools then honestly report unavailable).
    fn host_context_and_desktop(
        &self,
        chat_id: &str,
        remote_origin: bool,
    ) -> (RunHostContext, DesktopRunConfig) {
        let mut profile = RunProfile::Root;
        let mut task = None;
        let mut topic_pass = false;
        let mut local_interactive_chat = false;
        let mut chat_computer_use = None;
        let memory = self.memory.get();
        if let Some(ws) = self.workspace()
            && let Ok(Some(chat)) = ws.chat(chat_id)
        {
            // Normal local interactive sessions ONLY: hosted on this device, not a
            // bot/workspace/routine/peer/work thread (including BotThread::RoutineSession),
            // not a child subagent, not a memory pass, and not workspace-started.
            local_interactive_chat = chat.device_id == self.device_id
                && chat.bot.is_none()
                && chat.child.is_none()
                && chat.memory.is_none()
                && chat.started_by.is_none();
            chat_computer_use = ws
                .launch_config(chat_id)
                .or_else(|| chat.config.clone())
                .and_then(|c| c.computer_use);
            task = task_id::task_id(&chat, &ws.read_bot_records(), |id| {
                ws.chat(id).ok().flatten()
            });
            let topics = self.topics.get();
            if let Some(pass) = topics.and_then(|t| t.pass_env(&chat)) {
                profile = RunProfile::Bot(pass);
                topic_pass = true;
            } else if let Some(pass) = memory.and_then(|m| m.run_env(chat_id)) {
                profile = RunProfile::Memory(pass);
            } else if let Some(mut bot) = crate::bots::profile::bot_env(&ws, &chat) {
                // A workspace chat's frozen digest (earlier topics and
                // decisions) closes its system prompt.
                if let Some(frozen) = topics.and_then(|t| t.frozen_block(chat_id)) {
                    bot.system_prompt.push_str("\n\n");
                    bot.system_prompt.push_str(&frozen);
                }
                profile = RunProfile::Bot(bot);
            } else if let Some(child) = chat.child {
                profile = RunProfile::Child(self.child_env(chat_id, child));
            }
        }
        let allow_desktop = self.is_desktop_active()
            && !remote_origin
            && local_interactive_chat
            && !self.is_ephemeral(chat_id)
            && !self.is_unattended(chat_id)
            && matches!(profile, RunProfile::Root);
        let desktop_config = if allow_desktop {
            resolve_chat_desktop_config(chat_computer_use, self.desktop_default_model())
        } else {
            DesktopRunConfig::off()
        };
        let desktop_prompt = match desktop_config.mode {
            cypher_harness::DesktopControlMode::Direct => {
                Some(cypher_harness::DESKTOP_CONTROL_PROMPT.to_string())
            }
            cypher_harness::DesktopControlMode::DelegatedRun => {
                Some(cypher_harness::DESKTOP_RUN_PROMPT.to_string())
            }
            cypher_harness::DesktopControlMode::Off
            | cypher_harness::DesktopControlMode::SubRunner => None,
        };
        let host = RunHostContext {
            chat_id: Some(chat_id.to_string()),
            profile,
            // A close pass reads its topic with read_history (a memory
            // tool) and has no store to show.
            memory_prompt: if topic_pass {
                Some(String::new())
            } else {
                memory.and_then(|m| m.prompt_for(chat_id))
            },
            permission_seed: self.topics.get().and_then(|t| t.permission_seed(chat_id)),
            owner_words: self.owner_words(chat_id),
            task_id: task,
            message_id: None,
            native_fork: None,
            one_shot: false,
            desktop_prompt,
            desktop_mode: desktop_config.mode,
            desktop_grant: None,
        };
        (host, desktop_config)
    }

    /// The owner's own words in a chat as of now, for the permission check
    /// (`CYPHER_OWNER_WORDS`): what a person sent in it and the plan's
    /// instruction, never an agent's. A run's process gets them when it
    /// starts and asks again before each check (`OwnerWords`): the process
    /// outlives the turn it was started for, and a later message routed
    /// into it is as much the owner's as the first.
    fn owner_words(&self, chat_id: &str) -> Option<String> {
        if self.is_ephemeral(chat_id) {
            return None;
        }
        let mut origin = ChatOrigin::default();
        if let Some(ws) = self.workspace()
            && let Ok(Some(chat)) = ws.chat(chat_id)
        {
            origin = chat_origin(&ws, &chat);
            // A memory pass is the engine's own run.
            if self
                .memory
                .get()
                .is_some_and(|memory| memory.run_env(chat_id).is_some())
            {
                origin.agent_started = true;
            }
        }
        self.doc_host()
            .and_then(|host| host.owner_words_env(chat_id, &origin))
    }

    /// A child chat's run env, consuming its local messaging channel.
    fn child_env(&self, chat_id: &str, child: cypher_proto::ChildChat) -> ChildRunEnv {
        let channel = lock(&self.child_channels).remove(chat_id);
        if let Some(channel) = &channel {
            let mut spent = lock(&self.spent_child_channels);
            if spent.len() >= MAX_LOCAL_CHILD_CHANNELS
                && !spent.contains_key(chat_id)
                && let Some(oldest) = spent.keys().next().cloned()
            {
                spent.remove(&oldest);
            }
            spent.insert(chat_id.to_string(), channel.clone());
        }
        let (channel_root, child_index, address) = match channel {
            Some(c) => (Some(c.channel_root), c.child_index, c.address),
            None => (None, 0, None),
        };
        ChildRunEnv {
            read_only: child.profile.read_only,
            system_prompt: child.profile.system_prompt,
            tools: child.profile.tools,
            model: child.profile.model,
            thinking: child.profile.thinking,
            channel_root,
            run_id: child.parent_run_id,
            agent: address.unwrap_or(child.agent),
            child_index,
        }
    }

    /// Resolve a pending input request of `chat_id`'s live run; false when
    /// no such request is pending (unknown id, or the run already settled).
    fn respond_input(
        &self,
        chat_id: &str,
        request_id: &str,
        answers: Vec<UserInputAnswer>,
    ) -> bool {
        let target = lock(&self.runs)
            .get(chat_id)
            .map(|h| (h.pending_inputs.clone(), h.engine_tx.clone()));
        let Some((pending, engine_tx)) = target else {
            return false;
        };
        let Some(resolver) = lock(&pending).remove(request_id) else {
            return false;
        };
        let stored = (!answers.is_empty()).then(|| answers.clone());
        let _ = resolver.send(answers);
        let _ = engine_tx.send(AgentEvent::InputResolved {
            request_id: request_id.to_string(),
            answers: stored,
        });
        true
    }

    /// Mirror a Cypher-hosted child chat's question into its root chat — the
    /// chat the user is looking at. Child chats are hidden, so a subagent's
    /// question or permission prompt asked only there leaves it waiting on
    /// something nobody sees.
    ///
    /// The copy is written straight into the root's transcript, whatever the
    /// root is doing: a background subagent usually asks after the root's
    /// turn ended, so it cannot ride the root's run. While a copy is open the
    /// root shows as awaiting input (see [`Inner::set_status`]); its answer
    /// is relayed to the child by [`Inner::respond_forwarded`].
    fn forward_input(
        self: &Arc<Self>,
        chat_id: &str,
        request_id: &str,
        questions: Vec<UserInputQuestion>,
    ) -> Option<ForwardedInput> {
        if self.is_ephemeral(chat_id) {
            return None;
        }
        let ws = self.workspace()?;
        let asking = ws.chat(chat_id).ok()??;
        let agent = asking.child.as_ref()?.agent.clone();
        // Nested subagents: every chat between the asker and the root is a
        // hidden child chat too.
        let mut root = asking.parent_chat_id()?.to_owned();
        for _ in 0..MAX_FORWARD_DEPTH {
            let chat = ws.chat(&root).ok()??;
            match chat.parent_chat_id() {
                Some(parent) => root = parent.to_owned(),
                None => break,
            }
        }
        let handle = self.doc_host()?.open(&root).ok()?;
        let mirror_id = new_id();
        let permission = ask_permission(&questions);
        let tone = ask_tone(&questions);
        let questions = questions
            .into_iter()
            .map(|question| UserInputQuestion {
                // The gated call is in the child's transcript, not the root's.
                // The card names the subagent in its "Requested by" field
                // (its header never does): here, once, for every client.
                permission: question
                    .permission
                    .map(|prompt| cypher_proto::PermissionPrompt {
                        tool_call_id: None,
                        card: prompt.card.map(|mut card| {
                            card.name_requester(&agent);
                            card
                        }),
                        ..prompt
                    }),
                asked_by: Some(agent.clone()),
                ..question
            })
            .collect();
        let entry = cypher_doc::SessionMessageEntry {
            id: new_id(),
            role: MessageRole::Assistant,
            parts: vec![MessagePart::Input {
                // Input parts carry their request id as their part id.
                id: mirror_id.clone(),
                request_id: mirror_id.clone(),
                questions,
                resolved: false,
                answers: None,
            }],
            created_at: now_ms(),
            device_id: self.device_id.clone(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            completed_at: None,
            comments: Vec::new(),
            models: Vec::new(),
            turn_changes: None,
            recovery: None,
        };
        if let Err(err) = handle.doc().push_message(&entry) {
            tracing::warn!(chat = %root, child = %chat_id, error = %err,
                "subagent question could not be forwarded");
            return None;
        }
        lock(&self.forwarded).insert(
            mirror_id.clone(),
            ForwardedFrom {
                root: root.clone(),
                child: chat_id.to_string(),
                request_id: request_id.to_string(),
            },
        );
        self.open_ask(
            &root,
            SessionAsk {
                request_id: mirror_id.clone(),
                asked_at: now_ms(),
                permission,
                tone,
                asked_by: Some(agent.clone()),
                from_chat_id: Some(chat_id.to_string()),
                goal: None,
            },
        );
        self.hold_awaiting_input(&root);
        tracing::info!(chat = %root, child = %chat_id, "subagent question forwarded");
        Some(ForwardedInput {
            inner: Arc::downgrade(self),
            mirror_id,
        })
    }

    /// Answer a question forwarded into `chat_id`: the answer goes to the
    /// subagent that asked. False when `request_id` is no open copy there.
    fn respond_forwarded(
        &self,
        chat_id: &str,
        request_id: &str,
        answers: Vec<UserInputAnswer>,
    ) -> bool {
        let Some(from) = lock(&self.forwarded)
            .get(request_id)
            .filter(|from| from.root == chat_id)
            .cloned()
        else {
            return false;
        };
        // The child's settle retires the copy; a child that is already gone
        // never will, so retire it here.
        let stored = answers.clone();
        if !self.respond_input(&from.child, &from.request_id, answers) {
            self.retire_forward(request_id, Some(&stored));
        }
        true
    }

    /// Close a forwarded copy (idempotent), and end the root's awaiting-input
    /// hold with its last copy.
    fn retire_forward(&self, mirror_id: &str, answers: Option<&[UserInputAnswer]>) {
        let (from, last) = {
            let mut forwarded = lock(&self.forwarded);
            let Some(from) = forwarded.remove(mirror_id) else {
                return;
            };
            let last = !forwarded.values().any(|f| f.root == from.root);
            (from, last)
        };
        if let Some(handle) = self.doc_host().and_then(|host| host.open(&from.root).ok())
            && let Err(err) = handle.doc().resolve_input_with_answers(mirror_id, answers)
        {
            tracing::warn!(chat = %from.root, error = %err, "forwarded question resolve failed");
        }
        self.close_ask(&from.root, mirror_id);
        if last {
            self.release_awaiting_input(&from.root);
        } else {
            self.sync_asking(&from.root);
        }
    }

    /// Sidebar freshness: push a message-persist preview into the chat's workspace row.
    fn note_message(&self, chat_id: &str, text: &str) {
        if text.is_empty() || self.is_ephemeral(chat_id) {
            return; // temporary Side Chats never touch workspace rows
        }
        if let Some(ws) = self.workspace() {
            ws.note_message(chat_id, text);
        }
    }

    /// Record the chat's harness-native session id (and its cwd): live-process
    /// cache plus the durable workspace chat row — the row is what survives an
    /// engine restart.
    fn remember_harness_session(&self, chat_id: &str, session_id: &str, cwd: &str) {
        if session_id.is_empty() {
            return;
        }
        lock(&self.harness_sessions).insert(
            chat_id.to_string(),
            HarnessSessionRef {
                session_id: session_id.to_string(),
                cwd: cwd.to_string(),
            },
        );
        if self.is_ephemeral(chat_id) {
            // Temporary Side Chat: the in-memory map keeps resume continuity
            // within this process; the durable row is stamped at promotion.
            return;
        }
        if let Some(ws) = self.workspace() {
            ws.set_chat_harness_session(chat_id, session_id, cwd);
        }
    }

    // NB: there is deliberately no `forget_harness_session`. A run that dies
    // before SessionStarted means a child STARTUP failure (a stale id falls
    // back to a fresh session inside the harness), so tombstoning there would
    // sever good conversations. A truly stale id simply yields a fresh session
    // whose SessionStarted overwrites the row.

    /// The session id to resume for a run in `chat_id` launching from `cwd`
    /// (looked up on every dispatch):
    /// live-process cache → workspace chat row → journal scan (the crash path
    /// where the debounced row write never landed — SessionStarted/Done events
    /// are journaled per event, flushed immediately). Cwd-gated throughout:
    /// harness session stores are keyed by cwd, so a session created elsewhere
    /// never rides `--resume`. An empty stored id is the explicit tombstone —
    /// no resume, no falling through to staler sources.
    fn resume_for(&self, chat_id: &str, cwd: &str) -> Option<String> {
        let (session_id, session_cwd) = self.known_harness_session(chat_id)?;
        let cwd_ok = session_cwd.is_empty() || session_cwd == cwd;
        (!session_id.is_empty() && cwd_ok).then_some(session_id)
    }

    /// The chat's harness session id and the cwd it was created in, from the
    /// first source that knows it: live-process cache → workspace chat row →
    /// journal scan. The first source decides, tombstone (empty id) included.
    fn known_harness_session(&self, chat_id: &str) -> Option<(String, String)> {
        if let Some(known) = lock(&self.harness_sessions).get(chat_id).cloned() {
            return Some((known.session_id, known.cwd));
        }
        if let Some(ws) = self.workspace()
            && let Some((session_id, session_cwd)) = ws.chat_harness_session(chat_id)
        {
            return Some((session_id, session_cwd.unwrap_or_default()));
        }
        let (session_id, session_cwd) = self.journal_harness_session(chat_id)?;
        // Cache the journal hit (memory + row) so later dispatches skip the scan.
        self.remember_harness_session(chat_id, &session_id, &session_cwd);
        Some((session_id, session_cwd))
    }

    /// The last harness session id named anywhere in the chat's journal, with
    /// the cwd of the `SessionStarted` that governs it. `Done.session_id`
    /// inherits the cwd of the most recent `SessionStarted` (same run).
    fn journal_harness_session(&self, chat_id: &str) -> Option<(String, String)> {
        let events = match self.journal.replay(chat_id, 0) {
            Ok(events) => events,
            Err(err) => {
                tracing::warn!(chat = %chat_id, error = %err, "journal scan for harness session failed");
                return None;
            }
        };
        let mut current_cwd = String::new();
        let mut found: Option<(String, String)> = None;
        for (_, event) in events {
            match event {
                AgentEvent::SessionStarted {
                    session_id, cwd, ..
                } => {
                    current_cwd = cwd;
                    if !session_id.is_empty() {
                        found = Some((session_id, current_cwd.clone()));
                    }
                }
                AgentEvent::Done {
                    session_id: Some(session_id),
                    ..
                } if !session_id.is_empty() => {
                    found = Some((session_id, current_cwd.clone()));
                }
                _ => {}
            }
        }
        found
    }

    pub(super) fn finish_point(&self, chat_id: &str, point: FinishPoint) {
        let hook = lock(&self.finish_hook).clone();
        if let Some(hook) = hook {
            hook(chat_id, point);
        }
    }

    fn remove_run(&self, chat_id: &str, run_id: &str) {
        let mut runs = lock(&self.runs);
        if runs.get(chat_id).is_some_and(|h| h.run_id == run_id) {
            runs.remove(chat_id);
        }
    }
}
